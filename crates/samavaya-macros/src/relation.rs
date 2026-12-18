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
    MorphTo,
    MorphOne,
    MorphMany,
    MorphToMany,
    MorphedByMany,
}

impl Kind {
    /// Whether the relation goes through a join table.
    fn many_to_many(self) -> bool {
        matches!(self, Kind::BelongsToMany | Kind::MorphToMany | Kind::MorphedByMany)
    }
}

impl Kind {
    fn variant(self) -> Ident {
        Ident::new(
            match self {
                Kind::BelongsTo => "BelongsTo",
                Kind::HasOne => "HasOne",
                Kind::HasMany => "HasMany",
                Kind::BelongsToMany | Kind::MorphToMany | Kind::MorphedByMany => "BelongsToMany",
                Kind::HasOneThrough => "HasOneThrough",
                Kind::HasManyThrough => "HasManyThrough",
                // Polymorphic one- and many-relations are `has_*` with a type condition.
                Kind::MorphTo | Kind::MorphOne => "HasOne",
                Kind::MorphMany => "HasMany",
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
    /// The `MorphTo` a `MorphOne` or `MorphMany` names.
    morph: Option<syn::Path>,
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
                    Kind::MorphTo => &["with_trashed"],
                    Kind::MorphOne => &[
                        "morph",
                        "local_key",
                        "filter",
                        "latest_of_many",
                        "oldest_of_many",
                        "of_many",
                        "with_trashed",
                    ],
                    Kind::MorphMany => &["morph", "local_key", "filter", "with_trashed"],
                    Kind::MorphToMany => &["morph", "related_join_key", "local_key", "filter", "with_trashed"],
                    Kind::MorphedByMany => &["morph", "foreign_join_key", "local_key", "filter", "with_trashed"],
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
                    "morph" => parsed.morph = Some(meta.value()?.parse()?),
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
        if matches!(
            kind,
            Kind::MorphOne | Kind::MorphMany | Kind::MorphToMany | Kind::MorphedByMany
        ) && parsed.morph.is_none()
        {
            return Err(syn::Error::new(
                span,
                "a polymorphic relation names the `MorphTo` that points back: \
                 `#[samavaya(morph = Comment::commentable)]`",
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
            "MorphTo" => Kind::MorphTo,
            "MorphOne" => Kind::MorphOne,
            "MorphMany" => Kind::MorphMany,
            "MorphToMany" => Kind::MorphToMany,
            "MorphedByMany" => Kind::MorphedByMany,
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
        if join.is_some() && !kind.many_to_many() {
            return Err(syn::Error::new(
                field.ty.span(),
                "only `BelongsToMany`, `MorphToMany` and `MorphedByMany` take a join row",
            ));
        }
        if join.is_none() && matches!(kind, Kind::MorphToMany | Kind::MorphedByMany) {
            return Err(syn::Error::new(
                field.ty.span(),
                "a polymorphic many-to-many relation names its join row, which holds the `MorphKey`: \
                 `MorphToMany<Tag, Tagging>`",
            ));
        }

        let related = match (kind, option_inner(&first)) {
            (Kind::BelongsTo | Kind::HasOne | Kind::HasOneThrough | Kind::MorphTo | Kind::MorphOne, Some(inner)) => {
                inner.clone()
            }
            (
                Kind::HasMany
                | Kind::BelongsToMany
                | Kind::HasManyThrough
                | Kind::MorphMany
                | Kind::MorphToMany
                | Kind::MorphedByMany,
                Some(_),
            ) => {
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

    /// The columns assigning the relation sets: a `belongs_to`'s foreign key, or a `MorphTo`'s
    /// type and key columns.
    pub(crate) fn foreign_keys(&self) -> Vec<String> {
        match self.kind {
            Kind::MorphTo => vec![
                format!("{}_type", self.field_name()),
                format!("{}_id", self.field_name()),
            ],
            _ => self.foreign_key().into_iter().collect(),
        }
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

/// The type and key columns of the `MorphTo` a path names (`Comment::commentable`), and the
/// statement that checks a model is among its models.
fn morph_columns(path: &syn::Path, model: &Type) -> syn::Result<(String, String, TokenStream)> {
    let Some(last) = path.segments.last() else {
        return Err(syn::Error::new(
            path.span(),
            "expected a `MorphTo` relation: `Comment::commentable`",
        ));
    };
    let name = last.ident.to_string();
    let name = name.strip_prefix("r#").unwrap_or(&name).to_owned();
    let mut check = path.clone();
    let last = check.segments.last_mut().expect("checked above");
    last.ident = format_ident!("__samavaya_morph_{name}", span = last.ident.span());
    let span = path.span();
    let check = quote::quote_spanned!(span=> let _ = #check::<#model>;);
    Ok((format!("{name}_type"), format!("{name}_id"), check))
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
    /// The body of `Model::__set_parent`.
    pub(crate) parents: TokenStream,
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
    let mut parents = TokenStream::new();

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
        let morph_check = format_ident!("__samavaya_morph_{}", relation.field_name());

        if relation.kind == Kind::MorphTo {
            let field = relation.field_name();
            let (type_column, id_column) = (format!("{field}_type"), format!("{field}_id"));
            let find_field = |column: &str| {
                find(columns, column).ok_or_else(|| {
                    syn::Error::new(
                        relation.ident.span(),
                        format!(
                            "`{full_name}` reads the columns `{type_column}` and `{id_column}`, and `{name}` has no \
                             field for `{column}`: add a `{type_column}: MorphType<..>` field and a `{id_column}` key \
                             field"
                        ),
                    )
                })
            };
            let type_field = find_field(&type_column)?;
            let id_field = find_field(&id_column)?;
            let (type_ident, type_ty, id_ident, id_ty) = (type_field.ident, type_field.ty, id_field.ident, id_field.ty);
            let key = quote!(<#related as #krate::model::Morph>::Key);
            let morph_type = quote!(#krate::model::MorphType<#related>);
            let with_trashed = relation.attrs.with_trashed;
            let doc = format!("The model this model's `{field}` points to: `{field}().first().await?`.");
            methods.extend(quote! {
                fn #static_fn() -> &'static #private::MorphDef<#name, #related> {
                    fn target(parent: &#name) -> ::core::option::Option<(&'static str, #key)> {
                        let ty = #private::ForeignKey::<#morph_type>::foreign_key(&parent.#type_ident)?;
                        let id = #private::ForeignKey::<#key>::foreign_key(&parent.#id_ident)?;
                        ::core::option::Option::Some((ty.name(), id))
                    }
                    fn values(
                        target: ::core::option::Option<(&'static str, #key)>,
                    ) -> ::core::option::Option<(#type_ty, #id_ty)> {
                        let (ty, id) = match target {
                            ::core::option::Option::Some((name, key)) => (
                                ::core::option::Option::Some(<#morph_type>::__named(name)),
                                ::core::option::Option::Some(key),
                            ),
                            ::core::option::Option::None => (::core::option::Option::None, ::core::option::Option::None),
                        };
                        ::core::option::Option::Some((
                            <#type_ty as #private::ForeignKey<#morph_type>>::from_key(ty)?,
                            <#id_ty as #private::ForeignKey<#key>>::from_key(id)?,
                        ))
                    }
                    fn assign(parent: &mut #name, target: ::core::option::Option<(&'static str, #key)>) -> bool {
                        match values(target) {
                            ::core::option::Option::Some((ty, id)) => {
                                parent.#type_ident = ty;
                                parent.#id_ident = id;
                                true
                            }
                            ::core::option::Option::None => false,
                        }
                    }
                    #[allow(clippy::type_complexity, reason = "a pair of boxed values")]
                    fn draft(
                        target: ::core::option::Option<(&'static str, #key)>,
                    ) -> ::core::option::Option<(
                        ::std::boxed::Box<dyn #private::DraftValue<#db>>,
                        ::std::boxed::Box<dyn #private::DraftValue<#db>>,
                    )> {
                        let (ty, id) = values(target)?;
                        ::core::option::Option::Some((
                            #private::draft_value::<#db, #type_ty>(ty),
                            #private::draft_value::<#db, #id_ty>(id),
                        ))
                    }
                    fn slot(parent: &mut #name) -> &mut dyn #private::MorphSlot<#related> {
                        &mut parent.#ident
                    }
                    fn slot_ref(parent: &#name) -> &dyn #private::MorphSlot<#related> {
                        &parent.#ident
                    }
                    static DEFINITION: #private::MorphDef<#name, #related> = #private::MorphDef {
                        name: #full_name,
                        type_column: #type_column,
                        id_column: #id_column,
                        target,
                        slot,
                        slot_ref,
                        assign,
                        draft,
                        with_trashed: #with_trashed,
                    };
                    &DEFINITION
                }

                #[doc = #doc]
                #vis fn #ident(&self) -> #krate::model::MorphQuery<Self, #related> {
                    #krate::model::MorphQuery::__new(Self::#static_fn(), self)
                }

                /// Checks that `T` is one of this relation's models.
                #[doc(hidden)]
                #vis const fn #morph_check<T: #krate::model::MorphOf<#related>>() {}
            });
            column_fields.push(quote!(pub #ident: #private::MorphParent<#name, #related>));
            column_values.push(quote!(#ident: #private::MorphParent::new(#name::#static_fn)));
            parents.extend(quote!(#private::set_morph_parent(Self::#static_fn(), self, link, parent);));
            lookup.extend(quote! {
                if id == #private::type_id_of(&#name::#ident) {
                    return ::core::option::Option::Some(#name::#static_fn());
                }
            });
            continue;
        }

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

        // A polymorphic relation's type condition, and the check that this model is among the
        // `MorphTo`'s models.
        // The model the type column names: this one, or the related one of a `MorphedByMany`.
        let morph_model: Type = if relation.kind == Kind::MorphedByMany {
            related.clone()
        } else {
            syn::parse_quote!(#name)
        };
        let morph = match &relation.attrs.morph {
            Some(path) => Some(morph_columns(path, &morph_model)?),
            None => None,
        };
        let (morph_condition, morph_check_call) = match &morph {
            Some((type_column, _, check)) => (
                quote! {
                    ::core::option::Option::Some(#private::MorphCondition {
                        column: #type_column,
                        name: <#morph_model as #krate::model::Model>::MORPH,
                    })
                },
                check.clone(),
            ),
            None => (quote!(::core::option::Option::None), quote!()),
        };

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
            Kind::HasOne | Kind::HasMany | Kind::MorphOne | Kind::MorphMany => {
                let local = local(&relation.attrs.local_key)?;
                let local_ident = local.ident;
                let local_column = local.column;
                let key_ty = key_type(local.ty).clone();
                let foreign_key = match &morph {
                    Some((_, id_column, _)) => id_column.clone(),
                    None => relation
                        .attrs
                        .foreign_key
                        .clone()
                        .unwrap_or_else(|| format!("{snake}_id")),
                };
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
            Kind::BelongsToMany | Kind::MorphToMany | Kind::MorphedByMany => {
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
                let mut parent_join = relation
                    .attrs
                    .foreign_join_key
                    .clone()
                    .unwrap_or_else(|| format!("{snake}_id"));
                let mut related_join = relation
                    .attrs
                    .related_join_key
                    .clone()
                    .unwrap_or_else(|| format!("{related_name}_id"));
                // The `MorphKey`'s key column holds the side the type column names.
                match (relation.kind, &morph) {
                    (Kind::MorphToMany, Some((_, id_column, _))) => parent_join = id_column.clone(),
                    (Kind::MorphedByMany, Some((_, id_column, _))) => related_join = id_column.clone(),
                    _ => {}
                }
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
            Kind::HasOneThrough | Kind::HasManyThrough | Kind::MorphTo => {
                unreachable!("through and `MorphTo` relations return above")
            }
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
                #morph_check_call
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
                    meta: #private::Meta {
                        name: #full_name,
                        kind: #private::Kind::#kind,
                        parent_column: #parent_column,
                        related_column: #related_column,
                        pivot: #pivot,
                        filter: #filter,
                        of_many: #of_many,
                        morph: #morph_condition,
                        with_trashed: #with_trashed,
                        slot,
                        slot_ref,
                    },
                    parent_key,
                    related_key,
                    assign: #assign,
                    draft: #draft,
                };
                static RELATION: &'static dyn #private::AnyRelation<#name, #related> = &DEFINITION;
                &RELATION
            }
        });

        // How a through relation goes through this one.
        let eligible = if matches!(
            relation.kind,
            Kind::HasOne | Kind::HasMany | Kind::MorphOne | Kind::MorphMany
        ) && relation.attrs.of_many.is_none()
        {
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
            Kind::BelongsTo | Kind::HasOne | Kind::HasMany | Kind::MorphOne | Kind::MorphMany => {
                format!("The query of this model's `{}`.", relation.field_name())
            }
            Kind::BelongsToMany | Kind::MorphToMany | Kind::MorphedByMany => format!(
                "This model's `{}`: their query, and writes to the join table.",
                relation.field_name()
            ),
            Kind::HasOneThrough | Kind::HasManyThrough | Kind::MorphTo => {
                unreachable!("through and `MorphTo` relations return above")
            }
        };
        let query = match relation.kind {
            Kind::BelongsToMany | Kind::MorphToMany | Kind::MorphedByMany => {
                let join = relation.join.clone().unwrap_or_else(|| syn::parse_quote!(()));
                quote!(#krate::model::ManyToMany<#name, #related, #join>)
            }
            _ => quote!(#krate::db::Builder<#related, #related_db>),
        };
        methods.extend(match relation.kind {
            Kind::BelongsToMany | Kind::MorphToMany | Kind::MorphedByMany => quote! {
                #[doc = #doc]
                #vis fn #ident(&self) -> #query {
                    #krate::model::ManyToMany::__new(*Self::#static_fn(), self)
                }
            },
            _ => quote! {
                #[doc = #doc]
                #vis fn #ident(&self) -> #query {
                    #private::AnyRelation::scoped(*Self::#static_fn(), self)
                }
            },
        });

        // The field as `create!` sets it: a parent, or children to create with the model.
        if relation.kind == Kind::BelongsTo {
            column_fields.push(quote!(pub #ident: #private::Parent<#name, #related>));
            column_values.push(quote!(#ident: #private::Parent::new(|| *#name::#static_fn())));
            parents.extend(quote!(#private::set_parent(*Self::#static_fn(), self, link, parent);));
        } else {
            column_fields.push(quote!(pub #ident: #private::Children<#name, #query>));
            column_values.push(quote!(#ident: #private::Children::new(#name::#ident, || *#name::#static_fn())));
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
        parents,
    })
}
