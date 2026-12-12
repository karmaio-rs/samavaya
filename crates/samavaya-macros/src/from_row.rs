//! `#[derive(FromRow)]`: decodes a struct from a row of any backend, as SQLx's derive does.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::{
    Attribute, Data, DeriveInput, Fields, GenericArgument, GenericParam, Lifetime, LitStr, PathArguments, Type,
    WherePredicate, parse_quote,
};

/// How field names become column names.
#[derive(Clone, Copy)]
enum RenameAll {
    Lower,
    Upper,
    Snake,
    ScreamingSnake,
    Kebab,
    Camel,
    Pascal,
}

impl RenameAll {
    fn parse(lit: &LitStr) -> syn::Result<Self> {
        Ok(match lit.value().as_str() {
            "lowercase" => Self::Lower,
            "UPPERCASE" => Self::Upper,
            "snake_case" => Self::Snake,
            "SCREAMING_SNAKE_CASE" => Self::ScreamingSnake,
            "kebab-case" => Self::Kebab,
            "camelCase" => Self::Camel,
            "PascalCase" => Self::Pascal,
            _ => {
                return Err(syn::Error::new(
                    lit.span(),
                    "expected one of \"lowercase\", \"UPPERCASE\", \"snake_case\", \"SCREAMING_SNAKE_CASE\", \
                     \"kebab-case\", \"camelCase\" or \"PascalCase\"",
                ));
            }
        })
    }

    /// Converts a snake_case field name.
    fn apply(self, name: &str) -> String {
        let words = name.split('_').filter(|w| !w.is_empty());
        let capitalized = |w: &str| {
            let mut chars = w.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        };
        match self {
            Self::Lower => name.to_lowercase(),
            Self::Upper => name.to_uppercase(),
            Self::Snake => name.to_owned(),
            Self::ScreamingSnake => name.to_uppercase(),
            Self::Kebab => words.collect::<Vec<_>>().join("-"),
            Self::Pascal => words.map(capitalized).collect(),
            Self::Camel => words
                .enumerate()
                .map(|(i, w)| if i == 0 { w.to_owned() } else { capitalized(w) })
                .collect(),
        }
    }
}

#[derive(Default)]
pub(crate) struct ContainerAttrs {
    pub(crate) table: Option<String>,
    rename_all: Option<RenameAll>,
    default: bool,
    pub(crate) krate: Option<syn::Path>,
}

#[derive(Default)]
pub(crate) struct FieldAttrs {
    pub(crate) rename: Option<String>,
    default: bool,
    pub(crate) flatten: bool,
    pub(crate) skip: bool,
    json: bool,
    pub(crate) try_from: Option<Type>,
    /// `#[model]` only: the key.
    pub(crate) key: bool,
    /// `#[model]` only: the column has a database default.
    pub(crate) db_default: bool,
    /// `#[model]` only: an embedded struct, and its prefix if not the field's name.
    pub(crate) embed: Option<Option<String>>,
}

fn samavaya_attrs(attrs: &[Attribute]) -> impl Iterator<Item = &Attribute> {
    attrs.iter().filter(|attr| attr.path().is_ident("samavaya"))
}

impl ContainerAttrs {
    pub(crate) fn parse(attrs: &[Attribute]) -> syn::Result<Self> {
        let mut parsed = Self::default();
        for attr in samavaya_attrs(attrs) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename_all") {
                    parsed.rename_all = Some(RenameAll::parse(&meta.value()?.parse()?)?);
                } else if meta.path.is_ident("default") {
                    parsed.default = true;
                } else if meta.path.is_ident("crate") {
                    let path: LitStr = meta.value()?.parse()?;
                    parsed.krate = Some(path.parse()?);
                } else if meta.path.is_ident("table") {
                    parsed.table = Some(meta.value()?.parse::<LitStr>()?.value());
                } else {
                    return Err(
                        meta.error("expected `table = \"..\"`, `rename_all = \"..\"`, `default` or `crate = \"..\"`")
                    );
                }
                Ok(())
            })?;
        }
        Ok(parsed)
    }
}

impl FieldAttrs {
    pub(crate) fn parse(attrs: &[Attribute]) -> syn::Result<Self> {
        let mut parsed = Self::default();
        for attr in samavaya_attrs(attrs) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    parsed.rename = Some(meta.value()?.parse::<LitStr>()?.value());
                } else if meta.path.is_ident("default") {
                    parsed.default = true;
                } else if meta.path.is_ident("flatten") {
                    parsed.flatten = true;
                } else if meta.path.is_ident("skip") {
                    parsed.skip = true;
                } else if meta.path.is_ident("json") {
                    parsed.json = true;
                } else if meta.path.is_ident("try_from") {
                    parsed.try_from = Some(meta.value()?.parse::<LitStr>()?.parse()?);
                } else if meta.path.is_ident("key") {
                    parsed.key = true;
                } else if meta.path.is_ident("db_default") {
                    parsed.db_default = true;
                } else if meta.path.is_ident("embed") {
                    parsed.embed = Some(if meta.input.peek(syn::Token![=]) {
                        Some(meta.value()?.parse::<LitStr>()?.value())
                    } else {
                        None
                    });
                } else {
                    return Err(meta.error(
                        "expected `rename = \"..\"`, `default`, `flatten`, `skip`, `json`, `try_from = \"..\"`, \
                         or on a `#[model]`, `key`, `db_default` or `embed`",
                    ));
                }
                Ok(())
            })?;
        }

        let conflicting = [
            parsed.flatten,
            parsed.skip,
            parsed.json,
            parsed.try_from.is_some(),
            parsed.embed.is_some(),
        ]
        .into_iter()
        .filter(|&set| set)
        .count();
        if conflicting > 1 {
            return Err(syn::Error::new(
                Span::call_site(),
                "a field takes at most one of `flatten`, `skip`, `json`, `try_from` and `embed`",
            ));
        }
        Ok(parsed)
    }
}

/// The `T` of an `Option<T>`.
pub(crate) fn option_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else { return None };
    let segment = path.path.segments.last()?;
    if segment.ident != "Option" {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    match args.args.first()? {
        GenericArgument::Type(inner) if args.args.len() == 1 => Some(inner),
        _ => None,
    }
}

/// The column prefix of an embedded field: its own prefix or the field's name, then `_`, or
/// nothing for an empty prefix.
pub(crate) fn embed_prefix(ident: &syn::Ident, prefix: &Option<String>) -> String {
    let name = ident.to_string();
    let prefix = prefix
        .clone()
        .unwrap_or_else(|| name.strip_prefix("r#").unwrap_or(&name).to_owned());
    if prefix.is_empty() {
        prefix
    } else {
        format!("{prefix}_")
    }
}

/// The column a named field reads: its `rename`, or its name after the struct's `rename_all`.
pub(crate) fn column_name(ident: &syn::Ident, attrs: &FieldAttrs, container: &ContainerAttrs) -> String {
    let field_name = ident.to_string();
    let field_name = field_name.strip_prefix("r#").unwrap_or(&field_name);
    attrs.rename.clone().unwrap_or_else(|| {
        container
            .rename_all
            .map_or_else(|| field_name.to_owned(), |rename| rename.apply(field_name))
    })
}

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    expand_with(input, &Options::default())
}

/// What `#[model]` and `#[derive(Table)]` add to the derive.
#[derive(Default)]
pub(crate) struct Options {
    /// Fields that aren't columns, and the expressions that initialize them.
    pub(crate) inits: Vec<(syn::Ident, TokenStream)>,
    /// Also implement `Prefixed`, which decodes the struct from columns with a name prefix.
    pub(crate) prefixed: bool,
    /// The path to samavaya, when the caller knows it from its own attribute (`#[model(crate =
    /// "..")]`); otherwise `#[samavaya(crate = "..")]` or `::samavaya`.
    pub(crate) krate: Option<syn::Path>,
}

pub(crate) fn expand_with(input: &DeriveInput, options: &Options) -> syn::Result<TokenStream> {
    let container = ContainerAttrs::parse(&input.attrs)?;
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new(
            input.span(),
            "`FromRow` can be derived for structs only",
        ));
    };

    let krate = options
        .krate
        .clone()
        .or_else(|| container.krate.clone())
        .unwrap_or_else(|| parse_quote!(::samavaya));
    let driver = quote!(#krate::driver);
    let name = &input.ident;
    let row = format_ident!("__R");

    // The row's lifetime: the struct's own if it has one, so borrowed fields decode from the row.
    let lifetimes: Vec<&Lifetime> = input.generics.lifetimes().map(|l| &l.lifetime).collect();
    if lifetimes.len() > 1 {
        return Err(syn::Error::new(
            input.generics.span(),
            "`FromRow` supports at most one lifetime parameter, which borrows from the row",
        ));
    }
    let own_lifetime = lifetimes.first().map(|&l| l.clone());
    let r = own_lifetime
        .clone()
        .unwrap_or_else(|| Lifetime::new("'__r", Span::call_site()));

    let mut generics = input.generics.clone();
    if own_lifetime.is_none() {
        generics.params.insert(0, GenericParam::Lifetime(parse_quote!(#r)));
    }
    generics.params.push(parse_quote!(#row: #driver::Row));
    let database = quote!(<#row as #driver::Row>::Database);
    let named = matches!(data.fields, Fields::Named(_));

    // The reads, and their bounds: by column name, or with `prefix` before each name.
    let reads_for = |prefixed: bool| -> syn::Result<(Vec<TokenStream>, Vec<WherePredicate>)> {
        let decodes = |ty: &Type| -> WherePredicate {
            parse_quote!(#ty: #driver::Decode<#r, #database> + #driver::Type<#database>)
        };
        let mut predicates: Vec<WherePredicate> = Vec::new();
        let mut reads = Vec::new();
        if named {
            if prefixed {
                predicates.push(parse_quote!(for<'__a> &'__a str: #driver::ColumnIndex<#row>));
            } else {
                predicates.push(parse_quote!(&'static str: #driver::ColumnIndex<#row>));
            }
        } else if !data.fields.is_empty() {
            predicates.push(parse_quote!(usize: #driver::ColumnIndex<#row>));
        }

        for (index, field) in data.fields.iter().enumerate() {
            if let Some(ident) = &field.ident
                && let Some((_, init)) = options.inits.iter().find(|(name, _)| name == ident)
            {
                reads.push(quote!(#ident: #init));
                continue;
            }

            let attrs = FieldAttrs::parse(&field.attrs).map_err(|e| syn::Error::new(field.span(), e.to_string()))?;
            let ty = &field.ty;

            let key = match &field.ident {
                Some(ident) => {
                    let column = column_name(ident, &attrs, &container);
                    if prefixed {
                        quote!(::std::format!("{}{}", prefix, #column).as_str())
                    } else {
                        quote!(#column)
                    }
                }
                None => quote!(#index),
            };
            let key_text = match &field.ident {
                Some(ident) => {
                    let column = column_name(ident, &attrs, &container);
                    if prefixed {
                        quote!(::std::format!("{}{}", prefix, #column))
                    } else {
                        quote!(::std::string::ToString::to_string(#column))
                    }
                }
                None => quote!(::std::string::ToString::to_string(&#key)),
            };

            let value = if attrs.skip {
                predicates.push(parse_quote!(#ty: ::core::default::Default));
                quote!(::core::default::Default::default())
            } else if let (Some(prefix), Some(ident)) = (&attrs.embed, &field.ident) {
                let prefix = embed_prefix(ident, prefix);
                predicates.push(parse_quote!(#ty: #krate::db::__private::Prefixed<#r, #row>));
                let prefix = if prefixed {
                    quote!(&::std::format!("{}{}", prefix, #prefix))
                } else {
                    quote!(#prefix)
                };
                quote!(<#ty as #krate::db::__private::Prefixed<#r, #row>>::__from_prefixed(row, #prefix)?)
            } else if attrs.flatten {
                if prefixed {
                    predicates.push(parse_quote!(#ty: #krate::db::__private::Prefixed<#r, #row>));
                    quote!(<#ty as #krate::db::__private::Prefixed<#r, #row>>::__from_prefixed(row, prefix)?)
                } else {
                    predicates.push(parse_quote!(#ty: #driver::FromRow<#r, #row>));
                    quote!(<#ty as #driver::FromRow<#r, #row>>::from_row(row)?)
                }
            } else {
                let (decoded, convert) = if attrs.json {
                    match option_inner(ty) {
                        // Both SQL `NULL` and JSON `null` read as `None`.
                        Some(inner) => {
                            let json: Type = parse_quote!(
                                ::core::option::Option<#driver::types::Json<::core::option::Option<#inner>>>
                            );
                            (json, quote!(.and_then(|json| json.0)))
                        }
                        None => (parse_quote!(#driver::types::Json<#ty>), quote!(.0)),
                    }
                } else if let Some(from) = &attrs.try_from {
                    predicates.push(parse_quote!(#ty: ::core::convert::TryFrom<#from>));
                    predicates.push(parse_quote!(
                        <#ty as ::core::convert::TryFrom<#from>>::Error:
                            ::core::convert::Into<#driver::error::BoxDynError>
                    ));
                    (
                        from.clone(),
                        quote!(.try_into().map_err(|source: <#ty as ::core::convert::TryFrom<#from>>::Error| {
                            #driver::Error::ColumnDecode { index: #key_text, source: source.into() }
                        })?),
                    )
                } else {
                    (ty.clone(), quote!())
                };
                predicates.push(decodes(&decoded));

                let read = quote!(#driver::Row::try_get::<#decoded, _>(row, #key));
                if attrs.default || container.default {
                    predicates.push(parse_quote!(#ty: ::core::default::Default));
                    quote! {
                        match #read {
                            ::core::result::Result::Ok(value) => value #convert,
                            ::core::result::Result::Err(#driver::Error::ColumnNotFound(_)) => ::core::default::Default::default(),
                            ::core::result::Result::Err(error) => return ::core::result::Result::Err(error),
                        }
                    }
                } else {
                    quote!(#read? #convert)
                }
            };

            reads.push(match &field.ident {
                Some(ident) => quote!(#ident: #value),
                None => value,
            });
        }
        Ok((reads, predicates))
    };

    let construct = |reads: &[TokenStream]| match &data.fields {
        Fields::Named(_) => quote!(#name { #(#reads),* }),
        Fields::Unnamed(_) => quote!(#name(#(#reads),*)),
        Fields::Unit => quote!(#name),
    };

    let (impl_generics, _, _) = generics.split_for_impl();
    let (_, ty_generics, where_clause) = input.generics.split_for_impl();
    let base_where = where_clause.cloned().unwrap_or_else(|| parse_quote!(where));

    let (reads, predicates) = reads_for(false)?;
    let construct_plain = construct(&reads);
    let mut plain_where = base_where.clone();
    plain_where.predicates.extend(predicates);
    let mut tokens = quote! {
        #[automatically_derived]
        impl #impl_generics #driver::FromRow<#r, #row> for #name #ty_generics #plain_where {
            fn from_row(row: &#r #row) -> ::core::result::Result<Self, #driver::Error> {
                ::core::result::Result::Ok(#construct_plain)
            }
        }
    };

    if options.prefixed && named {
        let (reads, predicates) = reads_for(true)?;
        let construct_prefixed = construct(&reads);
        let mut prefixed_where = base_where;
        prefixed_where.predicates.extend(predicates);
        tokens.extend(quote! {
            #[automatically_derived]
            impl #impl_generics #krate::db::__private::Prefixed<#r, #row> for #name #ty_generics #prefixed_where {
                fn __from_prefixed(
                    row: &#r #row,
                    prefix: &str,
                ) -> ::core::result::Result<Self, #driver::Error> {
                    ::core::result::Result::Ok(#construct_prefixed)
                }
            }
        });
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::RenameAll;

    #[test]
    fn renames_snake_case_field_names() {
        let cases = [
            (RenameAll::Lower, "email_address"),
            (RenameAll::Upper, "EMAIL_ADDRESS"),
            (RenameAll::Snake, "email_address"),
            (RenameAll::ScreamingSnake, "EMAIL_ADDRESS"),
            (RenameAll::Kebab, "email-address"),
            (RenameAll::Camel, "emailAddress"),
            (RenameAll::Pascal, "EmailAddress"),
        ];
        for (rename, expected) in cases {
            assert_eq!(rename.apply("email_address"), expected);
        }
    }
}
