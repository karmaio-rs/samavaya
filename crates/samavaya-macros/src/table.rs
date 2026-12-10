//! `#[derive(Table)]`: typed columns, a query, and row decoding for a table without a model.

use proc_macro2::TokenStream;
use quote::quote;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, parse_quote};

use crate::from_row::{self, ContainerAttrs, FieldAttrs, column_name};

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
    for field in &fields.named {
        let attrs = FieldAttrs::parse(&field.attrs).map_err(|e| syn::Error::new(field.span(), e.to_string()))?;
        if attrs.skip || attrs.flatten {
            continue;
        }
        let ident = field.ident.as_ref().expect("named fields have names");
        let column = column_name(ident, &attrs, &container);
        // A `try_from` column holds the type the field converts from.
        let ty = attrs.try_from.as_ref().unwrap_or(&field.ty);
        let doc = format!("The `{column}` column.");
        names.push(column.clone());
        columns.push(quote! {
            #[doc = #doc]
            #vis const #ident: #krate::db::Column<Self, #ty> = #krate::db::Column::new(#table, #column);
        });
    }

    let from_row = from_row::expand_with(
        input,
        &from_row::Options {
            prefixed: true,
            ..Default::default()
        },
    )?;
    let query_doc = format!("A query on `{table}`, which returns `{name}`s.");

    Ok(quote! {
        #from_row

        #[automatically_derived]
        impl #impl_generics #krate::db::Record for #name #ty_generics #where_clause {}

        #[automatically_derived]
        impl #impl_generics #krate::db::Table for #name #ty_generics #where_clause {
            const NAME: &'static str = #table;
            const __COLUMNS: &'static [&'static str] = &[#(#names),*];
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
