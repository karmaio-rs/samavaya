//! `create!`, `update!` and `#[derive(Fill)]` (decision 0011).

use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};
use quote::quote;
use syn::parse::{Parse, ParseStream, Parser};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Expr, Fields, Ident, Path, Token, braced, parse_quote};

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
    let model = match &input.target {
        Target::Model(model) => model,
        Target::Relation(target) => {
            // Through a relation the model's type isn't known here: fields resolve through its
            // columns struct, and required fields are checked at run time.
            let columns = Ident::new("__samavaya_columns", Span::mixed_site());
            let steps = input.entries.iter().map(|entry| match entry {
                Entry::Set(field, value) => quote!(.__set(|#columns| #columns.#field, #value)),
                Entry::Fill(input) => quote!(.fill(#input)),
                Entry::Rest => quote!(),
                Entry::Add(..) | Entry::Sub(..) => unreachable!("only updates parse `+=` and `-=`"),
            });
            return quote! {
                #krate::model::__private::IntoCreate::into_create(#target) #(#steps)*
            };
        }
    };
    let mut given = Vec::new();
    let mut checked = true;
    let steps: Vec<TokenStream> = input
        .entries
        .iter()
        .map(|entry| match entry {
            Entry::Set(field, value) => {
                given.push(field.to_string().trim_start_matches("r#").to_owned());
                quote!(.set(#model::#field, #value))
            }
            Entry::Fill(input) => {
                checked = false;
                quote!(.fill(#input))
            }
            Entry::Rest => {
                checked = false;
                quote!()
            }
            Entry::Add(..) | Entry::Sub(..) => unreachable!("only updates parse `+=` and `-=`"),
        })
        .collect();

    // A missing required field fails to compile; with `..` the insert checks at run time.
    let check = checked.then(|| quote!(const _: () = #model::__samavaya_require(&[#(#given),*]);));
    quote! {{
        #check
        #model::create() #(#steps)*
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
        steps.push(match entry {
            Entry::Set(field, value) => quote!(.__set(|#columns| #columns.#field, #value)),
            Entry::Add(field, value) => quote!(.__increment(|#columns| #columns.#field, #value)),
            Entry::Sub(field, value) => quote!(.__decrement(|#columns| #columns.#field, #value)),
            Entry::Fill(input) => quote!(.fill(#input)),
            Entry::Rest => return Err(syn::Error::new(target.span(), "`update!` takes no bare `..`")),
        });
    }
    Ok(quote! {
        #krate::model::__private::Updatable::updater(&mut (#target)) #(#steps)*
    })
}

/// `#[derive(Fill)]` with `#[samavaya(fills = Model)]`.
pub(crate) fn fill(input: &DeriveInput) -> syn::Result<TokenStream> {
    let mut model: Option<Path> = None;
    let mut krate: Option<Path> = None;
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("samavaya")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("fills") {
                model = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("crate") {
                krate = Some(meta.value()?.parse::<syn::LitStr>()?.parse()?);
            } else {
                return Err(meta.error("expected `fills = Model` or `crate = \"..\"`"));
            }
            Ok(())
        })?;
    }
    let Some(model) = model else {
        return Err(syn::Error::new(
            input.ident.span(),
            "`Fill` needs the model it fills: `#[samavaya(fills = Post)]`",
        ));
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
    for field in &fields.named {
        let ident = field.ident.clone().expect("named fields have names");
        let mut target = ident.clone();
        let mut skip = false;
        for attr in field.attrs.iter().filter(|a| a.path().is_ident("samavaya")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("skip") {
                    skip = true;
                } else if meta.path.is_ident("rename") {
                    let name: syn::LitStr = meta.value()?.parse()?;
                    target = Ident::new(&name.value(), name.span());
                } else {
                    return Err(meta.error("expected `skip` or `rename = \"model_field\"`"));
                }
                Ok(())
            })?;
        }
        if skip {
            continue;
        }
        owned.push(quote!(let setter = #krate::model::Setter::set(setter, #model::#target, self.#ident);));
        borrowed.push(quote!(let setter = #krate::model::Setter::set(setter, #model::#target, &self.#ident);));
    }

    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        #[automatically_derived]
        impl #impl_generics #krate::model::Fill<#model> for #name #ty_generics #where_clause {
            fn fill<S: #krate::model::Setter<#model>>(self, setter: S) -> S {
                #(#owned)*
                setter
            }
        }

        #[automatically_derived]
        impl #impl_generics #krate::model::Fill<#model> for &#name #ty_generics #where_clause {
            fn fill<S: #krate::model::Setter<#model>>(self, setter: S) -> S {
                #(#borrowed)*
                setter
            }
        }
    })
}
