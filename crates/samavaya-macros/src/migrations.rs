//! `migrations!("dir")`: embeds the migration files in a directory as a `Migrator`.

use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};
use quote::{format_ident, quote};
use syn::{FnArg, Item, LitStr, Type};

/// How a migration function runs: in a transaction, or on the connection.
enum Mode {
    Transaction,
    Connection,
}

pub(crate) fn expand(krate: &TokenStream, dir: LitStr) -> syn::Result<TokenStream> {
    let root = std::env::var("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .map_err(|_| syn::Error::new(dir.span(), "`migrations!` needs CARGO_MANIFEST_DIR, which cargo sets"))?;
    let path = root.join(dir.value());
    let entries = std::fs::read_dir(&path).map_err(|e| {
        syn::Error::new(
            dir.span(),
            format!("can't read the directory `{}`: {e}", path.display()),
        )
    })?;

    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "rs"))
        .collect();
    files.sort();

    let mut modules = Vec::new();
    let mut migrations = Vec::new();
    for (i, file) in files.iter().enumerate() {
        let name = file
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| syn::Error::new(dir.span(), format!("the file name `{}` isn't UTF-8", file.display())))?;
        let source = std::fs::read_to_string(file)
            .map_err(|e| syn::Error::new(dir.span(), format!("can't read `{}`: {e}", file.display())))?;
        let tokens: TokenStream = source
            .parse()
            .map_err(|e| syn::Error::new(dir.span(), format!("can't read `{name}`: {e}")))?;
        let parsed: syn::File = syn::parse2(tokens.clone())
            .map_err(|e| syn::Error::new(dir.span(), format!("can't parse the migration `{name}`: {e}")))?;

        let up = mode(&parsed, "up", name, dir.span())?
            .ok_or_else(|| syn::Error::new(dir.span(), format!("the migration `{name}` has no `up` function")))?;
        let down = mode(&parsed, "down", name, dir.span())?;

        let module = format_ident!("__samavaya_migration_{i}");
        let file = absolute(file);
        modules.push(quote! {
            #[path = #file]
            mod #module;
        });

        let checksum = checksum(tokens);
        let up = match up {
            Mode::Transaction => quote!(.up(#module::up)),
            Mode::Connection => quote!(.up_without_transaction(#module::up)),
        };
        let down = match down {
            Some(Mode::Transaction) => quote!(.down(#module::down)),
            Some(Mode::Connection) => quote!(.down_without_transaction(#module::down)),
            None => quote!(),
        };
        migrations.push(quote! {
            .add(#krate::migrate::Migration::new(#name).checksum(#checksum) #up #down)
        });
    }

    Ok(quote! {{
        #(#modules)*
        #krate::migrate::Migrator::new() #(#migrations)*
    }})
}

fn absolute(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_owned())
        .to_string_lossy()
        .into_owned()
}

/// How the function `name` of the migration runs, if it has one: by the type of its parameter.
fn mode(file: &syn::File, name: &str, migration: &str, span: Span) -> syn::Result<Option<Mode>> {
    let Some(function) = file.items.iter().find_map(|item| match item {
        Item::Fn(f) if f.sig.ident == name => Some(f),
        _ => None,
    }) else {
        return Ok(None);
    };
    let wrong = || {
        syn::Error::new(
            span,
            format!(
                "`{name}` of the migration `{migration}` must be `pub async fn {name}(tx: &mut Transaction<'_>)` \
                 or `pub async fn {name}(conn: &Connection)`, returning `samavaya::Result<()>`"
            ),
        )
    };
    if function.sig.asyncness.is_none() || function.sig.inputs.len() != 1 {
        return Err(wrong());
    }
    let Some(FnArg::Typed(param)) = function.sig.inputs.first() else {
        return Err(wrong());
    };
    let Type::Reference(reference) = &*param.ty else {
        return Err(wrong());
    };
    let Type::Path(path) = &*reference.elem else {
        return Err(wrong());
    };
    let last = path.path.segments.last().map(|s| s.ident.to_string());
    match (last.as_deref(), reference.mutability.is_some()) {
        (Some("Transaction"), true) => Ok(Some(Mode::Transaction)),
        (Some("Connection"), false) => Ok(Some(Mode::Connection)),
        _ => Err(wrong()),
    }
}

/// A hash of the file's tokens, so formatting and comments don't change it: 64-bit FNV-1a over
/// each token's text, with groups' delimiters, as 16 hex digits. Trailing commas and top-level
/// `use` items are left out, since `rustfmt` adds the one and reorders the other.
fn checksum(tokens: TokenStream) -> String {
    fn walk(tokens: TokenStream, hash: &mut u64, top: bool) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let mut i = 0;
        while i < tokens.len() {
            match &tokens[i] {
                TokenTree::Ident(ident) if top && ident == "use" => {
                    while i < tokens.len() && !matches!(&tokens[i], TokenTree::Punct(p) if p.as_char() == ';') {
                        i += 1;
                    }
                }
                TokenTree::Group(group) => {
                    let (open, close) = match group.delimiter() {
                        Delimiter::Parenthesis => ("(", ")"),
                        Delimiter::Brace => ("{", "}"),
                        Delimiter::Bracket => ("[", "]"),
                        Delimiter::None => ("", ""),
                    };
                    feed(hash, open);
                    walk(group.stream(), hash, false);
                    feed(hash, close);
                }
                TokenTree::Ident(ident) => feed(hash, &ident.to_string()),
                TokenTree::Punct(punct) if punct.as_char() == ',' && i + 1 == tokens.len() => {}
                TokenTree::Punct(punct) => feed(hash, &punct.as_char().to_string()),
                TokenTree::Literal(literal) => feed(hash, &literal.to_string()),
            }
            i += 1;
        }
    }

    fn feed(hash: &mut u64, text: &str) {
        // A separator, so adjacent tokens can't run together.
        for byte in text.bytes().chain([0]) {
            *hash ^= u64::from(byte);
            *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    let mut hash = 0xcbf2_9ce4_8422_2325;
    walk(tokens, &mut hash, true);
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(source: &str) -> String {
        checksum(source.parse().unwrap())
    }

    #[test]
    fn checksums_ignore_formatting_comments_trailing_commas_and_imports() {
        let a = sum(
            "use a::B; use c::D;\npub async fn up(tx: &mut Transaction<'_>) -> Result<()> { create(\"posts\").await }",
        );
        let b = sum(
            "// Creates posts.\nuse c::D;\nuse a::B;\n\npub async fn up(\n    tx: &mut Transaction<'_>,\n) -> Result<()> {\n    \
             /* the table */ create(\"posts\").await\n}\n",
        );
        assert_eq!(a, b);
        assert_ne!(
            a,
            sum(
                "use a::B; use c::D;\npub async fn up(tx: &mut Transaction<'_>) -> Result<()> { create(\"post\").await }"
            )
        );
        assert_ne!(
            a,
            sum("pub async fn up(tx: &mut Transaction<'_>) -> Result<()> { create(\"posts\", 1).await }")
        );
        assert_eq!(a.len(), 16);
    }
}
