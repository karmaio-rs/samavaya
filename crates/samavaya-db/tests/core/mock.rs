//! An in-memory driver that implements every core trait.
//!
//! It records each statement it runs and answers `SELECT` with canned rows. Rows hold `Rc`, so
//! nothing here is `Send`: compiling these tests proves the core traits do not require it.

use std::{
    borrow::Cow,
    fmt,
    rc::Rc,
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use karmaio::stream::Stream;
use samavaya_db::{
    Arguments, Column, ColumnIndex, ConnectOptions, Connection, Database, Decode, Either, Encode, Error, Execute,
    Executor, Row, SqlStr, Statement, TransactionManager, Type, TypeInfo, Value, ValueRef,
    database::HasStatementCache,
    encode::IsNull,
    error::{BoxDynError, UnexpectedNullError},
};

#[derive(Debug)]
pub struct Mock;

impl Database for Mock {
    type Connection = MockConnection;
    type TransactionManager = MockTransactionManager;
    type Row = MockRow;
    type QueryResult = MockQueryResult;
    type Column = MockColumn;
    type TypeInfo = MockType;
    type Value = MockValue;
    type ValueRef<'r> = MockValueRef<'r>;
    type Arguments = MockArguments;
    type ArgumentBuffer = Vec<MockValue>;
    type Statement = MockStatement;
    type PoolSharing = samavaya_db::pool::PerCore;

    const NAME: &'static str = "Mock";
    const URL_SCHEMES: &'static [&'static str] = &["mock"];
}

impl HasStatementCache for Mock {}

#[derive(Debug, Clone, PartialEq)]
pub enum MockType {
    Int,
    Text,
    Null,
}

impl fmt::Display for MockType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl TypeInfo for MockType {
    fn is_null(&self) -> bool {
        *self == MockType::Null
    }

    fn name(&self) -> &str {
        match self {
            MockType::Int => "INT",
            MockType::Text => "TEXT",
            MockType::Null => "NULL",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum MockValue {
    Int(i64),
    Text(String),
    Null,
}

impl MockValue {
    fn ty(&self) -> MockType {
        match self {
            MockValue::Int(_) => MockType::Int,
            MockValue::Text(_) => MockType::Text,
            MockValue::Null => MockType::Null,
        }
    }
}

impl Value for MockValue {
    type Database = Mock;

    fn as_ref(&self) -> MockValueRef<'_> {
        MockValueRef(self)
    }

    fn type_info(&self) -> Cow<'_, MockType> {
        Cow::Owned(self.ty())
    }

    fn is_null(&self) -> bool {
        *self == MockValue::Null
    }
}

pub struct MockValueRef<'r>(&'r MockValue);

impl<'r> ValueRef<'r> for MockValueRef<'r> {
    type Database = Mock;

    fn to_owned(&self) -> MockValue {
        self.0.clone()
    }

    fn type_info(&self) -> Cow<'_, MockType> {
        Cow::Owned(self.0.ty())
    }

    fn is_null(&self) -> bool {
        *self.0 == MockValue::Null
    }
}

#[derive(Debug)]
pub struct MockColumn {
    ordinal: usize,
    name: &'static str,
    ty: MockType,
}

impl Column for MockColumn {
    type Database = Mock;

    fn ordinal(&self) -> usize {
        self.ordinal
    }

    fn name(&self) -> &str {
        self.name
    }

    fn type_info(&self) -> &MockType {
        &self.ty
    }
}

/// The columns of every canned row: `id INT, name TEXT`.
pub fn user_columns() -> Rc<[MockColumn]> {
    Rc::from(vec![
        MockColumn {
            ordinal: 0,
            name: "id",
            ty: MockType::Int,
        },
        MockColumn {
            ordinal: 1,
            name: "name",
            ty: MockType::Text,
        },
    ])
}

#[derive(Debug)]
pub struct MockRow {
    columns: Rc<[MockColumn]>,
    values: Vec<MockValue>,
}

impl Row for MockRow {
    type Database = Mock;

    fn columns(&self) -> &[MockColumn] {
        &self.columns
    }

    fn try_get_raw<I: ColumnIndex<Self>>(&self, index: I) -> Result<MockValueRef<'_>, Error> {
        Ok(MockValueRef(&self.values[index.index(self)?]))
    }
}

impl ColumnIndex<MockRow> for usize {
    fn index(&self, row: &MockRow) -> Result<usize, Error> {
        if *self >= row.len() {
            return Err(Error::ColumnIndexOutOfBounds {
                index: *self,
                len: row.len(),
            });
        }
        Ok(*self)
    }
}

impl ColumnIndex<MockRow> for &'_ str {
    fn index(&self, row: &MockRow) -> Result<usize, Error> {
        row.columns
            .iter()
            .position(|column| column.name == *self)
            .ok_or_else(|| Error::ColumnNotFound((*self).to_owned()))
    }
}

impl ColumnIndex<MockStatement> for usize {
    fn index(&self, statement: &MockStatement) -> Result<usize, Error> {
        if *self >= statement.columns.len() {
            return Err(Error::ColumnIndexOutOfBounds {
                index: *self,
                len: statement.columns.len(),
            });
        }
        Ok(*self)
    }
}

#[derive(Debug, Default)]
pub struct MockQueryResult {
    pub rows_affected: u64,
}

impl samavaya_db::QueryResult for MockQueryResult {
    fn rows_affected(&self) -> u64 {
        self.rows_affected
    }

    fn last_insert_id(&self) -> Option<i64> {
        None
    }
}

impl Extend<MockQueryResult> for MockQueryResult {
    fn extend<T: IntoIterator<Item = MockQueryResult>>(&mut self, iter: T) {
        for result in iter {
            self.rows_affected += result.rows_affected;
        }
    }
}

#[derive(Debug, Default)]
pub struct MockArguments {
    values: Vec<MockValue>,
}

impl Arguments for MockArguments {
    type Database = Mock;

    fn reserve(&mut self, additional: usize, _size: usize) {
        self.values.reserve(additional);
    }

    fn add<T: Encode<Mock> + Type<Mock>>(&mut self, value: T) -> Result<(), BoxDynError> {
        let mut buf = Vec::new();
        match value.encode(&mut buf)? {
            IsNull::Yes => self.values.push(MockValue::Null),
            IsNull::No => self.values.extend(buf),
        }
        Ok(())
    }

    fn len(&self) -> usize {
        self.values.len()
    }
}

#[derive(Debug, Clone)]
pub struct MockStatement {
    sql: SqlStr,
    columns: Rc<[MockColumn]>,
}

impl Statement for MockStatement {
    type Database = Mock;

    fn into_sql(self) -> SqlStr {
        self.sql
    }

    fn sql(&self) -> &SqlStr {
        &self.sql
    }

    fn parameters(&self) -> Option<Either<&[MockType], usize>> {
        None
    }

    fn columns(&self) -> &[MockColumn] {
        &self.columns
    }
}

/// A connection that records what it runs and answers `SELECT` with [`MockConnection::rows`].
#[derive(Debug, Default)]
pub struct MockConnection {
    /// Every statement run, with its bound arguments.
    pub log: Vec<String>,
    /// The `(id, name)` rows returned for `SELECT`.
    pub rows: Vec<(i64, &'static str)>,
    depth: usize,
    queued_rollbacks: usize,
    /// A number unique to this connection within its options' [`MockStats`].
    pub id: usize,
    stats: Arc<MockStats>,
}

/// Counts what connections opened with one [`MockOptions`] did.
#[derive(Debug, Default)]
pub struct MockStats {
    pub opened: AtomicUsize,
    pub closed: AtomicUsize,
    pub pings: AtomicUsize,
    /// Makes every ping fail while set.
    pub fail_pings: AtomicBool,
}

impl MockStats {
    pub fn opened(&self) -> usize {
        self.opened.load(Ordering::SeqCst)
    }

    pub fn closed(&self) -> usize {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn pings(&self) -> usize {
        self.pings.load(Ordering::SeqCst)
    }
}

impl MockConnection {
    pub fn with_rows(rows: &[(i64, &'static str)]) -> Self {
        Self {
            rows: rows.to_vec(),
            ..Self::default()
        }
    }

    fn run<'q, E: Execute<'q, Mock>>(&mut self, mut query: E) -> Vec<Result<Either<MockQueryResult, MockRow>, Error>> {
        let arguments = match query.take_arguments() {
            Ok(arguments) => arguments,
            Err(error) => return vec![Err(Error::Encode(error))],
        };
        let sql = query.sql();
        match arguments {
            Some(arguments) => self.log.push(format!("{} {:?}", sql.as_str(), arguments.values)),
            None => self.log.push(sql.as_str().to_owned()),
        }

        if !sql.as_str().starts_with("SELECT") {
            return vec![Ok(Either::Left(MockQueryResult { rows_affected: 1 }))];
        }

        let columns = user_columns();
        let mut out: Vec<_> = self
            .rows
            .iter()
            .map(|(id, name)| {
                Ok(Either::Right(MockRow {
                    columns: Rc::clone(&columns),
                    values: vec![MockValue::Int(*id), MockValue::Text((*name).to_owned())],
                }))
            })
            .collect();
        out.push(Ok(Either::Left(MockQueryResult { rows_affected: 0 })));
        out
    }
}

/// A stream over items computed up front.
pub struct Ready<T>(std::vec::IntoIter<T>);

impl<T> Stream for Ready<T> {
    type Item = T;

    async fn next(&mut self) -> Option<T> {
        self.0.next()
    }
}

impl<'c> Executor<'c> for &'c mut MockConnection {
    type Database = Mock;

    fn fetch_many<'q, E>(self, query: E) -> impl Stream<Item = Result<Either<MockQueryResult, MockRow>, Error>>
    where
        E: 'q + Execute<'q, Mock>,
    {
        Ready(self.run(query).into_iter())
    }

    async fn fetch_optional<'q, E>(self, query: E) -> Result<Option<MockRow>, Error>
    where
        E: 'q + Execute<'q, Mock>,
    {
        for item in self.run(query) {
            if let Either::Right(row) = item? {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    async fn prepare_with(self, sql: SqlStr, _parameters: &[MockType]) -> Result<MockStatement, Error> {
        self.log.push(format!("PREPARE {}", sql.as_str()));
        Ok(MockStatement {
            sql,
            columns: user_columns(),
        })
    }
}

impl Connection for MockConnection {
    type Database = Mock;
    type Options = MockOptions;

    async fn close(self) -> Result<(), Error> {
        self.stats.closed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn close_hard(self) -> Result<(), Error> {
        self.stats.closed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn ping(&mut self) -> Result<(), Error> {
        self.stats.pings.fetch_add(1, Ordering::SeqCst);
        if self.stats.fail_pings.load(Ordering::SeqCst) {
            return Err(Error::Protocol("ping failed".to_owned()));
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), Error> {
        for _ in 0..self.queued_rollbacks {
            self.log.push("ROLLBACK".to_owned());
        }
        self.queued_rollbacks = 0;
        Ok(())
    }

    fn should_flush(&self) -> bool {
        self.queued_rollbacks > 0
    }
}

pub struct MockTransactionManager;

impl TransactionManager for MockTransactionManager {
    type Database = Mock;

    // Follows the `begin` contract: the depth counts the new level before anything is sent.
    async fn begin(conn: &mut MockConnection, statement: Option<SqlStr>) -> Result<(), Error> {
        let depth = conn.depth;
        if depth > 0 && statement.is_some() {
            return Err(Error::InvalidSavePointStatement);
        }

        conn.depth += 1;
        match statement {
            Some(statement) => conn.log.push(statement.as_str().to_owned()),
            None if depth == 0 => conn.log.push("BEGIN".to_owned()),
            None => conn.log.push(format!("SAVEPOINT sp{depth}")),
        }

        // `BEGIN SLOW` never completes, to test a `begin` that is dropped mid-flight.
        if conn.log.last().is_some_and(|entry| entry == "BEGIN SLOW") {
            std::future::pending::<()>().await;
        }
        Ok(())
    }

    async fn commit(conn: &mut MockConnection) -> Result<(), Error> {
        conn.depth -= 1;
        let entry = if conn.depth == 0 {
            "COMMIT".to_owned()
        } else {
            format!("RELEASE sp{}", conn.depth)
        };
        conn.log.push(entry);
        Ok(())
    }

    async fn rollback(conn: &mut MockConnection) -> Result<(), Error> {
        conn.depth -= 1;
        let entry = if conn.depth == 0 {
            "ROLLBACK".to_owned()
        } else {
            format!("ROLLBACK TO sp{}", conn.depth)
        };
        conn.log.push(entry);
        Ok(())
    }

    fn start_rollback(conn: &mut MockConnection) {
        conn.depth -= 1;
        conn.queued_rollbacks += 1;
    }

    fn get_transaction_depth(conn: &MockConnection) -> usize {
        conn.depth
    }
}

#[derive(Debug, Clone, Default)]
pub struct MockOptions {
    pub stats: Arc<MockStats>,
}

impl FromStr for MockOptions {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        Self::from_url(&s.parse().map_err(|error| Error::Configuration(Box::new(error)))?)
    }
}

impl ConnectOptions for MockOptions {
    fn log_statements(self, _level: tracing::level_filters::LevelFilter) -> Self {
        self
    }

    fn log_slow_statements(self, _level: tracing::level_filters::LevelFilter, _duration: std::time::Duration) -> Self {
        self
    }

    type Connection = MockConnection;

    fn from_url(url: &url::Url) -> Result<Self, Error> {
        if url.scheme() == "mock" {
            Ok(MockOptions::default())
        } else {
            Err(Error::Configuration(
                format!("unsupported scheme `{}`", url.scheme()).into(),
            ))
        }
    }

    fn to_url_lossy(&self) -> url::Url {
        "mock://".parse().expect("valid URL")
    }

    async fn connect(&self) -> Result<MockConnection, Error> {
        let id = self.stats.opened.fetch_add(1, Ordering::SeqCst);
        Ok(MockConnection {
            id,
            stats: self.stats.clone(),
            ..MockConnection::default()
        })
    }
}

impl Type<Mock> for i64 {
    fn type_info() -> MockType {
        MockType::Int
    }
}

impl Encode<Mock> for i64 {
    fn encode_by_ref(&self, buf: &mut Vec<MockValue>) -> Result<IsNull, BoxDynError> {
        buf.push(MockValue::Int(*self));
        Ok(IsNull::No)
    }
}

impl Decode<'_, Mock> for i64 {
    fn decode(value: MockValueRef<'_>) -> Result<Self, BoxDynError> {
        match value.0 {
            MockValue::Int(int) => Ok(*int),
            MockValue::Null => Err(Box::new(UnexpectedNullError)),
            other => Err(format!("expected an integer, found {other:?}").into()),
        }
    }
}

impl Type<Mock> for str {
    fn type_info() -> MockType {
        MockType::Text
    }
}

impl Type<Mock> for String {
    fn type_info() -> MockType {
        MockType::Text
    }
}

impl Encode<Mock> for &'_ str {
    fn encode_by_ref(&self, buf: &mut Vec<MockValue>) -> Result<IsNull, BoxDynError> {
        buf.push(MockValue::Text((*self).to_owned()));
        Ok(IsNull::No)
    }
}

impl Encode<Mock> for String {
    fn encode_by_ref(&self, buf: &mut Vec<MockValue>) -> Result<IsNull, BoxDynError> {
        buf.push(MockValue::Text(self.clone()));
        Ok(IsNull::No)
    }
}

impl<'r> Decode<'r, Mock> for &'r str {
    fn decode(value: MockValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.0 {
            MockValue::Text(text) => Ok(text),
            MockValue::Null => Err(Box::new(UnexpectedNullError)),
            other => Err(format!("expected text, found {other:?}").into()),
        }
    }
}

impl Decode<'_, Mock> for String {
    fn decode(value: MockValueRef<'_>) -> Result<Self, BoxDynError> {
        <&str as Decode<Mock>>::decode(value).map(ToOwned::to_owned)
    }
}
