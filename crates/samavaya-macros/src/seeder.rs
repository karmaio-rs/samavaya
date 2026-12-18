//! `#[seeder]`: makes an async function a seeder.

use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{ItemFn, LitStr, Path, ReturnType, Token, parse_quote};

/// `#[seeder]`, `#[seeder(default, without_events)]` or `#[seeder(crate = "..")]`.
pub(crate) struct Args {
    default: bool,
    without_events: bool,
    krate: Path,
}

impl Parse for Args {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut args = Self {
            default: false,
            without_events: false,
            krate: parse_quote!(::samavaya),
        };
        while !input.is_empty() {
            if input.peek(Token![crate]) {
                input.parse::<Token![crate]>()?;
                input.parse::<Token![=]>()?;
                args.krate = input.parse::<LitStr>()?.parse()?;
            } else {
                let name: syn::Ident = input.parse()?;
                match name.to_string().as_str() {
                    "default" => args.default = true,
                    "without_events" => args.without_events = true,
                    _ => {
                        return Err(syn::Error::new(
                            name.span(),
                            "expected `default`, `without_events` or `crate = \"..\"`",
                        ));
                    }
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(args)
    }
}

pub(crate) fn expand(args: Args, item: ItemFn) -> syn::Result<TokenStream> {
    let ItemFn {
        attrs, vis, sig, block, ..
    } = item;
    let shape = "a seeder is an async function without parameters that returns `Result<(), E>`, such as \
                 `async fn roles() -> samavaya::Result<()>`";
    if sig.asyncness.is_none() || !sig.inputs.is_empty() || sig.variadic.is_some() {
        return Err(syn::Error::new_spanned(&sig, shape));
    }
    if !sig.generics.params.is_empty() || sig.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(&sig.generics, "a seeder has no generics"));
    }
    if sig.constness.is_some() || !matches!(sig.safety, syn::Safety::Default) || sig.abi.is_some() {
        return Err(syn::Error::new_spanned(&sig, shape));
    }
    let ReturnType::Type(_, output) = &sig.output else {
        return Err(syn::Error::new_spanned(&sig, shape));
    };
    let Args {
        default,
        without_events,
        krate,
    } = args;
    let ident = &sig.ident;
    let name = ident.to_string();
    let name = name.trim_start_matches("r#");
    let p = quote!(#krate::db::__private);
    let path = quote!(::core::concat!(::core::module_path!(), "::", #name));

    Ok(quote! {
        #(#attrs)*
        #vis async fn #ident() -> #output {
            async fn __samavaya_seeder() -> #output #block
            static __SAMAVAYA_SEEDER: #p::__Info = #p::__Info {
                name: #name,
                path: #path,
                without_events: #without_events,
            };
            #p::__seed::<#output>(&__SAMAVAYA_SEEDER, __samavaya_seeder()).await
        }

        #p::__submit! {
            #p::__Seeder {
                crate_name: ::core::env!("CARGO_CRATE_NAME"),
                name: #name,
                path: #path,
                default: #default,
                run: || ::std::boxed::Box::pin(async {
                    #krate::db::SeederResult::__erase(#ident().await)
                }),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand_str(args: &str, item: &str) -> syn::Result<TokenStream> {
        expand(syn::parse_str(args)?, syn::parse_str(item)?)
    }

    #[test]
    fn a_seeder_is_an_async_function_without_parameters() {
        for (item, message) in [
            ("fn roles() -> Result<()> { Ok(()) }", "async function"),
            (
                "async fn roles(count: usize) -> Result<()> { Ok(()) }",
                "without parameters",
            ),
            ("async fn roles() { }", "returns `Result<(), E>`"),
            ("async fn roles<T>() -> Result<()> { Ok(()) }", "has no generics"),
        ] {
            let error = expand_str("", item).unwrap_err().to_string();
            assert!(error.contains(message), "{item}: {error}");
        }
        assert!(
            expand_str(
                "default, without_events, crate = \"::app::db\"",
                "pub async fn database() -> Result<()> { Ok(()) }"
            )
            .is_ok()
        );
        let error = syn::parse_str::<Args>("defaults").err().unwrap().to_string();
        assert!(error.contains("expected `default`"), "{error}");
    }
}
