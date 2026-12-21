//! Reading tables' definitions from the database's catalog.

use samavaya_db::Arguments;
use samavaya_db::any::{Any, AnyConnection, AnyRow};

use super::blueprint::{IntoColumns, IntoKeyName, KeyName};
use super::{Schema, sqlite};
use crate::backend::Dialect;
use crate::backend::sealed::Sealed;
use crate::db::listener::Binding;
use crate::error::Result;
use crate::query::parse_table;
use crate::sql::Compiled;
use crate::sql::ast::ddl::{ForeignAction, Generated};

/// A column of a table, as the database describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ColumnInfo {
    /// The column's name.
    pub name: String,
    /// The type's name, lowercase and without arguments, as the database calls it: `int8` or
    /// `varchar` on Postgres, `bigint` or `varchar` on MySQL, the declared type on SQLite.
    pub type_name: String,
    /// The full type, with its arguments: `character varying(255)`, `varchar(255)`.
    pub full_type: String,
    /// Whether the column accepts `NULL`.
    pub nullable: bool,
    /// The default, as SQL in the database's own spelling.
    pub default: Option<String>,
    /// Whether the database generates the column's values: an identity or serial column on
    /// Postgres, `AUTO_INCREMENT` on MySQL, a rowid key on SQLite.
    pub auto_increment: bool,
    /// The column's comment; always `None` on SQLite.
    pub comment: Option<String>,
    /// For a generated column, its expression, in the database's own spelling, and whether it is
    /// stored. Its `default` is then `None`.
    pub generated: Option<Generated>,
    /// The column's collation: on Postgres and SQLite only one the column declares, and on MySQL
    /// any text column's.
    pub collation: Option<String>,
}

/// An index of a table, including its primary key.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct IndexInfo {
    /// The index's name. MySQL calls every primary key `PRIMARY`; on SQLite, a primary key on
    /// a rowid column is `primary`, and indexes of constraints are `sqlite_autoindex_..`.
    pub name: String,
    /// The indexed columns, in order; expressions are left out.
    pub columns: Vec<String>,
    /// Whether the index is unique.
    pub unique: bool,
    /// Whether the index is the primary key.
    pub primary: bool,
    /// Whether the index is a full-text index: `FULLTEXT` on MySQL, and on Postgres an index on
    /// `to_tsvector(..)`, whose `columns` are then empty.
    pub full_text: bool,
}

/// A foreign key of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ForeignKeyInfo {
    /// The key's name; `None` for an unnamed key on SQLite.
    pub name: Option<String>,
    /// The key's columns, in order.
    pub columns: Vec<String>,
    /// The referenced table's schema (Postgres) or database (MySQL).
    pub foreign_schema: Option<String>,
    /// The referenced table.
    pub foreign_table: String,
    /// The referenced columns; empty on SQLite when the key references the primary key
    /// implicitly.
    pub foreign_columns: Vec<String>,
    /// What happens to the row when the referenced key changes.
    pub on_update: ForeignAction,
    /// What happens to the row when the referenced row is deleted.
    pub on_delete: ForeignAction,
}

impl Schema {
    /// Runs `sql`, built for the connection's dialect, with its `$n` parameters bound to
    /// `params`, and returns its rows.
    async fn rows(&self, build: impl Fn(Dialect) -> (String, Vec<String>)) -> Result<(Dialect, Vec<AnyRow>)> {
        self.on
            .run(async |conn| {
                let dialect = Any::dialect(conn);
                let (sql, params) = build(dialect);
                let rows = query(conn, dialect, &sql, &params).await?;
                Ok((dialect, rows))
            })
            .await
    }

    /// The names of the tables in the current schema (Postgres), database (MySQL) or main
    /// database (SQLite).
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn tables(&self) -> Result<Vec<String>> {
        self.tables_in(None).await
    }

    async fn tables_in(&self, schema: Option<&str>) -> Result<Vec<String>> {
        let (_, rows) = self
            .rows(|dialect| {
                let mut params = Vec::new();
                let schema = Self::schema_param(dialect, schema, &mut params);
                let sql = match dialect {
                    Dialect::Postgres => format!(
                        "SELECT c.relname::text AS name FROM pg_class c \
                         JOIN pg_namespace n ON n.oid = c.relnamespace \
                         WHERE c.relkind IN ('r', 'p') AND n.nspname = {schema} ORDER BY c.relname"
                    ),
                    Dialect::MySql | Dialect::MariaDb => format!(
                        "SELECT table_name AS name FROM information_schema.tables \
                         WHERE table_schema = {schema} AND table_type = 'BASE TABLE' ORDER BY table_name"
                    ),
                    Dialect::Sqlite => format!(
                        "SELECT name FROM {schema}.sqlite_master WHERE type = 'table' \
                         AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name"
                    ),
                };
                (sql, params)
            })
            .await?;
        rows.iter().map(|row| text(row, "name")).collect()
    }

    /// The SQL naming the schema to look in: a parameter if `schema` is given, the connection's
    /// current one otherwise. SQLite's is a quoted name, which can't be a parameter.
    fn schema_param(dialect: Dialect, schema: Option<&str>, params: &mut Vec<String>) -> String {
        match (dialect, schema) {
            (Dialect::Sqlite, schema) => {
                let mut sql = String::new();
                crate::sql::push_ident(&mut sql, schema.unwrap_or("main"), dialect);
                sql
            }
            (_, Some(schema)) => {
                params.push(schema.to_owned());
                format!("${}", params.len())
            }
            (Dialect::Postgres, None) => "current_schema()".into(),
            (_, None) => "DATABASE()".into(),
        }
    }

    /// Whether the table `table` exists.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn has_table(&self, table: &str) -> Result<bool> {
        let table = parse_table(table);
        let tables = self.tables_in(table.schema.as_deref()).await?;
        Ok(tables.iter().any(|name| name.eq_ignore_ascii_case(&table.name)))
    }

    /// Whether the table `table` has the column `column`.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        self.has_columns(table, column).await
    }

    /// Whether the table `table` has every column of `columns`.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn has_columns(&self, table: &str, columns: impl IntoColumns) -> Result<bool> {
        let present = self.column_names(table).await?;
        Ok(columns
            .into_columns()
            .iter()
            .all(|column| present.iter().any(|name| name.eq_ignore_ascii_case(column))))
    }

    /// Whether the table `table` has the index `index`, given its name or its columns.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn has_index(&self, table: &str, index: impl IntoKeyName) -> Result<bool> {
        let indexes = self.indexes(table).await?;
        Ok(match index.into_key_name() {
            KeyName::Name(name) => indexes.iter().any(|index| index.name.eq_ignore_ascii_case(&name)),
            KeyName::Columns(columns) => indexes.iter().any(|index| {
                index.columns.len() == columns.len()
                    && index
                        .columns
                        .iter()
                        .zip(&columns)
                        .all(|(a, b)| a.eq_ignore_ascii_case(b))
            }),
        })
    }

    /// The names of the columns of the table `table`, in order.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn column_names(&self, table: &str) -> Result<Vec<String>> {
        Ok(self.columns(table).await?.into_iter().map(|c| c.name).collect())
    }

    /// The columns of the table `table`, in order; empty if there is no such table.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn columns(&self, table: &str) -> Result<Vec<ColumnInfo>> {
        let table = parse_table(table);
        let (dialect, rows) = self
            .rows(|dialect| {
                let mut params = vec![table.name.to_string()];
                let schema = Self::schema_param(dialect, table.schema.as_deref(), &mut params);
                let sql = match dialect {
                    Dialect::Postgres => format!(
                        "SELECT a.attname::text AS name, t.typname::text AS type_name, \
                         format_type(a.atttypid, a.atttypmod) AS full_type, NOT a.attnotnull AS nullable, \
                         pg_get_expr(d.adbin, d.adrelid) AS \"default\", \
                         (a.attidentity IN ('a', 'd') \
                          OR COALESCE(pg_get_expr(d.adbin, d.adrelid), '') LIKE 'nextval(%') AS auto_increment, \
                         col_description(c.oid, a.attnum) AS comment, a.attgenerated::text AS generated, \
                         CASE WHEN a.attcollation <> t.typcollation THEN \
                          (SELECT collname::text FROM pg_collation WHERE oid = a.attcollation) END AS collation \
                         FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid \
                         JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_type t ON t.oid = a.atttypid \
                         LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                         WHERE c.relname = $1 AND n.nspname = {schema} AND a.attnum > 0 AND NOT a.attisdropped \
                         ORDER BY a.attnum"
                    ),
                    Dialect::MySql | Dialect::MariaDb => format!(
                        "SELECT column_name AS name, data_type AS type_name, column_type AS full_type, \
                         CASE WHEN is_nullable = 'YES' THEN 1 ELSE 0 END AS nullable, \
                         column_default AS `default`, \
                         CASE WHEN extra LIKE '%auto_increment%' THEN 1 ELSE 0 END AS auto_increment, \
                         column_comment AS comment, extra AS extra, generation_expression AS generation, \
                         collation_name AS collation \
                         FROM information_schema.columns WHERE table_name = $1 AND table_schema = {schema} \
                         ORDER BY ordinal_position"
                    ),
                    Dialect::Sqlite => format!(
                        "SELECT name, type, \"notnull\", dflt_value, pk, hidden, \
                         (SELECT COUNT(*) FROM pragma_table_xinfo($1, '{0}') WHERE pk > 0) AS keys, \
                         (SELECT sql FROM {1}.sqlite_master WHERE type = 'table' AND name = $1) AS \"sql\" \
                         FROM pragma_table_xinfo($1, '{0}') WHERE hidden != 1 ORDER BY cid",
                        sqlite_schema(&schema),
                        schema,
                    ),
                };
                (sql, params)
            })
            .await?;

        rows.iter()
            .map(|row| {
                if dialect == Dialect::Sqlite {
                    let full_type = text(row, "type")?.to_lowercase();
                    let type_name = full_type.split('(').next().unwrap_or_default().trim().to_owned();
                    let rowid = get_i64(row, "pk")? == 1 && get_i64(row, "keys")? == 1 && type_name == "integer";
                    let name = text(row, "name")?;
                    // Hidden columns 2 and 3 are virtual and stored generated columns.
                    let hidden = get_i64(row, "hidden")?;
                    let generated = match hidden {
                        2 | 3 => Some(Generated {
                            expression: optional_text(row, "sql")?
                                .and_then(|sql| sqlite::generated_expression(&sql, &name))
                                .unwrap_or_default(),
                            stored: hidden == 3,
                        }),
                        _ => None,
                    };
                    let collation = optional_text(row, "sql")?.and_then(|sql| sqlite::column_collation(&sql, &name));
                    return Ok(ColumnInfo {
                        name,
                        type_name,
                        full_type,
                        nullable: get_i64(row, "notnull")? == 0,
                        default: optional_text(row, "dflt_value")?,
                        auto_increment: rowid,
                        comment: None,
                        generated,
                        collation,
                    });
                }
                let mut default = optional_text(row, "default")?;
                // MariaDB reports a column without a default as defaulting to `NULL`.
                if dialect == Dialect::MariaDb && default.as_deref() == Some("NULL") {
                    default = None;
                }
                let generated = if dialect == Dialect::Postgres {
                    match optional_text(row, "generated")?.as_deref() {
                        // Postgres keeps the expression where defaults go.
                        Some(kind @ ("s" | "v")) => Some(Generated {
                            expression: default.take().unwrap_or_default(),
                            stored: kind == "s",
                        }),
                        _ => None,
                    }
                } else {
                    let extra = optional_text(row, "extra")?.unwrap_or_default().to_ascii_uppercase();
                    match optional_text(row, "generation")?.filter(|g| !g.is_empty()) {
                        Some(expression) if extra.contains("GENERATED") => {
                            default = None;
                            Some(Generated {
                                expression,
                                stored: extra.contains("STORED") || extra.contains("PERSISTENT"),
                            })
                        }
                        _ => None,
                    }
                };
                Ok(ColumnInfo {
                    name: text(row, "name")?,
                    type_name: text(row, "type_name")?.to_lowercase(),
                    full_type: text(row, "full_type")?.to_lowercase(),
                    nullable: flag(row, "nullable", dialect)?,
                    default,
                    auto_increment: flag(row, "auto_increment", dialect)?,
                    comment: optional_text(row, "comment")?.filter(|c| !c.is_empty()),
                    generated,
                    collation: optional_text(row, "collation")?,
                })
            })
            .collect()
    }

    /// The indexes of the table `table`, including its primary key.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn indexes(&self, table: &str) -> Result<Vec<IndexInfo>> {
        let table = parse_table(table);
        let (dialect, rows) = self
            .rows(|dialect| {
                let mut params = vec![table.name.to_string()];
                let schema = Self::schema_param(dialect, table.schema.as_deref(), &mut params);
                let sql = match dialect {
                    Dialect::Postgres => format!(
                        "SELECT ic.relname::text AS name, array_to_string(ARRAY(\
                         SELECT a.attname::text FROM unnest(i.indkey::int2[]) WITH ORDINALITY AS k(attnum, ord) \
                         JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum ORDER BY k.ord\
                         ), ',') AS columns, i.indisunique AS \"unique\", i.indisprimary AS \"primary\", \
                         pg_get_indexdef(i.indexrelid) LIKE '%to_tsvector(%' AS full_text \
                         FROM pg_index i JOIN pg_class tc ON tc.oid = i.indrelid \
                         JOIN pg_namespace n ON n.oid = tc.relnamespace JOIN pg_class ic ON ic.oid = i.indexrelid \
                         WHERE tc.relname = $1 AND n.nspname = {schema} ORDER BY ic.relname"
                    ),
                    Dialect::MySql | Dialect::MariaDb => format!(
                        "SELECT index_name AS name, \
                         GROUP_CONCAT(column_name ORDER BY seq_in_index SEPARATOR ',') AS columns, \
                         CASE WHEN MIN(non_unique) = 0 THEN 1 ELSE 0 END AS `unique`, \
                         CASE WHEN index_name = 'PRIMARY' THEN 1 ELSE 0 END AS `primary`, \
                         CASE WHEN MIN(index_type) = 'FULLTEXT' THEN 1 ELSE 0 END AS full_text \
                         FROM information_schema.statistics WHERE table_name = $1 AND table_schema = {schema} \
                         GROUP BY index_name ORDER BY index_name"
                    ),
                    Dialect::Sqlite => format!(
                        "SELECT il.name AS name, il.\"unique\" AS \"unique\", \
                         CASE WHEN il.origin = 'pk' THEN 1 ELSE 0 END AS \"primary\", \
                         (SELECT group_concat(ii.name, ',') FROM \
                          (SELECT name FROM pragma_index_info(il.name, '{0}') ORDER BY seqno) ii) AS columns \
                         FROM pragma_index_list($1, '{0}') il ORDER BY il.name",
                        sqlite_schema(&schema),
                    ),
                };
                (sql, params)
            })
            .await?;

        let mut indexes = rows
            .iter()
            .map(|row| {
                Ok(IndexInfo {
                    name: text(row, "name")?,
                    columns: split(optional_text(row, "columns")?),
                    unique: flag(row, "unique", dialect)?,
                    primary: flag(row, "primary", dialect)?,
                    full_text: dialect != Dialect::Sqlite && flag(row, "full_text", dialect)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        // A primary key on SQLite's rowid has no index of its own.
        if dialect == Dialect::Sqlite && !indexes.iter().any(|index| index.primary) {
            let mut columns: Vec<(i64, String)> = Vec::new();
            for column in self.sqlite_key(&table).await? {
                columns.push(column);
            }
            if !columns.is_empty() {
                columns.sort();
                indexes.push(IndexInfo {
                    name: "primary".into(),
                    columns: columns.into_iter().map(|(_, name)| name).collect(),
                    unique: true,
                    primary: true,
                    full_text: false,
                });
            }
        }
        Ok(indexes)
    }

    /// The primary key columns of a SQLite table, with their positions in the key.
    async fn sqlite_key(&self, table: &crate::sql::ast::Table) -> Result<Vec<(i64, String)>> {
        let (_, rows) = self
            .rows(|dialect| {
                let schema = Self::schema_param(dialect, table.schema.as_deref(), &mut Vec::new());
                (
                    format!(
                        "SELECT pk, name FROM pragma_table_info($1, '{}') WHERE pk > 0",
                        sqlite_schema(&schema)
                    ),
                    vec![table.name.to_string()],
                )
            })
            .await?;
        rows.iter()
            .map(|row| Ok((get_i64(row, "pk")?, text(row, "name")?)))
            .collect()
    }

    /// The foreign keys of the table `table`.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn foreign_keys(&self, table: &str) -> Result<Vec<ForeignKeyInfo>> {
        let table = parse_table(table);
        let (dialect, rows) = self
            .rows(|dialect| {
                let mut params = vec![table.name.to_string()];
                let schema = Self::schema_param(dialect, table.schema.as_deref(), &mut params);
                let sql = match dialect {
                    Dialect::Postgres => format!(
                        "SELECT c.conname::text AS name, array_to_string(ARRAY(\
                         SELECT a.attname::text FROM unnest(c.conkey) WITH ORDINALITY AS k(attnum, ord) \
                         JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum ORDER BY k.ord\
                         ), ',') AS columns, fn.nspname::text AS foreign_schema, \
                         ft.relname::text AS foreign_table, array_to_string(ARRAY(\
                         SELECT a.attname::text FROM unnest(c.confkey) WITH ORDINALITY AS k(attnum, ord) \
                         JOIN pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.attnum ORDER BY k.ord\
                         ), ',') AS foreign_columns, \
                         c.confupdtype::text AS on_update, c.confdeltype::text AS on_delete \
                         FROM pg_constraint c JOIN pg_class t ON t.oid = c.conrelid \
                         JOIN pg_namespace n ON n.oid = t.relnamespace JOIN pg_class ft ON ft.oid = c.confrelid \
                         JOIN pg_namespace fn ON fn.oid = ft.relnamespace \
                         WHERE c.contype = 'f' AND t.relname = $1 AND n.nspname = {schema} ORDER BY c.conname"
                    ),
                    Dialect::MySql | Dialect::MariaDb => format!(
                        "SELECT kc.constraint_name AS name, \
                         GROUP_CONCAT(kc.column_name ORDER BY kc.ordinal_position SEPARATOR ',') AS columns, \
                         kc.referenced_table_schema AS foreign_schema, kc.referenced_table_name AS foreign_table, \
                         GROUP_CONCAT(kc.referenced_column_name ORDER BY kc.ordinal_position SEPARATOR ',') \
                         AS foreign_columns, rc.update_rule AS on_update, rc.delete_rule AS on_delete \
                         FROM information_schema.key_column_usage kc \
                         JOIN information_schema.referential_constraints rc \
                         ON rc.constraint_schema = kc.table_schema AND rc.constraint_name = kc.constraint_name \
                         AND rc.table_name = kc.table_name \
                         WHERE kc.table_name = $1 AND kc.table_schema = {schema} \
                         AND kc.referenced_table_name IS NOT NULL \
                         GROUP BY kc.constraint_name, kc.referenced_table_schema, kc.referenced_table_name, \
                         rc.update_rule, rc.delete_rule ORDER BY kc.constraint_name"
                    ),
                    Dialect::Sqlite => format!(
                        "SELECT f.id AS id, f.\"table\" AS foreign_table, f.\"from\" AS \"from\", f.\"to\" AS \"to\", \
                         f.on_update AS on_update, f.on_delete AS on_delete, \
                         (SELECT sql FROM {schema}.sqlite_master WHERE type = 'table' AND name = $1) AS \"sql\" \
                         FROM pragma_foreign_key_list($1, '{}') f ORDER BY f.id, f.seq",
                        sqlite_schema(&schema),
                    ),
                };
                (sql, params)
            })
            .await?;

        if dialect != Dialect::Sqlite {
            return rows
                .iter()
                .map(|row| {
                    Ok(ForeignKeyInfo {
                        name: Some(text(row, "name")?),
                        columns: split(optional_text(row, "columns")?),
                        foreign_schema: optional_text(row, "foreign_schema")?,
                        foreign_table: text(row, "foreign_table")?,
                        foreign_columns: split(optional_text(row, "foreign_columns")?),
                        on_update: action(&text(row, "on_update")?),
                        on_delete: action(&text(row, "on_delete")?),
                    })
                })
                .collect();
        }

        // SQLite lists a key's columns one row each, and keeps its name only in the table's SQL.
        let names = match rows.first() {
            Some(row) => sqlite::foreign_key_names(&optional_text(row, "sql")?.unwrap_or_default()),
            None => Vec::new(),
        };
        let mut keys: Vec<(i64, ForeignKeyInfo)> = Vec::new();
        for row in &rows {
            let id = get_i64(row, "id")?;
            if keys.last().is_none_or(|(last, _)| *last != id) {
                keys.push((
                    id,
                    ForeignKeyInfo {
                        name: None,
                        columns: Vec::new(),
                        foreign_schema: None,
                        foreign_table: text(row, "foreign_table")?,
                        foreign_columns: Vec::new(),
                        on_update: action(&text(row, "on_update")?),
                        on_delete: action(&text(row, "on_delete")?),
                    },
                ));
            }
            let key = &mut keys.last_mut().expect("just added").1;
            key.columns.push(text(row, "from")?);
            key.foreign_columns.extend(optional_text(row, "to")?);
        }
        let mut keys: Vec<ForeignKeyInfo> = keys.into_iter().map(|(_, key)| key).collect();
        for key in &mut keys {
            key.name = names
                .iter()
                .find(|(columns, _)| same_columns(columns, &key.columns))
                .map(|(_, name)| name.clone());
        }
        // SQLite lists keys newest first.
        keys.reverse();
        Ok(keys)
    }
}

/// Whether two lists name the same columns, in order, ignoring case.
pub(crate) fn same_columns(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// The schema name inside a quoted SQLite identifier, for a string argument.
fn sqlite_schema(quoted: &str) -> String {
    quoted.trim_matches('"').replace("\"\"", "\"").replace('\'', "''")
}

/// Runs `sql` on `conn` with its `$n` parameters bound to `params`, as untyped text.
///
/// Postgres keeps the `$n`; MySQL and SQLite get a `?` for each, bound in order.
pub(crate) async fn query(
    conn: &mut AnyConnection,
    dialect: Dialect,
    sql: &str,
    params: &[String],
) -> Result<Vec<AnyRow>> {
    let mut arguments = Any::arguments(conn);
    let mut text = String::with_capacity(sql.len());
    if dialect == Dialect::Postgres {
        for param in params {
            Any::text(param.clone())
                .bind(&mut arguments)
                .map_err(samavaya_db::Error::Encode)?;
        }
        text.push_str(sql);
    } else {
        let mut rest = sql;
        while let Some(at) = rest.find('$') {
            text.push_str(&rest[..at]);
            let digits = rest[at + 1..].chars().take_while(char::is_ascii_digit).count();
            if digits == 0 {
                text.push('$');
                rest = &rest[at + 1..];
                continue;
            }
            let n: usize = rest[at + 1..at + 1 + digits].parse().expect("digits");
            Any::text(params[n - 1].clone())
                .bind(&mut arguments)
                .map_err(samavaya_db::Error::Encode)?;
            arguments
                .format_placeholder(&mut text)
                .map_err(|e| samavaya_db::Error::Encode(e.into()))?;
            rest = &rest[at + 1 + digits..];
        }
        text.push_str(rest);
    }
    // Every parameter binds as text.
    let bindings = vec![Binding::of::<String>(); samavaya_db::Arguments::len(&arguments)];
    let compiled = Compiled {
        sql: text,
        arguments,
        bindings,
    };
    Ok(Any::fetch_all(conn, compiled).await?)
}

pub(crate) fn text(row: &AnyRow, name: &str) -> Result<String> {
    Ok(Any::get_text(row, name)?)
}

pub(crate) fn optional_text(row: &AnyRow, name: &str) -> Result<Option<String>> {
    Ok(Any::get::<Option<String>>(row, name)?)
}

pub(crate) fn get_i64(row: &AnyRow, name: &str) -> Result<i64> {
    Ok(Any::get_i64(row, name)?)
}

/// A yes-or-no column: a `BOOLEAN` on Postgres, an integer elsewhere.
fn flag(row: &AnyRow, name: &str, dialect: Dialect) -> Result<bool> {
    if dialect == Dialect::Postgres {
        Ok(Any::get::<bool>(row, name)?)
    } else {
        Ok(get_i64(row, name)? != 0)
    }
}

fn split(list: Option<String>) -> Vec<String> {
    match list {
        Some(list) if !list.is_empty() => list.split(',').map(str::to_owned).collect(),
        _ => Vec::new(),
    }
}

/// A foreign key action, from Postgres's one-letter code or the SQL words.
fn action(text: &str) -> ForeignAction {
    match text.to_ascii_uppercase().as_str() {
        "C" | "CASCADE" => ForeignAction::Cascade,
        "R" | "RESTRICT" => ForeignAction::Restrict,
        "N" | "SET NULL" => ForeignAction::SetNull,
        "D" | "SET DEFAULT" => ForeignAction::SetDefault,
        _ => ForeignAction::NoAction,
    }
}
