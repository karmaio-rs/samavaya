//! `#[derive(Morph)]`: the enum of the models a `MorphTo` relation can point to (decision 0017).

use proc_macro2::TokenStream;
use quote::quote;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields};

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let Data::Enum(data) = &input.data else {
        return Err(syn::Error::new(
            input.span(),
            "`#[derive(Morph)]` is for enums with one variant per model",
        ));
    };
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(
            input.generics.span(),
            "`#[derive(Morph)]` takes an enum without generics",
        ));
    }
    if data.variants.is_empty() {
        return Err(syn::Error::new(
            input.span(),
            "`#[derive(Morph)]` needs a variant per model",
        ));
    }
    let mut idents = Vec::new();
    let mut models = Vec::new();
    for variant in &data.variants {
        let model = match &variant.fields {
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 => fields.unnamed[0].ty.clone(),
            _ => {
                return Err(syn::Error::new(
                    variant.span(),
                    "each variant of a `#[derive(Morph)]` enum holds one model: `Post(Post)`",
                ));
            }
        };
        idents.push(variant.ident.clone());
        models.push(model);
    }

    let name = &input.ident;
    let name_str = name.to_string();
    let krate = crate::krate::crate_path(&input.attrs)?;
    let model = quote!(#krate::model::Model);
    let first = &models[0];
    let names = models.iter().map(|ty| quote!(<#ty as #model>::MORPH));
    let names_check = names.clone();
    let message =
        format!("two models of `{name}` have one morph name: give one another with `#[model(morph = \"..\")]`");
    let variant_strs = idents.iter().map(ToString::to_string);
    // With samavaya's `serde` feature, the enum serializes as its model, untagged.
    let serialize = if cfg!(feature = "serde") {
        quote! {
            impl #krate::__serde::Serialize for #name {
                fn serialize<S: #krate::__serde::Serializer>(
                    &self,
                    serializer: S,
                ) -> ::core::result::Result<S::Ok, S::Error> {
                    match self {
                        #(Self::#idents(model) => #krate::__serde::Serialize::serialize(model, serializer),)*
                    }
                }
            }
        }
    } else {
        quote!()
    };
    Ok(quote! {
        #serialize

        impl ::core::clone::Clone for #name {
            fn clone(&self) -> Self {
                match self {
                    #(Self::#idents(model) => Self::#idents(::core::clone::Clone::clone(model)),)*
                }
            }
        }

        impl ::core::fmt::Debug for #name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                match self {
                    #(Self::#idents(model) => f.debug_tuple(#variant_strs).field(model).finish(),)*
                }
            }
        }

        impl ::core::cmp::PartialEq for #name {
            #[allow(unreachable_patterns, reason = "an enum of one model has no other pair")]
            fn eq(&self, other: &Self) -> bool {
                match (self, other) {
                    #((Self::#idents(a), Self::#idents(b)) => a == b,)*
                    _ => false,
                }
            }
        }

        impl #krate::model::Morph for #name {
            type Key = <#first as #model>::Key;

            const NAMES: &'static [&'static str] = &[#(#names),*];

            fn morph_name(&self) -> &'static str {
                match self {
                    #(Self::#idents(_) => <#models as #model>::MORPH,)*
                }
            }

            fn key(&self) -> Self::Key {
                match self {
                    #(Self::#idents(model) => #model::key(model),)*
                }
            }

            fn __each<V: #krate::model::__private::MorphVisitor<Self>>(visitor: &mut V) {
                #(visitor.visit::<#models>();)*
            }
        }

        #(
            impl #krate::model::MorphOf<#name> for #models {
                fn __into_morph(self) -> #name {
                    #name::#idents(self)
                }
            }

            impl ::core::convert::From<#models> for #name {
                fn from(model: #models) -> Self {
                    Self::#idents(model)
                }
            }
        )*

        const _: () = ::core::assert!(
            #krate::model::__private::distinct(&[#(#names_check),*]),
            #message
        );

        const _: &str = #name_str;
    })
}
