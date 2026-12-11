//! Relation fields of `#[model]` (decisions 0010 and 0017): `BelongsTo<T>`, `HasOne<T>`,
//! `HasMany<T>`, `BelongsToMany<T, J>`, `HasOneThrough<T>` and `HasManyThrough<T>`.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::{Expr, GenericArgument, Ident, LitStr, PathArguments, Token, Type, parenthesized};

use crate::from_row::option_inner;
use crate::table::snake_case;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    BelongsTo,
    HasOne,
    HasMany,
    BelongsToMany,
    HasOneThrough,
    HasManyThrough,
}

impl Kind {
    fn variant(self) -> Ident {
        Ident::new(
            match self {
                Kind::BelongsTo => "BelongsTo",
                Kind::HasOne => "HasOne",
                Kind::HasMany => "HasMany",
                Kind::BelongsToMany => "BelongsToMany",
                Kind::HasOneThrough => "HasOneThrough",
                Kind::HasManyThrough => "HasManyThrough",
            },
            Span::call_site(),
        )
    }
}

/// `#[samavaya(..)]` on a relation field.
#[derive(Default)]
struct Attrs {
    foreign_key: Option<String>,
    owner_key: Option<String>,
    local_key: Option<String>,
    table: Option<String>,
    foreign_join_key: Option<String>,
    related_join_key: Option<String>,
    filter: Option<Expr>,
    /// The column to order by (the key when `None`), and whether descending.
    of_many: Option<(Option<Expr>, bool)>,
    with_trashed: bool,
    /// The relations a through relation goes through.
    through: Option<(syn::Path, syn::Path)>,
}

impl Attrs {
    fn parse(attrs: &[syn::Attribute], kind: Kind, span: Span) -> syn::Result<Self> {
        let mut parsed = Self::default();
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("samavaya")) {
            attr.parse_nested_meta(|meta| {
                let text = |meta: &syn::meta::ParseNestedMeta<'_>| -> syn::Result<String> {
                    Ok(meta.value()?.parse::<LitStr>()?.value())
                };
                let allowed: &[&str] = match kind {
                    Kind::BelongsTo => &["foreign_key", "owner_key", "filter", "with_trashed"],
                    Kind::HasOne => &[
                        "foreign_key",
                        "local_key",
                        "filter",
                        "latest_of_many",
                        "oldest_of_many",
                        "of_many",
                        "with_trashed",
                    ],
                    Kind::HasMany => &["foreign_key", "local_key", "filter", "with_trashed"],
                    Kind::BelongsToMany => &[
                        "table",
                        "foreign_join_key",
                        "related_join_key",
                        "local_key",
                        "filter",
                        "with_trashed",
                    ],
                    Kind::HasOneThrough => &["through", "filter", "latest_of_many", "oldest_of_many", "of_many"],
                    Kind::HasManyThrough => &["through", "filter"],
                };
                let Some(name) = meta.path.get_ident().map(ToString::to_string) else {
                    return Err(meta.error("expected a relation option"));
                };
                if !allowed.contains(&name.as_str()) {
                    return Err(meta.error(format!(
                        "this relation takes {}",
                        allowed.iter().map(|a| format!("`{a}`")).collect::<Vec<_>>().join(", ")
                    )));
                }
                match name.as_str() {
                    "foreign_key" => parsed.foreign_key = Some(text(&meta)?),
                    "owner_key" => parsed.owner_key = Some(text(&meta)?),
                    "local_key" => parsed.local_key = Some(text(&meta)?),
                    "table" => parsed.table = Some(text(&meta)?),
                    "foreign_join_key" => parsed.foreign_join_key = Some(text(&meta)?),
                    "related_join_key" => parsed.related_join_key = Some(text(&meta)?),
                    "filter" => parsed.filter = Some(meta.value()?.parse()?),
                    "with_trashed" => parsed.with_trashed = true,
                    "through" => {
                        let content;
                        parenthesized!(content in meta.input);
                        let first: syn::Path = content.parse()?;
                        content.parse::<Token![,]>()?;
                        let second: syn::Path = content.parse()?;
                        let _ = content.parse::<Option<Token![,]>>()?;
                        parsed.through = Some((first, second));
                    }
                    "latest_of_many" | "oldest_of_many" => {
                        let column = if meta.input.peek(Token![=]) {
                            Some(meta.value()?.parse()?)
                        } else {
                            None
                        };
                        parsed.of_many = Some((column, name == "latest_of_many"));
                    }
                    "of_many" => {
                        let content;
                        parenthesized!(content in meta.input);
                        let column: Expr = content.parse()?;
                        content.parse::<Token![,]>()?;
                        let direction: Ident = content.parse()?;
                        let descending = match direction.to_string().as_str() {
                            "max" => true,
                            "min" => false,
                            _ => return Err(syn::Error::new(direction.span(), "expected `max` or `min`")),
                        };
                        parsed.of_many = Some((Some(column), descending));
                    }
                    _ => unreachable!("checked against the allowed options"),
                }
                Ok(())
            })?;
        }
        if matches!(kind, Kind::HasOneThrough | Kind::HasManyThrough) && parsed.through.is_none() {
            return Err(syn::Error::new(
                span,
                "a through relation names the relations it goes through: \
                 `#[samavaya(through(Project::environments, Environment::deployments))]`",
            ));
        }
        Ok(parsed)
    }
}

/// A relation field.
pub(crate) struct Relation {
    pub(crate) ident: Ident,
    pub(crate) kind: Kind,
    pub(crate) ty: Type,
    related: Type,
    join: Option<Type>,
    attrs: Attrs,
}

impl Relation {
    /// The relation a field declares, if its type is a relation wrapper.
    pub(crate) fn parse(field: &syn::Field) -> syn::Result<Option<Self>> {
        let Type::Path(path) = &field.ty else { return Ok(None) };
        let Some(segment) = path.path.segments.last() else {
            return Ok(None);
        };
        let kind = match segment.ident.to_string().as_str() {
            "BelongsTo" => Kind::BelongsTo,
            "HasOne" => Kind::HasOne,
            "HasMany" => Kind::HasMany,
            "BelongsToMany" => Kind::BelongsToMany,
            "HasOneThrough" => Kind::HasOneThrough,
            "HasManyThrough" => Kind::HasManyThrough,
            _ => return Ok(None),
        };
        let PathArguments::AngleBracketed(args) = &segment.arguments else {
            return Err(syn::Error::new(
                field.ty.span(),
                "a relation names its model: `HasMany<Post>`",
            ));
        };
        let mut types = args.args.iter().filter_map(|arg| match arg {
            GenericArgument::Type(ty) => Some(ty.clone()),
            _ => None,
        });
        let Some(first) = types.next() else {
            return Err(syn::Error::new(
                field.ty.span(),
                "a relation names its model: `HasMany<Post>`",
            ));
        };
        let join = types.next();
        if join.is_some() && kind != Kind::BelongsToMany {
            return Err(syn::Error::new(
                field.ty.span(),
                "only `BelongsToMany` takes a join row",
            ));
        }

        let related = match (kind, option_inner(&first)) {
            (Kind::BelongsTo | Kind::HasOne | Kind::HasOneThrough, Some(inner)) => inner.clone(),
            (Kind::HasMany | Kind::BelongsToMany | Kind::HasManyThrough, Some(_)) => {
                return Err(syn::Error::new(
                    first.span(),
                    "a to-many relation holds models, not `Option`s",
                ));
            }
            (_, None) => first,
        };
        let ident = field.ident.clone().expect("named fields have names");
        Ok(Some(Self {
            attrs: Attrs::parse(&field.attrs, kind, field.ty.span())?,
            ident,
            kind,
            ty: field.ty.clone(),
            related,
            join,
        }))
    }

    /// The name of the related struct, for conventional names.
    fn related_name(&self) -> String {
        match &self.related {
            Type::Path(path) => path
                .path
                .segments
                .last()
                .map(|segment| segment.ident.to_string())
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    fn field_name(&self) -> String {
        let name = self.ident.to_string();
        name.strip_prefix("r#").unwrap_or(&name).to_owned()
    }

    /// The foreign key column a `belongs_to` reads on its model.
    pub(crate) fn foreign_key(&self) -> Option<String> {
        (self.kind == Kind::BelongsTo).then(|| {
            self.attrs
                .foreign_key
                .clone()
                .unwrap_or_else(|| format!("{}_id", self.field_name()))
        })
    }

    fn static_fn(&self) -> Ident {
        format_ident!("__samavaya_relation_{}", self.field_name())
    }
}

/// The function a through relation calls for a relation it goes through: `Environment::deployments`
/// becomes `Environment::__samavaya_hop_deployments()`.
fn hop_call(krate: &syn::Path, path: &syn::Path) -> TokenStream {
    let span = path.span();
    let mut path = path.clone();
    if let Some(last) = path.segments.last_mut() {
        let name = last.ident.to_string();
        let name = name.strip_prefix("r#").unwrap_or(&name);
        last.ident = format_ident!("__samavaya_hop_{name}", span = last.ident.span());
    }
    quote::quote_spanned!(span=> #krate::model::__private::check_hop(#path()))
}

/// A column of the model, as relations need it.
pub(crate) struct Column<'a> {
    pub(crate) ident: &'a Ident,
    pub(crate) ty: &'a Type,
    pub(crate) column: &'a str,
}

/// What `#[model]` generates for its relations.
pub(crate) struct Generated {
    /// Items for the model's inherent impl.
    pub(crate) methods: TokenStream,
    /// Fields for the columns struct, and their values.
    pub(crate) column_fields: Vec<TokenStream>,
    pub(crate) column_values: Vec<TokenStream>,
    /// The body of `Model::__relation`.
    pub(crate) lookup: TokenStream,
}

pub(crate) struct Context<'a> {
    pub(crate) krate: &'a syn::Path,
    pub(crate) name: &'a Ident,
    pub(crate) vis: &'a syn::Visibility,
    pub(crate) db: &'a Type,
    pub(crate) columns: &'a [Column<'a>],
    pub(crate) key: &'a Column<'a>,
}

fn find<'a>(columns: &'a [Column<'a>], column: &str) -> Option<&'a Column<'a>> {
    columns.iter().find(|c| c.column == column)
}

/// The key type a column holds: its type, or the inner type of an `Option`.
fn key_type(ty: &Type) -> &Type {
    option_inner(ty).unwrap_or(ty)
}

pub(crate) fn generate(cx: &Context<'_>, relations: &[Relation]) -> syn::Result<Generated> {
    let Context {
        krate,
        name,
        vis,
        db,
        columns,
        key,
    } = cx;
    let private = quote!(#krate::model::__private);
    let snake = snake_case(&name.to_string());

    let mut methods = TokenStream::new();
    let mut column_fields = Vec::new();
    let mut column_values = Vec::new();
    let mut lookup = TokenStream::new();

    for relation in relations {
        let ident = &relation.ident;
        let related = &relation.related;
        let kind = relation.kind.variant();
        let static_fn = relation.static_fn();
        let full_name = format!("{name}::{}", relation.field_name());
        let related_db = quote!(<#related as #krate::model::Model>::Db);

        let filter = match &relation.attrs.filter {
            Some(filter) => quote! {
                ::core::option::Option::Some({
                    fn filter() -> #krate::db::Condition<#related_db> {
                        #krate::db::IntoCondition::<#related_db>::into_condition(#filter)
                    }
                    filter
                })
            },
            None => quote!(::core::option::Option::None),
        };
        let of_many = match &relation.attrs.of_many {
            Some((column, descending)) => {
                let column = match column {
                    Some(column) => quote!((#column).name()),
                    None => quote!(<#related as #krate::model::Model>::KEY),
                };
                quote!(::core::option::Option::Some(#private::OfMany { column: #column, descending: #descending }))
            }
            None => quote!(::core::option::Option::None),
        };
        let hop = format_ident!("__samavaya_hop_{}", relation.field_name());

        if let Some((first, second)) = &relation.attrs.through {
            let (first, second) = (hop_call(krate, first), hop_call(krate, second));
            let doc = format!(
                "The query of this model's `{}`, which can filter on the intermediate model's columns.",
                relation.field_name()
            );
            methods.extend(quote! {
                fn #static_fn() -> &'static &'static dyn #private::AnyRelation<#name, #related> {
                    fn slot(parent: &mut #name) -> &mut dyn #private::Slot<#related> {
                        &mut parent.#ident
                    }
                    fn slot_ref(parent: &#name) -> &dyn #private::Slot<#related> {
                        &parent.#ident
                    }
                    static RELATION: ::std::sync::OnceLock<&'static dyn #private::AnyRelation<#name, #related>> =
                        ::std::sync::OnceLock::new();
                    RELATION.get_or_init(|| {
                        #private::through(
                            #private::ThroughSpec {
                                name: #full_name,
                                kind: #private::Kind::#kind,
                                filter: #filter,
                                of_many: #of_many,
                                slot,
                                slot_ref,
                            },
                            #first,
                            #second,
                        )
                    })
                }

                #[doc(hidden)]
                #vis fn #hop() -> #private::Hop<#name, #related, i64, #private::NotHasOneOrMany> {
                    fn parent_key(_: &#name) -> ::core::option::Option<i64> {
                        ::core::option::Option::None
                    }
                    #private::Hop::new(*Self::#static_fn(), parent_key)
                }

                #[doc = #doc]
                #vis fn #ident(&self) -> #krate::db::Builder<#related, #related_db> {
                    #private::AnyRelation::scoped(*Self::#static_fn(), self)
                }
            });
            lookup.extend(quote! {
                if id == #private::type_id_of(&#name::#ident) {
                    return ::core::option::Option::Some(#name::#static_fn());
                }
            });
            continue;
        }

        // The parent's column, its key type, and how each side reads the key.
        let local = |attr: &Option<String>| -> syn::Result<&Column<'_>> {
            match attr {
                Some(column) => find(columns, column).ok_or_else(|| {
                    syn::Error::new(
                        relation.ident.span(),
                        format!("`{name}` has no column `{column}` for `{full_name}`'s local key"),
                    )
                }),
                None => Ok(key),
            }
        };

        let (parent_column, related_column, key_ty, parent_key, related_key, pivot, assign, draft) = match relation.kind
        {
            Kind::BelongsTo => {
                let foreign_key = relation.foreign_key().expect("a belongs_to has a foreign key");
                let Some(fk) = find(columns, &foreign_key) else {
                    return Err(syn::Error::new(
                        relation.ident.span(),
                        format!(
                            "`{full_name}` reads the foreign key `{foreign_key}`, which `{name}` has no field for: \
                             add the field, or name its column with `#[samavaya(foreign_key = \"..\")]`"
                        ),
                    ));
                };
                let fk_ident = fk.ident;
                let fk_ty = fk.ty;
                let key_ty = key_type(fk_ty).clone();
                let related_column = match &relation.attrs.owner_key {
                    Some(owner) => quote!(#owner),
                    None => quote!(<#related as #krate::model::Model>::KEY),
                };
                let related_key = match &relation.attrs.owner_key {
                    Some(owner) => {
                        let owner = Ident::new(owner, Span::call_site());
                        quote!(#private::key_of::<#related, _, #key_ty>(related, #related::#owner))
                    }
                    None => quote!(#private::ForeignKey::<#key_ty>::foreign_key(&#krate::model::Model::key(related))),
                };
                (
                    quote!(#foreign_key),
                    related_column,
                    key_ty.clone(),
                    quote!(#private::ForeignKey::<#key_ty>::foreign_key(&parent.#fk_ident)),
                    related_key,
                    quote!(::core::option::Option::None),
                    quote! {
                        ::core::option::Option::Some({
                            fn assign(parent: &mut #name, key: ::core::option::Option<#key_ty>) -> bool {
                                match <#fk_ty as #private::ForeignKey<#key_ty>>::from_key(key) {
                                    ::core::option::Option::Some(value) => {
                                        parent.#fk_ident = value;
                                        true
                                    }
                                    ::core::option::Option::None => false,
                                }
                            }
                            assign
                        })
                    },
                    quote! {
                        ::core::option::Option::Some({
                            fn draft(
                                key: ::core::option::Option<#key_ty>,
                            ) -> ::core::option::Option<::std::boxed::Box<dyn #private::DraftValue<#db>>> {
                                <#fk_ty as #private::ForeignKey<#key_ty>>::from_key(key)
                                    .map(|value| #krate::model::__private::draft_value::<#db, #fk_ty>(value))
                            }
                            draft
                        })
                    },
                )
            }
            Kind::HasOne | Kind::HasMany => {
                let local = local(&relation.attrs.local_key)?;
                let local_ident = local.ident;
                let local_column = local.column;
                let key_ty = key_type(local.ty).clone();
                let foreign_key = relation
                    .attrs
                    .foreign_key
                    .clone()
                    .unwrap_or_else(|| format!("{snake}_id"));
                let fk_ident = Ident::new(&foreign_key, Span::call_site());
                (
                    quote!(#local_column),
                    quote!(#foreign_key),
                    key_ty.clone(),
                    quote!(#private::ForeignKey::<#key_ty>::foreign_key(&parent.#local_ident)),
                    quote!(#private::key_of::<#related, _, #key_ty>(related, #related::#fk_ident)),
                    quote!(::core::option::Option::None),
                    quote!(::core::option::Option::None),
                    quote!(::core::option::Option::None),
                )
            }
            Kind::BelongsToMany => {
                let local = local(&relation.attrs.local_key)?;
                let local_ident = local.ident;
                let local_column = local.column;
                let key_ty = key_type(local.ty).clone();
                let related_name = snake_case(&relation.related_name());
                let join = relation.join.clone().unwrap_or_else(|| syn::parse_quote!(()));
                let table = match (&relation.attrs.table, &relation.join) {
                    (Some(table), _) => quote!(#table),
                    (None, Some(join)) => quote!(<#join as #krate::db::Table>::NAME),
                    (None, None) => {
                        let mut names = [snake.clone(), related_name.clone()];
                        names.sort();
                        let table = names.join("_");
                        quote!(#table)
                    }
                };
                let parent_join = relation
                    .attrs
                    .foreign_join_key
                    .clone()
                    .unwrap_or_else(|| format!("{snake}_id"));
                let related_join = relation
                    .attrs
                    .related_join_key
                    .clone()
                    .unwrap_or_else(|| format!("{related_name}_id"));
                (
                    quote!(#local_column),
                    quote!(<#related as #krate::model::Model>::KEY),
                    key_ty.clone(),
                    quote!(#private::ForeignKey::<#key_ty>::foreign_key(&parent.#local_ident)),
                    quote!({
                        let _ = related;
                        ::core::option::Option::None
                    }),
                    quote! {
                        ::core::option::Option::Some(#private::Pivot {
                            table: #table,
                            binding: #table,
                            parent: #parent_join,
                            related: #related_join,
                            columns: <#join as #krate::model::JoinItem<#related>>::COLUMNS,
                            required: <#join as #krate::model::JoinItem<#related>>::REQUIRED,
                            stamps: <#join as #krate::model::JoinItem<#related>>::stamps,
                            decode: <#join as #krate::model::JoinItem<#related>>::decode,
                            through: ::core::option::Option::None,
                        })
                    },
                    quote!(::core::option::Option::None),
                    quote!(::core::option::Option::None),
                )
            }
            Kind::HasOneThrough | Kind::HasManyThrough => unreachable!("through relations return above"),
        };

        let with_trashed = relation.attrs.with_trashed;
        // `with_trashed` needs a soft-deleting related model.
        let trashed_check = if with_trashed {
            quote! {
                fn soft_deletes<N: #krate::model::SoftDeletes>() {}
                let _ = soft_deletes::<#related>;
            }
        } else {
            quote!()
        };
        methods.extend(quote! {
            fn #static_fn() -> &'static &'static dyn #private::AnyRelation<#name, #related> {
                #trashed_check
                fn parent_key(parent: &#name) -> ::core::option::Option<#key_ty> {
                    #parent_key
                }
                fn related_key(related: &#related) -> ::core::option::Option<#key_ty> {
                    #related_key
                }
                fn slot(parent: &mut #name) -> &mut dyn #private::Slot<#related> {
                    &mut parent.#ident
                }
                fn slot_ref(parent: &#name) -> &dyn #private::Slot<#related> {
                    &parent.#ident
                }
                static DEFINITION: #private::Definition<#name, #related, #key_ty> = #private::Definition {
                    name: #full_name,
                    kind: #private::Kind::#kind,
                    parent_column: #parent_column,
                    related_column: #related_column,
                    parent_key,
                    related_key,
                    pivot: #pivot,
                    filter: #filter,
                    of_many: #of_many,
                    with_trashed: #with_trashed,
                    slot,
                    slot_ref,
                    assign: #assign,
                    draft: #draft,
                };
                static RELATION: &'static dyn #private::AnyRelation<#name, #related> = &DEFINITION;
                &RELATION
            }
        });

        // How a through relation goes through this one.
        let eligible = if matches!(relation.kind, Kind::HasOne | Kind::HasMany) && relation.attrs.of_many.is_none() {
            quote!(#private::HasOneOrMany)
        } else {
            quote!(#private::NotHasOneOrMany)
        };
        methods.extend(quote! {
            #[doc(hidden)]
            #vis fn #hop() -> #private::Hop<#name, #related, #key_ty, #eligible> {
                fn parent_key(parent: &#name) -> ::core::option::Option<#key_ty> {
                    #parent_key
                }
                #private::Hop::new(*Self::#static_fn(), parent_key)
            }
        });

        let doc = match relation.kind {
            Kind::BelongsTo | Kind::HasOne => format!("The query of this model's `{}`.", relation.field_name()),
            Kind::HasMany => format!("The query of this model's `{}`.", relation.field_name()),
            Kind::BelongsToMany => format!(
                "This model's `{}`: their query, and writes to the join table.",
                relation.field_name()
            ),
            Kind::HasOneThrough | Kind::HasManyThrough => unreachable!("through relations return above"),
        };
        methods.extend(match relation.kind {
            Kind::BelongsToMany => {
                let join = relation.join.clone().unwrap_or_else(|| syn::parse_quote!(()));
                quote! {
                    #[doc = #doc]
                    #vis fn #ident(&self) -> #krate::model::ManyToMany<Self, #related, #join> {
                        #krate::model::ManyToMany::__new(*Self::#static_fn(), self)
                    }
                }
            }
            _ => quote! {
                #[doc = #doc]
                #vis fn #ident(&self) -> #krate::db::Builder<#related, #related_db> {
                    #private::AnyRelation::scoped(*Self::#static_fn(), self)
                }
            },
        });

        if relation.kind == Kind::BelongsTo {
            column_fields.push(quote!(pub #ident: #private::Parent<#name, #related>));
            column_values.push(quote!(#ident: #private::Parent::new(|| *#name::#static_fn())));
        }
        lookup.extend(quote! {
            if id == #private::type_id_of(&#name::#ident) {
                return ::core::option::Option::Some(#name::#static_fn());
            }
        });
    }

    Ok(Generated {
        methods,
        column_fields,
        column_values,
        lookup,
    })
}
