//! Procedural macros for samavaya: `#[model]`, `create!`, `update!`, `query!`, `raw!`,
//! `migrations!`, and the derives `FromRow`, `Table`, `Enum`, `Json`, `Embed`, `Morph`, `Newtype` and
//! `Fill`.
//!
//! Use them through `samavaya`, which re-exports and documents them.

use proc_macro::TokenStream;
use proc_macro2::Span;
use quote::quote;
use syn::{DeriveInput, Ident, parse_macro_input};

mod embed;
mod enums;
mod factory;
mod from_row;
mod json;
mod krate;
mod migrations;
mod model;
mod morph;
mod newtype;
mod relation;
mod seeder;
#[cfg(feature = "serde")]
mod serialize;
mod table;
mod template;
mod writes;

/// The expansion of `samavaya::db::query!`, which documents it. It takes samavaya's path first:
/// `query!($crate; "SELECT ..")`.
#[proc_macro]
pub fn query(input: TokenStream) -> TokenStream {
    let (krate, input) = split_crate(input);
    let input = parse_macro_input!(input as template::Input);
    let parts = match template::parse(&input.sql) {
        Ok(parts) => parts,
        Err(error) => return error.to_compile_error().into(),
    };

    let raw = Ident::new("__samavaya_raw", Span::mixed_site());
    let steps = template::steps(&parts, &raw);
    // Borrowed, so a transaction can be used again after the query.
    let on = input
        .target
        .map(|target| quote! { .on(#krate::db::__private::TargetRef::target(&#target)) });

    quote! {{
        let mut #raw = #krate::db::__private::RawBuilder::<#krate::driver::any::Any>::new();
        #steps
        #raw.into_query() #on
    }}
    .into()
}

/// The expansion of `samavaya::db::raw!`, which documents it. It takes samavaya's path first.
#[proc_macro]
pub fn raw(input: TokenStream) -> TokenStream {
    let (krate, input) = split_crate(input);
    let input = parse_macro_input!(input as template::Input);
    if let Some(target) = input.target {
        return syn::Error::new_spanned(
            target,
            "`raw!` takes only the SQL: it is part of a query, which picks the connection",
        )
        .to_compile_error()
        .into();
    }
    let parts = match template::parse(&input.sql) {
        Ok(parts) => parts,
        Err(error) => return error.to_compile_error().into(),
    };

    let raw = Ident::new("__samavaya_raw", Span::mixed_site());
    let steps = template::steps(&parts, &raw);

    quote! {{
        let mut #raw = #krate::db::__private::RawBuilder::new();
        #steps
        #raw.into_expr()
    }}
    .into()
}

/// Derives `FromRow`, reading each field from the column of the same name, on any backend. The
/// attributes are documented on `samavaya::FromRow`.
#[proc_macro_derive(FromRow, attributes(samavaya))]
pub fn derive_from_row(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    from_row::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `Table`: typed columns, a query, and `FromRow` for a table without a model. The
/// attributes are documented on `samavaya::Table`.
#[proc_macro_derive(Table, attributes(samavaya))]
pub fn derive_table(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    table::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Makes a struct a model. See `samavaya::model`.
#[proc_macro_attribute]
pub fn model(args: TokenStream, input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(args as model::Args);
    let input = parse_macro_input!(input as DeriveInput);
    model::expand(args, input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Makes a unit struct a model's factory. See `samavaya::model::Factory`.
#[proc_macro_attribute]
pub fn factory(args: TokenStream, input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(args as factory::Args);
    let input = parse_macro_input!(input as syn::ItemStruct);
    factory::expand(args, input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Makes an async function a seeder. See `samavaya::db::Seeders`.
#[proc_macro_attribute]
pub fn seeder(args: TokenStream, input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(args as seeder::Args);
    let input = parse_macro_input!(input as syn::ItemFn);
    seeder::expand(args, input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// The expansion of `samavaya::migrate::migrations!`, which documents it. It takes samavaya's
/// path first.
#[proc_macro]
pub fn migrations(input: TokenStream) -> TokenStream {
    let (krate, input) = split_crate(input);
    let dir = parse_macro_input!(input as syn::LitStr);
    migrations::expand(&krate, dir)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// The expansion of `samavaya::model::create!`, which documents it. It takes samavaya's path
/// first.
#[proc_macro]
pub fn create(input: TokenStream) -> TokenStream {
    let (krate, input) = split_crate(input);
    let input = parse_macro_input!(input as writes::Creates);
    writes::creates(input, &krate).into()
}

/// The expansion of `samavaya::model::update!`, which documents it. It takes samavaya's path
/// first.
#[proc_macro]
pub fn update(input: TokenStream) -> TokenStream {
    let (krate, input) = split_crate(input);
    let input = parse_macro_input!(input as writes::Update);
    writes::update(input, &krate)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Splits the path to samavaya, which samavaya's `macro_rules!` wrappers pass as `$crate`, from
/// the macro's own input: `$crate; input`. `$crate` resolves to samavaya however the caller
/// reaches it, renamed or re-exported.
fn split_crate(input: TokenStream) -> (proc_macro2::TokenStream, TokenStream) {
    let mut tokens = proc_macro2::TokenStream::from(input).into_iter();
    let krate: proc_macro2::TokenStream = tokens
        .by_ref()
        .take_while(|token| !matches!(token, proc_macro2::TokenTree::Punct(p) if p.as_char() == ';'))
        .collect();
    (krate, tokens.collect::<proc_macro2::TokenStream>().into())
}

/// Derives `Enum`: a unit-only enum stored as text, under its serde names. See
/// `samavaya::model::Enum`.
#[proc_macro_derive(Enum, attributes(serde, samavaya))]
pub fn derive_enum(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    enums::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `Morph` for an enum of the models a `MorphTo` relation can point to, one variant
/// per model: `enum Commentable { Post(Post), Video(Video) }`. It also implements `Clone`,
/// `Debug`, `PartialEq` and `From` each model, and checks at compile time that the models share
/// a key type and have distinct morph names.
#[proc_macro_derive(Morph, attributes(samavaya))]
pub fn derive_morph(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    morph::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `Json`: a type stored as JSON, as a `Json<T>` of it would be, so a model field can
/// be the type itself. It needs `Serialize` and `Deserialize`; back the column with `json` or
/// `jsonb`. Filter inside it with the column's `path`:
///
/// ```rust,ignore
/// #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, db::Json)]
/// pub struct Preferences { pub theme: String, pub languages: Vec<String> }
///
/// #[model]
/// pub struct User { pub id: i64, pub preferences: Preferences }
///
/// let dark = User::query().filter(User::preferences.path("theme").eq("dark")).get().await?;
/// ```
#[proc_macro_derive(Json, attributes(samavaya))]
pub fn derive_json(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    json::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `Embed`: a struct a model stores across several columns. See `samavaya::db::Embed`.
#[proc_macro_derive(Embed, attributes(samavaya))]
pub fn derive_embed(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    embed::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `Newtype`: a struct that wraps one value and is stored as it. See
/// `samavaya::db::Newtype`.
#[proc_macro_derive(Newtype, attributes(samavaya))]
pub fn derive_newtype(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    newtype::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `Fill`: a struct whose fields a create or update writes. See `samavaya::model::Fill`.
#[proc_macro_derive(Fill, attributes(samavaya))]
pub fn derive_fill(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    writes::fill(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
