//! SQLite's schema changes that `ALTER TABLE` can't make: the table is recreated with the
//! change, following SQLite's own procedure (<https://sqlite.org/lang_altertable.html#otheralter>).
//!
//! The new table's SQL is the old table's, as SQLite stored it, with the change applied: columns
//! and constraints the change doesn't touch keep their exact definitions. The table's indexes
//! and triggers are recreated from their stored SQL, except indexes on dropped columns.

use samavaya_db::any::{Any, AnyConnection};

use super::inspect::{get_i64, optional_text, query, same_columns, text};
use crate::backend::Dialect;
use crate::backend::sealed::Sealed;
use crate::error::{Error, Result};
use crate::sql::ast::Table;
use crate::sql::ddl::{Rebuild, RebuildChange};
use crate::sql::push_ident;

// Tokens.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A keyword, bare name or number.
    Word,
    /// A quoted name.
    Quoted,
    /// A string literal.
    String,
    Punct(char),
}

#[derive(Debug, Clone, Copy)]
struct Token<'a> {
    kind: Kind,
    text: &'a str,
    /// Byte offsets in the SQL.
    start: usize,
    end: usize,
}

impl Token<'_> {
    fn is(&self, keyword: &str) -> bool {
        self.kind == Kind::Word && self.text.eq_ignore_ascii_case(keyword)
    }

    fn is_punct(&self, c: char) -> bool {
        self.kind == Kind::Punct(c)
    }

    /// The name the token spells, unquoted.
    fn name(&self) -> String {
        match self.kind {
            Kind::Quoted => {
                let quote = self.text.chars().next().unwrap_or('"');
                let inner = &self.text[1..self.text.len().saturating_sub(1)];
                match quote {
                    '[' => inner.to_owned(),
                    quote => inner.replace(&format!("{quote}{quote}"), &quote.to_string()),
                }
            }
            _ => self.text.to_owned(),
        }
    }
}

/// Splits SQL into tokens, skipping whitespace and comments.
fn tokens(sql: &str) -> Vec<Token<'_>> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        let start = i;
        let kind = match c {
            c if c.is_ascii_whitespace() => {
                i += 1;
                continue;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            b'\'' | b'"' | b'`' | b'[' => {
                let close = if c == b'[' { b']' } else { c };
                i += 1;
                loop {
                    match bytes.get(i) {
                        None => break,
                        Some(&b) if b == close => {
                            // A doubled quote is an escaped one, except in brackets.
                            if c != b'[' && bytes.get(i + 1) == Some(&close) {
                                i += 2;
                                continue;
                            }
                            i += 1;
                            break;
                        }
                        Some(_) => i += 1,
                    }
                }
                if c == b'\'' { Kind::String } else { Kind::Quoted }
            }
            c if c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80 => {
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$' || bytes[i] >= 0x80)
                {
                    i += 1;
                }
                Kind::Word
            }
            _ => {
                // One character; multi-byte characters are covered by words above.
                i += 1;
                Kind::Punct(c as char)
            }
        };
        tokens.push(Token {
            kind,
            text: &sql[start..i],
            start,
            end: i,
        });
    }
    tokens
}

/// The names in a parenthesized list starting at `tokens[0]`: `("a" COLLATE nocase, b DESC)`
/// gives `a` and `b`.
fn column_list(tokens: &[Token<'_>]) -> Vec<String> {
    let mut names = Vec::new();
    let mut depth = 0;
    let mut expect_name = true;
    for token in tokens {
        match token.kind {
            Kind::Punct('(') => {
                depth += 1;
                if depth > 1 {
                    expect_name = false;
                }
            }
            Kind::Punct(')') => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Kind::Punct(',') if depth == 1 => expect_name = true,
            Kind::Word | Kind::Quoted if depth == 1 && expect_name => {
                names.push(token.name());
                expect_name = false;
            }
            _ => {}
        }
    }
    names
}

// `CREATE TABLE` statements.

/// A `CREATE TABLE` statement split into its columns and table constraints.
struct CreateTable {
    items: Vec<Item>,
    /// What follows the closing parenthesis, such as `WITHOUT ROWID` or `STRICT`.
    tail: String,
}

enum Item {
    Column { name: String, sql: String },
    Constraint { sql: String },
}

impl CreateTable {
    fn parse(sql: &str) -> Result<Self> {
        let tokens = tokens(sql);
        let Some(open) = tokens.iter().position(|t| t.is_punct('(')) else {
            return Err(Error::Schema("can't read the table's definition".into()));
        };
        let mut items = Vec::new();
        let mut depth = 0;
        let mut item_start = tokens[open].end;
        let mut tail = String::new();
        for token in &tokens[open..] {
            match token.kind {
                Kind::Punct('(') => depth += 1,
                Kind::Punct(')') => {
                    depth -= 1;
                    if depth == 0 {
                        items.push(Item::from_sql(sql[item_start..token.start].trim()));
                        tail = sql[token.end..].trim().to_owned();
                        break;
                    }
                }
                Kind::Punct(',') if depth == 1 => {
                    items.push(Item::from_sql(sql[item_start..token.start].trim()));
                    item_start = token.end;
                }
                _ => {}
            }
        }
        Ok(Self { items, tail })
    }

    fn column(&mut self, name: &str) -> Option<&mut String> {
        self.items.iter_mut().find_map(|item| match item {
            Item::Column { name: n, sql } if n.eq_ignore_ascii_case(name) => Some(sql),
            _ => None,
        })
    }

    fn has_primary(&self) -> bool {
        self.items.iter().any(|item| match item {
            Item::Column { sql, .. } => segments(sql).iter().any(|s| s.kind == Segment::Primary),
            Item::Constraint { sql } => constraint(sql).0 == Some(Segment::Primary),
        })
    }

    fn sql(&self, table: &str) -> String {
        let mut sql = String::from("CREATE TABLE ");
        push_ident(&mut sql, table, Dialect::Sqlite);
        sql.push_str(" (");
        for (i, item) in self.items.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str(match item {
                Item::Column { sql, .. } | Item::Constraint { sql } => sql,
            });
        }
        sql.push(')');
        if !self.tail.is_empty() {
            sql.push(' ');
            sql.push_str(&self.tail);
        }
        sql
    }
}

impl Item {
    fn from_sql(sql: &str) -> Self {
        let tokens = tokens(sql);
        let first = tokens.first();
        let is_constraint = first.is_some_and(|t| {
            ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"]
                .iter()
                .any(|k| t.is(k))
        });
        match first {
            Some(first) if !is_constraint => Item::Column {
                name: first.name(),
                sql: sql.to_owned(),
            },
            _ => Item::Constraint { sql: sql.to_owned() },
        }
    }
}

/// A table constraint's kind, name and columns.
fn constraint(sql: &str) -> (Option<Segment>, Option<String>, Vec<String>) {
    let tokens = tokens(sql);
    let mut i = 0;
    let mut name = None;
    if tokens.first().is_some_and(|t| t.is("CONSTRAINT")) {
        name = tokens.get(1).map(Token::name);
        i = 2;
    }
    let Some(token) = tokens.get(i) else {
        return (None, name, Vec::new());
    };
    let kind = if token.is("PRIMARY") {
        Segment::Primary
    } else if token.is("FOREIGN") {
        Segment::References
    } else if token.is("UNIQUE") {
        Segment::Unique
    } else if token.is("CHECK") {
        Segment::Check
    } else {
        Segment::Other
    };
    let columns = match tokens[i..].iter().position(|t| t.is_punct('(')) {
        Some(open) if !matches!(kind, Segment::Other | Segment::Check) => column_list(&tokens[i + open..]),
        _ => Vec::new(),
    };
    (Some(kind), name, columns)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Segment {
    /// `CONSTRAINT name`, which names the segment after it.
    Name,
    Primary,
    References,
    Unique,
    Check,
    Other,
}

/// A column constraint, as a byte range of the column's SQL.
struct ColumnSegment {
    kind: Segment,
    start: usize,
    end: usize,
    /// The constraint's name, from a `CONSTRAINT` segment just before it.
    name: Option<String>,
}

/// The constraints of a column definition, after its name and type.
fn segments(sql: &str) -> Vec<ColumnSegment> {
    const KEYWORDS: &[&str] = &[
        "CONSTRAINT",
        "PRIMARY",
        "NOT",
        "NULL",
        "UNIQUE",
        "CHECK",
        "DEFAULT",
        "COLLATE",
        "REFERENCES",
        "GENERATED",
        "AS",
    ];
    let all = tokens(sql);
    let mut segments: Vec<ColumnSegment> = Vec::new();
    let mut depth = 0;
    for (i, token) in all.iter().enumerate().skip(1) {
        match token.kind {
            Kind::Punct('(') => depth += 1,
            Kind::Punct(')') => depth -= 1,
            Kind::Word if depth == 0 && KEYWORDS.iter().any(|k| token.is(k)) => {
                let previous = &all[i - 1];
                let next = all.get(i + 1);
                let in_references = segments.last().is_some_and(|s| s.kind == Segment::References);
                // Inside `REFERENCES`: `SET NULL`, `SET DEFAULT` and `NOT DEFERRABLE`.
                if in_references
                    && ((token.is("NULL") || token.is("DEFAULT")) && previous.is("SET")
                        || token.is("NOT") && next.is_some_and(|t| t.is("DEFERRABLE")))
                {
                    continue;
                }
                // `NOT NULL` is one constraint.
                if token.is("NULL") && previous.is("NOT") {
                    continue;
                }
                if let Some(last) = segments.last_mut() {
                    last.end = previous.end;
                }
                let kind = if token.is("CONSTRAINT") {
                    Segment::Name
                } else if token.is("PRIMARY") {
                    Segment::Primary
                } else if token.is("REFERENCES") {
                    Segment::References
                } else if token.is("UNIQUE") {
                    Segment::Unique
                } else if token.is("CHECK") {
                    Segment::Check
                } else {
                    Segment::Other
                };
                let name = match segments.last() {
                    Some(last) if last.kind == Segment::Name => {
                        tokens(&sql[last.start..last.end]).get(1).map(Token::name)
                    }
                    _ => None,
                };
                segments.push(ColumnSegment {
                    kind,
                    start: token.start,
                    end: sql.len(),
                    name,
                });
            }
            _ => {}
        }
    }
    if let Some(last) = segments.last_mut() {
        last.end = all.last().map_or(sql.len(), |t| t.end);
    }
    segments
}

/// Removes the column constraints `remove` picks, with the `CONSTRAINT name` before each.
fn strip(sql: &str, remove: impl Fn(&ColumnSegment) -> bool) -> (String, bool) {
    let segments = segments(sql);
    let mut ranges = Vec::new();
    for (i, segment) in segments.iter().enumerate() {
        if segment.kind != Segment::Name && remove(segment) {
            let start = match i.checked_sub(1).map(|j| &segments[j]) {
                Some(named) if named.kind == Segment::Name => named.start,
                _ => segment.start,
            };
            ranges.push((start, segment.end));
        }
    }
    let removed = !ranges.is_empty();
    let mut out = String::new();
    let mut at = 0;
    for (start, end) in ranges {
        out.push_str(sql[at..start].trim_end());
        at = end;
    }
    out.push_str(&sql[at..]);
    (out.trim().to_owned(), removed)
}

/// The text of the column constraints `keep` picks, with the `CONSTRAINT name` before each.
fn kept(sql: &str, keep: impl Fn(&ColumnSegment) -> bool) -> Vec<String> {
    let segments = segments(sql);
    let mut kept = Vec::new();
    for (i, segment) in segments.iter().enumerate() {
        if segment.kind != Segment::Name && keep(segment) {
            let start = match i.checked_sub(1).map(|j| &segments[j]) {
                Some(named) if named.kind == Segment::Name => named.start,
                _ => segment.start,
            };
            kept.push(sql[start..segment.end].trim().to_owned());
        }
    }
    kept
}

/// The names of a `CREATE TABLE` statement's foreign keys, with their columns.
pub(crate) fn foreign_key_names(sql: &str) -> Vec<(Vec<String>, String)> {
    let Ok(table) = CreateTable::parse(sql) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for item in &table.items {
        match item {
            Item::Constraint { sql } => {
                if let (Some(Segment::References), Some(name), columns) = constraint(sql) {
                    names.push((columns, name));
                }
            }
            Item::Column { name: column, sql } => {
                for segment in segments(sql) {
                    if segment.kind == Segment::References
                        && let Some(name) = segment.name
                    {
                        names.push((vec![column.clone()], name));
                    }
                }
            }
        }
    }
    names
}

/// The expression of the generated column `column` in a `CREATE TABLE` statement.
pub(crate) fn generated_expression(sql: &str, column: &str) -> Option<String> {
    let table = CreateTable::parse(sql).ok()?;
    let sql = table.items.iter().find_map(|item| match item {
        Item::Column { name, sql } if name.eq_ignore_ascii_case(column) => Some(sql),
        _ => None,
    })?;
    let tokens = tokens(sql);
    let at = tokens.iter().position(|t| t.is("AS"))?;
    let open = tokens.get(at + 1).filter(|t| t.is_punct('('))?;
    let mut depth = 0;
    for token in &tokens[at + 1..] {
        match token.kind {
            Kind::Punct('(') => depth += 1,
            Kind::Punct(')') => {
                depth -= 1;
                if depth == 0 {
                    return Some(sql[open.end..token.start].trim().to_owned());
                }
            }
            _ => {}
        }
    }
    None
}

/// The collation the column `column` declares in a `CREATE TABLE` statement.
pub(crate) fn column_collation(sql: &str, column: &str) -> Option<String> {
    let table = CreateTable::parse(sql).ok()?;
    let sql = table.items.iter().find_map(|item| match item {
        Item::Column { name, sql } if name.eq_ignore_ascii_case(column) => Some(sql),
        _ => None,
    })?;
    let tokens = tokens(sql);
    let mut depth = 0;
    for (i, token) in tokens.iter().enumerate() {
        match token.kind {
            Kind::Punct('(') => depth += 1,
            Kind::Punct(')') => depth -= 1,
            _ if depth == 0 && token.is("COLLATE") => return tokens.get(i + 1).map(Token::name),
            _ => {}
        }
    }
    None
}

/// Replaces the name in a `CREATE [UNIQUE] INDEX [IF NOT EXISTS] name ON ..` statement.
fn rename_in_create_index(sql: &str, to: &str) -> Option<String> {
    let tokens = tokens(sql);
    let index = tokens.iter().position(|t| t.is("INDEX"))?;
    let mut at = index + 1;
    if tokens.get(at).is_some_and(|t| t.is("IF")) {
        at += 3;
    }
    let name = tokens.get(at)?;
    let mut out = String::from(&sql[..name.start]);
    push_ident(&mut out, to, Dialect::Sqlite);
    out.push_str(&sql[name.end..]);
    Some(out)
}

// Running.

async fn run(conn: &mut AnyConnection, sql: String) -> Result<()> {
    Ok(Any::execute_unprepared(conn, sql).await?)
}

fn quoted(name: &str) -> String {
    let mut sql = String::new();
    push_ident(&mut sql, name, Dialect::Sqlite);
    sql
}

fn main_only(table: &Table) -> Result<()> {
    match &table.schema {
        Some(schema) if !schema.eq_ignore_ascii_case("main") => Err(Error::Schema(format!(
            "SQLite recreates tables only in the main database, not `{schema}`"
        ))),
        _ => Ok(()),
    }
}

/// Runs `work` in a savepoint, released if it succeeds and rolled back otherwise.
async fn savepoint(conn: &mut AnyConnection, work: impl AsyncFnOnce(&mut AnyConnection) -> Result<()>) -> Result<()> {
    run(conn, "SAVEPOINT samavaya_schema".into()).await?;
    match work(conn).await {
        Ok(()) => run(conn, "RELEASE samavaya_schema".into()).await,
        Err(error) => {
            // Report the original error even if the rollback fails too.
            let _ = run(conn, "ROLLBACK TO samavaya_schema".into()).await;
            let _ = run(conn, "RELEASE samavaya_schema".into()).await;
            Err(error)
        }
    }
}

/// Renames an index by recreating it from its stored SQL under the new name.
pub(crate) async fn rename_index(conn: &mut AnyConnection, table: &Table, from: &str, to: &str) -> Result<()> {
    main_only(table)?;
    let rows = query(
        conn,
        Dialect::Sqlite,
        "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = $1 AND tbl_name = $2",
        &[from.to_owned(), table.name.to_string()],
    )
    .await?;
    let Some(sql) = rows.first().map(|row| optional_text(row, "sql")).transpose()? else {
        return Err(Error::Schema(format!("`{}` has no index named `{from}`", table.name)));
    };
    let Some(created) = sql.as_deref().and_then(|sql| rename_in_create_index(sql, to)) else {
        return Err(Error::Schema(format!(
            "SQLite can't rename `{from}`, the index of a constraint"
        )));
    };
    savepoint(conn, async |conn| {
        run(conn, format!("DROP INDEX {}", quoted(from))).await?;
        run(conn, created).await
    })
    .await
}

/// Recreates a table with `rebuild`'s changes.
///
/// With foreign keys enforced, dropping the old table would fire the actions of the keys that
/// reference it, so outside a transaction they are turned off meanwhile and checked afterwards.
/// They can't be turned off inside one, so there a table other tables reference can't be
/// recreated.
pub(crate) async fn rebuild(conn: &mut AnyConnection, rebuild: &Rebuild, in_transaction: bool) -> Result<()> {
    let table = &rebuild.table;
    main_only(table)?;
    let name = table.name.to_string();

    let rows = query(
        conn,
        Dialect::Sqlite,
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = $1",
        std::slice::from_ref(&name),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Err(Error::Schema(format!("there is no table `{name}`")));
    };
    let mut create = CreateTable::parse(&text(row, "sql")?)?;
    let dropped = apply(&mut create, &rebuild.changes, &name)?;

    let foreign_keys = get_i64(
        &query(
            conn,
            Dialect::Sqlite,
            "SELECT foreign_keys FROM pragma_foreign_keys",
            &[],
        )
        .await?[0],
        "foreign_keys",
    )? != 0;
    if foreign_keys && in_transaction {
        let referenced = query(
            conn,
            Dialect::Sqlite,
            "SELECT 1 AS referenced FROM sqlite_master m, pragma_foreign_key_list(m.name) f \
             WHERE m.type = 'table' AND lower(f.\"table\") = lower($1) LIMIT 1",
            std::slice::from_ref(&name),
        )
        .await?;
        if !referenced.is_empty() {
            return Err(Error::Schema(format!(
                "SQLite recreates `{name}` for this change, which other tables' foreign keys \
                 reference; inside a transaction, that needs foreign keys turned off first \
                 (`PRAGMA foreign_keys = OFF`, before the transaction begins)"
            )));
        }
    }

    if foreign_keys && !in_transaction {
        run(conn, "PRAGMA foreign_keys = OFF".into()).await?;
    }
    let result = savepoint(conn, async |conn| {
        recreate(conn, &name, &create, &dropped).await?;
        if foreign_keys && !in_transaction {
            let violations = query(conn, Dialect::Sqlite, "SELECT * FROM pragma_foreign_key_check", &[]).await?;
            if !violations.is_empty() {
                return Err(Error::Schema(format!(
                    "recreating `{name}` would leave rows that break foreign keys"
                )));
            }
        }
        Ok(())
    })
    .await;
    if foreign_keys && !in_transaction {
        run(conn, "PRAGMA foreign_keys = ON".into()).await?;
    }
    result
}

/// Applies the changes to the table's definition, and returns the columns it drops.
fn apply(create: &mut CreateTable, changes: &[RebuildChange], table: &str) -> Result<Vec<String>> {
    let mut dropped = Vec::new();
    for change in changes {
        match change {
            RebuildChange::AddColumn { name, sql } => {
                if create.column(name).is_some() {
                    return Err(Error::Schema(format!("`{table}` already has a column `{name}`")));
                }
                // After the last column, before the table constraints.
                let at = create
                    .items
                    .iter()
                    .rposition(|item| matches!(item, Item::Column { .. }))
                    .map_or(0, |i| i + 1);
                create.items.insert(
                    at,
                    Item::Column {
                        name: name.clone(),
                        sql: sql.clone(),
                    },
                );
            }
            RebuildChange::ChangeColumn { name, sql } => {
                let Some(old) = create.column(name) else {
                    return Err(Error::Schema(format!("`{table}` has no column `{name}`")));
                };
                // Like other databases, changing a column keeps its keys.
                let mut new = sql.clone();
                let has = |kind| segments(sql).iter().any(|s| s.kind == kind);
                for kind in [Segment::Primary, Segment::References] {
                    if !has(kind) {
                        for segment in kept(old, |s| s.kind == kind) {
                            new.push(' ');
                            new.push_str(&segment);
                        }
                    }
                }
                *old = new;
            }
            RebuildChange::DropColumn(name) => {
                let before = create.items.len();
                create.items.retain(|item| match item {
                    Item::Column { name: n, .. } => !n.eq_ignore_ascii_case(name),
                    Item::Constraint { sql } => !mentions(sql, name),
                });
                if create.items.len() == before {
                    return Err(Error::Schema(format!("`{table}` has no column `{name}`")));
                }
                dropped.push(name.clone());
            }
            RebuildChange::AddPrimary { sql } => {
                if create.has_primary() {
                    return Err(Error::Schema(format!("`{table}` already has a primary key")));
                }
                create.items.push(Item::Constraint { sql: sql.clone() });
            }
            RebuildChange::DropPrimary => {
                let mut found = false;
                create.items.retain(|item| match item {
                    Item::Constraint { sql } if constraint(sql).0 == Some(Segment::Primary) => {
                        found = true;
                        false
                    }
                    _ => true,
                });
                for item in &mut create.items {
                    if let Item::Column { sql, .. } = item {
                        let (stripped, removed) = strip(sql, |s| s.kind == Segment::Primary);
                        found |= removed;
                        *sql = stripped;
                    }
                }
                if !found {
                    return Err(Error::Schema(format!("`{table}` has no primary key")));
                }
            }
            RebuildChange::AddConstraint { sql } => create.items.push(Item::Constraint { sql: sql.clone() }),
            RebuildChange::DropCheck(name) => {
                let named = |n: Option<&str>| n.is_some_and(|n| n.eq_ignore_ascii_case(name));
                let mut found = false;
                create.items.retain(|item| match item {
                    Item::Constraint { sql } => match constraint(sql) {
                        (Some(Segment::Check), key_name, _) if named(key_name.as_deref()) => {
                            found = true;
                            false
                        }
                        _ => true,
                    },
                    Item::Column { .. } => true,
                });
                for item in &mut create.items {
                    if let Item::Column { sql, .. } = item {
                        let (stripped, removed) = strip(sql, |s| s.kind == Segment::Check && named(s.name.as_deref()));
                        found |= removed;
                        *sql = stripped;
                    }
                }
                if !found {
                    return Err(Error::Schema(format!("`{table}` has no check `{name}`")));
                }
            }
            RebuildChange::DropForeign { name, columns } => {
                let matches = |key_name: Option<&str>, key_columns: &[String]| {
                    key_name.is_some_and(|n| n.eq_ignore_ascii_case(name))
                        || columns.as_ref().is_some_and(|c| same_columns(c, key_columns))
                };
                let mut found = false;
                create.items.retain(|item| match item {
                    Item::Constraint { sql } => match constraint(sql) {
                        (Some(Segment::References), key_name, key_columns)
                            if matches(key_name.as_deref(), &key_columns) =>
                        {
                            found = true;
                            false
                        }
                        _ => true,
                    },
                    Item::Column { .. } => true,
                });
                for item in &mut create.items {
                    if let Item::Column { name: column, sql } = item {
                        let column = [column.clone()];
                        let (stripped, removed) = strip(sql, |s| {
                            s.kind == Segment::References && matches(s.name.as_deref(), &column)
                        });
                        found |= removed;
                        *sql = stripped;
                    }
                }
                if !found {
                    return Err(Error::Schema(format!("`{table}` has no foreign key `{name}`")));
                }
            }
        }
    }
    Ok(dropped)
}

/// Whether the SQL names `column`.
fn mentions(sql: &str, column: &str) -> bool {
    tokens(sql)
        .iter()
        .any(|t| matches!(t.kind, Kind::Word | Kind::Quoted) && t.name().eq_ignore_ascii_case(column))
}

/// Creates the new table, copies the rows, swaps the tables and recreates the indexes and
/// triggers.
async fn recreate(conn: &mut AnyConnection, name: &str, create: &CreateTable, dropped: &[String]) -> Result<()> {
    let temp = format!("__temp__{name}");
    let params = [name.to_owned()];

    let old_columns = query(
        conn,
        Dialect::Sqlite,
        "SELECT name, hidden FROM pragma_table_xinfo($1)",
        &params,
    )
    .await?;
    let indexes = query(
        conn,
        Dialect::Sqlite,
        "SELECT name, sql FROM sqlite_master WHERE type = 'index' AND tbl_name = $1 AND sql IS NOT NULL",
        &params,
    )
    .await?;
    let triggers = query(
        conn,
        Dialect::Sqlite,
        "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND tbl_name = $1",
        &params,
    )
    .await?;
    let sequence = query(
        conn,
        Dialect::Sqlite,
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_sequence'",
        &[],
    )
    .await?;
    let sequence = if sequence.is_empty() {
        None
    } else {
        query(
            conn,
            Dialect::Sqlite,
            "SELECT seq FROM sqlite_sequence WHERE name = $1",
            &params,
        )
        .await?
        .first()
        .map(|row| get_i64(row, "seq"))
        .transpose()?
    };

    // Index columns, to leave out indexes on dropped columns.
    let mut keep = Vec::new();
    for index in &indexes {
        let index_name = text(index, "name")?;
        let sql = text(index, "sql")?;
        let columns = query(
            conn,
            Dialect::Sqlite,
            "SELECT name FROM pragma_index_info($1)",
            std::slice::from_ref(&index_name),
        )
        .await?;
        let mut on_dropped = dropped.iter().any(|d| mentions(&sql, d));
        for column in &columns {
            if let Some(column) = optional_text(column, "name")? {
                on_dropped |= dropped.iter().any(|d| d.eq_ignore_ascii_case(&column));
            }
        }
        if !on_dropped {
            keep.push(sql);
        }
    }

    let legacy = get_i64(
        &query(
            conn,
            Dialect::Sqlite,
            "SELECT legacy_alter_table FROM pragma_legacy_alter_table",
            &[],
        )
        .await?[0],
        "legacy_alter_table",
    )?;

    run(conn, create.sql(&temp)).await?;

    // Copy the columns both tables store, leaving out generated ones.
    let new_columns = query(
        conn,
        Dialect::Sqlite,
        "SELECT name, hidden FROM pragma_table_xinfo($1)",
        std::slice::from_ref(&temp),
    )
    .await?;
    let stored = |rows: &[samavaya_db::any::AnyRow]| -> Result<Vec<String>> {
        let mut names = Vec::new();
        for row in rows {
            if get_i64(row, "hidden")? == 0 {
                names.push(text(row, "name")?);
            }
        }
        Ok(names)
    };
    let old_stored = stored(&old_columns)?;
    let copied: Vec<String> = stored(&new_columns)?
        .into_iter()
        .filter(|column| old_stored.iter().any(|old| old.eq_ignore_ascii_case(column)))
        .map(|column| quoted(&column))
        .collect();
    if !copied.is_empty() {
        let columns = copied.join(", ");
        run(
            conn,
            format!(
                "INSERT INTO {} ({columns}) SELECT {columns} FROM {}",
                quoted(&temp),
                quoted(name)
            ),
        )
        .await?;
    }

    // Without the legacy behaviour, renaming would check views and triggers mid-swap.
    run(conn, "PRAGMA legacy_alter_table = ON".into()).await?;
    run(conn, format!("DROP TABLE {}", quoted(name))).await?;
    run(
        conn,
        format!("ALTER TABLE {} RENAME TO {}", quoted(&temp), quoted(name)),
    )
    .await?;
    run(conn, format!("PRAGMA legacy_alter_table = {legacy}")).await?;

    for sql in keep {
        run(conn, sql).await?;
    }
    for trigger in &triggers {
        if let Some(sql) = optional_text(trigger, "sql")? {
            run(conn, sql).await?;
        }
    }
    if let Some(seq) = sequence {
        run(
            conn,
            format!("UPDATE sqlite_sequence SET seq = MAX(seq, {seq}) WHERE name = {}", {
                let mut literal = String::from("'");
                literal.push_str(&name.replace('\'', "''"));
                literal.push('\'');
                literal
            }),
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_quotes_comments_and_strings() {
        let sql = "CREATE TABLE \"a\"\"b\" (`c` INT -- note\n, [d e] TEXT DEFAULT 'it''s' /* x */)";
        let texts: Vec<_> = tokens(sql).iter().map(|t| t.text).collect();
        assert_eq!(
            texts,
            [
                "CREATE",
                "TABLE",
                "\"a\"\"b\"",
                "(",
                "`c`",
                "INT",
                ",",
                "[d e]",
                "TEXT",
                "DEFAULT",
                "'it''s'",
                ")"
            ]
        );
        assert_eq!(tokens(sql)[2].name(), "a\"b");
        assert_eq!(tokens(sql)[7].name(), "d e");
    }

    #[test]
    fn splits_a_table_into_columns_and_constraints() {
        let create = CreateTable::parse(
            "CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, \"name\" VARCHAR(10, 2) NOT NULL, \
             CONSTRAINT t_fk FOREIGN KEY (a, \"b\") REFERENCES p (x, y)) STRICT",
        )
        .unwrap();
        assert_eq!(create.tail, "STRICT");
        assert!(matches!(&create.items[0], Item::Column { name, .. } if name == "id"));
        assert!(matches!(&create.items[1], Item::Column { name, sql } if name == "name" && sql.ends_with("NOT NULL")));
        let Item::Constraint { sql } = &create.items[2] else {
            panic!()
        };
        assert_eq!(
            constraint(sql),
            (
                Some(Segment::References),
                Some("t_fk".into()),
                vec!["a".into(), "b".into()]
            )
        );
        assert!(create.has_primary());
    }

    #[test]
    fn strips_column_constraints() {
        let sql = "\"id\" INTEGER CONSTRAINT pk PRIMARY KEY AUTOINCREMENT NOT NULL DEFAULT 1";
        assert_eq!(
            strip(sql, |s| s.kind == Segment::Primary),
            ("\"id\" INTEGER NOT NULL DEFAULT 1".into(), true)
        );

        let sql = "user_id INTEGER CONSTRAINT fk REFERENCES users (id) ON DELETE SET NULL NOT DEFERRABLE NOT NULL";
        let segments = segments(sql);
        let references = segments.iter().find(|s| s.kind == Segment::References).unwrap();
        assert_eq!(references.name.as_deref(), Some("fk"));
        assert_eq!(
            strip(sql, |s| s.kind == Segment::References).0,
            "user_id INTEGER NOT NULL"
        );
        assert_eq!(
            kept(sql, |s| s.kind == Segment::References),
            ["CONSTRAINT fk REFERENCES users (id) ON DELETE SET NULL NOT DEFERRABLE"]
        );
    }

    #[test]
    fn finds_foreign_key_names() {
        let names = foreign_key_names(
            "CREATE TABLE t (a INTEGER CONSTRAINT \"t_a_foreign\" REFERENCES p, b INTEGER REFERENCES q, \
             CONSTRAINT t_c_d_foreign FOREIGN KEY (c, d) REFERENCES r (x, y))",
        );
        assert_eq!(
            names,
            [
                (vec!["a".to_owned()], "t_a_foreign".to_owned()),
                (vec!["c".to_owned(), "d".to_owned()], "t_c_d_foreign".to_owned()),
            ]
        );
    }

    #[test]
    fn renames_in_create_index() {
        assert_eq!(
            rename_in_create_index("CREATE UNIQUE INDEX IF NOT EXISTS \"old\" ON t (a)", "new").as_deref(),
            Some("CREATE UNIQUE INDEX IF NOT EXISTS \"new\" ON t (a)")
        );
    }
}
