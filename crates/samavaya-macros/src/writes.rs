//! `create!`, `update!` and `#[derive(Fill)]`.

use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};
use quote::quote;
use syn::parse::{Parse, ParseStream, Parser};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Expr, ExprStruct, Fields, Ident, Member, Path, Token, braced, parse_quote};

use crate::table::field_id;

/// One entry between the braces.
enum Entry {
    /// `field: value`, or `field` for `field: field`.
    Set(Ident, Expr),
    /// `field += amount`.
    Add(Ident, Expr),
    /// `field -= amount`.
    Sub(Ident, Expr),
    /// `..input`: a fill struct.
    Fill(Expr),
    /// `..` alone: check required fields at run time.
    Rest,
}

fn parse_entries(input: ParseStream<'_>, updates: bool) -> syn::Result<Vec<Entry>> {
    let content;
    braced!(content in input);
    let mut entries = Vec::new();
    while !content.is_empty() {
        if content.peek(Token![..]) {
            content.parse::<Token![..]>()?;
            if content.is_empty() {
                entries.push(Entry::Rest);
            } else {
                entries.push(Entry::Fill(content.parse()?));
            }
            if !content.is_empty() {
                return Err(content.error("`..` comes last"));
            }
            break;
        }

        let field: Ident = content.call(Ident::parse_any_ident)?;
        if content.peek(Token![:]) {
            content.parse::<Token![:]>()?;
            entries.push(Entry::Set(field, content.parse()?));
        } else if updates && content.peek(Token![+=]) {
            content.parse::<Token![+=]>()?;
            entries.push(Entry::Add(field, content.parse()?));
        } else if updates && content.peek(Token![-=]) {
            content.parse::<Token![-=]>()?;
            entries.push(Entry::Sub(field, content.parse()?));
        } else {
            entries.push(Entry::Set(field.clone(), parse_quote!(#field)));
        }

        if !content.is_empty() {
            content.parse::<Token![,]>()?;
        }
    }
    if !input.is_empty() {
        return Err(input.error("unexpected tokens after the braces"));
    }
    Ok(entries)
}

/// Parses an identifier, including keywords used as raw identifiers.
trait ParseAnyIdent {
    fn parse_any_ident(input: ParseStream<'_>) -> syn::Result<Ident>;
}

impl ParseAnyIdent for Ident {
    fn parse_any_ident(input: ParseStream<'_>) -> syn::Result<Ident> {
        use syn::ext::IdentExt;
        Ident::parse_any(input)
    }
}

/// What `create!` creates: a model, or a model through a relation query (`post.comments()`).
enum Target {
    Model(Path),
    Relation(Expr),
}

/// `create!(Model { field: value, field, ..input })`, or `create!(post.comments() { .. })`.
pub(crate) struct Create {
    target: Target,
    entries: Vec<Entry>,
}

impl Parse for Create {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        // The target is everything before the braces.
        let mut trees: Vec<TokenTree> = input.parse::<TokenStream>()?.into_iter().collect();
        let braces = match trees.pop() {
            Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Brace => group,
            _ => {
                return Err(syn::Error::new(
                    Span::call_site(),
                    "expected `create!(Model { .. })` or `create!(model.relation() { .. })`",
                ));
            }
        };
        let target: TokenStream = trees.into_iter().collect();
        let target = match syn::parse2::<Path>(target.clone()) {
            Ok(path) => Target::Model(path),
            Err(_) => Target::Relation(syn::parse2(target)?),
        };
        let entries = Parser::parse2(
            |input: ParseStream<'_>| parse_entries(input, false),
            TokenStream::from(TokenTree::Group(braces)),
        )?;
        Ok(Self { target, entries })
    }
}

/// `create!(..)`: one create, or `[..]`, a list of them that runs in one transaction.
pub(crate) enum Creates {
    One(Create),
    Many(Vec<Create>),
}

impl Parse for Creates {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        if !input.peek(syn::token::Bracket) {
            return input.parse().map(Self::One);
        }
        let content;
        let brackets = syn::bracketed!(content in input);
        if !input.is_empty() {
            return Err(input.error("unexpected tokens after the list"));
        }
        // Each item runs to the next comma outside its own groups.
        let mut items = Vec::new();
        let mut item = TokenStream::new();
        while !content.is_empty() {
            if content.peek(Token![,]) {
                content.parse::<Token![,]>()?;
                items.push(syn::parse2(std::mem::take(&mut item))?);
            } else {
                item.extend([content.parse::<TokenTree>()?]);
            }
        }
        if !item.is_empty() {
            items.push(syn::parse2(item)?);
        }
        if items.is_empty() {
            return Err(syn::Error::new(
                brackets.span.join(),
                "`create!([..])` needs at least one create, such as `create!([Post { title }])`",
            ));
        }
        Ok(Self::Many(items))
    }
}

pub(crate) fn creates(input: Creates, krate: &TokenStream) -> TokenStream {
    match input {
        Creates::One(create) => self::create(create, krate),
        Creates::Many(creates) => {
            let creates = creates.into_iter().map(|create| self::create(create, krate));
            quote!(#krate::model::CreateMany::new([#(#creates),*]))
        }
    }
}

pub(crate) fn create(input: Create, krate: &TokenStream) -> TokenStream {
    expand_create(&input.target, &input.entries, krate, false)
}

/// The creates of a value in a relation field: a struct literal, `User { .. }`, creates one
/// related model, and an array of them several. Any other value, creates made elsewhere among
/// them, is written as it is.
fn nested(value: &Expr, krate: &TokenStream) -> Option<TokenStream> {
    match value {
        Expr::Struct(literal) => Some(nested_create(literal, krate)),
        Expr::Array(array) if !array.elems.is_empty() && array.elems.iter().all(|e| matches!(e, Expr::Struct(_))) => {
            let creates = array.elems.iter().map(|element| match element {
                Expr::Struct(literal) => nested_create(literal, krate),
                _ => unreachable!("checked above"),
            });
            Some(quote!([#(#creates),*]))
        }
        _ => None,
    }
}

fn nested_create(literal: &ExprStruct, krate: &TokenStream) -> TokenStream {
    if literal.qself.is_some() {
        return syn::Error::new(literal.span(), "expected a model's name, such as `User { .. }`").to_compile_error();
    }
    let mut entries = Vec::new();
    for field in &literal.fields {
        match &field.member {
            Member::Named(ident) => entries.push(Entry::Set(ident.clone(), field.expr.clone())),
            Member::Unnamed(_) => {
                return syn::Error::new(field.span(), "a model's fields have names").to_compile_error();
            }
        }
    }
    if let Some(rest) = &literal.rest {
        entries.push(Entry::Fill((**rest).clone()));
    }
    expand_create(&Target::Model(literal.path.clone()), &entries, krate, true)
}

/// One call of a write's builder chain: its argument, and the call given the argument's tokens.
struct Step<'a> {
    value: TokenStream,
    call: Box<dyn Fn(TokenStream) -> TokenStream + 'a>,
    fill: bool,
}

impl<'a> Step<'a> {
    fn new(value: TokenStream, call: impl Fn(TokenStream) -> TokenStream + 'a) -> Self {
        Self {
            value,
            call: Box::new(call),
            fill: false,
        }
    }

    /// `..input`.
    fn fill(input: &Expr) -> Self {
        Self {
            fill: true,
            ..Self::new(quote!(#input), |input| quote!(.fill(#input)))
        }
    }
}

/// `start` with each step called on it. A fill is called first, so the fields named beside it win,
/// but its input is still evaluated last, as in a struct literal: `slug: slug(&input), ..input`
/// reads the input before the fill moves it. A `match` keeps the values' temporaries alive.
fn chain(start: &TokenStream, steps: Vec<Step<'_>>) -> TokenStream {
    if !steps.iter().any(|step| step.fill) {
        let calls = steps.into_iter().map(|step| (step.call)(step.value));
        return quote!(#start #(#calls)*);
    }
    let write = Ident::new("__samavaya_write", Span::mixed_site());
    let names: Vec<Ident> = (0..steps.len())
        .map(|i| Ident::new(&format!("__samavaya_value_{i}"), Span::mixed_site()))
        .collect();
    let values = steps.iter().map(|step| &step.value);
    let call = |fill: bool| {
        let named = steps.iter().zip(&names).filter(move |(step, _)| step.fill == fill);
        named.map(|(step, name)| (step.call)(quote!(#name)))
    };
    let (fills, sets) = (call(true), call(false));
    quote! {
        match (#start, #(#values,)*) {
            (#write, #(#names,)*) => #write #(#fills)* #(#sets)*,
        }
    }
}

/// A create's expansion. A nested one (`nested`) is checked at run time, since the relation
/// sets its foreign key.
fn expand_create(target: &Target, entries: &[Entry], krate: &TokenStream, nested_create: bool) -> TokenStream {
    let columns = Ident::new("__samavaya_columns", Span::mixed_site());
    let columns = &columns;
    let steps = entries.iter().filter_map(|entry| match entry {
        Entry::Set(field, value) => Some(match nested(value, krate) {
            Some(creates) => Step::new(
                creates,
                move |value| quote!(.__nest(|#columns| #columns.#field, #value)),
            ),
            None => Step::new(
                quote!(#value),
                move |value| quote!(.__set(|#columns| #columns.#field, #value)),
            ),
        }),
        Entry::Fill(input) => Some(Step::fill(input)),
        Entry::Rest => None,
        Entry::Add(..) | Entry::Sub(..) => unreachable!("only updates parse `+=` and `-=`"),
    });
    let steps: Vec<Step<'_>> = steps.collect();
    let model = match target {
        Target::Model(model) => model,
        Target::Relation(target) => {
            // Through a relation the model's type isn't known here: fields resolve through its
            // columns struct, and required fields are checked at run time.
            let start = quote!(#krate::model::__private::IntoCreate::into_create(#target));
            return chain(&start, steps);
        }
    };
    let given = entries.iter().filter_map(|entry| match entry {
        Entry::Set(field, _) => Some(field.to_string().trim_start_matches("r#").to_owned()),
        _ => None,
    });
    let checked = !nested_create && !entries.iter().any(|e| matches!(e, Entry::Fill(_) | Entry::Rest));

    // A missing required field fails to compile; with `..` the insert checks at run time.
    let check = checked.then(|| quote!(const _: () = #model::__samavaya_require(&[#(#given),*]);));
    let start = if nested_create {
        quote!(#krate::model::__private::nested::<#model>())
    } else {
        quote!(#model::create())
    };
    let create = chain(&start, steps);
    quote! {{
        #check
        #create
    }}
}

/// `update!(target { field: value, field += n, ..input })`.
pub(crate) struct Update {
    target: Expr,
    entries: Vec<Entry>,
}

impl Parse for Update {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let target = Expr::parse_without_eager_brace(input)?;
        let entries = parse_entries(input, true)?;
        Ok(Self { target, entries })
    }
}

pub(crate) fn update(input: Update, krate: &TokenStream) -> syn::Result<TokenStream> {
    let target = &input.target;
    let columns = Ident::new("__samavaya_columns", Span::mixed_site());
    let mut steps = Vec::new();
    for entry in &input.entries {
        let columns = &columns;
        steps.push(match entry {
            Entry::Set(field, value) => Step::new(
                quote!(#value),
                move |value| quote!(.__set(|#columns| #columns.#field, #value)),
            ),
            Entry::Add(field, value) => Step::new(
                quote!(#value),
                move |value| quote!(.__increment(|#columns| #columns.#field, #value)),
            ),
            Entry::Sub(field, value) => Step::new(
                quote!(#value),
                move |value| quote!(.__decrement(|#columns| #columns.#field, #value)),
            ),
            Entry::Fill(input) => Step::fill(input),
            Entry::Rest => return Err(syn::Error::new(target.span(), "`update!` takes no bare `..`")),
        });
    }
    let start = quote!(#krate::model::__private::Updatable::updater(&mut (#target)));
    Ok(chain(&start, steps))
}

/// `#[derive(Fill)]` with `#[samavaya(fills = Model)]`, or `#[samavaya(joins = JoinRow)]`.
pub(crate) fn fill(input: &DeriveInput) -> syn::Result<TokenStream> {
    let mut model: Option<Path> = None;
    let mut join: Option<Path> = None;
    let mut krate: Option<Path> = None;
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("samavaya")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("fills") {
                model = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("joins") {
                join = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("crate") {
                krate = Some(meta.value()?.parse::<syn::LitStr>()?.parse()?);
            } else {
                return Err(meta.error("expected `fills = Model`, `joins = JoinRow` or `crate = \"..\"`"));
            }
            Ok(())
        })?;
    }
    let (target_row, joins) = match (model, join) {
        (Some(model), None) => (model, false),
        (None, Some(join)) => (join, true),
        (Some(_), Some(join)) => {
            return Err(syn::Error::new(
                join.span(),
                "a struct fills a model (`fills = ..`) or a join row (`joins = ..`), not both",
            ));
        }
        (None, None) => {
            return Err(syn::Error::new(
                input.ident.span(),
                "`Fill` needs what it fills: a model, `#[samavaya(fills = Post)]`, or a join row, \
                 `#[samavaya(joins = Membership)]`",
            ));
        }
    };
    let krate = krate.unwrap_or_else(|| parse_quote!(::samavaya));
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new(input.span(), "`Fill` can be derived for structs only"));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new(input.span(), "`Fill` needs named fields"));
    };

    let mut owned = Vec::new();
    let mut borrowed = Vec::new();
    // The fields a join row's columns must have, to name their types.
    let mut columns = Vec::new();
    for field in &fields.named {
        let ident = field.ident.clone().expect("named fields have names");
        let mut target = ident.clone();
        let mut skip = false;
        let mut sometimes = false;
        for attr in field.attrs.iter().filter(|a| a.path().is_ident("samavaya")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("skip") {
                    skip = true;
                } else if meta.path.is_ident("sometimes") {
                    sometimes = true;
                } else if meta.path.is_ident("rename") {
                    let name: syn::LitStr = meta.value()?.parse()?;
                    target = Ident::new(&name.value(), name.span());
                } else {
                    return Err(meta.error("expected `skip`, `sometimes` or `rename = \"model_field\"`"));
                }
                Ok(())
            })?;
        }
        if skip {
            continue;
        }
        let set = |value: TokenStream| {
            let setter = Ident::new(if joins { "values" } else { "setter" }, Span::call_site());
            let set = |value: TokenStream| {
                if joins {
                    quote!(values.set(#target_row::#target, #value))
                } else {
                    quote!(#krate::model::Setter::set(setter, #target_row::#target, #value))
                }
            };
            let result = if sometimes {
                let set = set(quote!(value));
                quote! {
                    match #krate::model::OptionalValue::into_optional(#value) {
                        ::core::option::Option::Some(value) => #set,
                        ::core::option::Option::None => #setter,
                    }
                }
            } else {
                set(value)
            };
            quote!(let #setter = #result;)
        };
        owned.push(set(quote!(self.#ident)));
        borrowed.push(set(quote!(&self.#ident)));
        columns.push(field_id(&target));
    }

    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    if joins {
        return Ok(fill_join(input, &target_row, &krate, &columns, &owned, &borrowed));
    }
    Ok(quote! {
        #[automatically_derived]
        impl #impl_generics #krate::model::Fill<#target_row> for #name #ty_generics #where_clause {
            fn fill<S: #krate::model::Setter<#target_row>>(self, setter: S) -> S {
                #(#owned)*
                setter
            }
        }

        #[automatically_derived]
        impl #impl_generics #krate::model::Fill<#target_row> for &#name #ty_generics #where_clause {
            fn fill<S: #krate::model::Setter<#target_row>>(self, setter: S) -> S {
                #(#borrowed)*
                setter
            }
        }
    })
}

/// The `JoinFill` impls of a struct that fills the join row `join`, for every backend its columns'
/// types encode for: a join row, unlike a model, has no backend of its own.
fn fill_join(
    input: &DeriveInput,
    join: &Path,
    krate: &Path,
    columns: &[u64],
    owned: &[TokenStream],
    borrowed: &[TokenStream],
) -> TokenStream {
    let name = &input.ident;
    let (_, ty_generics, _) = input.generics.split_for_impl();
    let mut generics = input.generics.clone();
    generics.params.push(parse_quote!(__DB: #krate::Backend));
    let clause = generics.make_where_clause();
    for column in columns {
        clause.predicates.push(parse_quote! {
            <#join as #krate::db::__private::TypedField<#column>>::Value:
                #krate::db::IntoExpr<__DB> + ::core::clone::Clone + 'static
        });
    }
    let (impl_generics, _, where_clause) = generics.split_for_impl();
    quote! {
        #[automatically_derived]
        impl #impl_generics #krate::model::JoinFill<#join, __DB> for #name #ty_generics #where_clause {
            fn fill_join(
                self,
                values: #krate::model::JoinValues<#join, __DB>,
            ) -> #krate::model::JoinValues<#join, __DB> {
                #(#owned)*
                values
            }
        }

        #[automatically_derived]
        impl #impl_generics #krate::model::JoinFill<#join, __DB> for &#name #ty_generics #where_clause {
            fn fill_join(
                self,
                values: #krate::model::JoinValues<#join, __DB>,
            ) -> #krate::model::JoinValues<#join, __DB> {
                #(#borrowed)*
                values
            }
        }
    }
}
