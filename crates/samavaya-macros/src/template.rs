//! SQL templates with captured values: `"SELECT * FROM users WHERE id = {id} AND role IN ({...roles})"`.
//!
//! Shared by `query!` and `raw!`. Captures are recognized only in plain SQL: quoted strings,
//! quoted identifiers, dollar-quoted strings and comments are copied as written.

use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{Expr, LitStr, Token};

/// One piece of a template.
pub(crate) enum Part {
    Sql(String),
    /// `{name}` or `{name.field}`.
    Value(Expr),
    /// `{...items}`: each item, separated by commas.
    List(Expr),
    /// `{...items(a, b)}`: a parenthesized row per item, of its fields.
    Rows(Expr, Vec<Expr>),
}

/// The macro's input: an optional target expression, then the template.
pub(crate) struct Input {
    pub(crate) target: Option<Expr>,
    pub(crate) sql: LitStr,
}

impl Parse for Input {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let target = if input.peek(LitStr) {
            None
        } else {
            let target = input.parse()?;
            input.parse::<Token![,]>()?;
            Some(target)
        };
        let sql = input.parse()?;
        if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
        }
        if !input.is_empty() {
            return Err(input.error("expected a SQL string literal, optionally after a connection or transaction"));
        }
        Ok(Self { target, sql })
    }
}

enum State {
    Sql,
    /// Inside a quoted string or identifier, ended by this character.
    Quote(char),
    LineComment,
    /// Inside a block comment, at this nesting depth.
    BlockComment(usize),
    /// Inside a dollar-quoted string, ended by this tag (`$tag$`).
    DollarQuote(String),
}

/// Splits `sql` into text and captures.
pub(crate) fn parse(literal: &LitStr) -> syn::Result<Vec<Part>> {
    let source = literal.value();
    let error = |message: &str| syn::Error::new(literal.span(), message);

    let mut parts = Vec::new();
    let mut text = String::new();
    let mut state = State::Sql;
    let chars: Vec<char> = source.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();

        match &mut state {
            State::Sql => match c {
                '{' if next == Some('{') => {
                    text.push('{');
                    i += 2;
                    continue;
                }
                '}' if next == Some('}') => {
                    text.push('}');
                    i += 2;
                    continue;
                }
                '{' => {
                    let end = chars[i + 1..]
                        .iter()
                        .position(|&c| c == '}')
                        .ok_or_else(|| error("unclosed `{` in the SQL: write a literal brace as `{{`"))?;
                    let capture: String = chars[i + 1..i + 1 + end].iter().collect();
                    if !text.is_empty() {
                        parts.push(Part::Sql(std::mem::take(&mut text)));
                    }
                    parts.push(capture_part(&capture, literal)?);
                    i += end + 2;
                    continue;
                }
                '}' => return Err(error("unmatched `}` in the SQL: write a literal brace as `}}`")),
                '\'' | '"' | '`' => state = State::Quote(c),
                '-' if next == Some('-') => state = State::LineComment,
                '/' if next == Some('*') => {
                    text.push_str("/*");
                    state = State::BlockComment(1);
                    i += 2;
                    continue;
                }
                '$' => {
                    // `$tag$` or `$$` starts a dollar-quoted string; `$1` is a placeholder.
                    let rest = &chars[i + 1..];
                    let tag_len = rest.iter().take_while(|c| c.is_alphanumeric() || **c == '_').count();
                    let starts_with_digit = rest.first().is_some_and(char::is_ascii_digit);
                    if !starts_with_digit && rest.get(tag_len) == Some(&'$') {
                        let tag: String = chars[i..i + tag_len + 2].iter().collect();
                        text.push_str(&tag);
                        i += tag.chars().count();
                        state = State::DollarQuote(tag);
                        continue;
                    }
                }
                _ => {}
            },
            State::Quote(quote) => {
                if c == *quote {
                    // A doubled quote is an escaped one and stays inside.
                    if next == Some(*quote) {
                        text.push(c);
                        text.push(c);
                        i += 2;
                        continue;
                    }
                    state = State::Sql;
                }
            }
            State::LineComment => {
                if c == '\n' {
                    state = State::Sql;
                }
            }
            State::BlockComment(depth) => {
                if c == '*' && next == Some('/') {
                    text.push_str("*/");
                    *depth -= 1;
                    if *depth == 0 {
                        state = State::Sql;
                    }
                    i += 2;
                    continue;
                }
                if c == '/' && next == Some('*') {
                    text.push_str("/*");
                    *depth += 1;
                    i += 2;
                    continue;
                }
            }
            State::DollarQuote(tag) => {
                let tag_chars: Vec<char> = tag.chars().collect();
                if chars[i..].starts_with(&tag_chars) {
                    text.push_str(tag);
                    i += tag_chars.len();
                    state = State::Sql;
                    continue;
                }
            }
        }

        text.push(c);
        i += 1;
    }

    match state {
        State::Sql | State::LineComment => {}
        State::Quote(quote) => return Err(error(&format!("unclosed `{quote}` in the SQL"))),
        State::BlockComment(_) => return Err(error("unclosed `/*` comment in the SQL")),
        State::DollarQuote(tag) => return Err(error(&format!("unclosed `{tag}` string in the SQL"))),
    }

    if !text.is_empty() {
        parts.push(Part::Sql(text));
    }
    Ok(parts)
}

/// Parses a capture: `name`, `name.field`, `...items` or `...items(a, b)`.
fn capture_part(capture: &str, literal: &LitStr) -> syn::Result<Part> {
    let capture = capture.trim();
    let error = |message: String| syn::Error::new(literal.span(), message);

    let (spread, capture) = match capture.strip_prefix("...") {
        Some(rest) => (true, rest.trim()),
        None => (false, capture),
    };

    let (path, fields) = match capture.find('(') {
        Some(open) if spread && capture.ends_with(')') => {
            let fields: Vec<&str> = capture[open + 1..capture.len() - 1]
                .split(',')
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .collect();
            if fields.is_empty() {
                return Err(error(format!("`{{...{capture}}}` names no fields")));
            }
            (capture[..open].trim(), Some(fields))
        }
        _ => (capture, None),
    };

    let place = |text: &str| -> syn::Result<Expr> {
        let valid = !text.is_empty()
            && text.split('.').all(|segment| {
                let segment = segment.trim();
                !segment.is_empty()
                    && (segment.chars().all(|c| c.is_ascii_digit())
                        || (segment.starts_with(|c: char| c.is_alphabetic() || c == '_')
                            && segment.chars().all(|c| c.is_alphanumeric() || c == '_')))
            });
        if !valid {
            return Err(error(format!(
                "`{{{text}}}` is not a variable or field: captures are names such as `{{id}}` or `{{user.id}}`; \
                 compute other values into a variable first, or write a literal brace as `{{{{`"
            )));
        }
        let mut expr: Expr = syn::parse_str(text)?;
        // A capture names a variable where the macro is called, so it resolves at the literal,
        // which comes from the caller even through samavaya's `macro_rules!` wrapper.
        set_span(&mut expr, literal.span(), literal.span());
        Ok(expr)
    };

    let path = place(path)?;
    Ok(match (spread, fields) {
        (false, _) => Part::Value(path),
        (true, None) => Part::List(path),
        (true, Some(fields)) => Part::Rows(
            path,
            fields
                .iter()
                .map(|f| {
                    let mut field: Expr = syn::parse_str(&format!("__item.{f}"))?;
                    // `__item` is the macro's own binding, in `steps`.
                    set_span(&mut field, Span::mixed_site(), literal.span());
                    Ok(field)
                })
                .collect::<syn::Result<_>>()?,
        ),
    })
}

/// Resolves a parsed capture's names at `resolve` and points it at the literal (`locate`), so
/// errors about it land on the macro's SQL.
fn set_span(expr: &mut Expr, resolve: Span, locate: Span) {
    let tokens: TokenStream = quote!(#expr)
        .into_iter()
        .map(|mut token| {
            token.set_span(token.span().resolved_at(resolve).located_at(locate));
            token
        })
        .collect();
    if let Ok(parsed) = syn::parse2(tokens) {
        *expr = parsed;
    }
}

/// Statements that add the parts to the builder `raw`.
pub(crate) fn steps(parts: &[Part], raw: &syn::Ident) -> TokenStream {
    let item = syn::Ident::new("__item", Span::mixed_site());
    let count = syn::Ident::new("__samavaya_count", Span::mixed_site());

    let steps = parts.iter().map(|part| match part {
        Part::Sql(text) => quote! { #raw.sql(#text); },
        Part::Value(expr) => quote! { #raw.value(&#expr); },
        Part::List(expr) => quote! { #raw.list((#expr).iter()); },
        Part::Rows(expr, fields) => {
            let fields = fields.iter().enumerate().map(|(i, field)| {
                let comma = (i > 0).then(|| quote! { #raw.sql(", "); });
                quote! { #comma #raw.value(&#field); }
            });
            quote! {
                let mut #count = 0_usize;
                for #item in (#expr).iter() {
                    if #count > 0 {
                        #raw.sql(", ");
                    }
                    #raw.sql("(");
                    #(#fields)*
                    #raw.sql(")");
                    #count += 1;
                }
                if #count == 0 {
                    #raw.empty_list();
                }
            }
        }
    });

    quote! { #(#steps)* }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parts of `sql`, as text: SQL as is, captures in brackets.
    fn parts(sql: &str) -> Vec<String> {
        let literal = LitStr::new(sql, Span::call_site());
        parse(&literal)
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
            .into_iter()
            .map(|part| match part {
                Part::Sql(text) => text,
                Part::Value(expr) => format!("[{}]", quote!(#expr)),
                Part::List(expr) => format!("[...{}]", quote!(#expr)),
                Part::Rows(expr, fields) => {
                    let fields: Vec<String> = fields.iter().map(|f| quote!(#f).to_string()).collect();
                    format!("[...{}({})]", quote!(#expr), fields.join(", "))
                }
            })
            .collect()
    }

    fn error(sql: &str) -> String {
        match parse(&LitStr::new(sql, Span::call_site())) {
            Ok(_) => panic!("{sql}: expected an error"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn captures_values_fields_lists_and_rows() {
        assert_eq!(
            parts("SELECT * FROM t WHERE id = {id} AND a = { user.id } AND b IN ({...roles})"),
            [
                "SELECT * FROM t WHERE id = ",
                "[id]",
                " AND a = ",
                "[user . id]",
                " AND b IN (",
                "[...roles]",
                ")"
            ]
        );
        assert_eq!(
            parts("INSERT INTO t (a, b) VALUES {...rows(name, pair.0)}"),
            [
                "INSERT INTO t (a, b) VALUES ",
                "[...rows(__item . name, __item . pair . 0)]"
            ]
        );
    }

    #[test]
    fn doubled_braces_are_literal_outside_quotes() {
        assert_eq!(parts("SELECT {{y}}, '{{x}}'"), ["SELECT {y}, '{{x}}'"]);
    }

    #[test]
    fn quotes_comments_and_dollar_strings_are_copied() {
        let copied = r#"SELECT '{"a": 1}', "{col}", `{c}`, 'it''s {x}' -- {comment}"#;
        assert_eq!(parts(copied), [copied]);
        assert_eq!(parts("/* {a} /* {b} */ */ {c}"), ["/* {a} /* {b} */ */ ", "[c]"]);
        assert_eq!(
            parts("SELECT $tag${x}$tag$, $1, {y}"),
            ["SELECT $tag${x}$tag$, $1, ", "[y]"]
        );
        assert_eq!(parts("SELECT $${x}$$"), ["SELECT $${x}$$"]);
    }

    #[test]
    fn rejects_expressions_and_unbalanced_braces() {
        assert!(error("SELECT {name.len()}").contains("not a variable or field"));
        assert!(error("SELECT {a + 1}").contains("not a variable or field"));
        assert!(error("SELECT {}").contains("not a variable or field"));
        assert!(error("SELECT {...rows()}").contains("names no fields"));
        assert!(error("SELECT {id").contains("unclosed `{`"));
        assert!(error("SELECT id}").contains("unmatched `}`"));
        assert!(error("SELECT 'open").contains("unclosed `'`"));
        assert!(error("SELECT /* open").contains("unclosed `/*`"));
    }
}
