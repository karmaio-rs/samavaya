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
mod from_row;
mod json;
mod migrations;
mod model;
mod morph;
mod newtype;
mod relation;
mod table;
mod template;
mod writes;

/// Raw SQL with captured values, run like a [`db::table`] query.
///
/// Write the SQL as usual and put Rust variables in braces. Each capture is bound as a
/// parameter, so a value can never inject SQL, and the placeholders (`$1` or `?`) are written for
/// the backend the query runs on.
///
/// ```rust,ignore
/// use samavaya::db;
///
/// let user: Option<(i64, String)> = db::query!("SELECT id, name FROM users WHERE id = {id}")
///     .first()
///     .await?;
///
/// let roles = ["admin", "editor"];
/// let count = db::query!("SELECT COUNT(*) FROM users WHERE role IN ({...roles})")
///     .value::<i64>()
///     .await?;
///
/// db::query!(tx, "UPDATE users SET votes = votes + 1 WHERE id = {user.id}")
///     .execute()
///     .await?;
/// ```
///
/// - `{name}` and `{name.field}` bind a variable or a field. They are borrowed and cloned into
///   the query; compute anything else (a method call, arithmetic) into a variable first. Strings
///   are bound untyped, so Postgres infers their type: they work against enum, `citext` and
///   date columns. Where nothing gives one a type, cast it: `concat('%', {search}::text, '%')`.
///   `None` binds `NULL`.
/// - `{...list}` binds each item of a `Vec`, array or slice, separated by commas. An empty list
///   is an error when the query runs.
/// - `{...rows(a, b)}` writes `(a, b), (a, b), ..` for each item's fields, for inserting many
///   rows: `INSERT INTO users (name, email) VALUES {...users(name, email)}`.
/// - `{{` and `}}` are literal braces. Inside quoted strings, quoted identifiers, dollar-quoted
///   strings and comments, braces are copied as written.
///
/// An optional first argument picks where the query runs, as [`on`] would: a connection,
/// transaction or pool. Otherwise it runs on the default connection and joins a transaction its
/// scope has open on it.
///
/// It returns a [`RawQuery`], run with the same methods as a `db::table` query: `get`, `first`,
/// `sole`, `value`, `pluck`, `rows`, `cursor`, `execute`, and `unprepared` for several
/// statements without captures. The SQL isn't checked against the schema when compiling.
///
/// [`db::table`]: ../samavaya/db/fn.table.html
/// [`on`]: ../samavaya/db/struct.RawQuery.html#method.on
/// [`RawQuery`]: ../samavaya/db/struct.RawQuery.html
#[proc_macro]
pub fn query(input: TokenStream) -> TokenStream {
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
        .map(|target| quote! { .on(::samavaya::db::__private::TargetRef::target(&#target)) });

    quote! {{
        let mut #raw = ::samavaya::db::__private::RawBuilder::<::samavaya::driver::any::Any>::new();
        #steps
        #raw.into_query() #on
    }}
    .into()
}

/// A raw SQL expression with captured values, for use inside a `db::table` query.
///
/// It takes the same captures as [`query!`], and is an expression, or a condition when passed
/// to `filter`, `having` or a join:
///
/// ```rust,ignore
/// use samavaya::db::{self, col};
///
/// let ranked = db::table("players")
///     .select((col("name"), db::raw!("score * {multiplier}").alias("rank")))
///     .filter(db::raw!("score > {minimum}"))
///     .get::<(String, f64)>()
///     .await?;
/// ```
#[proc_macro]
pub fn raw(input: TokenStream) -> TokenStream {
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
        let mut #raw = ::samavaya::db::__private::RawBuilder::new();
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

/// Inserts a model: `create!(Post { title, user_id: 1 }).await?`. See `samavaya::model`.
/// Embeds the migrations in a directory as a `samavaya::migrate::Migrator`. Use it as
/// `samavaya::migrate::migrations!`, whose documentation describes it.
#[proc_macro]
pub fn migrations(input: TokenStream) -> TokenStream {
    let dir = parse_macro_input!(input as syn::LitStr);
    migrations::expand(dir)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[proc_macro]
pub fn create(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as writes::Create);
    writes::create(input, &quote!(::samavaya)).into()
}

/// Updates a model or a model query: `update!(post { title, views += 1 }).await?`. See
/// `samavaya::model`.
#[proc_macro]
pub fn update(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as writes::Update);
    writes::update(input, &quote!(::samavaya))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `Enum`: a unit-only enum stored as text, under its serde names. See
/// `samavaya::model::Enum`.
#[proc_macro_derive(Enum, attributes(serde))]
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
#[proc_macro_derive(Morph)]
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
#[proc_macro_derive(Json)]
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
