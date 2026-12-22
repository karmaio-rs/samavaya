//! `#[model]`: a plain struct as a model.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, Ident, LitStr, Path, Token, Type, parse_quote};

use crate::from_row::{self, ContainerAttrs, FieldAttrs, column_name, option_inner};
use crate::relation::{self, Relation};
use crate::table::snake_case;

/// `#[model(table = "..", connection = "..", db = Postgres, hooks, soft_deletes, crate = "..")]`.
#[derive(Default)]
pub(crate) struct Args {
    table: Option<String>,
    connection: Option<String>,
    db: Option<Path>,
    hooks: bool,
    soft_deletes: bool,
    krate: Option<Path>,
    morph: Option<String>,
}

impl Parse for Args {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut args = Self::default();
        while !input.is_empty() {
            // `parse_any` also reads keywords, for `crate`.
            let name = Ident::parse_any(input)?;
            match name.to_string().as_str() {
                "hooks" => args.hooks = true,
                "soft_deletes" => args.soft_deletes = true,
                "table" => {
                    input.parse::<Token![=]>()?;
                    args.table = Some(input.parse::<LitStr>()?.value());
                }
                "morph" => {
                    input.parse::<Token![=]>()?;
                    args.morph = Some(input.parse::<LitStr>()?.value());
                }
                "connection" => {
                    input.parse::<Token![=]>()?;
                    args.connection = Some(input.parse::<LitStr>()?.value());
                }
                "db" => {
                    input.parse::<Token![=]>()?;
                    args.db = Some(input.parse()?);
                }
                "crate" => {
                    input.parse::<Token![=]>()?;
                    args.krate = Some(input.parse::<LitStr>()?.parse()?);
                }
                _ => {
                    return Err(syn::Error::new(
                        name.span(),
                        "expected `table = \"..\"`, `connection = \"..\"`, `db = Backend`, `morph = \"..\"`, `hooks`, \
                         `soft_deletes` or `crate = \"..\"`",
                    ));
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(args)
    }
}

/// The English plural of the last word of a snake_case name: `blog_post` is `blog_posts`,
/// `category` is `categories`, `person` is `people`.
pub(crate) fn plural(name: &str) -> String {
    let (head, word) = match name.rfind('_') {
        Some(at) => name.split_at(at + 1),
        None => ("", name),
    };
    const IRREGULAR: &[(&str, &str)] = &[
        ("person", "people"),
        ("child", "children"),
        ("man", "men"),
        ("woman", "women"),
        ("mouse", "mice"),
        ("goose", "geese"),
        ("tooth", "teeth"),
        ("foot", "feet"),
        ("ox", "oxen"),
        ("datum", "data"),
        ("medium", "media"),
        ("index", "indices"),
        ("status", "statuses"),
    ];
    const UNCOUNTABLE: &[&str] = &[
        "equipment",
        "information",
        "money",
        "series",
        "species",
        "news",
        "sheep",
        "fish",
        "deer",
        "metadata",
        "feedback",
    ];

    let plural = if let Some((_, plural)) = IRREGULAR.iter().find(|(singular, _)| *singular == word) {
        (*plural).to_owned()
    } else if UNCOUNTABLE.contains(&word) {
        word.to_owned()
    } else if let Some(stem) = word.strip_suffix('y')
        && !stem.ends_with(['a', 'e', 'i', 'o', 'u'])
    {
        format!("{stem}ies")
    } else if word.ends_with(['s', 'x', 'z']) || word.ends_with("ch") || word.ends_with("sh") {
        format!("{word}es")
    } else {
        format!("{word}s")
    };
    format!("{head}{plural}")
}

/// Names `#[model]` generates, which fields can't use.
const RESERVED: &[&str] = &[
    "query",
    "replicate",
    "without_relations",
    "all",
    "find",
    "find_or_fail",
    "find_many",
    "first_where",
    "destroy",
    "create",
    "update",
    "delete",
    "delete_quietly",
    "fresh",
    "refresh",
    "increment",
    "decrement",
    "key",
];

/// Names `#[model(soft_deletes)]` also generates.
const SOFT_DELETE_RESERVED: &[&str] = &[
    "trashed",
    "restore",
    "restore_quietly",
    "force_delete",
    "force_delete_quietly",
];

/// Removes `#[samavaya(..)]` attributes, which only the macro reads.
fn strip(attrs: &mut Vec<syn::Attribute>) {
    attrs.retain(|attr| !attr.path().is_ident("samavaya"));
}

pub(crate) fn expand(args: Args, input: DeriveInput) -> syn::Result<TokenStream> {
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new(input.span(), "`#[model]` applies to structs"));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new(
            input.span(),
            "a model needs named fields, one per column",
        ));
    };
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(input.generics.span(), "a model can't be generic"));
    }

    let container = ContainerAttrs::parse(&input.attrs)?;
    let krate = args
        .krate
        .clone()
        .or(container.krate.clone())
        .unwrap_or_else(|| parse_quote!(::samavaya));
    let name = &input.ident;
    let vis = &input.vis;
    let table = args
        .table
        .clone()
        .unwrap_or_else(|| plural(&snake_case(&name.to_string())));
    let db: Type = match &args.db {
        Some(db) => parse_quote!(#db),
        None => parse_quote!(#krate::driver::any::Any),
    };
    let connection = match &args.connection {
        Some(connection) => quote!(::core::option::Option::Some(#connection)),
        None => quote!(::core::option::Option::None),
    };

    struct Column {
        ident: Ident,
        ty: Type,
        column: String,
        required: bool,
        /// The model's key, required only when its `ModelKey` source is `Input`.
        key: bool,
        /// An embedded field's prefix.
        embed: Option<String>,
        /// `created_at` or `updated_at`, which writes set themselves.
        managed: bool,
    }
    let mut columns = Vec::new();
    let mut relations: Vec<Relation> = Vec::new();
    let mut key: Option<(Ident, Type, String)> = None;
    let mut created_at = None;
    let mut updated_at = None;
    let mut deleted_at = None;
    let mut generated_key = quote!();

    for field in &fields.named {
        let ident = field.ident.clone().expect("named fields have names");
        if let Some(relation) = Relation::parse(field)? {
            let field_name = ident.to_string();
            let field_name = field_name.strip_prefix("r#").unwrap_or(&field_name);
            if RESERVED.contains(&field_name) || (args.soft_deletes && SOFT_DELETE_RESERVED.contains(&field_name)) {
                return Err(syn::Error::new(
                    ident.span(),
                    format!(
                        "`#[model]` generates a `{field_name}` method, so a relation can't be named `{field_name}`"
                    ),
                ));
            }
            relations.push(relation);
            continue;
        }
        let attrs = FieldAttrs::parse(&field.attrs).map_err(|e| syn::Error::new(field.span(), e.to_string()))?;
        if attrs.skip || attrs.flatten || attrs.try_from.is_some() {
            return Err(syn::Error::new(
                field.span(),
                "model fields take `key`, `db_default`, `rename` and `embed`: `skip`, `flatten` and `try_from` are \
                 for `FromRow`, and a JSON column is a `Json<T>` field",
            ));
        }
        let field_name = ident.to_string();
        let field_name = field_name.strip_prefix("r#").unwrap_or(&field_name).to_owned();
        if RESERVED.contains(&field_name.as_str())
            || (args.soft_deletes && SOFT_DELETE_RESERVED.contains(&field_name.as_str()))
        {
            return Err(syn::Error::new(
                ident.span(),
                format!(
                    "`#[model]` generates a `{field_name}` method, so a field can't be named `{field_name}`: \
                     name the field something else and add `#[samavaya(rename = \"{field_name}\")]`"
                ),
            ));
        }
        let ty = field.ty.clone();
        if let Some(prefix) = &attrs.embed {
            if attrs.key || attrs.rename.is_some() || option_inner(&ty).is_some() {
                return Err(syn::Error::new(
                    field.span(),
                    "an embedded field is a non-`Option` struct with `#[derive(Embed)]`; its prefix replaces \
                     `rename`: `#[samavaya(embed = \"..\")]`",
                ));
            }
            columns.push(Column {
                ident,
                ty,
                column: field_name.clone(),
                required: !attrs.db_default,
                key: false,
                embed: Some(prefix.clone().unwrap_or(field_name)),
                managed: false,
            });
            continue;
        }
        let column = column_name(&ident, &attrs, &container);

        let is_key = attrs.key || (field_name == "id" && key.is_none());
        if attrs.key && key.as_ref().is_some_and(|(k, _, _)| *k != "id") {
            return Err(syn::Error::new(field.span(), "a model has one key"));
        }
        let managed = field_name == "created_at" || field_name == "updated_at";
        if is_key {
            key = Some((ident.clone(), ty.clone(), column.clone()));
            // A key the application generates (`ModelKey::generate`) is filled in when a create
            // leaves it out.
            generated_key = quote! {
                if !draft.contains(#column) {
                    if let ::core::option::Option::Some(key) = <#ty as #krate::model::ModelKey>::generate() {
                        draft.insert(#column, #krate::model::__private::draft_value::<#db, _>(key));
                    }
                }
            };
        }
        if field_name == "created_at" {
            created_at = Some((ty.clone(), column.clone()));
        }
        if field_name == "updated_at" {
            updated_at = Some((ty.clone(), column.clone()));
        }
        if field_name == "deleted_at" && args.soft_deletes {
            if option_inner(&ty).is_none() {
                return Err(syn::Error::new(
                    ty.span(),
                    "`deleted_at` must be an `Option` of a timestamp type, such as `Option<Timestamp>`",
                ));
            }
            deleted_at = Some((ty.clone(), column.clone()));
        }
        let required = option_inner(&ty).is_none() && !attrs.db_default && !managed;
        columns.push(Column {
            ident,
            ty,
            column,
            required,
            key: is_key,
            embed: None,
            managed,
        });
    }
    let Some((key_ident, key_ty, key_column)) = key else {
        return Err(syn::Error::new(
            input.ident.span(),
            "a model needs a key: an `id` field, or a field with `#[samavaya(key)]`",
        ));
    };

    // The struct, with the derives `#[model]` promises and without the macro's attributes.
    let mut item = input.clone();
    if let Data::Struct(data) = &mut item.data {
        for field in data.fields.iter_mut() {
            strip(&mut field.attrs);
        }
    }
    strip(&mut item.attrs);

    // With samavaya's `serde` feature: the `Serialize` derive, and each relation field flattened
    // into the model's map through a function that writes its entries.
    #[cfg(feature = "serde")]
    let (serde_derive, serde_functions) = {
        crate::serialize::reject_derive(&input.attrs)?;
        let rename = crate::serialize::rename_all(&krate, &input.attrs)?;
        let mut functions = Vec::new();
        if let Data::Struct(data) = &mut item.data {
            for field in data.fields.iter_mut() {
                match relations
                    .iter()
                    .find(|relation| Some(&relation.ident) == field.ident.as_ref())
                {
                    Some(relation) => {
                        if crate::serialize::mark_relation(name, field)? {
                            functions.push(crate::serialize::function(
                                &krate,
                                &relation.ident,
                                &relation.ty,
                                &rename,
                            ));
                        }
                    }
                    None => crate::serialize::reject_secret(field)?,
                }
            }
        }
        (crate::serialize::derive(&krate), quote!(#(#functions)*))
    };
    #[cfg(not(feature = "serde"))]
    let (serde_derive, serde_functions) = (quote!(), quote!());

    // `without_relations`: the columns, cloned, and each relation unloaded.
    let copied_fields: Vec<TokenStream> = fields
        .named
        .iter()
        .map(|field| {
            let ident = field.ident.as_ref().expect("named fields have names");
            match relations.iter().find(|relation| relation.ident == *ident) {
                Some(relation) => {
                    let ty = &relation.ty;
                    let full_name = format!("{name}::{}", ident.unraw());
                    quote!(#ident: <#ty>::__unloaded(#full_name))
                }
                None => quote!(#ident: ::core::clone::Clone::clone(&self.#ident)),
            }
        })
        .collect();

    let inits = relations
        .iter()
        .map(|relation| {
            let ty = &relation.ty;
            let full_name = format!("{name}::{}", relation.ident.to_string().trim_start_matches("r#"));
            (relation.ident.clone(), quote!(<#ty>::__unloaded(#full_name)))
        })
        .collect();
    let from_row = from_row::expand_with(
        &input,
        &from_row::Options {
            inits,
            prefixed: true,
            krate: Some(krate.clone()),
        },
    )?;

    let relation_columns: Vec<relation::Column<'_>> = columns
        .iter()
        .filter(|c| c.embed.is_none())
        .map(|c| relation::Column {
            ident: &c.ident,
            ty: &c.ty,
            column: &c.column,
        })
        .collect();
    let key_entry = relation::Column {
        ident: &key_ident,
        ty: &key_ty,
        column: &key_column,
    };
    let generated = relation::generate(
        &relation::Context {
            krate: &krate,
            name,
            vis,
            db: &db,
            columns: &relation_columns,
            key: &key_entry,
        },
        &relations,
    )?;
    let relation_methods = &generated.methods;
    let relation_lookup = &generated.lookup;
    let relation_parents = &generated.parents;
    let embedded: Vec<&Column> = columns.iter().filter(|c| c.embed.is_some()).collect();
    let embed_const =
        |c: &Column, what: &str| format_ident!("__samavaya_{}_{}", c.ident.to_string().trim_start_matches("r#"), what);
    // The model's columns: each field's, or an embedded field's several, built at compile time.
    let (column_list, columns_const) = if embedded.is_empty() {
        let names = columns.iter().map(|c| &c.column);
        (quote!(), quote!(&[#(#names),*]))
    } else {
        let parts = columns.iter().map(|c| match &c.embed {
            Some(_) => {
                let list = embed_const(c, "columns");
                quote!(#name::#list)
            }
            None => {
                let column = &c.column;
                quote!(&[#column])
            }
        });
        (
            quote! {
                #[doc(hidden)]
                const __samavaya_columns: &'static (
                    [&'static str; #krate::model::__private::MAX_COLUMNS],
                    usize,
                ) = &#krate::model::__private::column_list(&[#(#parts),*]);
            },
            quote!(#name::__samavaya_columns.0.split_at(#name::__samavaya_columns.1).0),
        )
    };
    let embed_consts = embedded.iter().map(|c| {
        let (ident, ty, column, prefix) = (&c.ident, &c.ty, &c.column, c.embed.as_ref().expect("embedded"));
        let (names, strs, list) = (
            embed_const(c, "names"),
            embed_const(c, "strs"),
            embed_const(c, "columns"),
        );
        let doc = format!("The columns of `{}`.", ident.to_string().trim_start_matches("r#"));
        quote! {
            #[doc(hidden)]
            const #names: &'static [#krate::model::__private::EmbedName; #krate::model::__private::MAX_EMBEDDED] =
                &#krate::model::__private::embed_names(#prefix, <#ty as #krate::db::Embed>::__FIELDS);
            #[doc(hidden)]
            const #strs: &'static [&'static str; #krate::model::__private::MAX_EMBEDDED] =
                &#krate::model::__private::embed_strs(Self::#names);
            #[doc(hidden)]
            const #list: &'static [&'static str] =
                Self::#strs.split_at(<#ty as #krate::db::Embed>::__FIELDS.len()).0;
            #[doc = #doc]
            #vis const #ident: <#ty as #krate::db::Embed>::__Columns<#name> =
                <<#ty as #krate::db::Embed>::__Columns<#name>>::__new(#table, #column, Self::#strs);
        }
    });
    let embedded_arms = embedded.iter().map(|c| {
        let (column, list) = (&c.column, embed_const(c, "columns"));
        quote!(#column => ::core::option::Option::Some(#name::#list))
    });
    let embedded_fields = embedded.iter().map(|c| {
        let (ident, ty, list) = (&c.ident, &c.ty, embed_const(c, "columns"));
        quote! {
            if let ::core::option::Option::Some(index) = #krate::model::__private::column_index(#name::#list, column) {
                return <#ty as #krate::db::Embed>::__field(&self.#ident, index);
            }
        }
    });
    let embedded_fields_mut = embedded.iter().map(|c| {
        let (ident, ty, list) = (&c.ident, &c.ty, embed_const(c, "columns"));
        quote! {
            if let ::core::option::Option::Some(index) = #krate::model::__private::column_index(#name::#list, column) {
                return <#ty as #krate::db::Embed>::__field_mut(&mut self.#ident, index);
            }
        }
    });
    let embedded_exprs = embedded.iter().map(|c| {
        let (ident, list) = (&c.ident, embed_const(c, "columns"));
        quote! {
            if let ::core::option::Option::Some(index) = #krate::model::__private::column_index(#name::#list, column) {
                return #krate::model::__private::row_item(
                    #krate::db::IntoExpr::<#db>::into_expr(::core::clone::Clone::clone(&self.#ident)),
                    index,
                );
            }
        }
    });

    let columns_struct = format_ident!("__{}Columns", name);
    let column_fields = columns
        .iter()
        .map(|c| {
            let (ident, ty) = (&c.ident, &c.ty);
            quote!(pub #ident: #krate::db::Column<#name, #ty>)
        })
        .chain(generated.column_fields.iter().cloned());
    let column_values = columns
        .iter()
        .map(|c| {
            let ident = &c.ident;
            if c.embed.is_some() {
                quote!(#ident: #name::#ident.__whole)
            } else {
                quote!(#ident: #name::#ident)
            }
        })
        .chain(generated.column_values.iter().cloned());
    let column_consts = columns.iter().filter(|c| c.embed.is_none()).map(|c| {
        let (ident, ty, column) = (&c.ident, &c.ty, &c.column);
        let doc = format!("The `{column}` column.");
        quote! {
            #[doc = #doc]
            #vis const #ident: #krate::db::Column<#name, #ty> = #krate::db::Column::new(#table, #column);
        }
    });

    // A replica copies each column but the key and the timestamps, unless set already.
    let replicate_steps = columns.iter().filter(|c| !c.key && !c.managed).map(|c| {
        let ident = &c.ident;
        let column = if c.embed.is_some() {
            quote!(#name::#ident.__whole)
        } else {
            quote!(#name::#ident)
        };
        quote! {
            let column = #column;
            if !except.contains(&column.name()) && !#krate::model::Setter::__has(&setter, column.name()) {
                setter = #krate::model::Setter::set(setter, column, &self.#ident);
            }
        }
    });

    let required: Vec<&Column> = columns.iter().filter(|c| c.required).collect();
    let required_pairs = required.iter().map(|c| {
        let field = c.ident.to_string();
        let column = &c.column;
        quote!((#field, #column))
    });
    // A `creating` hook may set required columns, so a model with hooks checks at run time.
    let compile_time = if args.hooks { &[][..] } else { &required[..] };
    let required_checks = compile_time.iter().map(|c| {
        let field = c.ident.to_string();
        // A `belongs_to` assigned a model sets its foreign key.
        let parents: Vec<String> = relations
            .iter()
            .filter(|r| r.foreign_keys().contains(&c.column))
            .map(|r| r.ident.to_string())
            .collect();
        let message = match parents.first() {
            Some(parent) => format!("can't create a `{name}` without `{field}` or `{parent}`"),
            None => format!("can't create a `{name}` without `{field}`"),
        };
        // A create given to a parent's relation gets its foreign key from it.
        let message = if parents.is_empty() && !field.ends_with("_id") {
            message
        } else {
            format!("{message}; if a relation it is created through sets that, end the fields with `..`")
        };
        // The key is required only when its type's `ModelKey` source is `Input`.
        let key_required = c.key.then(|| {
            let ty = &c.ty;
            quote!(#krate::model::__private::key_required::<#ty>() &&)
        });
        quote! {
            if #key_required !#krate::model::__private::has(given, #field)
                #(&& !#krate::model::__private::has(given, #parents))*
            {
                panic!(#message);
            }
        }
    });

    let field_arms = columns.iter().map(|c| {
        let (ident, column) = (&c.ident, &c.column);
        quote!(#column => ::core::option::Option::Some(&self.#ident as &dyn ::core::any::Any))
    });
    let field_mut_arms = columns.iter().map(|c| {
        let (ident, column) = (&c.ident, &c.column);
        quote!(#column => ::core::option::Option::Some(&mut self.#ident as &mut dyn ::core::any::Any))
    });
    let expr_arms = columns.iter().map(|c| {
        let (ident, column) = (&c.ident, &c.column);
        quote! {
            #column => ::core::option::Option::Some(
                #krate::db::IntoExpr::<#db>::into_expr(::core::clone::Clone::clone(&self.#ident)),
            )
        }
    });
    let changed = columns.iter().map(|c| {
        let (ident, column) = (&c.ident, &c.column);
        if c.embed.is_some() {
            let (ty, list) = (&c.ty, embed_const(c, "columns"));
            return quote! {
                for index in <#ty as #krate::db::Embed>::__changed(&self.#ident, &before.#ident) {
                    changed.push(#name::#list[index]);
                }
            };
        }
        quote! {
            if self.#ident != before.#ident {
                changed.push(#column);
            }
        }
    });

    let stamp = |stamp: &Option<(Type, String)>| match stamp {
        Some((ty, column)) => quote! {
            if !draft.contains(#column) {
                draft.insert(#column, #krate::model::__private::draft_value::<#db, _>(
                    <#ty as #krate::model::Timestamp>::now_with_precision(#krate::model::__private::time_precision::<Self>()),
                ));
            }
        },
        None => quote!(),
    };
    let same_type = matches!((&created_at, &updated_at), (Some((a, _)), Some((b, _))) if quote!(#a).to_string() == quote!(#b).to_string());
    let (stamp_created, stamp_updated) = if same_type {
        // One instant for both.
        let (ty, created) = created_at.as_ref().expect("checked above");
        let updated = &updated_at.as_ref().expect("checked above").1;
        (
            quote! {
                let now = <#ty as #krate::model::Timestamp>::now_with_precision(#krate::model::__private::time_precision::<Self>());
                if !draft.contains(#created) {
                    draft.insert(#created, #krate::model::__private::draft_value::<#db, _>(::core::clone::Clone::clone(&now)));
                }
                if !draft.contains(#updated) {
                    draft.insert(#updated, #krate::model::__private::draft_value::<#db, _>(now));
                }
            },
            quote!(),
        )
    } else {
        (stamp(&created_at), stamp(&updated_at))
    };
    let (touch, touch_value) = match &updated_at {
        Some((ty, column)) => {
            let ident = Ident::new("updated_at", Span::call_site());
            (
                quote!(self.#ident = <#ty as #krate::model::Timestamp>::now_with_precision(#krate::model::__private::time_precision::<Self>());),
                quote! {
                    ::core::option::Option::Some((
                        #column,
                        #krate::db::IntoExpr::<#db>::into_expr(<#ty as #krate::model::Timestamp>::now_with_precision(#krate::model::__private::time_precision::<Self>())),
                    ))
                },
            )
        }
        None => (quote!(), quote!(::core::option::Option::None)),
    };

    let soft_deletes = match &deleted_at {
        Some((ty, column)) => {
            let ident = Ident::new("deleted_at", Span::call_site());
            let trait_items = quote! {
                const __DELETED_AT: ::core::option::Option<&'static str> = ::core::option::Option::Some(#column);

                fn __deleted_value() -> ::core::option::Option<#krate::db::Expr<#db>> {
                    ::core::option::Option::Some(#krate::db::IntoExpr::<#db>::into_expr(
                        <#ty as #krate::model::Timestamp>::now_with_precision(#krate::model::__private::time_precision::<Self>()),
                    ))
                }

                fn __set_deleted(&mut self, deleted: bool) {
                    self.#ident = if deleted {
                        <#ty as #krate::model::Timestamp>::now_with_precision(#krate::model::__private::time_precision::<Self>())
                    } else {
                        ::core::option::Option::None
                    };
                }
            };
            let methods = quote! {
                /// Whether this model is soft-deleted.
                #vis fn trashed(&self) -> bool {
                    ::core::option::Option::is_some(&self.#ident)
                }

                /// Clears `deleted_at`, here and in the database, running the `restoring` hook and
                /// reporting `Restored`.
                #vis async fn restore(&mut self) -> #krate::Result<()> {
                    #krate::model::__private::restore(self).await
                }

                /// Restores this model without reporting events, as `model::without_events` does.
                #vis async fn restore_quietly(&mut self) -> #krate::Result<()> {
                    #krate::model::without_events(#krate::model::__private::restore(self)).await
                }

                /// Deletes this model's row for good, running its `deleting` hook and reporting
                /// `Deleted` and `ForceDeleted`.
                #vis async fn force_delete(self) -> #krate::Result<()> {
                    #krate::model::__private::force_delete(self).await
                }

                /// Deletes this model's row for good without reporting events, as `model::without_events`
                /// does.
                #vis async fn force_delete_quietly(self) -> #krate::Result<()> {
                    #krate::model::without_events(#krate::model::__private::force_delete(self)).await
                }
            };
            let impl_trait = quote! {
                impl #krate::model::SoftDeletes for #name {
                    fn trashed(&self) -> bool {
                        ::core::option::Option::is_some(&self.#ident)
                    }
                }
            };
            (trait_items, methods, impl_trait)
        }
        None if args.soft_deletes => {
            return Err(syn::Error::new(
                input.ident.span(),
                "`#[model(soft_deletes)]` needs a `deleted_at: Option<..>` field of a timestamp type",
            ));
        }
        None => (quote!(), quote!(), quote!()),
    };
    let (soft_delete_items, soft_delete_methods, soft_delete_impl) = soft_deletes;
    let delete_doc = if args.soft_deletes {
        "Soft-deletes this model, setting `deleted_at`, running its `deleting` hook and reporting `Deleted`."
    } else {
        "Deletes this model, running its `deleting` hook and reporting `Deleted`."
    };

    let hooks = if args.hooks {
        quote!()
    } else {
        quote! {
            impl #krate::model::Hooks for #name {}
        }
    };
    let name_str = name.to_string();
    let snake_name = snake_case(&name_str);
    let morph_name = args.morph.clone().unwrap_or_else(|| snake_name.clone());
    let query_doc = format!("A query on `{table}`, which returns `{name}`s.");

    Ok(quote! {
        #[derive(::core::clone::Clone, ::core::fmt::Debug, ::core::cmp::PartialEq)]
        #serde_derive
        #item

        #from_row

        impl #krate::db::Record for #name {
            fn __reader<DB: #krate::Backend>() -> ::core::option::Option<#krate::db::__private::Reader<Self, DB>> {
                ::core::option::Option::Some(#krate::model::__private::reader::<Self, DB>())
            }
        }

        #[doc(hidden)]
        #[allow(non_camel_case_types, reason = "named after the model")]
        #vis struct #columns_struct {
            #(#column_fields,)*
        }

        #[allow(non_upper_case_globals, reason = "columns are named after their fields")]
        impl #name {
            #(#column_consts)*
            #(#embed_consts)*
            #column_list

            #[doc = #query_doc]
            #vis fn query() -> #krate::db::Builder<Self, #db> {
                #krate::model::query::<Self>()
            }

            /// Every row.
            #vis async fn all() -> #krate::Result<::std::vec::Vec<Self>> {
                #krate::model::all::<Self>().await
            }

            /// The model with this key, if any.
            #vis async fn find(key: impl #krate::db::Operand<#key_ty, #db>) -> #krate::Result<::core::option::Option<Self>> {
                #krate::model::find::<Self>(key).await
            }

            /// The model with this key, or `Error::ModelNotFound`.
            #vis async fn find_or_fail(
                key: impl #krate::db::Operand<#key_ty, #db> + ::core::fmt::Debug,
            ) -> #krate::Result<Self> {
                #krate::model::find_or_fail::<Self>(key).await
            }

            /// The models with these keys, in key order.
            #vis async fn find_many(keys: impl #krate::db::OperandList<#key_ty, #db>) -> #krate::Result<::std::vec::Vec<Self>> {
                #krate::model::find_many::<Self>(keys).await
            }

            /// The first model matching `condition`, if any.
            #vis async fn first_where(condition: impl #krate::db::IntoCondition<#db>) -> #krate::Result<::core::option::Option<Self>> {
                #krate::model::query::<Self>().filter(condition).first().await
            }

            /// Deletes the models with these keys, running their hooks and events, and returns how
            /// many were deleted.
            #vis async fn destroy(keys: impl #krate::db::OperandList<#key_ty, #db>) -> #krate::Result<u64> {
                #krate::model::destroy::<Self>(keys).await
            }

            /// Starts an insert; `create!` is usually shorter.
            #vis fn create() -> #krate::model::CreateBuilder<Self> {
                #krate::model::CreateBuilder::new()
            }

            /// Starts an update of this model; `update!` is usually shorter.
            #vis fn update(&mut self) -> #krate::model::UpdateBuilder<'_, Self> {
                #krate::model::UpdateBuilder::new(self)
            }

            /// Adds `amount` to `column` atomically, here and in the database.
            #vis async fn increment<T>(&mut self, column: #krate::db::Column<Self, T>, amount: T) -> #krate::Result<()>
            where
                T: ::core::ops::Add<Output = T> + #krate::db::IntoExpr<#db> + ::core::clone::Clone + 'static,
            {
                self.update().increment(column, amount).await
            }

            /// Subtracts `amount` from `column` atomically, here and in the database.
            #vis async fn decrement<T>(&mut self, column: #krate::db::Column<Self, T>, amount: T) -> #krate::Result<()>
            where
                T: ::core::ops::Sub<Output = T> + #krate::db::IntoExpr<#db> + ::core::clone::Clone + 'static,
            {
                self.update().decrement(column, amount).await
            }

            #[doc = #delete_doc]
            #vis async fn delete(self) -> #krate::Result<()> {
                #krate::model::__private::delete(self).await
            }

            /// Deletes (or soft-deletes) this model without reporting events, as
            /// `model::without_events` does.
            #vis async fn delete_quietly(self) -> #krate::Result<()> {
                #krate::model::without_events(#krate::model::__private::delete(self)).await
            }

            /// This model's row as it is now, if it still exists, even if soft-deleted.
            #vis async fn fresh(&self) -> #krate::Result<::core::option::Option<Self>> {
                #krate::model::__private::fresh(self).await
            }

            /// Reloads this model from its row.
            #vis async fn refresh(&mut self) -> #krate::Result<()> {
                #krate::model::__private::refresh(self).await
            }

            /// The key.
            #vis fn key(&self) -> #key_ty {
                ::core::clone::Clone::clone(&self.#key_ident)
            }

            /// A copy of this model's columns but its key and timestamps, to fill a new one:
            /// `create!(Model { field: value, ..model.replicate() })`, where the fields named
            /// replace the copied values. See [`Replica`](#krate::model::Replica).
            #vis fn replicate(&self) -> #krate::model::Replica<'_, Self> {
                #krate::model::Replica::__new(self)
            }

            /// A copy of this model with its columns and no relation loaded, for when the
            /// relations shouldn't travel with it, as in a serialized response or event.
            #vis fn without_relations(&self) -> Self {
                Self { #(#copied_fields,)* }
            }

            #serde_functions

            #[doc(hidden)]
            #vis const fn __samavaya_require(given: &[&str]) {
                #(#required_checks)*
            }

            #soft_delete_methods

            #relation_methods
        }

        impl #krate::model::Model for #name {
            type Db = #db;
            type Key = #key_ty;
            type Columns = #columns_struct;

            const NAME: &'static str = #name_str;
            const SNAKE_NAME: &'static str = #snake_name;
            const TABLE: &'static str = #table;
            const MORPH: &'static str = #morph_name;
            const KEY: &'static str = #key_column;
            const CONNECTION: ::core::option::Option<&'static str> = #connection;
            const __COLUMNS: &'static [&'static str] = #columns_const;

            fn key(&self) -> #key_ty {
                ::core::clone::Clone::clone(&self.#key_ident)
            }

            fn __columns() -> &'static #columns_struct {
                static COLUMNS: #columns_struct = #columns_struct { #(#column_values,)* };
                &COLUMNS
            }

            fn __from_row(
                row: &<#db as #krate::driver::Database>::Row,
            ) -> ::core::result::Result<Self, #krate::driver::Error> {
                <Self as #krate::driver::FromRow<'_, _>>::from_row(row)
            }

            fn __from_prefixed(
                row: &<#db as #krate::driver::Database>::Row,
                prefix: &str,
            ) -> ::core::result::Result<Self, #krate::driver::Error> {
                <Self as #krate::db::__private::Prefixed<'_, _>>::__from_prefixed(row, prefix)
            }

            fn __relation(id: ::core::any::TypeId) -> ::core::option::Option<&'static dyn ::core::any::Any> {
                #relation_lookup
                ::core::option::Option::None
            }

            #[allow(unused_variables, reason = "a model without parents ignores them")]
            fn __set_parent(&mut self, link: &#krate::model::__private::Link, parent: &dyn ::core::any::Any) {
                #relation_parents
            }

            fn __replicate<S: #krate::model::Setter<Self>>(&self, mut setter: S, except: &[&'static str]) -> S {
                #(#replicate_steps)*
                setter
            }

            fn __required() -> &'static [(&'static str, &'static str)] {
                &[#(#required_pairs),*]
            }

            fn __field(&self, column: &str) -> ::core::option::Option<&dyn ::core::any::Any> {
                match column {
                    #(#field_arms,)*
                    _ => {
                        #(#embedded_fields)*
                        ::core::option::Option::None
                    }
                }
            }

            fn __field_mut(&mut self, column: &str) -> ::core::option::Option<&mut dyn ::core::any::Any> {
                match column {
                    #(#field_mut_arms,)*
                    _ => {
                        #(#embedded_fields_mut)*
                        ::core::option::Option::None
                    }
                }
            }

            fn __expr(&self, column: &str) -> ::core::option::Option<#krate::db::Expr<#db>> {
                match column {
                    #(#expr_arms,)*
                    _ => {
                        #(#embedded_exprs)*
                        ::core::option::Option::None
                    }
                }
            }

            fn __embedded(field: &str) -> ::core::option::Option<&'static [&'static str]> {
                match field {
                    #(#embedded_arms,)*
                    _ => ::core::option::Option::None,
                }
            }

            fn __changed(&self, before: &Self) -> ::std::vec::Vec<&'static str> {
                let mut changed = ::std::vec::Vec::new();
                #(#changed)*
                changed
            }

            fn __prepare(draft: &mut #krate::model::Draft<Self>) {
                #stamp_created
                #stamp_updated
                #generated_key
            }

            fn __touch(&mut self) {
                #touch
            }

            fn __touch_value() -> ::core::option::Option<(&'static str, #krate::db::Expr<#db>)> {
                #touch_value
            }

            #soft_delete_items
        }

        #soft_delete_impl

        #hooks
    })
}

#[cfg(test)]
mod tests {
    use super::plural;

    #[test]
    fn tables_are_snake_case_plurals() {
        for (singular, table) in [
            ("post", "posts"),
            ("blog_post", "blog_posts"),
            ("category", "categories"),
            ("day", "days"),
            ("status", "statuses"),
            ("box", "boxes"),
            ("match", "matches"),
            ("person", "people"),
            ("user_child", "user_children"),
            ("news", "news"),
        ] {
            assert_eq!(plural(singular), table);
        }
    }
}
