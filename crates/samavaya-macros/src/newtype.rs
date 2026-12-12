//! `#[derive(Newtype)]`: a struct that wraps one value and is stored as it (decision 0018).

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, LitStr, Path, parse_quote};

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let name = &input.ident;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "`Newtype` doesn't support generic types",
        ));
    }
    let field = match &input.data {
        Data::Struct(data) if data.fields.len() == 1 => data.fields.iter().next(),
        _ => None,
    };
    let Some(field) = field else {
        return Err(syn::Error::new_spanned(
            name,
            "`Newtype` needs a struct with one field, such as `struct UserId(i64);`",
        ));
    };

    let mut krate: Path = parse_quote!(::samavaya);
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("samavaya")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("crate") {
                krate = meta.value()?.parse::<LitStr>()?.parse()?;
                Ok(())
            } else {
                Err(meta.error("expected `crate = \"..\"`"))
            }
        })?;
    }
    let driver = quote!(#krate::driver);

    let inner = &field.ty;
    let (member, construct) = match &field.ident {
        Some(ident) => (quote!(#ident), quote!(Self { #ident: inner })),
        None => (quote!(0), quote!(Self(inner))),
    };

    Ok(quote! {
        impl #krate::db::Newtype for #name {
            type Inner = #inner;

            #[inline]
            fn from_inner(inner: #inner) -> Self {
                #construct
            }

            #[inline]
            fn into_inner(self) -> #inner {
                self.#member
            }

            #[inline]
            fn inner(&self) -> &#inner {
                &self.#member
            }
        }

        impl<DB: #driver::Database> #driver::types::Type<DB> for #name
        where
            #inner: #driver::types::Type<DB>,
        {
            fn type_info() -> <DB as #driver::Database>::TypeInfo {
                <#inner as #driver::types::Type<DB>>::type_info()
            }

            fn compatible(ty: &<DB as #driver::Database>::TypeInfo) -> bool {
                <#inner as #driver::types::Type<DB>>::compatible(ty)
            }
        }

        impl<DB: #driver::Database> #driver::Encode<DB> for #name
        where
            #inner: #driver::Encode<DB>,
        {
            fn encode_by_ref(
                &self,
                buf: &mut <DB as #driver::Database>::ArgumentBuffer,
            ) -> ::core::result::Result<#driver::encode::IsNull, #driver::error::BoxDynError> {
                <#inner as #driver::Encode<DB>>::encode_by_ref(&self.#member, buf)
            }

            fn produces(&self) -> ::core::option::Option<<DB as #driver::Database>::TypeInfo> {
                <#inner as #driver::Encode<DB>>::produces(&self.#member)
            }

            fn size_hint(&self) -> usize {
                <#inner as #driver::Encode<DB>>::size_hint(&self.#member)
            }
        }

        impl<'r, DB: #driver::Database> #driver::Decode<'r, DB> for #name
        where
            #inner: #driver::Decode<'r, DB>,
        {
            fn decode(
                value: <DB as #driver::Database>::ValueRef<'r>,
            ) -> ::core::result::Result<Self, #driver::error::BoxDynError> {
                let inner = <#inner as #driver::Decode<'r, DB>>::decode(value)?;
                ::core::result::Result::Ok(#construct)
            }
        }

        /// Bound as the wrapped value: text stays untyped on Postgres, and keys still bind as one
        /// array in batched loads.
        impl<DB: #krate::Backend> #krate::db::IntoExpr<DB> for #name
        where
            #inner: #krate::db::IntoExpr<DB> + ::core::clone::Clone,
        {
            fn into_expr(self) -> #krate::db::Expr<DB> {
                <#inner as #krate::db::IntoExpr<DB>>::into_expr(self.#member)
            }

            fn __key_array(keys: &[Self]) -> ::core::option::Option<#krate::db::__private::BoundValue<DB>> {
                let inner: ::std::vec::Vec<#inner> = keys
                    .iter()
                    .map(|key| ::core::clone::Clone::clone(&key.#member))
                    .collect();
                <#inner as #krate::db::IntoExpr<DB>>::__key_array(&inner)
            }
        }

        #krate::__samavaya_pg_array!(#name, #inner);
    })
}
