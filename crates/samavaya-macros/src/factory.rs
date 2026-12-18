//! `#[factory(Model)]`: makes a unit struct a model's factory.

use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{Fields, ItemStruct, LitStr, Path, Token, parse_quote};

/// `#[factory(User)]` or `#[factory(User, crate = "..")]`.
pub(crate) struct Args {
    model: Path,
    krate: Path,
}

impl Parse for Args {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        if input.is_empty() {
            return Err(input.error("expected the model this factory creates, such as `#[factory(User)]`"));
        }
        let model: Path = input.parse()?;
        let mut krate: Path = parse_quote!(::samavaya);
        while input.parse::<Option<Token![,]>>()?.is_some() && !input.is_empty() {
            if !input.peek(Token![crate]) {
                return Err(input.error("expected `crate = \"..\"`"));
            }
            input.parse::<Token![crate]>()?;
            input.parse::<Token![=]>()?;
            krate = input.parse::<LitStr>()?.parse()?;
        }
        Ok(Self { model, krate })
    }
}

pub(crate) fn expand(args: Args, item: ItemStruct) -> syn::Result<TokenStream> {
    if !matches!(item.fields, Fields::Unit) {
        return Err(syn::Error::new_spanned(
            &item,
            "`#[factory]` goes on a unit struct, such as `pub struct UserFactory;`; it adds the fields itself",
        ));
    }
    if !item.generics.params.is_empty() || item.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(&item.generics, "a factory has no generics"));
    }
    let Args { model, krate } = args;
    let ItemStruct { attrs, vis, ident, .. } = item;
    let m = quote!(#krate::model);
    let p = quote!(#krate::model::__private);
    let create = quote!(#m::CreateBuilder<#model>);

    Ok(quote! {
        #(#attrs)*
        #[must_use = "a factory creates nothing until its `create()` is awaited"]
        #vis struct #ident(#m::Factory<#model>);

        impl #model {
            /// The model's factory.
            #vis fn factory() -> #ident {
                #ident(#m::Factory::__new(|fake| #p::IntoCreate::into_create(#ident::definition(fake))))
            }
        }

        #[allow(dead_code)]
        impl #ident {
            /// Changes each create after the definition: see `Factory::state`.
            #vis fn state(
                self,
                state: impl ::core::ops::Fn(#create, &mut #m::Faker) -> #create + 'static,
            ) -> Self {
                Self(self.0.state(state))
            }

            /// Creates related models with each model: see `Factory::has`.
            #vis fn has<__F, __Q, __C>(self, relation: __F, children: __C) -> Self
            where
                __F: ::core::ops::Fn(&#model) -> __Q + ::core::marker::Copy + 'static,
                __Q: #p::HasQuery<#model>,
                __C: #m::IntoChildren<#model, __Q>,
            {
                Self(self.0.has(relation, children))
            }

            /// Sets a parent of every model: see `Factory::for_`.
            #vis fn for_<__F, __N, __P>(self, relation: __F, parent: __P) -> Self
            where
                __F: #p::Field<#model, #p::Shared<__N>> + ::core::marker::Copy + 'static,
                __N: #m::Model,
                __P: #m::ForParent<__N>,
            {
                Self(self.0.for_(relation, parent))
            }

            /// Uses `models` wherever the creates would create a model of their type: see
            /// `Factory::recycle`.
            #vis fn recycle<__N: #m::Model>(self, models: impl #m::IntoModels<__N>) -> Self {
                Self(self.0.recycle(models))
            }

            /// Runs `callback` with each model once created: see `Factory::after_creating`.
            #vis fn after_creating<__C, __Fut>(self, callback: __C) -> Self
            where
                __C: ::core::ops::Fn(#model) -> __Fut + 'static,
                __Fut: ::core::future::Future<Output = #krate::Result<()>> + 'static,
            {
                Self(self.0.after_creating(callback))
            }

            /// `count` models: see `Factory::count`.
            #vis fn count(self, count: usize) -> #m::Many<#model> {
                self.0.count(count)
            }

            /// The create of one model: see `Factory::create`.
            #vis fn create(self) -> #create {
                self.0.create()
            }
        }

        impl ::core::convert::From<#ident> for #m::Factory<#model> {
            fn from(factory: #ident) -> Self {
                factory.0
            }
        }

        impl ::core::clone::Clone for #ident {
            fn clone(&self) -> Self {
                Self(self.0.clone())
            }
        }

        impl ::core::fmt::Debug for #ident {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                ::core::fmt::Debug::fmt(&self.0, f)
            }
        }

        impl #p::IntoCreate for #ident {
            type Model = #model;

            fn into_create(self) -> #create {
                self.0.create()
            }
        }

        impl #m::ParentValue<#model> for #ident {
            #[track_caller]
            fn __parent(self) -> ::core::option::Option<#model> {
                #m::ParentValue::__parent(self.0)
            }

            fn __assign_parent<__M: #m::Model>(
                self,
                relation: &'static dyn #p::AnyRelation<__M, #model>,
            ) -> #p::Assigned<__M> {
                #m::ParentValue::__assign_parent(self.0, relation)
            }
        }

        impl<__E: #m::Morph> #m::MorphValue<__E> for #ident
        where
            #model: #m::MorphOf<__E>,
        {
            #[track_caller]
            fn __morph(self) -> ::core::option::Option<__E> {
                #m::MorphValue::__morph(self.0)
            }

            fn __assign_morph<__M: #m::Model>(
                self,
                definition: &'static #p::MorphDef<__M, __E>,
            ) -> #p::Assigned<__M> {
                #m::MorphValue::__assign_morph(self.0, definition)
            }
        }

        impl #m::ForParent<#model> for #ident {
            fn __shared(self) -> #p::Shared<#model> {
                #m::ForParent::__shared(self.0)
            }
        }

        impl<__P: #m::Model, __Q: #p::RelationQuery> #m::IntoChildren<__P, __Q> for #ident
        where
            #m::Factory<#model>: #m::IntoChildren<__P, __Q>,
        {
            fn __children(self) -> #p::ChildRows<__Q::Related> {
                #m::IntoChildren::__children(self.0)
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
    fn a_factory_is_a_unit_struct_without_generics() {
        for (item, message) in [
            ("struct UserFactory { name: String }", "goes on a unit struct"),
            ("struct UserFactory(String);", "goes on a unit struct"),
            ("struct UserFactory<T>;", "has no generics"),
        ] {
            let error = expand_str("User", item).unwrap_err().to_string();
            assert!(error.contains(message), "{item}: {error}");
        }
        assert!(expand_str("User, crate = \"::app::db\"", "pub struct UserFactory;").is_ok());
        let error = syn::parse_str::<Args>("User, table = \"x\"").err().unwrap().to_string();
        assert!(error.contains("expected `crate"), "{error}");
    }
}
