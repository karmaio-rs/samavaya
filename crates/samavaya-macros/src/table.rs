//! `#[derive(Table)]`: typed columns, a query, and row decoding for a table without a model.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, parse_quote};

use crate::from_row::{self, ContainerAttrs, FieldAttrs, column_name};

/// The enum of a `MorphKey<E>` field's type.
fn morph_key(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(path) = ty else { return None };
    let segment = path.path.segments.last()?;
    if segment.ident != "MorphKey" {
        return None;
    }
    match &segment.arguments {
        syn::PathArguments::AngleBracketed(args) => args.args.iter().find_map(|arg| match arg {
            syn::GenericArgument::Type(ty) => Some(ty),
            _ => None,
        }),
        _ => None,
    }
}

/// `RoleUser` is `role_user`: snake_case and singular, as for pivot tables.
pub(crate) fn snake_case(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c.is_uppercase() {
            let prev = i.checked_sub(1).map(|p| chars[p]);
            let next = chars.get(i + 1);
            let boundary = prev.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit())
                || (prev.is_some_and(char::is_uppercase) && next.is_some_and(|n| n.is_lowercase()));
            if boundary {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let container = ContainerAttrs::parse(&input.attrs)?;
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new(input.span(), "`Table` can be derived for structs only"));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new(
            input.span(),
            "`Table` needs a struct with named fields, one per column",
        ));
    };

    let krate = container.krate.clone().unwrap_or_else(|| parse_quote!(::samavaya));
    let name = &input.ident;
    let vis = &input.vis;
    let table = container.table.clone().unwrap_or_else(|| snake_case(&name.to_string()));
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();

    let mut columns = Vec::new();
    let mut names = Vec::new();
    let mut required = Vec::new();
    let mut typed_fields = Vec::new();
    let mut created_at = None;
    let mut updated_at = None;
    // The input with `MorphKey` fields embedded, for decoding.
    let mut decoded = input.clone();
    for field in &fields.named {
        let attrs = FieldAttrs::parse(&field.attrs).map_err(|e| syn::Error::new(field.span(), e.to_string()))?;
        if attrs.skip || attrs.flatten {
            continue;
        }
        let ident = field.ident.as_ref().expect("named fields have names");
        let column = column_name(ident, &attrs, &container);
        // A `MorphKey` spans `{field}_type` and `{field}_id`.
        if let Some(morph) = morph_key(&field.ty) {
            names.push(format!("{column}_type"));
            names.push(format!("{column}_id"));
            required.push(format!("{column}_type"));
            required.push(format!("{column}_id"));
            let name = ident.to_string();
            let check = format_ident!("__samavaya_morph_{}", name.strip_prefix("r#").unwrap_or(&name));
            columns.push(quote! {
                /// Checks that `T` is one of this field's models.
                #[doc(hidden)]
                #vis const fn #check<T: #krate::model::MorphOf<#morph>>() {}
            });
            if let Data::Struct(data) = &mut decoded.data {
                let field = data
                    .fields
                    .iter_mut()
                    .find(|f| f.ident.as_ref() == Some(ident))
                    .expect("the same field");
                let prefix = column.clone();
                field.attrs.push(parse_quote!(#[samavaya(embed = #prefix)]));
            }
            continue;
        }
        // A `try_from` column holds the type the field converts from.
        let ty = attrs.try_from.as_ref().unwrap_or(&field.ty);
        let doc = format!("The `{column}` column.");
        let stamp = ident == "created_at" || ident == "updated_at";
        if ident == "created_at" {
            created_at = Some((ty.clone(), column.clone()));
        } else if ident == "updated_at" {
            updated_at = Some((ty.clone(), column.clone()));
        }
        if !stamp && !attrs.db_default && from_row::option_inner(ty).is_none() {
            required.push(column.clone());
        }
        names.push(column.clone());
        let id = field_id(ident);
        typed_fields.push(quote! {
            #[automatically_derived]
            impl #impl_generics #krate::db::__private::TypedField<#id> for #name #ty_generics #where_clause {
                type Value = #ty;
            }
        });
        columns.push(quote! {
            #[doc = #doc]
            #vis const #ident: #krate::db::Column<Self, #ty> = #krate::db::Column::new(#table, #column);
        });
    }

    let from_row = from_row::expand_with(
        &decoded,
        &from_row::Options {
            prefixed: true,
            krate: Some(krate.clone()),
            ..Default::default()
        },
    )?;
    let query_doc = format!("A query on `{table}`, which returns `{name}`s.");

    // Join-table writes set the timestamps, with one instant when both have the same type.
    let mut stamp_generics = input.generics.clone();
    stamp_generics.params.push(parse_quote!(__DB: #krate::Backend));
    let (stamp_impl_generics, _, _) = stamp_generics.split_for_impl();
    let mut stamp_where = where_clause.cloned().unwrap_or_else(|| parse_quote!(where));
    for (ty, _) in created_at.iter().chain(&updated_at) {
        stamp_where
            .predicates
            .push(parse_quote!(#ty: #krate::model::__private::StampValue<__DB>));
    }
    let same_type = matches!((&created_at, &updated_at), (Some((a, _)), Some((b, _))) if quote!(#a).to_string() == quote!(#b).to_string());
    let push = |stamp: &Option<(syn::Type, String)>, insert_only: bool, shared: bool| match stamp {
        Some((ty, column)) => {
            let now = if shared {
                quote!(::core::clone::Clone::clone(&now))
            } else {
                quote!(<#ty as #krate::model::Timestamp>::now_with_precision(#krate::model::__private::default_time_precision()))
            };
            let push = quote! {
                stamps.push((#column, #krate::db::IntoExpr::<__DB>::into_expr(#now)));
            };
            if insert_only {
                quote!(if write == #krate::db::__private::JoinWrite::Insert { #push })
            } else {
                push
            }
        }
        None => quote!(),
    };
    let shared_now = if same_type {
        let (ty, _) = created_at.as_ref().expect("checked above");
        quote!(let now = <#ty as #krate::model::Timestamp>::now_with_precision(#krate::model::__private::default_time_precision());)
    } else {
        quote!()
    };
    let push_created = push(&created_at, true, same_type);
    let push_updated = push(&updated_at, false, same_type);

    Ok(quote! {
        #from_row

        #[automatically_derived]
        impl #impl_generics #krate::db::Record for #name #ty_generics #where_clause {}

        #[automatically_derived]
        impl #impl_generics #krate::db::Table for #name #ty_generics #where_clause {
            const NAME: &'static str = #table;
            const __COLUMNS: &'static [&'static str] = &[#(#names),*];
            const __REQUIRED: &'static [&'static str] = &[#(#required),*];
        }

        #(#typed_fields)*

        #[automatically_derived]
        impl #stamp_impl_generics #krate::db::__private::JoinStamps<__DB> for #name #ty_generics #stamp_where {
            #[allow(unused_variables, unused_mut, reason = "a table without timestamps sets none")]
            fn __stamps(write: #krate::db::__private::JoinWrite) -> ::std::vec::Vec<(&'static str, #krate::db::Expr<__DB>)> {
                let mut stamps = ::std::vec::Vec::new();
                #shared_now
                #push_created
                #push_updated
                stamps
            }
        }

        #[automatically_derived]
        #[allow(non_upper_case_globals, reason = "columns are named after their fields")]
        impl #impl_generics #name #ty_generics #where_clause {
            #(#columns)*

            #[doc = #query_doc]
            #vis fn query() -> #krate::db::Builder<Self> {
                <Self as #krate::db::Table>::query()
            }
        }
    })
}

/// The number that stands for a field's name where a type is needed (`TypedField`), so
/// `#[derive(Fill)]` can name the column types of a struct it doesn't see: FNV-1a of the name. Two
/// names of one struct with the same number would fail to compile as conflicting impls.
pub(crate) fn field_id(field: &syn::Ident) -> u64 {
    let name = field.to_string();
    let name = name.strip_prefix("r#").unwrap_or(&name);
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::snake_case;

    #[test]
    fn table_names_are_snake_case() {
        for (name, table) in [
            ("RoleUser", "role_user"),
            ("User", "user"),
            ("HTTPRequestLog", "http_request_log"),
            ("Log2Entry", "log2_entry"),
            ("already_snake", "already_snake"),
        ] {
            assert_eq!(snake_case(name), table);
        }
    }
}
