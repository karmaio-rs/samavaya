//! What `#[model]` adds with samavaya's `serde` feature: the `Serialize` derive, relation fields
//! flattened into the model's map, and the checks that keep secrets out of it (decision 0020).

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::{Attribute, Field, Ident, LitStr, Meta, Path, Token, Type, parse_quote};

use crate::from_row::option_inner;

/// The `#[serde(..)]` arguments of `attrs`, including those inside a `#[cfg_attr(..)]`, which an
/// attribute macro sees unexpanded; its condition is taken to hold.
fn serde_metas(attrs: &[Attribute]) -> syn::Result<Vec<Meta>> {
    let mut metas = Vec::new();
    for attr in attrs {
        if attr.path().is_ident("serde") {
            metas.extend(attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?);
        } else if attr.path().is_ident("cfg_attr") {
            let args = attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
            for meta in args.iter().skip(1) {
                if let Meta::List(list) = meta
                    && list.path.is_ident("serde")
                {
                    metas.extend(list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?);
                }
            }
        }
    }
    Ok(metas)
}

/// The model's `rename_all` rule for serializing, as samavaya's runtime value, which renames a
/// relation's keys.
pub(crate) fn rename_all(krate: &Path, attrs: &[Attribute]) -> syn::Result<TokenStream> {
    let mut rule: Option<LitStr> = None;
    for meta in serde_metas(attrs)? {
        if !meta.path().is_ident("rename_all") {
            continue;
        }
        match &meta {
            Meta::NameValue(value) => match &value.value {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(lit),
                    ..
                }) => rule = Some(lit.clone()),
                other => return Err(syn::Error::new_spanned(other, "expected a string")),
            },
            Meta::List(list) => {
                list.parse_nested_meta(|nested| {
                    if nested.path.is_ident("serialize") {
                        rule = Some(nested.value()?.parse()?);
                    } else {
                        let _: LitStr = nested.value()?.parse()?;
                    }
                    Ok(())
                })?;
            }
            Meta::Path(_) => {}
        }
    }
    let variant = match rule.as_ref().map(LitStr::value).as_deref() {
        None | Some("lowercase" | "snake_case") => quote!(None),
        Some("UPPERCASE" | "SCREAMING_SNAKE_CASE") => quote!(Upper),
        Some("PascalCase") => quote!(Pascal),
        Some("camelCase") => quote!(Camel),
        Some("kebab-case") => quote!(Kebab),
        Some("SCREAMING-KEBAB-CASE") => quote!(ScreamingKebab),
        Some(_) => {
            return Err(syn::Error::new_spanned(rule, "unknown serde `rename_all` rule"));
        }
    };
    Ok(quote!(#krate::model::__private::SerdeRename::#variant))
}

/// Fails for a `#[derive(Serialize)]` the struct already has: `#[model]` derives it.
pub(crate) fn reject_derive(attrs: &[Attribute]) -> syn::Result<()> {
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("derive")) {
        let paths = attr.parse_args_with(Punctuated::<Path, Token![,]>::parse_terminated)?;
        if let Some(path) = paths
            .iter()
            .find(|path| path.segments.last().is_some_and(|segment| segment.ident == "Serialize"))
        {
            return Err(syn::Error::new_spanned(
                path,
                "`#[model]` derives `Serialize` with samavaya's `serde` feature: remove this derive",
            ));
        }
    }
    Ok(())
}

/// Whether the field is left out of the model's `Serialize`.
fn skipped(field: &Field) -> syn::Result<bool> {
    Ok(serde_metas(&field.attrs)?
        .iter()
        .any(|meta| meta.path().is_ident("skip") || meta.path().is_ident("skip_serializing")))
}

/// Fails for a `PasswordHash` or `Encrypted` column that the model's `Serialize` would write.
/// Neither implements `Serialize`, and serde's own error would suggest deriving it.
pub(crate) fn reject_secret(field: &Field) -> syn::Result<()> {
    let ty = option_inner(&field.ty).unwrap_or(&field.ty);
    let Type::Path(path) = ty else { return Ok(()) };
    let Some(secret) = path
        .path
        .segments
        .last()
        .map(|segment| &segment.ident)
        .filter(|ident| *ident == "PasswordHash" || *ident == "Encrypted")
    else {
        return Ok(());
    };
    if skipped(field)? {
        return Ok(());
    }
    let ident = field.ident.as_ref().expect("named fields have names").unraw();
    let message = if secret == "Encrypted" {
        format!(
            "`{ident}` is encrypted, so its value stays on the server: mark the field `#[serde(skip)]`, and send \
             the value yourself where it's needed"
        )
    } else {
        format!("`{ident}` holds a `PasswordHash`, which never leaves the server: mark the field `#[serde(skip)]`")
    };
    Err(syn::Error::new_spanned(&field.ty, message))
}

/// Marks a relation field to flatten into the model's map through the function [`function`]
/// generates, unless the field is skipped. Returns whether it did.
pub(crate) fn mark_relation(model: &Ident, field: &mut Field) -> syn::Result<bool> {
    let name = field
        .ident
        .as_ref()
        .expect("named fields have names")
        .unraw()
        .to_string();
    for meta in serde_metas(&field.attrs)? {
        if meta.path().is_ident("rename") || meta.path().is_ident("flatten") || meta.path().is_ident("serialize_with") {
            return Err(syn::Error::new_spanned(
                meta,
                format!(
                    "a relation serializes as the entries `{name}`, `{name}_count` and its other aggregates in the \
                     model's map, so this attribute can't apply to it: rename the field, or the model's keys with \
                     `#[serde(rename_all = \"..\")]`"
                ),
            ));
        }
    }
    if skipped(field)? {
        return Ok(false);
    }
    let path = format!("{model}::__serialize_{name}");
    field
        .attrs
        .push(parse_quote!(#[serde(flatten, serialize_with = #path)]));
    Ok(true)
}

/// The function that writes a relation field's entries: `posts`, `posts_count` and the other
/// aggregates.
pub(crate) fn function(krate: &Path, field: &Ident, ty: &Type, rename: &TokenStream) -> TokenStream {
    let name = field.unraw().to_string();
    let function = format_ident!("__serialize_{name}");
    quote! {
        #[doc(hidden)]
        fn #function<S: #krate::__serde::Serializer>(
            field: &#ty,
            serializer: S,
        ) -> ::core::result::Result<S::Ok, S::Error> {
            #krate::model::__private::SerializeRelation::__serialize(
                field,
                &#krate::model::__private::RelationKeys { field: #name, rename: #rename },
                serializer,
            )
        }
    }
}

/// The derive, with serde reached through samavaya.
pub(crate) fn derive(krate: &Path) -> TokenStream {
    let serde = format!("{}::__serde", quote!(#krate)).replace(' ', "");
    quote! {
        #[derive(#krate::__serde::Serialize)]
        #[serde(crate = #serde)]
    }
}

#[cfg(test)]
mod tests {
    use syn::{DeriveInput, Fields, parse_quote};

    use super::*;

    fn fields(input: &DeriveInput) -> Vec<Field> {
        let syn::Data::Struct(data) = &input.data else {
            unreachable!()
        };
        let Fields::Named(fields) = &data.fields else {
            unreachable!()
        };
        fields.named.iter().cloned().collect()
    }

    #[test]
    fn secrets_need_skipping() {
        let input: DeriveInput = parse_quote! {
            struct User {
                password: samavaya::hash::PasswordHash,
                token: Option<Encrypted<String>>,
                #[serde(skip)]
                skipped: PasswordHash,
                #[cfg_attr(feature = "serde", serde(skip_serializing))]
                configured: Encrypted<String>,
            }
        };
        let fields = fields(&input);
        let error = reject_secret(&fields[0]).unwrap_err().to_string();
        assert!(error.contains("`password` holds a `PasswordHash`"), "{error}");
        let error = reject_secret(&fields[1]).unwrap_err().to_string();
        assert!(error.contains("`token` is encrypted"), "{error}");
        assert!(reject_secret(&fields[2]).is_ok());
        assert!(reject_secret(&fields[3]).is_ok());
    }

    #[test]
    fn a_model_does_not_derive_serialize_itself() {
        let input: DeriveInput = parse_quote! {
            #[derive(Clone, serde::Serialize)]
            struct User { id: i64 }
        };
        let error = reject_derive(&input.attrs).unwrap_err().to_string();
        assert!(error.contains("remove this derive"), "{error}");
    }

    #[test]
    fn relations_take_no_rename() {
        let model: Ident = parse_quote!(User);
        let input: DeriveInput = parse_quote! {
            struct User {
                #[serde(rename = "articles")]
                posts: HasMany<Post>,
                #[serde(skip)]
                roles: BelongsToMany<Role>,
                tags: HasMany<Tag>,
            }
        };
        let mut fields = fields(&input);
        let error = mark_relation(&model, &mut fields[0]).unwrap_err().to_string();
        assert!(error.contains("`posts_count`"), "{error}");
        assert!(!mark_relation(&model, &mut fields[1]).unwrap());
        assert!(mark_relation(&model, &mut fields[2]).unwrap());
    }

    #[test]
    fn rename_all_rules() {
        let krate: Path = parse_quote!(::samavaya);
        let rule = |attrs: Vec<Attribute>| rename_all(&krate, &attrs).map(|tokens| tokens.to_string());
        assert!(rule(vec![]).unwrap().ends_with("None"));
        assert!(
            rule(vec![parse_quote!(#[serde(rename_all = "camelCase")])])
                .unwrap()
                .ends_with("Camel")
        );
        assert!(
            rule(vec![
                parse_quote!(#[serde(rename_all(serialize = "kebab-case", deserialize = "camelCase"))])
            ])
            .unwrap()
            .ends_with("Kebab")
        );
        assert!(rule(vec![parse_quote!(#[serde(rename_all = "Title Case")])]).is_err());
    }
}
