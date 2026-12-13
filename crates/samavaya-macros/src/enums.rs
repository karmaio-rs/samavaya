//! `#[derive(Enum)]`: a unit-only enum stored as text, under the names serde gives its variants.

use proc_macro2::TokenStream;
use quote::quote;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, LitStr};

/// The `#[serde(..)]` options that name variants; others are serde's business.
#[derive(Default)]
struct SerdeNames {
    rename: Option<String>,
    rename_all: Option<String>,
    aliases: Vec<String>,
}

impl SerdeNames {
    fn parse(attrs: &[syn::Attribute]) -> syn::Result<Self> {
        let mut names = Self::default();
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
            attr.parse_nested_meta(|meta| {
                let text = || -> syn::Result<String> { Ok(meta.value()?.parse::<LitStr>()?.value()) };
                if meta.path.is_ident("rename") {
                    if !meta.input.peek(syn::Token![=]) {
                        return Err(meta.error(
                            "`#[derive(Enum)]` stores one name per variant: use `rename = \"..\"`, not separate \
                             serialize and deserialize names",
                        ));
                    }
                    names.rename = Some(text()?);
                } else if meta.path.is_ident("rename_all") {
                    if !meta.input.peek(syn::Token![=]) {
                        return Err(meta.error("`#[derive(Enum)]` needs one `rename_all = \"..\"` for both directions"));
                    }
                    names.rename_all = Some(text()?);
                } else if meta.path.is_ident("alias") {
                    names.aliases.push(text()?);
                } else if meta.input.peek(syn::Token![=]) {
                    meta.value()?.parse::<syn::Expr>()?;
                } else if meta.input.peek(syn::token::Paren) {
                    let content;
                    syn::parenthesized!(content in meta.input);
                    content.parse::<TokenStream>()?;
                }
                Ok(())
            })?;
        }
        Ok(names)
    }
}

/// A variant's name under serde's `rename_all` rule, as serde computes it.
fn renamed(variant: &str, rule: &str) -> Option<String> {
    let snake = || {
        let mut snake = String::new();
        for (i, ch) in variant.char_indices() {
            if i > 0 && ch.is_uppercase() {
                snake.push('_');
            }
            snake.push(ch.to_ascii_lowercase());
        }
        snake
    };
    Some(match rule {
        "lowercase" => variant.to_ascii_lowercase(),
        "UPPERCASE" => variant.to_ascii_uppercase(),
        "PascalCase" => variant.to_owned(),
        "camelCase" => {
            // serde lowercases the first byte; split on a character so a non-ASCII name can't panic.
            let split = variant.chars().next().map_or(0, char::len_utf8);
            variant[..split].to_ascii_lowercase() + &variant[split..]
        }
        "snake_case" => snake(),
        "SCREAMING_SNAKE_CASE" => snake().to_ascii_uppercase(),
        "kebab-case" => snake().replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => snake().to_ascii_uppercase().replace('_', "-"),
        _ => return None,
    })
}

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let Data::Enum(data) = &input.data else {
        return Err(syn::Error::new(input.span(), "`#[derive(Enum)]` is for enums"));
    };
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(
            input.generics.span(),
            "`#[derive(Enum)]` takes an enum without generics",
        ));
    }
    let container = SerdeNames::parse(&input.attrs)?;

    let mut idents = Vec::new();
    let mut names = Vec::new();
    let mut patterns = Vec::new();
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(syn::Error::new(
                variant.span(),
                "`#[derive(Enum)]` stores variants without fields; store data-carrying enums in a JSON column",
            ));
        }
        let own = SerdeNames::parse(&variant.attrs)?;
        let ident = variant.ident.to_string();
        let name = match (&own.rename, &container.rename_all) {
            (Some(name), _) => name.clone(),
            (None, Some(rule)) => renamed(&ident, rule).ok_or_else(|| {
                syn::Error::new(
                    input.span(),
                    format!("`#[derive(Enum)]` doesn't know `rename_all = \"{rule}\"`"),
                )
            })?,
            (None, None) => ident,
        };
        let mut accepted = vec![name.clone()];
        accepted.extend(own.aliases);
        idents.push(variant.ident.clone());
        names.push(name);
        patterns.push(quote!(#(#accepted)|*));
    }

    let name = &input.ident;
    let name_str = name.to_string();
    let krate = crate::krate::crate_path(&input.attrs)?;
    let driver = quote!(#krate::driver);
    Ok(quote! {
        impl #krate::model::Enum for #name {
            const NAMES: &'static [&'static str] = &[#(#names),*];

            fn name(&self) -> &'static str {
                match self {
                    #(Self::#idents => #names,)*
                }
            }

            fn from_name(name: &str) -> ::core::option::Option<Self> {
                match name {
                    #(#patterns => ::core::option::Option::Some(Self::#idents),)*
                    _ => ::core::option::Option::None,
                }
            }
        }

        impl<DB: #driver::Database> #driver::types::Type<DB> for #name
        where
            str: #driver::types::Type<DB>,
        {
            fn type_info() -> <DB as #driver::Database>::TypeInfo {
                <str as #driver::types::Type<DB>>::type_info()
            }

            fn compatible(ty: &<DB as #driver::Database>::TypeInfo) -> bool {
                <str as #driver::types::Type<DB>>::compatible(ty)
            }
        }

        impl<DB: #driver::Database> #driver::Encode<DB> for #name
        where
            for<'a> &'a str: #driver::Encode<DB>,
        {
            fn encode_by_ref(
                &self,
                buf: &mut <DB as #driver::Database>::ArgumentBuffer,
            ) -> ::core::result::Result<#driver::encode::IsNull, #driver::error::BoxDynError> {
                <&str as #driver::Encode<DB>>::encode(#krate::model::Enum::name(self), buf)
            }
        }

        impl<'r, DB: #driver::Database> #driver::Decode<'r, DB> for #name
        where
            &'r str: #driver::Decode<'r, DB>,
        {
            fn decode(
                value: <DB as #driver::Database>::ValueRef<'r>,
            ) -> ::core::result::Result<Self, #driver::error::BoxDynError> {
                let text = <&'r str as #driver::Decode<'r, DB>>::decode(value)?;
                <Self as #krate::model::Enum>::from_name(text)
                    .ok_or_else(|| ::std::format!("`{text}` is not a `{}`", #name_str).into())
            }
        }

        /// Bound as text, like a `String`.
        impl<DB: #krate::Backend> #krate::db::IntoExpr<DB> for #name
        where
            ::std::string::String: #krate::db::IntoExpr<DB>,
        {
            fn into_expr(self) -> #krate::db::Expr<DB> {
                #krate::db::IntoExpr::<DB>::into_expr(::std::string::String::from(
                    #krate::model::Enum::name(&self),
                ))
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::renamed;

    #[test]
    fn variants_are_renamed_as_serde_does() {
        for (rule, name) in [
            ("lowercase", "inprogress"),
            ("UPPERCASE", "INPROGRESS"),
            ("PascalCase", "InProgress"),
            ("camelCase", "inProgress"),
            ("snake_case", "in_progress"),
            ("SCREAMING_SNAKE_CASE", "IN_PROGRESS"),
            ("kebab-case", "in-progress"),
            ("SCREAMING-KEBAB-CASE", "IN-PROGRESS"),
        ] {
            assert_eq!(renamed("InProgress", rule).as_deref(), Some(name), "{rule}");
        }
        assert_eq!(renamed("InProgress", "Title Case"), None);
    }
}
