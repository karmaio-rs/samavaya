//! `#[derive(Json)]`: a struct (or enum) stored as JSON, as a `Json<T>` of it would be.

use proc_macro2::TokenStream;
use quote::quote;
use syn::DeriveInput;
use syn::spanned::Spanned;

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(
            input.generics.span(),
            "`#[derive(Json)]` takes a type without generics; use `Json<T>` for a generic one",
        ));
    }
    let name = &input.ident;
    let krate = crate::krate::crate_path(&input.attrs)?;
    let driver = quote!(#krate::driver);
    let json = quote!(#driver::types::Json);
    Ok(quote! {
        impl<DB: #driver::Database> #driver::types::Type<DB> for #name
        where
            #json<#name>: #driver::types::Type<DB>,
        {
            fn type_info() -> <DB as #driver::Database>::TypeInfo {
                <#json<#name> as #driver::types::Type<DB>>::type_info()
            }

            fn compatible(ty: &<DB as #driver::Database>::TypeInfo) -> bool {
                <#json<#name> as #driver::types::Type<DB>>::compatible(ty)
            }
        }

        impl<DB: #driver::Database> #driver::Encode<DB> for #name
        where
            for<'a> #json<&'a #name>: #driver::Encode<DB>,
        {
            fn encode_by_ref(
                &self,
                buf: &mut <DB as #driver::Database>::ArgumentBuffer,
            ) -> ::core::result::Result<#driver::encode::IsNull, #driver::error::BoxDynError> {
                <#json<&#name> as #driver::Encode<DB>>::encode(#json(self), buf)
            }
        }

        impl<'r, DB: #driver::Database> #driver::Decode<'r, DB> for #name
        where
            #json<#name>: #driver::Decode<'r, DB>,
        {
            fn decode(
                value: <DB as #driver::Database>::ValueRef<'r>,
            ) -> ::core::result::Result<Self, #driver::error::BoxDynError> {
                <#json<#name> as #driver::Decode<'r, DB>>::decode(value).map(|json| json.0)
            }
        }

        /// Bound as JSON, like a `Json<T>`.
        impl<DB: #krate::Backend> #krate::db::IntoExpr<DB> for #name
        where
            #json<#name>: #krate::db::IntoExpr<DB>,
        {
            fn into_expr(self) -> #krate::db::Expr<DB> {
                #krate::db::IntoExpr::<DB>::into_expr(#json(self))
            }
        }

        impl #krate::db::JsonColumn for #name {}
    })
}
