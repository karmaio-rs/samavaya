//! Compiles schema statements into SQL for a dialect.
//!
//! A statement can take several SQL statements, run in order. SQLite alters little in place, so
//! some of its changes compile to a [`Rebuild`] instead, which the schema builder carries out
//! once it has read the table's definition.

use crate::backend::Dialect;
use crate::sql::CompileError;
use crate::sql::ast::Table;
use crate::sql::ast::ddl::{
    Algorithm, AlterCommand, AlterLock, AlterTable, ColumnDef, ColumnType, Constraint, CreateTable, DefaultValue,
    ForeignAction, ForeignKey, ForeignRef, Key, Position, SchemaStatement,
};
use crate::sql::compile::{push_ident, push_literal};

type Result<T = ()> = std::result::Result<T, CompileError>;

/// One step of a compiled schema statement.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    Sql(String),
    /// SQLite: recreates the table with changes it can't make in place.
    Rebuild(Rebuild),
    /// SQLite: renames an index by recreating it under the new name.
    RenameIndex {
        table: Table,
        from: String,
        to: String,
    },
}

/// Changes to make by recreating a SQLite table, in order.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Rebuild {
    pub table: Table,
    pub changes: Vec<RebuildChange>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RebuildChange {
    /// Adds a column, given its definition's SQL.
    AddColumn {
        name: String,
        sql: String,
    },
    /// Replaces a column's definition.
    ChangeColumn {
        name: String,
        sql: String,
    },
    DropColumn(String),
    /// Adds a primary key, given its table constraint's SQL.
    AddPrimary {
        sql: String,
    },
    DropPrimary,
    /// Adds a foreign key or check, given its table constraint's SQL.
    AddConstraint {
        sql: String,
    },
    /// Drops a foreign key, found by name or by its columns.
    DropForeign {
        name: String,
        columns: Option<Vec<String>>,
    },
    DropCheck(String),
}

/// Compiles `statement` for `dialect`.
/// Time columns without a precision of their own keep `time_precision` fractional digits.
pub(crate) fn compile_schema(statement: &SchemaStatement, dialect: Dialect, time_precision: u8) -> Result<Vec<Step>> {
    let mut c = Ddl {
        dialect,
        time_precision,
        steps: Vec::new(),
        alter_options: String::new(),
    };
    match statement {
        SchemaStatement::Create(create) => c.create(create)?,
        SchemaStatement::Alter(alter) => c.alter(alter)?,
        SchemaStatement::Rename { from, to } => c.rename(from, to),
        SchemaStatement::Drop { table, if_exists } => {
            let mut sql = String::from(if *if_exists {
                "DROP TABLE IF EXISTS "
            } else {
                "DROP TABLE "
            });
            c.table(&mut sql, table);
            c.steps.push(Step::Sql(sql));
        }
    }
    Ok(c.steps)
}

struct Ddl {
    dialect: Dialect,
    /// The fractional digits of time columns that don't set their own.
    time_precision: u8,
    steps: Vec<Step>,
    /// MySQL's `ALGORITHM` and `LOCK` options, appended to each `ALTER TABLE`.
    alter_options: String,
}

/// An `ALTER TABLE` clause, or a statement of its own.
enum Piece {
    /// A clause that changes a column; consecutive ones share an `ALTER TABLE`.
    Column(String),
    /// A clause in an `ALTER TABLE` of its own.
    Clause(String),
    Statement(String),
}

impl Ddl {
    fn mysql(&self) -> bool {
        self.dialect.is_mysql_family()
    }

    fn unsupported(&self, what: &'static str) -> CompileError {
        CompileError::Unsupported {
            what,
            dialect: self.dialect,
        }
    }

    fn ident(&self, sql: &mut String, name: &str) {
        push_ident(sql, name, self.dialect);
    }

    fn table(&self, sql: &mut String, table: &Table) {
        if let Some(schema) = &table.schema {
            self.ident(sql, schema);
            sql.push('.');
        }
        self.ident(sql, &table.name);
    }

    /// An index's name, qualified by its table's schema: Postgres and SQLite keep indexes in the
    /// table's schema.
    fn index_name(&self, sql: &mut String, table: &Table, name: &str) {
        if let Some(schema) = &table.schema {
            self.ident(sql, schema);
            sql.push('.');
        }
        self.ident(sql, name);
    }

    fn columns(&self, sql: &mut String, columns: &[impl AsRef<str>]) {
        sql.push('(');
        for (i, column) in columns.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            self.ident(sql, column.as_ref());
        }
        sql.push(')');
    }

    // Tables.

    fn create(&mut self, create: &CreateTable) -> Result {
        if create.columns.is_empty() {
            return Err(CompileError::Invalid("a table needs at least one column"));
        }
        let primaries = create.columns.iter().filter(|c| c.auto_increment).count()
            + create
                .constraints
                .iter()
                .filter(|c| matches!(c, Constraint::Primary(_)))
                .count();
        if primaries > 1 {
            return Err(CompileError::Invalid("a table has at most one primary key"));
        }

        let table = &create.table;
        let options = &create.options;
        let mut sql = String::from(if options.temporary {
            "CREATE TEMPORARY TABLE "
        } else {
            "CREATE TABLE "
        });
        self.table(&mut sql, table);
        sql.push_str(" (");
        let mut indexes = Vec::new();
        let mut comments = Vec::new();
        for (i, column) in create.columns.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&self.column(table, column, false)?);
            comments.extend(self.comment(table, column, false));
        }
        for constraint in &create.constraints {
            match constraint {
                Constraint::Primary(key) => {
                    sql.push_str(", ");
                    sql.push_str(&self.primary(key));
                }
                Constraint::Foreign(foreign) => {
                    sql.push_str(", ");
                    sql.push_str(&self.foreign(foreign));
                }
                Constraint::Check { name, expression } => {
                    sql.push_str(", ");
                    sql.push_str(&self.check(name, expression));
                }
                Constraint::Unique(key) if self.dialect == Dialect::Postgres => {
                    sql.push_str(", ");
                    sql.push_str(&self.unique_constraint(key));
                }
                Constraint::Unique(key) | Constraint::Index(key) if self.mysql() => {
                    sql.push_str(", ");
                    sql.push_str(if matches!(constraint, Constraint::Unique(_)) {
                        "UNIQUE INDEX "
                    } else {
                        "INDEX "
                    });
                    self.ident(&mut sql, &key.name);
                    sql.push(' ');
                    self.columns(&mut sql, &key.columns);
                    self.index_using(&mut sql, key)?;
                }
                Constraint::FullText(key) if self.mysql() => {
                    sql.push_str(", FULLTEXT INDEX ");
                    self.ident(&mut sql, &key.name);
                    sql.push(' ');
                    self.columns(&mut sql, &key.columns);
                }
                Constraint::FullText(key) if self.dialect == Dialect::Postgres => {
                    indexes.push(self.full_text_index(table, key, false)?);
                }
                Constraint::FullText(_) => {}
                // A new table has no writes to let through: no `CONCURRENTLY`.
                Constraint::Unique(key) => indexes.push(self.create_index(table, key, true, false)?),
                Constraint::Index(key) => indexes.push(self.create_index(table, key, false, false)?),
            }
        }
        sql.push(')');
        if self.mysql() {
            if let Some(engine) = &options.engine {
                sql.push_str(" ENGINE = ");
                sql.push_str(bare_name(engine)?);
            }
            if let Some(charset) = &options.charset {
                sql.push_str(" DEFAULT CHARACTER SET ");
                sql.push_str(bare_name(charset)?);
            }
            if let Some(collation) = &options.collation {
                sql.push_str(" COLLATE ");
                sql.push_str(bare_name(collation)?);
            }
            if let Some(value) = create.columns.iter().find_map(|c| c.starting_value) {
                sql.push_str(&format!(" AUTO_INCREMENT = {value}"));
            }
            if let Some(comment) = &options.comment {
                sql.push_str(" COMMENT = ");
                push_literal(&mut sql, comment, self.dialect);
            }
        }
        self.steps.push(Step::Sql(sql));
        self.steps.extend(indexes.into_iter().chain(comments).map(Step::Sql));
        if let Some(comment) = self.table_comment(table, options.comment.as_deref()) {
            self.steps.push(Step::Sql(comment));
        }
        if self.dialect == Dialect::Sqlite
            && let Some(value) = create.columns.iter().find_map(|c| c.starting_value)
        {
            self.sqlite_sequence(table, options.temporary, value);
        }
        Ok(())
    }

    /// Postgres's `COMMENT ON TABLE`; MySQL writes the comment as a table option, and SQLite has
    /// none.
    fn table_comment(&self, table: &Table, comment: Option<&str>) -> Option<String> {
        let comment = comment.filter(|_| self.dialect == Dialect::Postgres)?;
        let mut sql = String::from("COMMENT ON TABLE ");
        self.table(&mut sql, table);
        sql.push_str(" IS ");
        push_literal(&mut sql, comment, self.dialect);
        Some(sql)
    }

    /// SQLite: makes the next key of `table`'s `AUTOINCREMENT` column `value`. The sequence table
    /// has no key, so the table's row, if any, is deleted first.
    fn sqlite_sequence(&mut self, table: &Table, temporary: bool, value: u64) {
        let mut sequence = String::new();
        match (&table.schema, temporary) {
            (Some(schema), _) => {
                self.ident(&mut sequence, schema);
                sequence.push('.');
            }
            (None, true) => sequence.push_str("temp."),
            (None, false) => {}
        }
        sequence.push_str("sqlite_sequence");
        let mut name = String::new();
        push_literal(&mut name, &table.name, self.dialect);
        self.steps
            .push(Step::Sql(format!("DELETE FROM {sequence} WHERE name = {name}")));
        self.steps.push(Step::Sql(format!(
            "INSERT INTO {sequence} (name, seq) VALUES ({name}, {})",
            value.saturating_sub(1)
        )));
    }

    fn rename(&mut self, from: &Table, to: &str) {
        let mut sql = String::new();
        if self.mysql() {
            sql.push_str("RENAME TABLE ");
            self.table(&mut sql, from);
            sql.push_str(" TO ");
            // MySQL would move the table to the default database otherwise.
            if let Some(schema) = &from.schema {
                self.ident(&mut sql, schema);
                sql.push('.');
            }
        } else {
            sql.push_str("ALTER TABLE ");
            self.table(&mut sql, from);
            sql.push_str(" RENAME TO ");
        }
        self.ident(&mut sql, to);
        self.steps.push(Step::Sql(sql));
    }

    fn alter(&mut self, alter: &AlterTable) -> Result {
        if self.dialect == Dialect::Sqlite {
            self.alter_sqlite(alter)?;
        } else {
            self.alter_server(alter)?;
        }
        self.starting_values(alter);
        Ok(())
    }

    /// The starting values of the auto-incrementing columns an alter adds or changes: Postgres
    /// writes them into the column's definition.
    fn starting_values(&mut self, alter: &AlterTable) {
        for command in &alter.commands {
            let (AlterCommand::AddColumn(column) | AlterCommand::ChangeColumn(column)) = command else {
                continue;
            };
            let Some(value) = column.starting_value else {
                continue;
            };
            match self.dialect {
                Dialect::Postgres => {}
                Dialect::MySql | Dialect::MariaDb => {
                    let mut sql = String::from("ALTER TABLE ");
                    self.table(&mut sql, &alter.table);
                    sql.push_str(&format!(" AUTO_INCREMENT = {value}"));
                    self.steps.push(Step::Sql(sql));
                }
                Dialect::Sqlite => self.sqlite_sequence(&alter.table, false, value),
            }
        }
    }

    fn alter_server(&mut self, alter: &AlterTable) -> Result {
        if self.mysql() {
            for option in [
                alter.algorithm.map(|a| format!("ALGORITHM={}", a.sql())),
                alter.lock.map(|l| format!("LOCK={}", l.sql())),
            ]
            .into_iter()
            .flatten()
            {
                self.alter_options.push_str(", ");
                self.alter_options.push_str(&option);
            }
        }

        let table = &alter.table;
        let mut pieces = Vec::new();
        for command in &alter.commands {
            if self.dialect == Dialect::Postgres {
                self.alter_postgres(table, command, &mut pieces)?;
            } else {
                self.alter_mysql(table, command, &mut pieces)?;
            }
        }

        let mut columns: Vec<String> = Vec::new();
        for piece in pieces {
            match piece {
                Piece::Column(clause) => {
                    columns.push(clause);
                    continue;
                }
                Piece::Clause(clause) => {
                    self.flush(table, &mut columns);
                    self.alter_table(table, &[clause]);
                }
                Piece::Statement(sql) => {
                    self.flush(table, &mut columns);
                    self.steps.push(Step::Sql(sql));
                }
            }
        }
        self.flush(table, &mut columns);
        if let Some(comment) = &alter.comment {
            if self.mysql() {
                let mut sql = String::from("COMMENT = ");
                push_literal(&mut sql, comment, self.dialect);
                self.alter_table(table, &[sql]);
            } else {
                self.steps
                    .extend(self.table_comment(table, Some(comment)).map(Step::Sql));
            }
        }
        Ok(())
    }

    fn flush(&mut self, table: &Table, columns: &mut Vec<String>) {
        if !columns.is_empty() {
            self.alter_table(table, columns);
            columns.clear();
        }
    }

    fn alter_table(&mut self, table: &Table, clauses: &[String]) {
        let mut sql = String::from("ALTER TABLE ");
        self.table(&mut sql, table);
        sql.push(' ');
        sql.push_str(&clauses.join(", "));
        sql.push_str(&self.alter_options);
        self.steps.push(Step::Sql(sql));
    }

    fn alter_postgres(&self, table: &Table, command: &AlterCommand, pieces: &mut Vec<Piece>) -> Result {
        match command {
            AlterCommand::AddColumn(column) => {
                pieces.push(Piece::Column(format!(
                    "ADD COLUMN {}",
                    self.column(table, column, false)?
                )));
                if let Some(comment) = self.comment(table, column, false) {
                    pieces.push(Piece::Statement(comment));
                }
            }
            AlterCommand::ChangeColumn(column) => {
                if column.auto_increment {
                    return Err(self.unsupported("changing a column to auto-increment"));
                }
                if column.generated.is_some() {
                    return Err(self.unsupported("changing a generated column"));
                }
                let mut name = String::new();
                self.ident(&mut name, &column.name);
                let ty = self.ty(&column.ty)?;
                // An enum's values may change, or it may stop being one.
                let check = self.check_name(table, &column.name);
                pieces.push(Piece::Column(format!("DROP CONSTRAINT IF EXISTS {check}")));
                let mut sql = format!("ALTER COLUMN {name} TYPE {ty}");
                self.collation(&mut sql, column)?;
                match &column.using {
                    Some(using) => sql.push_str(&format!(" USING {using}")),
                    None => sql.push_str(&format!(" USING {name}::{ty}")),
                }
                pieces.push(Piece::Column(sql));
                pieces.push(Piece::Column(format!(
                    "ALTER COLUMN {name} {} NOT NULL",
                    if column.nullable { "DROP" } else { "SET" }
                )));
                pieces.push(Piece::Column(match &column.default {
                    Some(default) => format!("ALTER COLUMN {name} SET DEFAULT {}", self.default(column, default)?),
                    None => format!("ALTER COLUMN {name} DROP DEFAULT"),
                }));
                if let ColumnType::Enum(values) = &column.ty {
                    pieces.push(Piece::Column(format!(
                        "ADD CONSTRAINT {check} {}",
                        self.enum_check(&column.name, values)
                    )));
                }
                pieces.extend(self.comment(table, column, true).map(Piece::Statement));
            }
            AlterCommand::DropColumn(name) => {
                let mut sql = String::from("DROP COLUMN ");
                self.ident(&mut sql, name);
                pieces.push(Piece::Column(sql));
            }
            AlterCommand::RenameColumn { from, to } => {
                // Postgres renames in an `ALTER TABLE` of its own.
                let mut sql = String::from("ALTER TABLE ");
                self.table(&mut sql, table);
                sql.push_str(" RENAME COLUMN ");
                self.ident(&mut sql, from);
                sql.push_str(" TO ");
                self.ident(&mut sql, to);
                pieces.push(Piece::Statement(sql));
            }
            AlterCommand::Add(Constraint::Primary(key)) => {
                pieces.push(Piece::Clause(format!("ADD {}", self.primary(key))));
            }
            AlterCommand::Add(Constraint::Unique(key)) if key.concurrently => {
                // Built concurrently as an index, then made the constraint at once.
                pieces.push(Piece::Statement(self.create_index(table, key, true, true)?));
                let mut sql = String::from("ADD CONSTRAINT ");
                self.ident(&mut sql, &key.name);
                sql.push_str(" UNIQUE USING INDEX ");
                self.ident(&mut sql, &key.name);
                pieces.push(Piece::Clause(sql));
            }
            AlterCommand::Add(Constraint::Unique(key)) => {
                pieces.push(Piece::Clause(format!("ADD {}", self.unique_constraint(key))));
            }
            AlterCommand::Add(Constraint::Index(key)) => {
                pieces.push(Piece::Statement(self.create_index(table, key, false, true)?));
            }
            AlterCommand::Add(Constraint::FullText(key)) => {
                pieces.push(Piece::Statement(self.full_text_index(table, key, true)?));
            }
            AlterCommand::Add(Constraint::Foreign(foreign)) => {
                pieces.push(Piece::Clause(format!("ADD {}", self.foreign(foreign))));
            }
            AlterCommand::Add(Constraint::Check { name, expression }) => {
                pieces.push(Piece::Clause(format!("ADD {}", self.check(name, expression))));
            }
            AlterCommand::DropIndex(name) | AlterCommand::DropFullText(name) => {
                let mut sql = String::from("DROP INDEX ");
                self.index_name(&mut sql, table, name);
                pieces.push(Piece::Statement(sql));
            }
            AlterCommand::DropUnique(name)
            | AlterCommand::DropForeign(ForeignRef { name, .. })
            | AlterCommand::DropCheck(name)
            | AlterCommand::DropPrimary(Some(name)) => {
                let mut sql = String::from("DROP CONSTRAINT ");
                self.ident(&mut sql, name);
                pieces.push(Piece::Clause(sql));
            }
            AlterCommand::DropPrimary(None) => {
                let mut sql = String::from("DROP CONSTRAINT ");
                self.ident(&mut sql, &format!("{}_pkey", table.name));
                pieces.push(Piece::Clause(sql));
            }
            AlterCommand::RenameIndex { from, to } => {
                let mut sql = String::from("ALTER INDEX ");
                self.index_name(&mut sql, table, from);
                sql.push_str(" RENAME TO ");
                self.ident(&mut sql, to);
                pieces.push(Piece::Statement(sql));
            }
        }
        Ok(())
    }

    fn alter_mysql(&self, table: &Table, command: &AlterCommand, pieces: &mut Vec<Piece>) -> Result {
        let mut sql = String::new();
        let column = match command {
            AlterCommand::AddColumn(column) => {
                sql.push_str("ADD COLUMN ");
                sql.push_str(&self.column(table, column, false)?);
                self.position(&mut sql, column);
                true
            }
            AlterCommand::ChangeColumn(column) => {
                sql.push_str("MODIFY COLUMN ");
                sql.push_str(&self.column(table, column, true)?);
                self.position(&mut sql, column);
                true
            }
            AlterCommand::DropColumn(name) => {
                sql.push_str("DROP COLUMN ");
                self.ident(&mut sql, name);
                true
            }
            AlterCommand::RenameColumn { from, to } => {
                sql.push_str("RENAME COLUMN ");
                self.ident(&mut sql, from);
                sql.push_str(" TO ");
                self.ident(&mut sql, to);
                true
            }
            AlterCommand::Add(Constraint::Primary(key)) => {
                sql.push_str("ADD ");
                sql.push_str(&self.primary(key));
                false
            }
            AlterCommand::Add(Constraint::Unique(key) | Constraint::Index(key)) => {
                sql.push_str(if matches!(command, AlterCommand::Add(Constraint::Unique(_))) {
                    "ADD UNIQUE INDEX "
                } else {
                    "ADD INDEX "
                });
                self.ident(&mut sql, &key.name);
                sql.push(' ');
                self.columns(&mut sql, &key.columns);
                self.index_using(&mut sql, key)?;
                false
            }
            AlterCommand::Add(Constraint::Foreign(foreign)) => {
                sql.push_str("ADD ");
                sql.push_str(&self.foreign(foreign));
                false
            }
            AlterCommand::Add(Constraint::FullText(key)) => {
                sql.push_str("ADD FULLTEXT INDEX ");
                self.ident(&mut sql, &key.name);
                sql.push(' ');
                self.columns(&mut sql, &key.columns);
                false
            }
            AlterCommand::DropIndex(name) | AlterCommand::DropUnique(name) | AlterCommand::DropFullText(name) => {
                sql.push_str("DROP INDEX ");
                self.ident(&mut sql, name);
                false
            }
            AlterCommand::DropPrimary(_) => {
                sql.push_str("DROP PRIMARY KEY");
                false
            }
            AlterCommand::DropForeign(foreign) => {
                sql.push_str("DROP FOREIGN KEY ");
                self.ident(&mut sql, &foreign.name);
                false
            }
            AlterCommand::Add(Constraint::Check { name, expression }) => {
                sql.push_str("ADD ");
                sql.push_str(&self.check(name, expression));
                false
            }
            AlterCommand::DropCheck(name) => {
                sql.push_str("DROP CONSTRAINT ");
                self.ident(&mut sql, name);
                false
            }
            AlterCommand::RenameIndex { from, to } => {
                sql.push_str("RENAME INDEX ");
                self.ident(&mut sql, from);
                sql.push_str(" TO ");
                self.ident(&mut sql, to);
                false
            }
        };
        pieces.push(if column { Piece::Column(sql) } else { Piece::Clause(sql) });
        Ok(())
    }

    fn alter_sqlite(&mut self, alter: &AlterTable) -> Result {
        let table = &alter.table;
        for command in &alter.commands {
            let change = match command {
                AlterCommand::AddColumn(column) if Self::adds_in_place(column) => {
                    let mut sql = String::from("ALTER TABLE ");
                    self.table(&mut sql, table);
                    sql.push_str(" ADD COLUMN ");
                    sql.push_str(&self.column(table, column, false)?);
                    self.steps.push(Step::Sql(sql));
                    continue;
                }
                AlterCommand::AddColumn(column) => RebuildChange::AddColumn {
                    name: column.name.to_string(),
                    sql: self.column(table, column, false)?,
                },
                AlterCommand::ChangeColumn(column) => RebuildChange::ChangeColumn {
                    name: column.name.to_string(),
                    sql: self.column(table, column, true)?,
                },
                AlterCommand::DropColumn(name) => RebuildChange::DropColumn(name.to_string()),
                AlterCommand::RenameColumn { from, to } => {
                    let mut sql = String::from("ALTER TABLE ");
                    self.table(&mut sql, table);
                    sql.push_str(" RENAME COLUMN ");
                    self.ident(&mut sql, from);
                    sql.push_str(" TO ");
                    self.ident(&mut sql, to);
                    self.steps.push(Step::Sql(sql));
                    continue;
                }
                AlterCommand::Add(Constraint::Primary(key)) => RebuildChange::AddPrimary { sql: self.primary(key) },
                AlterCommand::Add(Constraint::Unique(key)) => {
                    self.steps.push(Step::Sql(self.create_index(table, key, true, false)?));
                    continue;
                }
                AlterCommand::Add(Constraint::Index(key)) => {
                    self.steps.push(Step::Sql(self.create_index(table, key, false, false)?));
                    continue;
                }
                // SQLite has no full-text indexes; migrations for a server run unchanged.
                AlterCommand::Add(Constraint::FullText(_)) | AlterCommand::DropFullText(_) => continue,
                AlterCommand::Add(Constraint::Foreign(foreign)) => RebuildChange::AddConstraint {
                    sql: self.foreign(foreign),
                },
                AlterCommand::Add(Constraint::Check { name, expression }) => RebuildChange::AddConstraint {
                    sql: self.check(name, expression),
                },
                AlterCommand::DropCheck(name) => RebuildChange::DropCheck(name.to_string()),
                AlterCommand::DropIndex(name) | AlterCommand::DropUnique(name) => {
                    let mut sql = String::from("DROP INDEX ");
                    self.index_name(&mut sql, table, name);
                    self.steps.push(Step::Sql(sql));
                    continue;
                }
                AlterCommand::DropPrimary(_) => RebuildChange::DropPrimary,
                AlterCommand::DropForeign(foreign) => RebuildChange::DropForeign {
                    name: foreign.name.to_string(),
                    columns: foreign
                        .columns
                        .as_ref()
                        .map(|columns| columns.iter().map(|c| c.to_string()).collect()),
                },
                AlterCommand::RenameIndex { from, to } => {
                    self.steps.push(Step::RenameIndex {
                        table: table.clone(),
                        from: from.to_string(),
                        to: to.to_string(),
                    });
                    continue;
                }
            };
            // Consecutive changes share one rebuild.
            match self.steps.last_mut() {
                Some(Step::Rebuild(rebuild)) => rebuild.changes.push(change),
                _ => self.steps.push(Step::Rebuild(Rebuild {
                    table: table.clone(),
                    changes: vec![change],
                })),
            }
        }
        Ok(())
    }

    /// Whether SQLite can add `column` with `ALTER TABLE .. ADD COLUMN`: not a key, not stored
    /// generated, not `NOT NULL` without a default, and with a constant default.
    fn adds_in_place(column: &ColumnDef) -> bool {
        !column.auto_increment
            && column.generated.as_ref().is_none_or(|g| !g.stored)
            && (column.nullable || column.default.is_some())
            && !matches!(
                column.default,
                Some(DefaultValue::CurrentTimestamp | DefaultValue::Raw(_))
            )
    }

    // Columns.

    /// A column's definition. `change` leaves out what a redefinition must not repeat, such as
    /// MySQL's `PRIMARY KEY`.
    fn column(&self, table: &Table, column: &ColumnDef, change: bool) -> Result<String> {
        if column.auto_increment
            && !matches!(
                column.ty,
                ColumnType::TinyInteger
                    | ColumnType::SmallInteger
                    | ColumnType::MediumInteger
                    | ColumnType::Integer
                    | ColumnType::BigInteger
            )
        {
            return Err(CompileError::Invalid("only an integer column can auto-increment"));
        }
        if column.on_update_current && !self.mysql() {
            return Err(self.unsupported("ON UPDATE CURRENT_TIMESTAMP"));
        }
        if column.generated.is_some() && (column.default.is_some() || column.auto_increment) {
            return Err(CompileError::Invalid("a generated column has no default"));
        }
        if column.starting_value.is_some() && !column.auto_increment {
            return Err(CompileError::Invalid(
                "a starting value needs an auto-incrementing column",
            ));
        }

        let mut sql = String::new();
        self.ident(&mut sql, &column.name);
        sql.push(' ');
        sql.push_str(&self.ty(&column.ty)?);
        if column.unsigned && self.mysql() {
            sql.push_str(" UNSIGNED");
        }
        self.collation(&mut sql, column)?;
        if let Some(generated) = &column.generated {
            sql.push_str(" GENERATED ALWAYS AS (");
            sql.push_str(&generated.expression);
            sql.push_str(if generated.stored { ") STORED" } else { ") VIRTUAL" });
        }

        match self.dialect {
            Dialect::Postgres => {
                if column.auto_increment {
                    sql.push_str(" GENERATED BY DEFAULT AS IDENTITY");
                    if let Some(value) = column.starting_value {
                        sql.push_str(&format!(" (START WITH {value})"));
                    }
                    sql.push_str(" PRIMARY KEY");
                } else if !column.nullable {
                    sql.push_str(" NOT NULL");
                }
            }
            // MariaDB takes no nullability on a generated column, whose expression decides it.
            Dialect::MariaDb if column.generated.is_some() => {}
            Dialect::MySql | Dialect::MariaDb => {
                sql.push_str(if column.nullable { " NULL" } else { " NOT NULL" });
            }
            Dialect::Sqlite => {
                if column.auto_increment {
                    sql.push_str(" PRIMARY KEY AUTOINCREMENT");
                }
                if !column.nullable {
                    sql.push_str(" NOT NULL");
                }
            }
        }

        if let Some(default) = &column.default {
            sql.push_str(" DEFAULT ");
            sql.push_str(&self.default(column, default)?);
        }

        if self.mysql() {
            if column.on_update_current {
                sql.push_str(" ON UPDATE ");
                sql.push_str(&self.current_timestamp(&column.ty)?);
            }
            if column.auto_increment {
                sql.push_str(" AUTO_INCREMENT");
                if !change {
                    sql.push_str(" PRIMARY KEY");
                }
            }
            if let Some(comment) = &column.comment {
                sql.push_str(" COMMENT ");
                push_literal(&mut sql, comment, self.dialect);
            }
        }

        if let ColumnType::Enum(values) = &column.ty
            && !self.mysql()
        {
            sql.push_str(" CONSTRAINT ");
            sql.push_str(&self.check_name(table, &column.name));
            sql.push(' ');
            sql.push_str(&self.enum_check(&column.name, values));
        }
        Ok(sql)
    }

    /// A column's character set (MySQL) and collation.
    fn collation(&self, sql: &mut String, column: &ColumnDef) -> Result {
        if self.mysql()
            && let Some(charset) = &column.charset
        {
            sql.push_str(" CHARACTER SET ");
            sql.push_str(bare_name(charset)?);
        }
        if let Some(collation) = &column.collation {
            sql.push_str(" COLLATE ");
            if self.dialect == Dialect::Postgres {
                self.ident(sql, collation);
            } else {
                sql.push_str(bare_name(collation)?);
            }
        }
        Ok(())
    }

    /// MySQL's `FIRST` or `AFTER` for a column being added or changed.
    fn position(&self, sql: &mut String, column: &ColumnDef) {
        match &column.position {
            Some(Position::First) => sql.push_str(" FIRST"),
            Some(Position::After(after)) => {
                sql.push_str(" AFTER ");
                self.ident(sql, after);
            }
            None => {}
        }
    }

    /// Postgres's `COMMENT ON COLUMN`; a changed column without a comment loses its comment.
    fn comment(&self, table: &Table, column: &ColumnDef, change: bool) -> Option<String> {
        if self.dialect != Dialect::Postgres || (column.comment.is_none() && !change) {
            return None;
        }
        let mut sql = String::from("COMMENT ON COLUMN ");
        self.table(&mut sql, table);
        sql.push('.');
        self.ident(&mut sql, &column.name);
        sql.push_str(" IS ");
        match &column.comment {
            Some(comment) => push_literal(&mut sql, comment, self.dialect),
            None => sql.push_str("NULL"),
        }
        Some(sql)
    }

    /// The name of the check constraint of an enum column.
    fn check_name(&self, table: &Table, column: &str) -> String {
        let mut sql = String::new();
        self.ident(&mut sql, &format!("{}_{column}_check", table.name));
        sql
    }

    fn enum_check(&self, column: &str, values: &[String]) -> String {
        let mut sql = String::from("CHECK (");
        self.ident(&mut sql, column);
        sql.push_str(" IN (");
        for (i, value) in values.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            push_literal(&mut sql, value, self.dialect);
        }
        sql.push_str("))");
        sql
    }

    fn ty(&self, ty: &ColumnType) -> Result<String> {
        use ColumnType as T;
        use Dialect::{MariaDb, MySql, Postgres, Sqlite};

        Ok(match (self.dialect, ty) {
            (_, T::Raw(ty)) => ty.clone(),
            (Sqlite, T::TinyInteger | T::SmallInteger | T::MediumInteger | T::Integer | T::BigInteger) => {
                "INTEGER".into()
            }
            (Postgres, T::TinyInteger | T::SmallInteger) => "SMALLINT".into(),
            (Postgres, T::MediumInteger | T::Integer) => "INTEGER".into(),
            (MySql | MariaDb, T::TinyInteger) => "TINYINT".into(),
            (MySql | MariaDb, T::SmallInteger) => "SMALLINT".into(),
            (MySql | MariaDb, T::MediumInteger) => "MEDIUMINT".into(),
            (MySql | MariaDb, T::Integer) => "INT".into(),
            (_, T::BigInteger) => "BIGINT".into(),
            (Postgres | Sqlite, T::Float) => "REAL".into(),
            (MySql | MariaDb, T::Float) => "FLOAT".into(),
            (Postgres, T::Double) => "DOUBLE PRECISION".into(),
            (MySql | MariaDb, T::Double) => "DOUBLE".into(),
            (Sqlite, T::Double) => "REAL".into(),
            (MySql | MariaDb, T::Decimal { precision, scale }) => format!("DECIMAL({precision}, {scale})"),
            (_, T::Decimal { precision, scale }) => format!("NUMERIC({precision}, {scale})"),
            (MySql | MariaDb, T::Boolean) => "TINYINT(1)".into(),
            (_, T::Boolean) => "BOOLEAN".into(),
            (_, T::String(length)) => format!("VARCHAR({length})"),
            (_, T::Char(length)) => format!("CHAR({length})"),
            (MySql | MariaDb, T::TinyText) => "TINYTEXT".into(),
            (MySql | MariaDb, T::MediumText) => "MEDIUMTEXT".into(),
            (MySql | MariaDb, T::LongText) => "LONGTEXT".into(),
            (_, T::TinyText | T::Text | T::MediumText | T::LongText) => "TEXT".into(),
            (Postgres, T::Binary(_)) => "BYTEA".into(),
            (MySql | MariaDb, T::Binary(Some(length))) => format!("VARBINARY({length})"),
            (_, T::Binary(_)) => "BLOB".into(),
            (Sqlite, T::Date | T::Time(_) | T::DateTime(_) | T::Timestamp(_)) => "TEXT".into(),
            (_, T::Date) => "DATE".into(),
            (_, T::Time(digits)) => format!("TIME({})", self.digits(*digits)?),
            (Postgres, T::DateTime(digits)) => format!("TIMESTAMP({})", self.digits(*digits)?),
            (Postgres, T::Timestamp(digits)) => format!("TIMESTAMP({}) WITH TIME ZONE", self.digits(*digits)?),
            (MySql | MariaDb, T::DateTime(digits) | T::Timestamp(digits)) => {
                format!("DATETIME({})", self.digits(*digits)?)
            }
            (Postgres, T::Json) => "JSONB".into(),
            (MySql | MariaDb, T::Json) => "JSON".into(),
            (Sqlite, T::Json) => "TEXT".into(),
            (Postgres, T::Uuid) => "UUID".into(),
            (MySql | MariaDb, T::Uuid) => "BINARY(16)".into(),
            (Sqlite, T::Uuid) => "BLOB".into(),
            (MySql | MariaDb, T::Enum(values)) => {
                if values.is_empty() {
                    return Err(CompileError::Invalid("an enum column needs at least one value"));
                }
                let mut sql = String::from("ENUM(");
                for (i, value) in values.iter().enumerate() {
                    if i > 0 {
                        sql.push_str(", ");
                    }
                    push_literal(&mut sql, value, self.dialect);
                }
                sql.push(')');
                sql
            }
            (_, T::Enum(values)) => {
                if values.is_empty() {
                    return Err(CompileError::Invalid("an enum column needs at least one value"));
                }
                "VARCHAR(255)".into()
            }
        })
    }

    fn default(&self, column: &ColumnDef, default: &DefaultValue) -> Result<String> {
        Ok(match default {
            DefaultValue::Bool(value) => match (self.dialect, value) {
                (Dialect::Postgres, true) => "TRUE".into(),
                (Dialect::Postgres, false) => "FALSE".into(),
                (_, true) => "1".into(),
                (_, false) => "0".into(),
            },
            DefaultValue::Int(value) => value.to_string(),
            DefaultValue::Float(value) => {
                if !value.is_finite() {
                    return Err(CompileError::Invalid("a default number must be finite"));
                }
                format!("{value:?}")
            }
            DefaultValue::Text(text) => {
                let mut sql = String::new();
                push_literal(&mut sql, text, self.dialect);
                sql
            }
            DefaultValue::CurrentTimestamp => self.current_timestamp(&column.ty)?,
            DefaultValue::Raw(sql) => sql.clone(),
        })
    }

    fn current_timestamp(&self, ty: &ColumnType) -> Result<String> {
        // MySQL wants the column's fractional precision repeated.
        match ty.fraction() {
            Some(digits) if self.mysql() => match self.digits(digits)? {
                0 => Ok("CURRENT_TIMESTAMP".into()),
                digits => Ok(format!("CURRENT_TIMESTAMP({digits})")),
            },
            _ => Ok("CURRENT_TIMESTAMP".into()),
        }
    }

    /// A time column's fractional digits of seconds: its own, or the connection's.
    fn digits(&self, digits: Option<u8>) -> Result<u8> {
        match digits.unwrap_or(self.time_precision) {
            digits @ 0..=6 => Ok(digits),
            _ => Err(CompileError::Invalid(
                "a time precision is at most 6 digits (microseconds)",
            )),
        }
    }

    // Keys and indexes.

    fn primary(&self, key: &Key) -> String {
        let mut sql = String::new();
        if key.named && !self.mysql() {
            sql.push_str("CONSTRAINT ");
            self.ident(&mut sql, &key.name);
            sql.push(' ');
        }
        sql.push_str("PRIMARY KEY ");
        self.columns(&mut sql, &key.columns);
        sql
    }

    fn unique_constraint(&self, key: &Key) -> String {
        let mut sql = String::from("CONSTRAINT ");
        self.ident(&mut sql, &key.name);
        sql.push_str(" UNIQUE ");
        self.columns(&mut sql, &key.columns);
        sql
    }

    /// `CREATE INDEX`; `concurrently` allows Postgres's `CONCURRENTLY`, if the key asks for it.
    fn create_index(&self, table: &Table, key: &Key, unique: bool, concurrently: bool) -> Result<String> {
        let mut sql = String::from(if unique {
            "CREATE UNIQUE INDEX "
        } else {
            "CREATE INDEX "
        });
        if concurrently && key.concurrently && self.dialect == Dialect::Postgres {
            sql.push_str("CONCURRENTLY ");
        }
        // SQLite puts an index in its table's schema by qualifying the index, not the table.
        if self.dialect == Dialect::Sqlite {
            self.index_name(&mut sql, table, &key.name);
            sql.push_str(" ON ");
            self.ident(&mut sql, &table.name);
        } else {
            self.ident(&mut sql, &key.name);
            sql.push_str(" ON ");
            self.table(&mut sql, table);
        }
        sql.push(' ');
        if self.dialect == Dialect::Postgres
            && let Some(using) = &key.using
        {
            sql.push_str("USING ");
            sql.push_str(bare_name(using)?);
            sql.push(' ');
        }
        self.columns(&mut sql, &key.columns);
        Ok(sql)
    }

    /// Postgres's full-text index: a GIN index on the expression `db::search` writes for these
    /// columns, so searches use it.
    fn full_text_index(&self, table: &Table, key: &Key, concurrently: bool) -> Result<String> {
        let language = key.language.as_deref().unwrap_or("english");
        if language.is_empty() || !language.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(CompileError::Invalid(
                "a text search language is a configuration name, such as `english`",
            ));
        }
        let mut sql = String::from("CREATE INDEX ");
        if concurrently && key.concurrently {
            sql.push_str("CONCURRENTLY ");
        }
        self.ident(&mut sql, &key.name);
        sql.push_str(" ON ");
        self.table(&mut sql, table);
        sql.push_str(" USING gin ((to_tsvector(");
        push_literal(&mut sql, language, self.dialect);
        sql.push_str(", ");
        // The same text as `Compiler::search_document`: one column, or several joined by spaces.
        match key.columns.as_slice() {
            [] => return Err(CompileError::Invalid("a full-text index needs a column")),
            [column] => self.ident(&mut sql, column),
            columns => {
                for (i, column) in columns.iter().enumerate() {
                    if i > 0 {
                        sql.push_str(" || ' ' || ");
                    }
                    sql.push_str("coalesce(");
                    self.ident(&mut sql, column);
                    sql.push_str(", '')");
                }
            }
        }
        sql.push_str(")))");
        Ok(sql)
    }

    /// MySQL's index method, after an index's columns.
    fn index_using(&self, sql: &mut String, key: &Key) -> Result {
        if let Some(using) = &key.using {
            sql.push_str(" USING ");
            sql.push_str(&bare_name(using)?.to_ascii_uppercase());
        }
        Ok(())
    }

    fn check(&self, name: &str, expression: &str) -> String {
        let mut sql = String::from("CONSTRAINT ");
        self.ident(&mut sql, name);
        sql.push_str(" CHECK (");
        sql.push_str(expression);
        sql.push(')');
        sql
    }

    fn foreign(&self, foreign: &ForeignKey) -> String {
        let mut sql = String::from("CONSTRAINT ");
        self.ident(&mut sql, &foreign.name);
        sql.push_str(" FOREIGN KEY ");
        self.columns(&mut sql, &foreign.columns);
        sql.push_str(" REFERENCES ");
        // SQLite's foreign keys name a table of the same schema, unqualified.
        if self.dialect == Dialect::Sqlite {
            self.ident(&mut sql, &foreign.table.name);
        } else {
            self.table(&mut sql, &foreign.table);
        }
        sql.push(' ');
        self.columns(&mut sql, &foreign.references);
        if let Some(action) = foreign.on_delete {
            sql.push_str(" ON DELETE ");
            sql.push_str(action.sql());
        }
        if let Some(action) = foreign.on_update {
            sql.push_str(" ON UPDATE ");
            sql.push_str(action.sql());
        }
        sql
    }
}

impl Algorithm {
    fn sql(self) -> &'static str {
        match self {
            Self::Default => "DEFAULT",
            Self::Instant => "INSTANT",
            Self::Inplace => "INPLACE",
            Self::Copy => "COPY",
        }
    }
}

impl AlterLock {
    fn sql(self) -> &'static str {
        match self {
            Self::Default => "DEFAULT",
            Self::None => "NONE",
            Self::Shared => "SHARED",
            Self::Exclusive => "EXCLUSIVE",
        }
    }
}

impl ForeignAction {
    pub(crate) fn sql(self) -> &'static str {
        match self {
            Self::Cascade => "CASCADE",
            Self::Restrict => "RESTRICT",
            Self::SetNull => "SET NULL",
            Self::SetDefault => "SET DEFAULT",
            Self::NoAction => "NO ACTION",
        }
    }
}

/// A name MySQL and SQLite take unquoted, such as a charset, collation or engine: letters, digits
/// and underscores.
fn bare_name(name: &str) -> Result<&str> {
    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        Ok(name)
    } else {
        Err(CompileError::Invalid(
            "a charset, collation, engine or index method is a name of letters, digits and underscores",
        ))
    }
}
