//! Compiles the tree into SQL text for a dialect, binding values as it writes their placeholders.
//!
//! sea-query was the reference for where the dialects differ.

use samavaya_db::Arguments;

use crate::backend::Dialect;
use crate::backend::sealed::Sealed;
use crate::db::listener::Binding;
use crate::sql::ast::{
    Aggregate, Arithmetic, Assignment, Cast, ColumnRef, Compare, Condition, ConflictAction, Delete, Distinct, Expr,
    Function, InList, IndexHint, IndexHintKind, Insert, InsertSource, JoinKind, JsonKey, LikeKind, LikePattern, Lock,
    LockMode, LockWait, Name, Order, Query, Raw, RawPart, SearchMode, Select, Selection, Source, Statement, Table,
    TextSearch, Union, Update,
};
use crate::sql::{CompileError, Value};

type Result<T = ()> = std::result::Result<T, CompileError>;

/// Compiles `statement` for `dialect`, binding its values into `arguments`, and returns the SQL.
///
/// `arguments` must be fresh arguments for a connection that speaks `dialect`.
pub(crate) fn compile<DB: Sealed>(
    statement: &Statement<Value<DB>>,
    dialect: Dialect,
    arguments: &mut DB::Arguments,
) -> Result<String> {
    compile_noting(statement, dialect, arguments, None)
}

/// Compiles `statement` as [`compile`] does, adding each bound value's Rust type to `bindings`,
/// for query listeners.
pub(crate) fn compile_noting<DB: Sealed>(
    statement: &Statement<Value<DB>>,
    dialect: Dialect,
    arguments: &mut DB::Arguments,
    bindings: Option<&mut Vec<Binding>>,
) -> Result<String> {
    let mut c = Compiler::<DB> {
        dialect,
        sql: String::with_capacity(128),
        arguments,
        bindings,
    };
    match statement {
        Statement::Query(query) => c.query(query)?,
        Statement::Insert(insert) => c.insert(insert)?,
        Statement::Update(update) => c.update(update)?,
        Statement::Delete(delete) => c.delete(delete)?,
        Statement::Truncate(table) => c.truncate(table),
        Statement::Raw(raw) => c.raw(raw)?,
    }
    Ok(c.sql)
}

struct Compiler<'a, DB: Sealed> {
    dialect: Dialect,
    sql: String,
    arguments: &'a mut DB::Arguments,
    bindings: Option<&'a mut Vec<Binding>>,
}

impl<DB: Sealed> Compiler<'_, DB> {
    fn push(&mut self, text: &str) {
        self.sql.push_str(text);
    }

    fn unsupported(&self, what: &'static str) -> CompileError {
        CompileError::Unsupported {
            what,
            dialect: self.dialect,
        }
    }

    fn mysql(&self) -> bool {
        self.dialect.is_mysql_family()
    }

    // Names and literals.

    fn ident(&mut self, name: &str) {
        push_ident(&mut self.sql, name, self.dialect);
    }

    /// A string literal. Only for text the compiler builds, such as JSON paths.
    fn literal(&mut self, text: &str) {
        push_literal(&mut self.sql, text, self.dialect);
    }

    fn table(&mut self, table: &Table) {
        if let Some(schema) = &table.schema {
            self.ident(schema);
            self.sql.push('.');
        }
        self.ident(&table.name);
        if let Some(alias) = &table.alias {
            self.push(" AS ");
            self.ident(alias);
        }
    }

    /// MySQL's index hints, after a table. Other databases have none, and hints never change
    /// results, so they are left out there.
    fn index_hints(&mut self, hints: &[IndexHint]) {
        if !self.mysql() {
            return;
        }
        for hint in hints {
            self.push(match hint.kind {
                IndexHintKind::Use => " USE INDEX (",
                IndexHintKind::Force => " FORCE INDEX (",
                IndexHintKind::Ignore => " IGNORE INDEX (",
            });
            for (i, name) in hint.names.iter().enumerate() {
                if i > 0 {
                    self.push(", ");
                }
                self.ident(name);
            }
            self.sql.push(')');
        }
    }

    fn column(&mut self, column: &ColumnRef) {
        if let Some(table) = &column.table {
            self.ident(table);
            self.sql.push('.');
        }
        self.ident(&column.name);
    }

    fn value(&mut self, value: &Value<DB>) -> Result {
        value.bind(self.arguments).map_err(CompileError::Encode)?;
        if let Some(bindings) = self.bindings.as_deref_mut() {
            bindings.push(Binding {
                type_name: value.type_name(),
            });
        }
        self.placeholder()
    }

    fn text_value(&mut self, text: String) -> Result {
        DB::bind_text(self.arguments, text).map_err(CompileError::Encode)?;
        if let Some(bindings) = self.bindings.as_deref_mut() {
            bindings.push(Binding::of::<String>());
        }
        self.placeholder()
    }

    /// Writes the placeholder of the argument just bound.
    fn placeholder(&mut self) -> Result {
        self.arguments
            .format_placeholder(&mut self.sql)
            .map_err(|_| CompileError::Invalid("could not write a placeholder"))
    }

    fn list<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T) -> Result) -> Result {
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            each(self, item)?;
        }
        Ok(())
    }

    // Expressions.

    fn expr(&mut self, expr: &Expr<Value<DB>>) -> Result {
        match expr {
            Expr::Column(column) => self.column(column),
            Expr::All(None) => self.push("*"),
            Expr::All(Some(table)) => {
                self.ident(table);
                self.push(".*");
            }
            Expr::Value(value) => self.value(value)?,
            Expr::Null => self.push("NULL"),
            Expr::Arithmetic(left, op, right) => {
                self.sql.push('(');
                self.expr(left)?;
                self.push(match op {
                    Arithmetic::Add => " + ",
                    Arithmetic::Subtract => " - ",
                    Arithmetic::Multiply => " * ",
                    Arithmetic::Divide => " / ",
                    Arithmetic::IntegerDivide if self.mysql() => " DIV ",
                    Arithmetic::IntegerDivide => " / ",
                    Arithmetic::Remainder => " % ",
                });
                self.expr(right)?;
                self.sql.push(')');
            }
            Expr::Function(function, args) => self.function(*function, args)?,
            Expr::Aggregate(aggregate, arg) => {
                self.push(match aggregate {
                    Aggregate::Count | Aggregate::CountDistinct => "COUNT(",
                    Aggregate::Sum => "SUM(",
                    Aggregate::Avg => "AVG(",
                    Aggregate::Min => "MIN(",
                    Aggregate::Max => "MAX(",
                });
                if *aggregate == Aggregate::CountDistinct {
                    self.push("DISTINCT ");
                }
                self.expr(arg)?;
                self.sql.push(')');
            }
            Expr::Json { target, path, as_text } => self.json(target, path, *as_text)?,
            Expr::Subquery(query) => {
                self.sql.push('(');
                self.query(query)?;
                self.sql.push(')');
            }
            Expr::Condition(condition) => {
                self.sql.push('(');
                self.condition(condition)?;
                self.sql.push(')');
            }
            Expr::Case(arms, otherwise) => {
                if arms.is_empty() {
                    return Err(CompileError::Invalid("a CASE needs at least one WHEN"));
                }
                self.push("CASE");
                for (when, then) in arms {
                    self.push(" WHEN ");
                    self.condition(when)?;
                    self.push(" THEN ");
                    self.expr(then)?;
                }
                if let Some(otherwise) = otherwise {
                    self.push(" ELSE ");
                    self.expr(otherwise)?;
                }
                self.push(" END");
            }
            Expr::Excluded(column) => match self.dialect {
                Dialect::Postgres => {
                    self.push("EXCLUDED.");
                    self.ident(column);
                }
                Dialect::Sqlite => {
                    self.push("excluded.");
                    self.ident(column);
                }
                // `VALUES()` works on MySQL and MariaDB alike; MySQL 8.0.20 deprecated it in
                // favour of a row alias, which MariaDB lacks.
                Dialect::MySql | Dialect::MariaDb => {
                    self.push("VALUES(");
                    self.ident(column);
                    self.sql.push(')');
                }
            },
            Expr::Cast(expr, cast) => {
                self.push("CAST(");
                self.expr(expr)?;
                self.push(match (self.dialect, cast) {
                    (Dialect::Postgres, Cast::SmallInt) => " AS SMALLINT)",
                    (Dialect::Postgres, Cast::Integer) => " AS INTEGER)",
                    (Dialect::Postgres, Cast::BigInt) => " AS BIGINT)",
                    (Dialect::Postgres, Cast::Real) => " AS REAL)",
                    (Dialect::Postgres, Cast::Double) => " AS DOUBLE PRECISION)",
                    // MySQL casts integers only to a 64-bit `SIGNED`, which its driver decodes
                    // into any integer type that fits.
                    (Dialect::MySql | Dialect::MariaDb, Cast::SmallInt | Cast::Integer | Cast::BigInt) => " AS SIGNED)",
                    (Dialect::MySql | Dialect::MariaDb, Cast::Real) => " AS FLOAT)",
                    (Dialect::MySql | Dialect::MariaDb, Cast::Double) => " AS DOUBLE)",
                    (Dialect::Sqlite, Cast::SmallInt | Cast::Integer | Cast::BigInt) => " AS INTEGER)",
                    (Dialect::Sqlite, Cast::Real | Cast::Double) => " AS REAL)",
                    (Dialect::Postgres | Dialect::Sqlite, Cast::Text) => " AS TEXT)",
                    (Dialect::MySql | Dialect::MariaDb, Cast::Text) => " AS CHAR)",
                });
            }
            Expr::RowNumber { partition, order } => {
                self.push("ROW_NUMBER() OVER (");
                if !partition.is_empty() {
                    self.push("PARTITION BY ");
                    self.list(partition, |c, expr| c.expr(expr))?;
                }
                self.order_by(order)?;
                self.sql.push(')');
            }
            Expr::SearchRank(search) => self.search(search, true)?,
            Expr::Row(values) => {
                self.sql.push('(');
                self.list(values, |c, expr| c.expr(expr))?;
                self.sql.push(')');
            }
            Expr::Raw(raw) => self.raw(raw)?,
        }
        Ok(())
    }

    fn function(&mut self, function: Function, args: &[Expr<Value<DB>>]) -> Result {
        let arity_ok = match function {
            Function::Now | Function::Random => args.is_empty(),
            Function::Coalesce => !args.is_empty(),
            _ => args.len() == 1,
        };
        if !arity_ok {
            return Err(CompileError::Invalid("wrong number of function arguments"));
        }
        let d = self.dialect;
        match function {
            Function::Now => self.push("CURRENT_TIMESTAMP"),
            Function::Random => self.push(if self.mysql() { "RAND()" } else { "RANDOM()" }),
            Function::Coalesce => {
                self.push("COALESCE(");
                self.list(args, |c, arg| c.expr(arg))?;
                self.sql.push(')');
            }
            Function::Lower | Function::Upper | Function::Abs | Function::Length => {
                self.push(match function {
                    Function::Lower => "LOWER(",
                    Function::Upper => "UPPER(",
                    Function::Abs => "ABS(",
                    // MySQL's `LENGTH` counts bytes.
                    _ if self.mysql() => "CHAR_LENGTH(",
                    _ => "LENGTH(",
                });
                self.expr(&args[0])?;
                self.sql.push(')');
            }
            Function::Date | Function::Time => {
                let part = if function == Function::Date { "DATE" } else { "TIME" };
                match d {
                    Dialect::Postgres => {
                        self.push("CAST(");
                        self.expr(&args[0])?;
                        self.push(" AS ");
                        self.push(part);
                        self.sql.push(')');
                    }
                    Dialect::MySql | Dialect::MariaDb => {
                        self.push(part);
                        self.sql.push('(');
                        self.expr(&args[0])?;
                        self.sql.push(')');
                    }
                    Dialect::Sqlite => {
                        self.push(if function == Function::Date { "date(" } else { "time(" });
                        self.expr(&args[0])?;
                        self.sql.push(')');
                    }
                }
            }
            Function::Year | Function::Month | Function::Day => {
                let (name, strftime) = match function {
                    Function::Year => ("YEAR", "%Y"),
                    Function::Month => ("MONTH", "%m"),
                    _ => ("DAY", "%d"),
                };
                match d {
                    // `EXTRACT` returns `numeric`.
                    Dialect::Postgres => {
                        self.push("CAST(EXTRACT(");
                        self.push(name);
                        self.push(" FROM ");
                        self.expr(&args[0])?;
                        self.push(") AS INTEGER)");
                    }
                    // MySQL's `YEAR` returns its own `YEAR` type.
                    Dialect::MySql | Dialect::MariaDb => {
                        self.push("CAST(");
                        self.push(name);
                        self.sql.push('(');
                        self.expr(&args[0])?;
                        self.push(") AS SIGNED)");
                    }
                    Dialect::Sqlite => {
                        self.push("CAST(strftime('");
                        self.push(strftime);
                        self.push("', ");
                        self.expr(&args[0])?;
                        self.push(") AS INTEGER)");
                    }
                }
            }
            Function::JsonLength => {
                self.push(match d {
                    Dialect::Postgres => "jsonb_array_length(CAST(",
                    Dialect::MySql | Dialect::MariaDb => "JSON_LENGTH(",
                    Dialect::Sqlite => "json_array_length(",
                });
                self.expr(&args[0])?;
                self.push(if d == Dialect::Postgres { " AS jsonb))" } else { ")" });
            }
        }
        Ok(())
    }

    /// The JSON path `$."a"[0]` used by MySQL and SQLite.
    fn json_path(path: &[JsonKey]) -> String {
        let mut out = String::from("$");
        for key in path {
            match key {
                JsonKey::Key(name) => {
                    out.push_str(".\"");
                    for c in name.chars() {
                        if c == '"' || c == '\\' {
                            out.push('\\');
                        }
                        out.push(c);
                    }
                    out.push('"');
                }
                JsonKey::Index(i) => {
                    out.push('[');
                    out.push_str(&i.to_string());
                    out.push(']');
                }
            }
        }
        out
    }

    /// The text-array path `{"a","0"}` used by Postgres's `#>` and `jsonb_set`.
    fn pg_path(path: &[JsonKey]) -> String {
        let mut out = String::from("{");
        for (i, key) in path.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('"');
            let text = match key {
                JsonKey::Key(name) => name.to_string(),
                JsonKey::Index(i) => i.to_string(),
            };
            for c in text.chars() {
                if c == '"' || c == '\\' {
                    out.push('\\');
                }
                out.push(c);
            }
            out.push('"');
        }
        out.push('}');
        out
    }

    fn json(&mut self, target: &Expr<Value<DB>>, path: &[JsonKey], as_text: bool) -> Result {
        match self.dialect {
            Dialect::Postgres => {
                self.sql.push('(');
                self.expr(target)?;
                for (i, key) in path.iter().enumerate() {
                    self.push(if as_text && i + 1 == path.len() {
                        " ->> "
                    } else {
                        " -> "
                    });
                    match key {
                        JsonKey::Key(name) => self.literal(name),
                        JsonKey::Index(index) => self.push(&index.to_string()),
                    }
                }
                self.sql.push(')');
            }
            Dialect::MySql | Dialect::MariaDb => {
                self.push(if as_text {
                    "JSON_UNQUOTE(JSON_EXTRACT("
                } else {
                    "JSON_EXTRACT("
                });
                self.expr(target)?;
                self.push(", ");
                self.literal(&Self::json_path(path));
                self.push(if as_text { "))" } else { ")" });
            }
            // `json_extract` returns SQL values for scalars and JSON text for the rest.
            Dialect::Sqlite => {
                self.push("json_extract(");
                self.expr(target)?;
                self.push(", ");
                self.literal(&Self::json_path(path));
                self.sql.push(')');
            }
        }
        Ok(())
    }

    fn raw(&mut self, raw: &Raw<Value<DB>>) -> Result {
        for part in &raw.parts {
            match part {
                RawPart::Sql(text) => self.push(text),
                RawPart::Value(value) => self.value(value)?,
                RawPart::List(values) => {
                    if values.is_empty() {
                        return Err(CompileError::Invalid("a list spread into raw SQL is empty"));
                    }
                    self.list(values, |c, value| c.value(value))?;
                }
                RawPart::Expr(expr) => self.expr(expr)?,
            }
        }
        Ok(())
    }

    // Conditions.

    fn condition(&mut self, condition: &Condition<Value<DB>>) -> Result {
        match condition {
            Condition::Compare(left, op, right) => {
                self.expr(left)?;
                self.push(match op {
                    Compare::Eq => " = ",
                    Compare::Ne => " <> ",
                    Compare::Lt => " < ",
                    Compare::Le => " <= ",
                    Compare::Gt => " > ",
                    Compare::Ge => " >= ",
                });
                self.expr(right)?;
            }
            Condition::In { expr, list, negated } => match list {
                // An empty list matches nothing, and its negation everything.
                InList::Keys { array: Some(array), .. } if self.dialect == Dialect::Postgres => {
                    self.expr(expr)?;
                    self.push(if *negated { " <> ALL(" } else { " = ANY(" });
                    self.value(array)?;
                    self.sql.push(')');
                }
                InList::Values(values) | InList::Keys { values, .. } if values.is_empty() => {
                    self.push(if *negated { "1 = 1" } else { "1 = 0" });
                }
                InList::Values(values) | InList::Keys { values, .. } => {
                    self.expr(expr)?;
                    self.push(if *negated { " NOT IN (" } else { " IN (" });
                    self.list(values, |c, value| c.expr(value))?;
                    self.sql.push(')');
                }
                InList::Query(query) => {
                    self.expr(expr)?;
                    self.push(if *negated { " NOT IN (" } else { " IN (" });
                    self.query(query)?;
                    self.sql.push(')');
                }
            },
            Condition::Null { expr, negated } => {
                self.expr(expr)?;
                self.push(if *negated { " IS NOT NULL" } else { " IS NULL" });
            }
            Condition::Between {
                expr,
                low,
                high,
                negated,
            } => {
                self.expr(expr)?;
                self.push(if *negated { " NOT BETWEEN " } else { " BETWEEN " });
                self.expr(low)?;
                self.push(" AND ");
                self.expr(high)?;
            }
            Condition::Like {
                expr,
                pattern,
                case_sensitive,
                negated,
            } => {
                self.like(expr, pattern, *case_sensitive, *negated)?;
            }
            Condition::DistinctFrom { left, right, negated } => match self.dialect {
                Dialect::Postgres => {
                    self.expr(left)?;
                    self.push(if *negated {
                        " IS NOT DISTINCT FROM "
                    } else {
                        " IS DISTINCT FROM "
                    });
                    self.expr(right)?;
                }
                // `<=>` is MySQL's NULL-safe equality.
                Dialect::MySql | Dialect::MariaDb => {
                    if !*negated {
                        self.push("NOT (");
                    }
                    self.expr(left)?;
                    self.push(" <=> ");
                    self.expr(right)?;
                    if !*negated {
                        self.sql.push(')');
                    }
                }
                Dialect::Sqlite => {
                    self.expr(left)?;
                    self.push(if *negated { " IS " } else { " IS NOT " });
                    self.expr(right)?;
                }
            },
            Condition::Exists { query, negated } => {
                self.push(if *negated { "NOT EXISTS (" } else { "EXISTS (" });
                self.query(query)?;
                self.sql.push(')');
            }
            Condition::All(conditions) => self.junction(conditions, " AND ", "1 = 1")?,
            Condition::Any(conditions) => self.junction(conditions, " OR ", "1 = 0")?,
            Condition::Not(condition) => {
                self.push("NOT (");
                self.condition(condition)?;
                self.sql.push(')');
            }
            Condition::JsonContains { target, value } => match self.dialect {
                Dialect::Postgres => {
                    self.push("(CAST(");
                    self.expr(target)?;
                    self.push(" AS jsonb) @> CAST(");
                    self.expr(value)?;
                    self.push(" AS jsonb))");
                }
                Dialect::MySql | Dialect::MariaDb => {
                    self.push("JSON_CONTAINS(");
                    self.expr(target)?;
                    self.push(", ");
                    self.expr(value)?;
                    self.sql.push(')');
                }
                Dialect::Sqlite => return Err(self.unsupported("JSON containment")),
            },
            Condition::JsonHasKey { target, path } => {
                if path.is_empty() {
                    return Err(CompileError::Invalid("a JSON key check needs a path"));
                }
                match self.dialect {
                    Dialect::Postgres => {
                        self.push("(CAST(");
                        self.expr(target)?;
                        self.push(" AS jsonb) #> ");
                        self.literal(&Self::pg_path(path));
                        self.push(") IS NOT NULL");
                    }
                    Dialect::MySql | Dialect::MariaDb => {
                        self.push("JSON_CONTAINS_PATH(");
                        self.expr(target)?;
                        self.push(", 'one', ");
                        self.literal(&Self::json_path(path));
                        self.sql.push(')');
                    }
                    Dialect::Sqlite => {
                        self.push("json_type(");
                        self.expr(target)?;
                        self.push(", ");
                        self.literal(&Self::json_path(path));
                        self.push(") IS NOT NULL");
                    }
                }
            }
            Condition::Search(search) => self.search(search, false)?,
            Condition::Expr(expr) => self.expr(expr)?,
        }
        Ok(())
    }

    /// A condition inside an `AND` or `OR`: parenthesized when it combines conditions itself.
    fn nested(&mut self, condition: &Condition<Value<DB>>) -> Result {
        let compound = matches!(condition, Condition::All(c) | Condition::Any(c) if c.len() > 1);
        if compound {
            self.sql.push('(');
        }
        self.condition(condition)?;
        if compound {
            self.sql.push(')');
        }
        Ok(())
    }

    fn junction(&mut self, conditions: &[Condition<Value<DB>>], joiner: &str, empty: &str) -> Result {
        match conditions {
            [] => self.push(empty),
            [only] => self.condition(only)?,
            _ => {
                for (i, condition) in conditions.iter().enumerate() {
                    if i > 0 {
                        self.push(joiner);
                    }
                    self.nested(condition)?;
                }
            }
        }
        Ok(())
    }

    fn like(&mut self, expr: &Expr<Value<DB>>, pattern: &LikePattern, case_sensitive: bool, negated: bool) -> Result {
        let pattern = like_pattern(pattern);
        let not = if negated { " NOT" } else { "" };
        match self.dialect {
            Dialect::Postgres => {
                self.expr(expr)?;
                self.push(not);
                self.push(if case_sensitive { " LIKE " } else { " ILIKE " });
                self.text_value(pattern)?;
            }
            // `LIKE` follows the column's collation, case-insensitive by default; comparing
            // bytes makes it case-sensitive.
            Dialect::MySql | Dialect::MariaDb if case_sensitive => {
                self.push("CAST(");
                self.expr(expr)?;
                self.push(" AS BINARY)");
                self.push(not);
                self.push(" LIKE CAST(");
                self.text_value(pattern)?;
                self.push(" AS BINARY)");
            }
            Dialect::MySql | Dialect::MariaDb => {
                self.expr(expr)?;
                self.push(not);
                self.push(" LIKE ");
                self.text_value(pattern)?;
            }
            // SQLite's `LIKE` ignores ASCII case; `GLOB` respects it.
            Dialect::Sqlite if case_sensitive => {
                self.expr(expr)?;
                self.push(not);
                self.push(" GLOB ");
                self.text_value(like_to_glob(&pattern))?;
            }
            // SQLite has no default `LIKE` escape character.
            Dialect::Sqlite => {
                self.expr(expr)?;
                self.push(not);
                self.push(" LIKE ");
                self.text_value(pattern)?;
                self.push(" ESCAPE '\\'");
            }
        }
        Ok(())
    }

    // Queries.

    fn query(&mut self, query: &Query<Value<DB>>) -> Result {
        match query {
            Query::Select(select) => self.select(select),
            Query::Union(union) => self.union(union),
        }
    }

    fn source(&mut self, source: &Source<Value<DB>>) -> Result {
        match source {
            Source::Table(table) => self.table(table),
            Source::Subquery(query, alias) => {
                self.sql.push('(');
                self.query(query)?;
                self.push(") AS ");
                self.ident(alias);
            }
        }
        Ok(())
    }

    fn selection(&mut self, selection: &Selection<Value<DB>>) -> Result {
        self.expr(&selection.expr)?;
        if let Some(alias) = &selection.alias {
            self.push(" AS ");
            self.ident(alias);
        }
        Ok(())
    }

    fn filter(&mut self, keyword: &str, conditions: &[Condition<Value<DB>>]) -> Result {
        if conditions.is_empty() {
            return Ok(());
        }
        self.push(keyword);
        if let [only] = conditions {
            return self.condition(only);
        }
        for (i, condition) in conditions.iter().enumerate() {
            if i > 0 {
                self.push(" AND ");
            }
            self.nested(condition)?;
        }
        Ok(())
    }

    fn order_by(&mut self, order: &[Order<Value<DB>>]) -> Result {
        if order.is_empty() {
            return Ok(());
        }
        self.push(" ORDER BY ");
        self.list(order, |c, order| {
            c.expr(&order.expr)?;
            if order.descending {
                c.push(" DESC");
            }
            Ok(())
        })
    }

    fn limit_offset(&mut self, limit: Option<u64>, offset: Option<u64>) {
        match (limit, offset) {
            (Some(limit), offset) => {
                self.push(" LIMIT ");
                self.push(&limit.to_string());
                if let Some(offset) = offset {
                    self.push(" OFFSET ");
                    self.push(&offset.to_string());
                }
            }
            // MySQL and SQLite need a limit for an offset.
            (None, Some(offset)) => {
                self.push(match self.dialect {
                    Dialect::Postgres => " OFFSET ",
                    Dialect::MySql | Dialect::MariaDb => " LIMIT 18446744073709551615 OFFSET ",
                    Dialect::Sqlite => " LIMIT -1 OFFSET ",
                });
                self.push(&offset.to_string());
            }
            (None, None) => {}
        }
    }

    fn lock(&mut self, lock: &Lock) -> Result {
        // SQLite locks the whole database for a write transaction (decision 0002's
        // `BEGIN IMMEDIATE`) and has no row locks.
        if self.dialect == Dialect::Sqlite {
            return Ok(());
        }
        self.push(match (lock.mode, self.dialect) {
            (LockMode::Update, _) => " FOR UPDATE",
            (LockMode::Share, Dialect::MariaDb) => " LOCK IN SHARE MODE",
            (LockMode::Share, _) => " FOR SHARE",
            (LockMode::NoKeyUpdate, Dialect::Postgres) => " FOR NO KEY UPDATE",
            (LockMode::KeyShare, Dialect::Postgres) => " FOR KEY SHARE",
            (LockMode::NoKeyUpdate, _) => return Err(self.unsupported("FOR NO KEY UPDATE")),
            (LockMode::KeyShare, _) => return Err(self.unsupported("FOR KEY SHARE")),
        });
        if !lock.of.is_empty() {
            if self.dialect == Dialect::MariaDb {
                return Err(self.unsupported("row locks of chosen tables"));
            }
            self.push(" OF ");
            self.list(&lock.of, |c, table| {
                c.ident(table);
                Ok(())
            })?;
        }
        self.push(match lock.wait {
            LockWait::Wait => "",
            LockWait::NoWait => " NOWAIT",
            LockWait::SkipLocked => " SKIP LOCKED",
        });
        Ok(())
    }

    /// The text a Postgres full-text search reads: one column, or several joined by spaces. The
    /// schema builder's full-text index writes the same expression (`sql::ddl`), so keep them
    /// alike.
    fn search_document(&mut self, search: &TextSearch<Value<DB>>, language: &str) -> Result {
        self.push("to_tsvector(");
        self.literal(language);
        self.push(", ");
        match search.columns.as_slice() {
            [column] => self.expr(column)?,
            columns => {
                for (i, column) in columns.iter().enumerate() {
                    if i > 0 {
                        self.push(" || ' ' || ");
                    }
                    self.push("coalesce(");
                    self.expr(column)?;
                    self.push(", '')");
                }
            }
        }
        self.sql.push(')');
        Ok(())
    }

    /// A full-text search: the match condition, or its relevance score when `rank`.
    fn search(&mut self, search: &TextSearch<Value<DB>>, rank: bool) -> Result {
        if search.columns.is_empty() {
            return Err(CompileError::Invalid("a full-text search needs a column"));
        }
        match self.dialect {
            Dialect::Postgres => {
                let language = search.language.as_deref().unwrap_or("english");
                if language.is_empty() || !language.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    return Err(CompileError::Invalid(
                        "a text search language is a configuration name, such as `english`",
                    ));
                }
                let function = match search.mode {
                    SearchMode::Natural => "plainto_tsquery(",
                    SearchMode::Websearch => "websearch_to_tsquery(",
                    SearchMode::Phrase => "phraseto_tsquery(",
                    SearchMode::Boolean => return Err(self.unsupported("boolean-mode full-text search")),
                    SearchMode::Expanded => return Err(self.unsupported("full-text search with query expansion")),
                };
                if rank {
                    self.push("ts_rank(");
                    self.search_document(search, language)?;
                    self.push(", ");
                } else {
                    self.search_document(search, language)?;
                    self.push(" @@ ");
                }
                self.push(function);
                self.literal(language);
                self.push(", ");
                self.expr(&search.terms)?;
                self.sql.push(')');
                if rank {
                    self.sql.push(')');
                }
            }
            Dialect::MySql | Dialect::MariaDb => {
                if search.language.is_some() {
                    return Err(self.unsupported("full-text search languages"));
                }
                let mode = match search.mode {
                    SearchMode::Natural => "",
                    SearchMode::Boolean => " IN BOOLEAN MODE",
                    SearchMode::Expanded => " WITH QUERY EXPANSION",
                    SearchMode::Websearch => return Err(self.unsupported("web search syntax")),
                    SearchMode::Phrase => return Err(self.unsupported("phrase full-text search")),
                };
                self.push("MATCH (");
                self.list(&search.columns, |c, column| c.expr(column))?;
                self.push(") AGAINST (");
                self.expr(&search.terms)?;
                self.push(mode);
                self.sql.push(')');
            }
            Dialect::Sqlite => return Err(self.unsupported("full-text search")),
        }
        Ok(())
    }

    fn select(&mut self, select: &Select<Value<DB>>) -> Result {
        self.push("SELECT ");
        match &select.distinct {
            Distinct::No => {}
            Distinct::Rows => self.push("DISTINCT "),
            Distinct::On(exprs) if self.dialect == Dialect::Postgres => {
                self.push("DISTINCT ON (");
                self.list(exprs, |c, expr| c.expr(expr))?;
                self.push(") ");
            }
            Distinct::On(_) => return Err(self.unsupported("DISTINCT ON")),
        }
        if select.columns.is_empty() {
            self.sql.push('*');
        } else {
            self.list(&select.columns, |c, selection| c.selection(selection))?;
        }
        if let Some(from) = &select.from {
            self.push(" FROM ");
            self.source(from)?;
            if let Source::Table(_) = from {
                self.index_hints(&select.index_hints);
            }
        }
        for join in &select.joins {
            self.push(match join.kind {
                JoinKind::Inner => " INNER JOIN ",
                JoinKind::Left => " LEFT JOIN ",
                JoinKind::Right => " RIGHT JOIN ",
                JoinKind::Cross => " CROSS JOIN ",
            });
            self.source(&join.source)?;
            match (&join.on, join.kind) {
                (Some(_), JoinKind::Cross) => return Err(CompileError::Invalid("a cross join has no condition")),
                (Some(on), _) => {
                    self.push(" ON ");
                    self.condition(on)?;
                }
                (None, JoinKind::Cross) => {}
                (None, _) => return Err(CompileError::Invalid("a join needs a condition")),
            }
        }
        self.filter(" WHERE ", &select.filter)?;
        if !select.group_by.is_empty() {
            self.push(" GROUP BY ");
            self.list(&select.group_by, |c, expr| c.expr(expr))?;
        }
        self.filter(" HAVING ", &select.having)?;
        self.order_by(&select.order_by)?;
        self.limit_offset(select.limit, select.offset);
        if let Some(lock) = &select.lock {
            self.lock(lock)?;
        }
        Ok(())
    }

    fn union_member(&mut self, select: &Select<Value<DB>>) -> Result {
        if self.dialect != Dialect::Sqlite {
            self.sql.push('(');
            self.select(select)?;
            self.sql.push(')');
        } else if select.has_row_clauses() {
            // SQLite allows neither parentheses nor ordering and limits on a member.
            self.push("SELECT * FROM (");
            self.select(select)?;
            self.sql.push(')');
        } else {
            self.select(select)?;
        }
        Ok(())
    }

    fn union(&mut self, union: &Union<Value<DB>>) -> Result {
        self.union_member(&union.first)?;
        for (all, select) in &union.rest {
            self.push(if *all { " UNION ALL " } else { " UNION " });
            self.union_member(select)?;
        }
        self.order_by(&union.order_by)?;
        self.limit_offset(union.limit, union.offset);
        Ok(())
    }

    // Writes.

    fn returning(&mut self, returning: &[Selection<Value<DB>>], update: bool) -> Result {
        if returning.is_empty() {
            return Ok(());
        }
        match self.dialect {
            Dialect::Postgres | Dialect::Sqlite => {}
            // MariaDB returns rows from `INSERT` and `DELETE` only.
            Dialect::MariaDb if !update => {}
            Dialect::MariaDb => return Err(self.unsupported("RETURNING on UPDATE")),
            Dialect::MySql => return Err(self.unsupported("RETURNING")),
        }
        self.push(" RETURNING ");
        self.list(returning, |c, selection| c.selection(selection))
    }

    fn insert(&mut self, insert: &Insert<Value<DB>>) -> Result {
        let mysql_ignore = self.mysql()
            && matches!(&insert.conflict, Some(conflict) if conflict.target.is_empty()
                && matches!(conflict.action, ConflictAction::Ignore));
        let replace = matches!(&insert.conflict, Some(conflict) if matches!(conflict.action, ConflictAction::Replace));
        self.push(match self.dialect {
            _ if mysql_ignore => "INSERT IGNORE INTO ",
            Dialect::MySql | Dialect::MariaDb if replace => "REPLACE INTO ",
            Dialect::Sqlite if replace => "INSERT OR REPLACE INTO ",
            Dialect::Postgres if replace => return Err(self.unsupported("INSERT OR REPLACE")),
            _ => "INSERT INTO ",
        });
        // An insert's table takes no alias.
        self.table(&Table {
            alias: None,
            ..insert.table.clone()
        });
        if !insert.columns.is_empty() {
            self.push(" (");
            self.list(&insert.columns, |c, column| {
                c.ident(column);
                Ok(())
            })?;
            self.sql.push(')');
        }
        match &insert.source {
            InsertSource::Values(rows) => {
                if rows.is_empty() {
                    return Err(CompileError::Invalid("an insert needs at least one row"));
                }
                if rows.iter().any(|row| row.len() != insert.columns.len()) {
                    return Err(CompileError::Invalid("an inserted row has a value per column"));
                }
                self.push(" VALUES ");
                self.list(rows, |c, row| {
                    c.sql.push('(');
                    c.list(row, |c, value| c.expr(value))?;
                    c.sql.push(')');
                    Ok(())
                })?;
            }
            InsertSource::Defaults => {
                if !insert.columns.is_empty() {
                    return Err(CompileError::Invalid("an insert of defaults names no columns"));
                }
                self.push(if self.mysql() {
                    " () VALUES ()"
                } else {
                    " DEFAULT VALUES"
                });
            }
            InsertSource::Query(query) => {
                self.sql.push(' ');
                self.query(query)?;
            }
        }
        if let Some(conflict) = &insert.conflict {
            let target = |c: &mut Self| -> Result {
                c.push(" (");
                c.list(&conflict.target, |c, column| {
                    c.ident(column);
                    Ok(())
                })?;
                c.sql.push(')');
                Ok(())
            };
            match (&conflict.action, self.mysql()) {
                (ConflictAction::Ignore, false) => {
                    self.push(" ON CONFLICT");
                    if !conflict.target.is_empty() {
                        target(self)?;
                    }
                    self.push(" DO NOTHING");
                }
                (ConflictAction::Update(set), false) => {
                    if conflict.target.is_empty() {
                        return Err(CompileError::Invalid(
                            "an upsert needs its unique columns on this database",
                        ));
                    }
                    self.push(" ON CONFLICT");
                    target(self)?;
                    self.push(" DO UPDATE SET ");
                    self.assignments(set)?;
                }
                (ConflictAction::Ignore, true) if mysql_ignore => {}
                // A no-op update ignores the duplicate without `INSERT IGNORE`'s demotion of other
                // errors to warnings.
                (ConflictAction::Ignore, true) => {
                    self.push(" ON DUPLICATE KEY UPDATE ");
                    self.ident(&conflict.target[0]);
                    self.push(" = ");
                    self.ident(&conflict.target[0]);
                }
                (ConflictAction::Update(set), true) => {
                    self.push(" ON DUPLICATE KEY UPDATE ");
                    self.assignments(set)?;
                }
                (ConflictAction::Replace, _) => {}
            }
        }
        self.returning(&insert.returning, false)
    }

    fn update(&mut self, update: &Update<Value<DB>>) -> Result {
        self.push("UPDATE ");
        self.table(&update.table);
        self.index_hints(&update.index_hints);
        self.push(" SET ");
        self.assignments(&update.set)?;
        self.filter(" WHERE ", &update.filter)?;
        self.returning(&update.returning, true)
    }

    /// `TRUNCATE` on Postgres and MySQL; SQLite has none, so a `DELETE` of every row.
    fn truncate(&mut self, table: &Table) {
        self.push(if self.dialect == Dialect::Sqlite {
            "DELETE FROM "
        } else {
            "TRUNCATE TABLE "
        });
        self.table(table);
    }

    fn delete(&mut self, delete: &Delete<Value<DB>>) -> Result {
        self.push("DELETE FROM ");
        self.table(&delete.table);
        self.filter(" WHERE ", &delete.filter)?;
        self.returning(&delete.returning, false)
    }

    /// `SET` assignments. Assignments into one JSON column are merged into one, since Postgres
    /// allows a column to be assigned only once.
    fn assignments(&mut self, set: &[Assignment<Value<DB>>]) -> Result {
        if set.is_empty() {
            return Err(CompileError::Invalid("an update sets at least one column"));
        }
        let mut groups: Vec<(&Name, Vec<&Assignment<Value<DB>>>)> = Vec::new();
        for assignment in set {
            match groups.iter_mut().find(|(column, _)| **column == assignment.column) {
                Some((_, group)) => group.push(assignment),
                None => groups.push((&assignment.column, vec![assignment])),
            }
        }
        for (i, (column, group)) in groups.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            let json = group.iter().filter(|a| !a.path.is_empty()).count();
            match (json, group.as_slice()) {
                (0, [only]) => {
                    self.ident(column);
                    self.push(" = ");
                    self.expr(&only.value)?;
                }
                (0, _) => return Err(CompileError::Invalid("a column is assigned twice")),
                (n, _) if n != group.len() => {
                    return Err(CompileError::Invalid(
                        "a column is assigned both whole and by JSON path",
                    ));
                }
                _ => self.json_set(column, group)?,
            }
        }
        Ok(())
    }

    fn json_set(&mut self, column: &str, group: &[&Assignment<Value<DB>>]) -> Result {
        self.ident(column);
        self.push(" = ");
        match self.dialect {
            Dialect::Postgres => {
                for _ in group {
                    self.push("jsonb_set(");
                }
                self.push("CAST(");
                self.ident(column);
                self.push(" AS jsonb)");
                for assignment in group {
                    self.push(", ");
                    self.literal(&Self::pg_path(&assignment.path));
                    self.push(", to_jsonb(");
                    self.expr(&assignment.value)?;
                    // `to_jsonb` takes any type, so an untyped string needs one.
                    if matches!(&assignment.value, Expr::Value(value) if value.is_untyped()) {
                        self.push("::text");
                    }
                    self.push("))");
                }
            }
            Dialect::MySql | Dialect::MariaDb | Dialect::Sqlite => {
                self.push(if self.mysql() { "JSON_SET(" } else { "json_set(" });
                self.ident(column);
                for assignment in group {
                    self.push(", ");
                    self.literal(&Self::json_path(&assignment.path));
                    self.push(", ");
                    self.expr(&assignment.value)?;
                }
                self.sql.push(')');
            }
        }
        Ok(())
    }
}

/// The `LIKE` pattern for `pattern`, escaping literal text with backslashes.
pub(super) fn like_pattern(pattern: &LikePattern) -> String {
    fn escape(text: &str) -> String {
        let mut out = String::with_capacity(text.len() + 2);
        for c in text.chars() {
            if matches!(c, '\\' | '%' | '_') {
                out.push('\\');
            }
            out.push(c);
        }
        out
    }

    match pattern.kind {
        LikeKind::Pattern => pattern.text.clone(),
        LikeKind::Prefix => format!("{}%", escape(&pattern.text)),
        LikeKind::Suffix => format!("%{}", escape(&pattern.text)),
        LikeKind::Contains => format!("%{}%", escape(&pattern.text)),
    }
}

/// Writes `name` as a quoted identifier.
pub(crate) fn push_ident(sql: &mut String, name: &str, dialect: Dialect) {
    let quote = if dialect.is_mysql_family() { '`' } else { '"' };
    sql.push(quote);
    for c in name.chars() {
        if c == quote {
            sql.push(quote);
        }
        sql.push(c);
    }
    sql.push(quote);
}

/// Writes `text` as a string literal.
pub(crate) fn push_literal(sql: &mut String, text: &str, dialect: Dialect) {
    sql.push('\'');
    for c in text.chars() {
        match c {
            '\'' => sql.push_str("''"),
            // MySQL treats backslashes in literals as escapes.
            '\\' if dialect.is_mysql_family() => sql.push_str("\\\\"),
            c => sql.push(c),
        }
    }
    sql.push('\'');
}

/// Translates a `LIKE` pattern (with `\` escapes) into SQLite's `GLOB` syntax.
pub(super) fn like_to_glob(pattern: &str) -> String {
    fn literal(out: &mut String, c: char) {
        if matches!(c, '*' | '?' | '[') {
            out.push('[');
            out.push(c);
            out.push(']');
        } else {
            out.push(c);
        }
    }

    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => literal(&mut out, chars.next().unwrap_or('\\')),
            '%' => out.push('*'),
            '_' => out.push('?'),
            c => literal(&mut out, c),
        }
    }
    out
}
