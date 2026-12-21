//! The blueprint of a table: the columns, keys and indexes a create or alter declares.

use crate::sql::ast::ddl::{
    Algorithm, AlterCommand, AlterLock, AlterTable, ColumnDef, ColumnType, Constraint, CreateTable, DefaultValue,
    ForeignAction, ForeignKey, ForeignRef, Generated, Key, Position, SchemaStatement, TableOptions,
};
use crate::sql::ast::{Name, Table};

/// The columns, keys and indexes of a table to create, or the changes to a table to alter: what
/// the closure of [`schema::create`](super::create) and [`schema::table`](super::table) declares.
///
/// Column methods add a column and return its [`ColumnDefinition`], whose modifiers chain:
///
/// ```rust,no_run
/// # async fn example() -> samavaya::Result<()> {
/// use samavaya::schema;
///
/// schema::create("posts", |t| {
///     t.id();
///     t.foreign_id("user_id").constrained().cascade_on_delete();
///     t.string("title");
///     t.string("slug").length(100).unique();
///     t.text("body").nullable();
///     t.boolean("published").default(false);
///     t.timestamps();
///     t.index(["user_id", "published"]);
/// })
/// .await?;
/// # Ok(())
/// # }
/// ```
///
/// # Types
///
/// Each type decodes into the same Rust type on every backend:
///
/// | Method | Rust type | Postgres | MySQL, MariaDB | SQLite |
/// |---|---|---|---|---|
/// | [`tiny_integer`](Self::tiny_integer), [`small_integer`](Self::small_integer) | `i16` | `SMALLINT` | `TINYINT`, `SMALLINT` | `INTEGER` |
/// | [`medium_integer`](Self::medium_integer), [`integer`](Self::integer) | `i32` | `INTEGER` | `MEDIUMINT`, `INT` | `INTEGER` |
/// | [`big_integer`](Self::big_integer), [`id`](Self::id), [`foreign_id`](Self::foreign_id) | `i64` | `BIGINT` | `BIGINT` (`UNSIGNED` for keys) | `INTEGER` |
/// | [`float`](Self::float) | `f32` | `REAL` | `FLOAT` | `REAL` |
/// | [`double`](Self::double) | `f64` | `DOUBLE PRECISION` | `DOUBLE` | `REAL` |
/// | [`decimal`](Self::decimal) | a decimal type | `NUMERIC(p, s)` | `DECIMAL(p, s)` | `NUMERIC(p, s)` |
/// | [`boolean`](Self::boolean) | `bool` | `BOOLEAN` | `TINYINT(1)` | `BOOLEAN` |
/// | [`string`](Self::string), [`char`](Self::char) | `String` | `VARCHAR(n)`, `CHAR(n)` | `VARCHAR(n)`, `CHAR(n)` | `VARCHAR(n)`, `CHAR(n)` |
/// | [`text`](Self::text) and its sizes | `String` | `TEXT` | `TINYTEXT` .. `LONGTEXT` | `TEXT` |
/// | [`enumeration`](Self::enumeration) | `String` | `VARCHAR(255)` with a check | `ENUM(..)` | `VARCHAR(255)` with a check |
/// | [`binary`](Self::binary) | `Vec<u8>` | `BYTEA` | `BLOB` | `BLOB` |
/// | [`date`](Self::date) | `civil::Date` | `DATE` | `DATE` | `TEXT` |
/// | [`time`](Self::time) | `civil::Time` | `TIME(p)` | `TIME(p)` | `TEXT` |
/// | [`date_time`](Self::date_time) | `civil::DateTime` | `TIMESTAMP(p)` | `DATETIME(p)` | `TEXT` |
/// | [`timestamp`](Self::timestamp) | `Timestamp` | `TIMESTAMP(p) WITH TIME ZONE` | `DATETIME(p)` | `TEXT` |
/// | [`json`](Self::json) | `serde_json::Value`, `Json<T>` | `JSONB` | `JSON` | `TEXT` |
/// | [`uuid`](Self::uuid) | `Uuid` | `UUID` | `BINARY(16)` | `BLOB` |
/// | [`ulid`](Self::ulid) | `String` | `CHAR(26)` | `CHAR(26)` | `CHAR(26)` |
///
/// `p` is the connection's [`time_precision`](crate::db::Pools::time_precision), 6 (microseconds)
/// by default, or the column's own [`precision`](ColumnDefinition::precision).
///
/// [`column`](Self::column) adds a column of a type spelled out, used as written.
///
/// # Altering
///
/// In [`schema::table`](super::table), new columns are added, and
/// [`change`](ColumnDefinition::change) redefines an existing one: declare its type and every
/// modifier it keeps. Changes apply in the order declared. SQLite changes columns, primary keys
/// and foreign keys by recreating the table, keeping its rows, indexes and triggers.
#[derive(Debug)]
pub struct Blueprint {
    table: Table,
    columns: Vec<ColumnDefinition>,
    indexes: Vec<IndexDefinition>,
    foreign_keys: Vec<ForeignKeyDefinition>,
    commands: Vec<Command>,
    algorithm: Option<Algorithm>,
    lock: Option<AlterLock>,
    options: TableOptions,
}

#[derive(Debug)]
enum Command {
    Column(usize),
    Index(usize),
    Foreign(usize),
    Check { name: Name, expression: String },
    Alter(Box<AlterCommand>),
}

/// Column names: one name, or an array or `Vec` of them.
pub trait IntoColumns {
    /// The names, in order.
    fn into_columns(self) -> Vec<Name>;
}

impl IntoColumns for &str {
    fn into_columns(self) -> Vec<Name> {
        vec![self.to_owned().into()]
    }
}

impl IntoColumns for String {
    fn into_columns(self) -> Vec<Name> {
        vec![self.into()]
    }
}

impl<S: Into<String>, const N: usize> IntoColumns for [S; N] {
    fn into_columns(self) -> Vec<Name> {
        self.into_iter().map(|c| Name::from(c.into())).collect()
    }
}

impl<S: Into<String>> IntoColumns for Vec<S> {
    fn into_columns(self) -> Vec<Name> {
        self.into_iter().map(|c| Name::from(c.into())).collect()
    }
}

impl<S: AsRef<str>> IntoColumns for &[S] {
    fn into_columns(self) -> Vec<Name> {
        self.iter().map(|c| Name::from(c.as_ref().to_owned())).collect()
    }
}

/// An index or key to drop: its name (`"users_email_unique"`), or its columns (`["email"]`), from
/// which its default name is derived.
pub trait IntoKeyName {
    #[doc(hidden)]
    fn into_key_name(self) -> KeyName;
}

#[doc(hidden)]
pub enum KeyName {
    Name(Name),
    Columns(Vec<Name>),
}

impl IntoKeyName for &str {
    fn into_key_name(self) -> KeyName {
        KeyName::Name(self.to_owned().into())
    }
}

impl IntoKeyName for String {
    fn into_key_name(self) -> KeyName {
        KeyName::Name(self.into())
    }
}

impl<S: Into<String>, const N: usize> IntoKeyName for [S; N] {
    fn into_key_name(self) -> KeyName {
        KeyName::Columns(self.into_columns())
    }
}

impl<S: Into<String>> IntoKeyName for Vec<S> {
    fn into_key_name(self) -> KeyName {
        KeyName::Columns(self.into_columns())
    }
}

/// The default name of a key or index: `{table}_{columns}_{kind}`.
pub(crate) fn key_name(table: &str, columns: &[Name], kind: &str) -> Name {
    let mut name = String::from(table);
    for column in columns {
        name.push('_');
        name.push_str(column);
    }
    name.push('_');
    name.push_str(kind);
    name.to_lowercase().replace(['-', '.'], "_").into()
}

macro_rules! columns {
    ($($(#[$doc:meta])* $method:ident => $ty:expr;)*) => {$(
        $(#[$doc])*
        pub fn $method(&mut self, name: &str) -> &mut ColumnDefinition {
            self.add(name, $ty)
        }
    )*};
}

macro_rules! increments {
    ($($(#[$doc:meta])* $method:ident => $ty:expr;)*) => {$(
        $(#[$doc])*
        pub fn $method(&mut self, name: &str) -> &mut ColumnDefinition {
            let column = self.add(name, $ty);
            column.def.auto_increment = true;
            column.def.unsigned = true;
            column
        }
    )*};
}

impl Blueprint {
    pub(crate) fn new(table: Table) -> Self {
        Self {
            table,
            columns: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            commands: Vec::new(),
            algorithm: None,
            lock: None,
            options: TableOptions::default(),
        }
    }

    /// The name of the table.
    pub fn table_name(&self) -> &str {
        &self.table.name
    }

    fn add(&mut self, name: &str, ty: ColumnType) -> &mut ColumnDefinition {
        self.commands.push(Command::Column(self.columns.len()));
        self.columns.push(ColumnDefinition::new(name, ty));
        self.columns.last_mut().expect("just added")
    }

    // Columns.

    /// Adds an auto-incrementing `BIGINT` primary key named `id`, unsigned on MySQL and MariaDB.
    pub fn id(&mut self) -> &mut ColumnDefinition {
        self.big_increments("id")
    }

    increments! {
        /// Adds an auto-incrementing `BIGINT` primary key, unsigned on MySQL and MariaDB.
        big_increments => ColumnType::BigInteger;
        /// Adds an auto-incrementing `INTEGER` primary key, unsigned on MySQL and MariaDB.
        increments => ColumnType::Integer;
        /// Adds an auto-incrementing `MEDIUMINT` primary key (`INTEGER` on Postgres), unsigned on
        /// MySQL and MariaDB.
        medium_increments => ColumnType::MediumInteger;
        /// Adds an auto-incrementing `SMALLINT` primary key, unsigned on MySQL and MariaDB.
        small_increments => ColumnType::SmallInteger;
        /// Adds an auto-incrementing `TINYINT` primary key (`SMALLINT` on Postgres), unsigned on
        /// MySQL and MariaDB.
        tiny_increments => ColumnType::TinyInteger;
    }

    columns! {
        /// Adds a `TINYINT` column (`SMALLINT` on Postgres), read as `i16`.
        tiny_integer => ColumnType::TinyInteger;
        /// Adds a `SMALLINT` column, read as `i16`.
        small_integer => ColumnType::SmallInteger;
        /// Adds a `MEDIUMINT` column (`INTEGER` on Postgres), read as `i32`.
        medium_integer => ColumnType::MediumInteger;
        /// Adds an `INTEGER` column, read as `i32`.
        integer => ColumnType::Integer;
        /// Adds a `BIGINT` column, read as `i64`.
        big_integer => ColumnType::BigInteger;
        /// Adds a single-precision float column, read as `f32`.
        float => ColumnType::Float;
        /// Adds a double-precision float column, read as `f64`.
        double => ColumnType::Double;
        /// Adds a boolean column, read as `bool`.
        boolean => ColumnType::Boolean;
        /// Adds a `VARCHAR(255)` column; [`length`](ColumnDefinition::length) changes the length.
        string => ColumnType::String(255);
        /// Adds a `CHAR(255)` column; [`length`](ColumnDefinition::length) changes the length.
        char => ColumnType::Char(255);
        /// Adds a `TINYTEXT` column (`TEXT` on Postgres and SQLite).
        tiny_text => ColumnType::TinyText;
        /// Adds a `TEXT` column.
        text => ColumnType::Text;
        /// Adds a `MEDIUMTEXT` column (`TEXT` on Postgres and SQLite).
        medium_text => ColumnType::MediumText;
        /// Adds a `LONGTEXT` column (`TEXT` on Postgres and SQLite).
        long_text => ColumnType::LongText;
        /// Adds a bytes column; a [`length`](ColumnDefinition::length) makes it `VARBINARY(n)` on
        /// MySQL.
        binary => ColumnType::Binary(None);
        /// Adds a date column.
        date => ColumnType::Date;
        /// Adds a time-of-day column, with the connection's time precision.
        time => ColumnType::Time(None);
        /// Adds a date and time column without a time zone, with the connection's time precision.
        date_time => ColumnType::DateTime(None);
        /// Adds a timestamp column, with the connection's time precision, read as jiff's
        /// `Timestamp`: `TIMESTAMP WITH TIME ZONE` on Postgres, and UTC by convention elsewhere.
        timestamp => ColumnType::Timestamp(None);
        /// Adds a JSON column (`JSONB` on Postgres).
        json => ColumnType::Json;
        /// Adds a UUID column, read as `Uuid`.
        uuid => ColumnType::Uuid;
        /// Adds a `CHAR(26)` column for a ULID.
        ulid => ColumnType::Char(26);
    }

    /// Adds a `DECIMAL(precision, scale)` column.
    pub fn decimal(&mut self, name: &str, precision: u8, scale: u8) -> &mut ColumnDefinition {
        self.add(name, ColumnType::Decimal { precision, scale })
    }

    /// Adds a text column limited to `values`: `ENUM` on MySQL, and `VARCHAR(255)` with a check
    /// constraint elsewhere.
    pub fn enumeration<S: Into<String>>(
        &mut self,
        name: &str,
        values: impl IntoIterator<Item = S>,
    ) -> &mut ColumnDefinition {
        let values = values.into_iter().map(Into::into).collect();
        self.add(name, ColumnType::Enum(values))
    }

    /// Adds a column of the type `ty`, used as written on every backend: `t.column("tags",
    /// "TEXT[]")`.
    pub fn column(&mut self, name: &str, ty: &str) -> &mut ColumnDefinition {
        self.add(name, ColumnType::Raw(ty.to_owned()))
    }

    /// Adds a `BIGINT` column for a foreign key, unsigned on MySQL and MariaDB to match
    /// [`id`](Self::id); [`constrained`](ColumnDefinition::constrained) adds the key.
    pub fn foreign_id(&mut self, name: &str) -> &mut ColumnDefinition {
        self.big_integer(name).unsigned()
    }

    /// Adds a UUID column for a foreign key.
    pub fn foreign_uuid(&mut self, name: &str) -> &mut ColumnDefinition {
        self.uuid(name)
    }

    /// Adds a ULID column for a foreign key.
    pub fn foreign_ulid(&mut self, name: &str) -> &mut ColumnDefinition {
        self.ulid(name)
    }

    /// Adds nullable `created_at` and `updated_at` timestamps; [`Timestamps::precision`] sets
    /// both columns' precision.
    pub fn timestamps(&mut self) -> Timestamps<'_> {
        self.timestamp("created_at").nullable();
        self.timestamp("updated_at").nullable();
        let at = self.columns.len() - 2;
        Timestamps {
            columns: &mut self.columns[at..],
        }
    }

    /// Adds a nullable `deleted_at` timestamp.
    pub fn soft_deletes(&mut self) -> &mut ColumnDefinition {
        self.timestamp("deleted_at").nullable()
    }

    /// Adds the columns of a polymorphic relation, `{name}_type` and `{name}_id`, and an index
    /// on them.
    pub fn morphs(&mut self, name: &str) {
        self.morph_columns(name, false);
    }

    /// Adds nullable columns of a polymorphic relation, and an index on them.
    pub fn nullable_morphs(&mut self, name: &str) {
        self.morph_columns(name, true);
    }

    /// Adds the columns of a polymorphic relation to models with UUID keys: `{name}_type`, and
    /// `{name}_id` as a UUID, with an index on them.
    pub fn uuid_morphs(&mut self, name: &str) {
        self.morph_columns_with(name, false, Self::uuid);
    }

    /// Adds nullable columns of a polymorphic relation to models with UUID keys, and an index on
    /// them.
    pub fn nullable_uuid_morphs(&mut self, name: &str) {
        self.morph_columns_with(name, true, Self::uuid);
    }

    /// Adds the columns of a polymorphic relation to models with ULID keys: `{name}_type`, and
    /// `{name}_id` as a ULID, with an index on them.
    pub fn ulid_morphs(&mut self, name: &str) {
        self.morph_columns_with(name, false, Self::ulid);
    }

    /// Adds nullable columns of a polymorphic relation to models with ULID keys, and an index on
    /// them.
    pub fn nullable_ulid_morphs(&mut self, name: &str) {
        self.morph_columns_with(name, true, Self::ulid);
    }

    fn morph_columns(&mut self, name: &str, nullable: bool) {
        self.morph_columns_with(name, nullable, Self::foreign_id);
    }

    fn morph_columns_with(
        &mut self,
        name: &str,
        nullable: bool,
        key: for<'a> fn(&'a mut Self, &str) -> &'a mut ColumnDefinition,
    ) {
        let (ty, id) = (format!("{name}_type"), format!("{name}_id"));
        self.string(&ty).def.nullable = nullable;
        key(self, &id).def.nullable = nullable;
        self.index([ty, id]);
    }

    // Keys and indexes.

    fn key(&mut self, columns: Vec<Name>, kind: IndexKind) -> &mut IndexDefinition {
        self.commands.push(Command::Index(self.indexes.len()));
        self.indexes.push(IndexDefinition {
            kind,
            columns,
            name: None,
            concurrently: false,
            using: None,
            language: None,
        });
        self.indexes.last_mut().expect("just added")
    }

    /// Adds the primary key: `t.primary(["post_id", "tag_id"])`.
    pub fn primary(&mut self, columns: impl IntoColumns) -> &mut IndexDefinition {
        self.key(columns.into_columns(), IndexKind::Primary)
    }

    /// Adds a unique index, named `{table}_{columns}_unique` unless [named](IndexDefinition::name).
    pub fn unique(&mut self, columns: impl IntoColumns) -> &mut IndexDefinition {
        self.key(columns.into_columns(), IndexKind::Unique)
    }

    /// Adds an index, named `{table}_{columns}_index` unless [named](IndexDefinition::name).
    pub fn index(&mut self, columns: impl IntoColumns) -> &mut IndexDefinition {
        self.key(columns.into_columns(), IndexKind::Index)
    }

    /// Adds a full-text index for [`db::search`](crate::db::search), named
    /// `{table}_{columns}_fulltext` unless [named](IndexDefinition::name).
    ///
    /// On MySQL and MariaDB it is a `FULLTEXT` index, which a search uses when it searches
    /// exactly these columns. On Postgres it is a GIN index on the `to_tsvector(..)` expression a
    /// search of these columns in this order writes, in the index's
    /// [`language`](IndexDefinition::language). SQLite has no full-text search here, and leaves
    /// the index out, so migrations run there unchanged.
    pub fn full_text(&mut self, columns: impl IntoColumns) -> &mut IndexDefinition {
        self.key(columns.into_columns(), IndexKind::FullText)
    }

    /// Adds a foreign key on `columns`, named `{table}_{columns}_foreign` unless
    /// [named](ForeignKeyDefinition::name): `t.foreign("user_id").on("users")`.
    pub fn foreign(&mut self, columns: impl IntoColumns) -> &mut ForeignKeyDefinition {
        self.commands.push(Command::Foreign(self.foreign_keys.len()));
        self.foreign_keys.push(ForeignKeyDefinition {
            columns: columns.into_columns(),
            ..ForeignKeyDefinition::default()
        });
        self.foreign_keys.last_mut().expect("just added")
    }

    /// Adds a check constraint named `name`, whose condition is the SQL `sql`:
    /// `t.check("price_positive", "price >= 0")`. MySQL enforces checks from version 8.0.16.
    pub fn check(&mut self, name: &str, sql: &str) {
        self.commands.push(Command::Check {
            name: name.to_owned().into(),
            expression: sql.to_owned(),
        });
    }

    /// Carries out each `ALTER TABLE` with `ALGORITHM=..` on MySQL and MariaDB, failing if the
    /// change can't be made that way. Other databases ignore it.
    pub fn algorithm(&mut self, algorithm: Algorithm) {
        self.algorithm = Some(algorithm);
    }

    /// Carries out each `ALTER TABLE` with `LOCK=..` on MySQL and MariaDB, failing if the change
    /// needs a stronger lock. Other databases ignore it.
    pub fn lock(&mut self, lock: AlterLock) {
        self.lock = Some(lock);
    }

    /// Creates the table as `TEMPORARY`: only the session that creates it sees it, and the
    /// database drops it when the session ends. Pooled connections are shared, so create one
    /// through [`Transaction::schema`](crate::db::Transaction::schema) or on a connection held for
    /// the work that uses it. Only when creating a table.
    pub fn temporary(&mut self) {
        self.options.temporary = true;
    }

    /// Sets the table's storage engine on MySQL and MariaDB, such as `InnoDB`. Other databases
    /// ignore it. Only when creating a table.
    pub fn engine(&mut self, engine: &str) {
        self.options.engine = Some(engine.to_owned());
    }

    /// Sets the default character set of the table's text columns on MySQL and MariaDB, such as
    /// `utf8mb4`. Other databases ignore it. Only when creating a table.
    pub fn charset(&mut self, charset: &str) {
        self.options.charset = Some(charset.to_owned());
    }

    /// Sets the default collation of the table's text columns on MySQL and MariaDB, such as
    /// `utf8mb4_unicode_ci`. Other databases ignore it, and take a collation per column
    /// ([`ColumnDefinition::collation`]). Only when creating a table.
    pub fn collation(&mut self, collation: &str) {
        self.options.collation = Some(collation.to_owned());
    }

    /// Sets the table's comment, when creating or altering it. SQLite has none, and ignores it.
    pub fn comment(&mut self, comment: &str) {
        self.options.comment = Some(comment.to_owned());
    }

    /// Places the columns `define` adds after `column`, in the order added, on MySQL and MariaDB:
    ///
    /// ```rust,no_run
    /// # async fn example() -> samavaya::Result<()> {
    /// samavaya::schema::table("users", |t| {
    ///     t.after("password", |t| {
    ///         t.string("address_line1");
    ///         t.string("address_line2").nullable();
    ///         t.string("city");
    ///     });
    /// })
    /// .await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Other databases add columns at the end, and ignore it.
    pub fn after(&mut self, column: &str, define: impl FnOnce(&mut Self)) {
        let start = self.columns.len();
        define(self);
        let mut previous: Name = column.to_owned().into();
        for column in &mut self.columns[start..] {
            let name = column.def.name.clone();
            column
                .def
                .position
                .get_or_insert(Position::After(std::mem::replace(&mut previous, name)));
        }
    }

    // Changes.

    fn alter(&mut self, command: AlterCommand) {
        self.commands.push(Command::Alter(Box::new(command)));
    }

    fn name_of(&self, key: impl IntoKeyName, kind: &str) -> Name {
        match key.into_key_name() {
            KeyName::Name(name) => name,
            KeyName::Columns(columns) => key_name(&self.table.name, &columns, kind),
        }
    }

    /// Drops columns: `t.drop_column(["votes", "avatar"])`.
    pub fn drop_column(&mut self, columns: impl IntoColumns) {
        for column in columns.into_columns() {
            self.alter(AlterCommand::DropColumn(column));
        }
    }

    /// Renames a column.
    pub fn rename_column(&mut self, from: &str, to: &str) {
        self.alter(AlterCommand::RenameColumn {
            from: from.to_owned().into(),
            to: to.to_owned().into(),
        });
    }

    /// Drops an index, given its name or its columns.
    pub fn drop_index(&mut self, index: impl IntoKeyName) {
        let name = self.name_of(index, "index");
        self.alter(AlterCommand::DropIndex(name));
    }

    /// Drops a full-text index, given its name or its columns. SQLite has none, and ignores it.
    pub fn drop_full_text(&mut self, index: impl IntoKeyName) {
        let name = self.name_of(index, "fulltext");
        self.alter(AlterCommand::DropFullText(name));
    }

    /// Drops a unique index, given its name or its columns.
    pub fn drop_unique(&mut self, index: impl IntoKeyName) {
        let name = self.name_of(index, "unique");
        self.alter(AlterCommand::DropUnique(name));
    }

    /// Drops the primary key.
    pub fn drop_primary(&mut self) {
        self.alter(AlterCommand::DropPrimary(None));
    }

    /// Drops a foreign key, given its name or its columns.
    pub fn drop_foreign(&mut self, key: impl IntoKeyName) {
        let foreign = match key.into_key_name() {
            KeyName::Name(name) => ForeignRef { name, columns: None },
            KeyName::Columns(columns) => ForeignRef {
                name: key_name(&self.table.name, &columns, "foreign"),
                columns: Some(columns),
            },
        };
        self.alter(AlterCommand::DropForeign(foreign));
    }

    /// Drops the check constraint named `name`.
    pub fn drop_check(&mut self, name: &str) {
        self.alter(AlterCommand::DropCheck(name.to_owned().into()));
    }

    /// Drops the foreign key on `column`, then the column.
    pub fn drop_constrained_foreign_id(&mut self, column: &str) {
        self.drop_foreign([column]);
        self.drop_column(column);
    }

    /// Renames an index.
    pub fn rename_index(&mut self, from: &str, to: &str) {
        self.alter(AlterCommand::RenameIndex {
            from: from.to_owned().into(),
            to: to.to_owned().into(),
        });
    }

    /// Drops `created_at` and `updated_at`.
    pub fn drop_timestamps(&mut self) {
        self.drop_column(["created_at", "updated_at"]);
    }

    /// Drops `deleted_at`.
    pub fn drop_soft_deletes(&mut self) {
        self.drop_column("deleted_at");
    }

    /// Drops the columns of a polymorphic relation and their index.
    pub fn drop_morphs(&mut self, name: &str) {
        let columns = [format!("{name}_type"), format!("{name}_id")];
        self.drop_index(columns.clone());
        self.drop_column(columns);
    }

    // Statements.

    fn foreign_key(&self, foreign: &ForeignKeyDefinition) -> Result<ForeignKey, &'static str> {
        let Some(table) = &foreign.table else {
            return Err("a foreign key needs the table it references, from `on`");
        };
        Ok(ForeignKey {
            name: foreign
                .name
                .clone()
                .unwrap_or_else(|| key_name(&self.table.name, &foreign.columns, "foreign")),
            columns: foreign.columns.clone(),
            table: crate::query::parse_table(table),
            references: foreign.references.clone().unwrap_or_else(|| vec!["id".into()]),
            on_delete: foreign.on_delete,
            on_update: foreign.on_update,
        })
    }

    fn index_constraint(&self, index: &IndexDefinition) -> Result<Constraint, &'static str> {
        if index.using.is_some() && !matches!(index.kind, IndexKind::Index) {
            return Err("only a plain index takes an index method");
        }
        if index.language.is_some() && !matches!(index.kind, IndexKind::FullText) {
            return Err("only a full-text index takes a language");
        }
        let kind = match index.kind {
            IndexKind::Primary => "primary",
            IndexKind::Unique => "unique",
            IndexKind::Index => "index",
            IndexKind::FullText => "fulltext",
        };
        let key = Key {
            name: index
                .name
                .clone()
                .unwrap_or_else(|| key_name(&self.table.name, &index.columns, kind)),
            columns: index.columns.clone(),
            named: index.name.is_some(),
            concurrently: index.concurrently,
            using: index.using.clone(),
            language: index.language.clone(),
        };
        Ok(match index.kind {
            IndexKind::Primary => Constraint::Primary(key),
            IndexKind::Unique => Constraint::Unique(key),
            IndexKind::Index => Constraint::Index(key),
            IndexKind::FullText => Constraint::FullText(key),
        })
    }

    /// The keys and indexes a column's modifiers add.
    fn column_constraints(&self, column: &ColumnDefinition) -> Result<Vec<Constraint>, &'static str> {
        if let Some(why) = column.invalid {
            return Err(why);
        }
        let columns = vec![column.def.name.clone()];
        let mut constraints = Vec::new();
        if column.primary {
            constraints.push(self.index_constraint(&IndexDefinition {
                kind: IndexKind::Primary,
                columns: columns.clone(),
                name: None,
                concurrently: false,
                using: None,
                language: None,
            })?);
        }
        if column.unique {
            constraints.push(self.index_constraint(&IndexDefinition {
                kind: IndexKind::Unique,
                columns: columns.clone(),
                name: None,
                concurrently: false,
                using: None,
                language: None,
            })?);
        }
        if column.full_text {
            constraints.push(self.index_constraint(&IndexDefinition {
                kind: IndexKind::FullText,
                columns: columns.clone(),
                name: None,
                concurrently: false,
                using: None,
                language: None,
            })?);
        }
        if column.index {
            constraints.push(self.index_constraint(&IndexDefinition {
                kind: IndexKind::Index,
                columns: columns.clone(),
                name: None,
                concurrently: false,
                using: None,
                language: None,
            })?);
        }
        match &column.foreign {
            Some(foreign) => {
                let mut foreign = foreign.clone();
                foreign.columns = columns;
                constraints.push(Constraint::Foreign(self.foreign_key(&foreign)?));
            }
            None if column.foreign_actions => {
                return Err("a column's foreign key actions need `constrained` first");
            }
            None => {}
        }
        Ok(constraints)
    }

    /// The `CREATE TABLE` statement.
    pub(crate) fn create(self) -> Result<SchemaStatement, &'static str> {
        let mut columns = Vec::new();
        let mut primary = Vec::new();
        let mut constraints = Vec::new();
        for command in &self.commands {
            match command {
                Command::Column(i) => {
                    let column = &self.columns[*i];
                    if column.change {
                        return Err("a table being created has no columns to change");
                    }
                    if column.def.using.is_some() {
                        return Err("`using` converts the values of a changed column: add `change`");
                    }
                    columns.push(column.def.clone());
                    for constraint in self.column_constraints(column)? {
                        match constraint {
                            // Primary key modifiers make one key, which may span columns.
                            Constraint::Primary(key) => primary.extend(key.columns),
                            constraint => constraints.push(constraint),
                        }
                    }
                }
                Command::Index(i) => constraints.push(self.index_constraint(&self.indexes[*i])?),
                Command::Foreign(i) => constraints.push(Constraint::Foreign(self.foreign_key(&self.foreign_keys[*i])?)),
                Command::Check { name, expression } => constraints.push(Constraint::Check {
                    name: name.clone(),
                    expression: expression.clone(),
                }),
                Command::Alter(_) => return Err("a table being created has nothing to drop or rename"),
            }
        }
        if !primary.is_empty() {
            let key = Key {
                name: key_name(&self.table.name, &primary, "primary"),
                columns: primary,
                named: false,
                concurrently: false,
                using: None,
                language: None,
            };
            constraints.insert(0, Constraint::Primary(key));
        }
        Ok(SchemaStatement::Create(CreateTable {
            table: self.table,
            columns,
            constraints,
            options: self.options,
        }))
    }

    /// The `ALTER TABLE` statement.
    pub(crate) fn alter_table(self) -> Result<SchemaStatement, &'static str> {
        let TableOptions {
            temporary,
            engine,
            charset,
            collation,
            comment,
        } = &self.options;
        let comment = comment.clone();
        if *temporary || engine.is_some() || charset.is_some() || collation.is_some() {
            return Err("`temporary`, `engine`, `charset` and `collation` apply only when creating a table");
        }
        let mut commands = Vec::new();
        for command in &self.commands {
            match command {
                Command::Column(i) => {
                    let column = &self.columns[*i];
                    if column.def.using.is_some() && !column.change {
                        return Err("`using` converts the values of a changed column: add `change`");
                    }
                    commands.push(if column.change {
                        AlterCommand::ChangeColumn(column.def.clone())
                    } else {
                        AlterCommand::AddColumn(column.def.clone())
                    });
                    commands.extend(self.column_constraints(column)?.into_iter().map(AlterCommand::Add));
                }
                Command::Index(i) => commands.push(AlterCommand::Add(self.index_constraint(&self.indexes[*i])?)),
                Command::Foreign(i) => {
                    commands.push(AlterCommand::Add(Constraint::Foreign(
                        self.foreign_key(&self.foreign_keys[*i])?,
                    )));
                }
                Command::Check { name, expression } => commands.push(AlterCommand::Add(Constraint::Check {
                    name: name.clone(),
                    expression: expression.clone(),
                })),
                Command::Alter(command) => commands.push((**command).clone()),
            }
        }
        Ok(SchemaStatement::Alter(AlterTable {
            table: self.table,
            commands,
            algorithm: self.algorithm,
            lock: self.lock,
            comment,
        }))
    }
}

/// A column being added or changed. Its modifiers chain: `t.string("email").nullable().unique()`.
#[derive(Debug)]
pub struct ColumnDefinition {
    def: ColumnDef,
    change: bool,
    primary: bool,
    unique: bool,
    index: bool,
    full_text: bool,
    foreign: Option<ForeignKeyDefinition>,
    /// Whether foreign key actions were set, which need a key.
    foreign_actions: bool,
    /// Why a modifier doesn't apply to the column.
    invalid: Option<&'static str>,
}

impl ColumnDefinition {
    fn new(name: &str, ty: ColumnType) -> Self {
        Self {
            def: ColumnDef {
                name: name.to_owned().into(),
                ty,
                nullable: false,
                default: None,
                on_update_current: false,
                auto_increment: false,
                comment: None,
                generated: None,
                position: None,
                starting_value: None,
                charset: None,
                collation: None,
                using: None,
                unsigned: false,
            },
            change: false,
            primary: false,
            unique: false,
            index: false,
            full_text: false,
            foreign: None,
            foreign_actions: false,
            invalid: None,
        }
    }

    /// Allows `NULL`. Columns are `NOT NULL` otherwise.
    pub fn nullable(&mut self) -> &mut Self {
        self.def.nullable = true;
        self
    }

    /// Sets the column's default, written into the SQL: a number, `bool` or string.
    pub fn default(&mut self, value: impl IntoDefault) -> &mut Self {
        self.def.default = Some(value.into_default());
        self
    }

    /// Sets the column's default to an SQL expression, used as written.
    pub fn default_raw(&mut self, sql: &str) -> &mut Self {
        self.def.default = Some(DefaultValue::Raw(sql.to_owned()));
        self
    }

    /// Defaults the column to the current time.
    pub fn use_current(&mut self) -> &mut Self {
        self.def.default = Some(DefaultValue::CurrentTimestamp);
        self
    }

    /// Sets the column to the current time whenever its row is updated. MySQL and MariaDB only.
    pub fn use_current_on_update(&mut self) -> &mut Self {
        self.def.on_update_current = true;
        self
    }

    /// Computes the column from the SQL expression `sql` when the row is written, and stores it.
    pub fn stored_as(&mut self, sql: &str) -> &mut Self {
        self.def.generated = Some(Generated {
            expression: sql.to_owned(),
            stored: true,
        });
        self
    }

    /// Computes the column from the SQL expression `sql` when it is read. Postgres has virtual
    /// generated columns from version 18.
    pub fn virtual_as(&mut self, sql: &str) -> &mut Self {
        self.def.generated = Some(Generated {
            expression: sql.to_owned(),
            stored: false,
        });
        self
    }

    /// Sets the length of a string, char or binary column.
    pub fn length(&mut self, length: u32) -> &mut Self {
        match &mut self.def.ty {
            ColumnType::String(n) | ColumnType::Char(n) => *n = length,
            ColumnType::Binary(n) => *n = Some(length),
            _ => {}
        }
        self
    }

    /// Sets the column's comment. SQLite has none, and ignores it.
    pub fn comment(&mut self, comment: &str) -> &mut Self {
        self.def.comment = Some(comment.to_owned());
        self
    }

    /// Makes an integer column `UNSIGNED` on MySQL and MariaDB, which have unsigned integers. Other
    /// databases ignore it. The column still reads into the signed Rust type, which holds every
    /// value up to its own maximum; a larger value fails to decode.
    pub fn unsigned(&mut self) -> &mut Self {
        if matches!(
            self.def.ty,
            ColumnType::TinyInteger
                | ColumnType::SmallInteger
                | ColumnType::MediumInteger
                | ColumnType::Integer
                | ColumnType::BigInteger
        ) {
            self.def.unsigned = true;
        } else {
            self.invalid = Some("only an integer column can be unsigned");
        }
        self
    }

    /// Sets how many fractional digits of seconds a time, date and time, or timestamp column
    /// keeps, from 0 to 6, instead of its connection's
    /// [`time_precision`](crate::db::Pools::time_precision). SQLite stores times as text, and
    /// ignores it.
    pub fn precision(&mut self, digits: u8) -> &mut Self {
        match &mut self.def.ty {
            ColumnType::Time(precision) | ColumnType::DateTime(precision) | ColumnType::Timestamp(precision) => {
                *precision = Some(digits);
                if digits > 6 {
                    self.invalid = Some("a time precision is at most 6 digits (microseconds)");
                }
            }
            _ => self.invalid = Some("only a time, date and time, or timestamp column has a precision"),
        }
        self
    }

    /// Sets the column's collation: `"C"` or `"und-x-icu"` on Postgres, `utf8mb4_bin` on MySQL
    /// and MariaDB, `NOCASE` on SQLite.
    pub fn collation(&mut self, collation: &str) -> &mut Self {
        self.def.collation = Some(collation.to_owned());
        self
    }

    /// Sets the character set of a text column on MySQL and MariaDB, such as `latin1`. Other
    /// databases ignore it.
    pub fn charset(&mut self, charset: &str) -> &mut Self {
        self.def.charset = Some(charset.to_owned());
        self
    }

    /// Converts the column's values with the SQL expression `sql` when [`change`](Self::change)
    /// changes its type on Postgres, instead of casting them: `t.date("birthday").using(
    /// "to_date(birthday, 'YYYY-MM-DD')").change()`. Other databases convert values themselves,
    /// and ignore it.
    pub fn using(&mut self, sql: &str) -> &mut Self {
        self.def.using = Some(sql.to_owned());
        self
    }

    /// Places the column after `column` when adding or changing it, on MySQL and MariaDB. Other
    /// databases, and a table being created, ignore it.
    pub fn after(&mut self, column: &str) -> &mut Self {
        self.def.position = Some(Position::After(column.to_owned().into()));
        self
    }

    /// Places the column first when adding or changing it, on MySQL and MariaDB. Other
    /// databases, and a table being created, ignore it.
    pub fn first(&mut self) -> &mut Self {
        self.def.position = Some(Position::First);
        self
    }

    /// Sets the first value of an auto-incrementing column, such as `t.id().starting_value(1000)`.
    pub fn starting_value(&mut self, value: u64) -> &mut Self {
        self.def.starting_value = Some(value);
        self
    }

    /// Makes the column the primary key, or part of it.
    pub fn primary(&mut self) -> &mut Self {
        self.primary = true;
        self
    }

    /// Adds a unique index on the column.
    pub fn unique(&mut self) -> &mut Self {
        self.unique = true;
        self
    }

    /// Adds an index on the column.
    pub fn index(&mut self) -> &mut Self {
        self.index = true;
        self
    }

    /// Adds a full-text index on the column: see [`Blueprint::full_text`].
    pub fn full_text(&mut self) -> &mut Self {
        self.full_text = true;
        self
    }

    /// Redefines an existing column instead of adding it, in
    /// [`schema::table`](super::table). Declare every modifier the column keeps: a modifier left
    /// out is removed.
    pub fn change(&mut self) -> &mut Self {
        self.change = true;
        self
    }

    /// Adds a foreign key on the column to the `id` of the table its name implies: `user_id`
    /// references `users`, and `author_post_id` references `author_posts`.
    pub fn constrained(&mut self) -> &mut Self {
        let stem = self.def.name.strip_suffix("_id").unwrap_or(&self.def.name);
        let table = plural(stem);
        self.constrained_on(&table)
    }

    /// Adds a foreign key on the column to the `id` of `table`.
    pub fn constrained_on(&mut self, table: &str) -> &mut Self {
        let foreign = self.foreign.get_or_insert_with(ForeignKeyDefinition::default);
        foreign.table = Some(table.to_owned());
        self
    }

    /// Sets the column the foreign key references, instead of `id`.
    pub fn references(&mut self, column: &str) -> &mut Self {
        let foreign = self.foreign.get_or_insert_with(ForeignKeyDefinition::default);
        foreign.references = Some(vec![column.to_owned().into()]);
        self
    }

    fn foreign_action(&mut self, set: impl FnOnce(&mut ForeignKeyDefinition)) -> &mut Self {
        match &mut self.foreign {
            Some(foreign) => set(foreign),
            None => self.foreign_actions = true,
        }
        self
    }

    /// Sets what the foreign key does when the referenced row is deleted.
    pub fn on_delete(&mut self, action: ForeignAction) -> &mut Self {
        self.foreign_action(|f| f.on_delete = Some(action))
    }

    /// Sets what the foreign key does when the referenced key changes.
    pub fn on_update(&mut self, action: ForeignAction) -> &mut Self {
        self.foreign_action(|f| f.on_update = Some(action))
    }

    /// Deletes the row when the row it references is deleted.
    pub fn cascade_on_delete(&mut self) -> &mut Self {
        self.on_delete(ForeignAction::Cascade)
    }

    /// Refuses to delete a row this one references.
    pub fn restrict_on_delete(&mut self) -> &mut Self {
        self.on_delete(ForeignAction::Restrict)
    }

    /// Sets the column to `NULL` when the row it references is deleted.
    pub fn null_on_delete(&mut self) -> &mut Self {
        self.on_delete(ForeignAction::SetNull)
    }

    /// Refuses to delete a row this one references, at the end of the statement.
    pub fn no_action_on_delete(&mut self) -> &mut Self {
        self.on_delete(ForeignAction::NoAction)
    }

    /// Updates the column when the key it references changes.
    pub fn cascade_on_update(&mut self) -> &mut Self {
        self.on_update(ForeignAction::Cascade)
    }

    /// Refuses to change a key this row references.
    pub fn restrict_on_update(&mut self) -> &mut Self {
        self.on_update(ForeignAction::Restrict)
    }

    /// Sets the column to `NULL` when the key it references changes.
    pub fn null_on_update(&mut self) -> &mut Self {
        self.on_update(ForeignAction::SetNull)
    }
}

/// The `created_at` and `updated_at` columns [`Blueprint::timestamps`] adds.
#[derive(Debug)]
pub struct Timestamps<'a> {
    columns: &'a mut [ColumnDefinition],
}

impl Timestamps<'_> {
    /// Sets how many fractional digits of seconds both columns keep: see
    /// [`ColumnDefinition::precision`].
    pub fn precision(&mut self, digits: u8) -> &mut Self {
        for column in self.columns.iter_mut() {
            column.precision(digits);
        }
        self
    }
}

/// A value a column can default to: an integer, float, `bool` or string.
pub trait IntoDefault {
    #[doc(hidden)]
    fn into_default(self) -> DefaultValue;
}

macro_rules! int_defaults {
    ($($ty:ty),*) => {$(
        impl IntoDefault for $ty {
            fn into_default(self) -> DefaultValue {
                DefaultValue::Int(self.into())
            }
        }
    )*};
}

int_defaults!(i8, i16, i32, i64, u8, u16, u32);

impl IntoDefault for f32 {
    fn into_default(self) -> DefaultValue {
        DefaultValue::Float(self.into())
    }
}

impl IntoDefault for f64 {
    fn into_default(self) -> DefaultValue {
        DefaultValue::Float(self)
    }
}

impl IntoDefault for bool {
    fn into_default(self) -> DefaultValue {
        DefaultValue::Bool(self)
    }
}

impl IntoDefault for &str {
    fn into_default(self) -> DefaultValue {
        DefaultValue::Text(self.to_owned())
    }
}

impl IntoDefault for String {
    fn into_default(self) -> DefaultValue {
        DefaultValue::Text(self)
    }
}

#[derive(Clone, Copy, Debug)]
enum IndexKind {
    Primary,
    Unique,
    Index,
    FullText,
}

/// A primary key, unique index or index being added.
#[derive(Debug)]
pub struct IndexDefinition {
    kind: IndexKind,
    columns: Vec<Name>,
    name: Option<Name>,
    concurrently: bool,
    using: Option<String>,
    language: Option<String>,
}

impl IndexDefinition {
    /// Sets the Postgres text search configuration of a full-text index, `english` by default.
    /// Searches use the index only with the same [`language`](crate::db::Search::language).
    /// Other databases ignore it.
    pub fn language(&mut self, language: &str) -> &mut Self {
        self.language = Some(language.to_owned());
        self
    }

    /// Builds a plain index with the index method `method`: `gin` or `gist` on Postgres, such as
    /// `t.index("tags").using("gin")` for a JSON column, or `hash` on MySQL and MariaDB. SQLite
    /// has one kind of index, and ignores it.
    pub fn using(&mut self, method: &str) -> &mut Self {
        self.using = Some(method.to_owned());
        self
    }

    /// Builds the index on an existing table without blocking writes: Postgres's `CREATE INDEX
    /// CONCURRENTLY`, which can't run in a transaction, so the migration must run without one.
    /// MySQL and MariaDB build indexes without blocking writes already, and other databases
    /// ignore it.
    pub fn concurrently(&mut self) -> &mut Self {
        self.concurrently = true;
        self
    }

    /// Names the index, instead of `{table}_{columns}_{kind}`. MySQL names every primary key
    /// `PRIMARY`.
    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = Some(name.to_owned().into());
        self
    }
}

/// A foreign key being added: `t.foreign("author_id").references("id").on("users")`.
#[derive(Debug, Clone, Default)]
pub struct ForeignKeyDefinition {
    columns: Vec<Name>,
    table: Option<String>,
    references: Option<Vec<Name>>,
    name: Option<Name>,
    on_delete: Option<ForeignAction>,
    on_update: Option<ForeignAction>,
}

impl ForeignKeyDefinition {
    /// Sets the columns the key references; `id` by default.
    pub fn references(&mut self, columns: impl IntoColumns) -> &mut Self {
        self.references = Some(columns.into_columns());
        self
    }

    /// Sets the table the key references.
    pub fn on(&mut self, table: &str) -> &mut Self {
        self.table = Some(table.to_owned());
        self
    }

    /// Names the key, instead of `{table}_{columns}_foreign`.
    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = Some(name.to_owned().into());
        self
    }

    /// Sets what the key does when the referenced row is deleted.
    pub fn on_delete(&mut self, action: ForeignAction) -> &mut Self {
        self.on_delete = Some(action);
        self
    }

    /// Sets what the key does when the referenced key changes.
    pub fn on_update(&mut self, action: ForeignAction) -> &mut Self {
        self.on_update = Some(action);
        self
    }

    /// Deletes the row when the row it references is deleted.
    pub fn cascade_on_delete(&mut self) -> &mut Self {
        self.on_delete(ForeignAction::Cascade)
    }

    /// Refuses to delete a row this one references.
    pub fn restrict_on_delete(&mut self) -> &mut Self {
        self.on_delete(ForeignAction::Restrict)
    }

    /// Sets the columns to `NULL` when the row they reference is deleted.
    pub fn null_on_delete(&mut self) -> &mut Self {
        self.on_delete(ForeignAction::SetNull)
    }

    /// Refuses to delete a row this one references, at the end of the statement.
    pub fn no_action_on_delete(&mut self) -> &mut Self {
        self.on_delete(ForeignAction::NoAction)
    }

    /// Updates the columns when the key they reference changes.
    pub fn cascade_on_update(&mut self) -> &mut Self {
        self.on_update(ForeignAction::Cascade)
    }

    /// Refuses to change a key this row references.
    pub fn restrict_on_update(&mut self) -> &mut Self {
        self.on_update(ForeignAction::Restrict)
    }

    /// Sets the columns to `NULL` when the key they reference changes.
    pub fn null_on_update(&mut self) -> &mut Self {
        self.on_update(ForeignAction::SetNull)
    }
}

/// The English plural of the last word of a snake_case name, for
/// [`constrained`](ColumnDefinition::constrained). Kept in step with `samavaya-macros`' `plural`,
/// which names model tables.
pub(crate) fn plural(name: &str) -> String {
    let (head, word) = match name.rfind('_') {
        Some(at) => name.split_at(at + 1),
        None => ("", name),
    };
    const IRREGULAR: &[(&str, &str)] = &[
        ("person", "people"),
        ("child", "children"),
        ("man", "men"),
        ("woman", "women"),
        ("mouse", "mice"),
        ("goose", "geese"),
        ("tooth", "teeth"),
        ("foot", "feet"),
        ("ox", "oxen"),
        ("datum", "data"),
        ("medium", "media"),
        ("index", "indices"),
        ("status", "statuses"),
    ];
    const UNCOUNTABLE: &[&str] = &[
        "equipment",
        "information",
        "money",
        "series",
        "species",
        "news",
        "sheep",
        "fish",
        "deer",
        "metadata",
        "feedback",
    ];

    let plural = if let Some((_, plural)) = IRREGULAR.iter().find(|(singular, _)| *singular == word) {
        (*plural).to_owned()
    } else if UNCOUNTABLE.contains(&word) {
        word.to_owned()
    } else if let Some(stem) = word.strip_suffix('y')
        && !stem.ends_with(['a', 'e', 'i', 'o', 'u'])
    {
        format!("{stem}ies")
    } else if word.ends_with(['s', 'x', 'z']) || word.ends_with("ch") || word.ends_with("sh") {
        format!("{word}es")
    } else {
        format!("{word}s")
    };
    format!("{head}{plural}")
}
