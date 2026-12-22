//! `#[derive(Embed)]`: a struct a model stores across several columns.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields};

use crate::from_row::{self, ContainerAttrs, FieldAttrs, column_name};

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new(input.span(), "`#[derive(Embed)]` is for structs"));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new(
            input.span(),
            "an embedded struct needs named fields, one per column",
        ));
    };
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(
            input.generics.span(),
            "an embedded struct can't be generic",
        ));
    }
    let container = ContainerAttrs::parse(&input.attrs)?;
    let krate = container.krate.clone().unwrap_or_else(|| syn::parse_quote!(::samavaya));

    let mut idents = Vec::new();
    let mut types = Vec::new();
    let mut columns = Vec::new();
    for field in &fields.named {
        let attrs = FieldAttrs::parse(&field.attrs).map_err(|e| syn::Error::new(field.span(), e.to_string()))?;
        if attrs.skip || attrs.flatten || attrs.try_from.is_some() || attrs.embed.is_some() {
            return Err(syn::Error::new(
                field.span(),
                "an embedded struct's fields take only `rename`",
            ));
        }
        let ident = field.ident.clone().expect("named fields have names");
        columns.push(column_name(&ident, &attrs, &container));
        idents.push(ident);
        types.push(field.ty.clone());
    }
    let indexes = 0..idents.len();
    let indexes_mut = 0..idents.len();
    let positions = 0..idents.len();

    let name = &input.ident;
    let vis = &input.vis;
    let columns_struct = format_ident!("__{}EmbedColumns", name);
    let from_row = from_row::expand_with(
        input,
        &from_row::Options {
            inits: Vec::new(),
            prefixed: true,
            krate: Some(krate.clone()),
        },
    )?;
    let doc = format!("The columns of a `{name}` a model embeds.");

    Ok(quote! {
        #from_row

        impl #krate::db::Embed for #name {
            const __FIELDS: &'static [&'static str] = &[#(#columns),*];

            type __Columns<M: 'static> = #columns_struct<M>;

            fn __changed(&self, before: &Self) -> ::std::vec::Vec<usize> {
                let mut changed = ::std::vec::Vec::new();
                #(
                    if self.#idents != before.#idents {
                        changed.push(#positions);
                    }
                )*
                changed
            }

            fn __field(&self, index: usize) -> ::core::option::Option<&dyn ::core::any::Any> {
                match index {
                    #(#indexes => ::core::option::Option::Some(&self.#idents as &dyn ::core::any::Any),)*
                    _ => ::core::option::Option::None,
                }
            }

            fn __field_mut(&mut self, index: usize) -> ::core::option::Option<&mut dyn ::core::any::Any> {
                match index {
                    #(#indexes_mut => ::core::option::Option::Some(&mut self.#idents as &mut dyn ::core::any::Any),)*
                    _ => ::core::option::Option::None,
                }
            }
        }

        /// The fields as a row of values, which writes spread over the columns.
        impl<DB: #krate::Backend> #krate::db::IntoExpr<DB> for #name
        where
            #(#types: #krate::db::IntoExpr<DB>,)*
        {
            fn into_expr(self) -> #krate::db::Expr<DB> {
                #krate::model::__private::row::<DB>(::std::vec![
                    #(#krate::db::IntoExpr::<DB>::into_expr(self.#idents),)*
                ])
            }
        }

        #[doc = #doc]
        #[allow(non_camel_case_types, reason = "named after the embedded type")]
        #vis struct #columns_struct<M> {
            #(
                #[allow(missing_docs)]
                pub #idents: #krate::db::Column<M, #types>,
            )*
            /// The whole field, which `create!` sets.
            #[doc(hidden)]
            pub __whole: #krate::db::Column<M, #name>,
        }

        impl<M> ::core::clone::Clone for #columns_struct<M> {
            fn clone(&self) -> Self {
                *self
            }
        }

        impl<M> ::core::marker::Copy for #columns_struct<M> {}

        /// `create!` and `update!` set the whole value.
        impl<M, V> #krate::model::__private::Field<M, V> for #columns_struct<M>
        where
            M: #krate::model::Model,
            #name: #krate::db::IntoExpr<<M as #krate::model::Model>::Db>,
            V: #krate::model::FieldValue<#name>,
        {
            fn __assign(self, value: V) -> #krate::model::__private::Assigned<M> {
                #krate::model::__private::Field::__assign(self.__whole, value)
            }
        }

        impl<M, V> #krate::model::__private::UpdateField<M, V> for #columns_struct<M>
        where
            M: #krate::model::Model,
            #name: #krate::db::IntoExpr<<M as #krate::model::Model>::Db>,
            V: #krate::model::FieldValue<#name>,
        {
        }

        impl<M: #krate::model::Model> #krate::model::ColumnList<M> for #columns_struct<M> {
            fn __names(self, names: &mut ::std::vec::Vec<&'static str>) {
                names.push(self.__whole.name());
            }
        }

        impl<M> #columns_struct<M> {
            #[doc(hidden)]
            pub const fn __new(
                table: &'static str,
                field: &'static str,
                names: &'static [&'static str; #krate::model::__private::MAX_EMBEDDED],
            ) -> Self {
                let mut i = 0;
                Self {
                    #(#idents: {
                        i += 1;
                        #krate::db::Column::new(table, names[i - 1])
                    },)*
                    __whole: #krate::db::Column::new(table, field),
                }
            }

            /// Every column equals `value`'s field.
            pub fn eq<DB: #krate::Backend>(self, value: &#name) -> #krate::db::Condition<DB>
            where
                #(#types: #krate::db::IntoExpr<DB> + ::core::clone::Clone,)*
            {
                #krate::db::all([
                    #(self.#idents.eq(::core::clone::Clone::clone(&value.#idents)),)*
                ])
            }

            /// Some column differs from `value`'s field.
            pub fn ne<DB: #krate::Backend>(self, value: &#name) -> #krate::db::Condition<DB>
            where
                #(#types: #krate::db::IntoExpr<DB> + ::core::clone::Clone,)*
            {
                !self.eq(value)
            }
        }
    })
}
