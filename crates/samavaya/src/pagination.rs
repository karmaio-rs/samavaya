//! Pagination: a query's rows one page at a time, by page number or by cursor.
//!
//! ```rust,ignore
//! // Page 2, 15 per page, with the total.
//! let page = Post::query().order_by(Post::id).paginate(15).page(2).await?;
//! assert_eq!((page.current_page(), page.last_page()), (2, 4));
//!
//! // Without the count: only whether another page follows.
//! let page = db::table("users").order_by("name").simple_paginate::<User>(15).page(3).await?;
//!
//! // After a cursor: the next page starts after the last row of the page before.
//! let page = Post::query()
//!     .order_by(Post::created_at.desc())
//!     .order_by(Post::id.desc())
//!     .cursor_paginate(15)
//!     .cursor(request.cursor.as_deref())
//!     .await?;
//! let next = page.next_cursor().map(ToString::to_string);
//! ```
//!
//! Paginators hold the page's items and where the page is; the page number or cursor comes in
//! explicitly (`.page(..)`, `.cursor(..)`), and building URLs and links from them is the
//! framework's. With the `serde` feature they serialize as JSON without the URLs, for
//! the framework to add beside them. Model queries load their eager relations for each page, as `get` does.
//!
//! [`paginate`](crate::db::Builder::paginate) counts the rows with a second query;
//! [`simple_paginate`](crate::db::Builder::simple_paginate) reads one extra row instead.
//! Both skip rows with `OFFSET`. [`cursor_paginate`](crate::db::Builder::cursor_paginate)
//! filters on the ordered columns of the last row instead, so deep pages stay fast and rows
//! inserted meanwhile don't shift pages. Its order must identify each row (end it with the key)
//! and its columns must not be `NULL`; a model query without an order is ordered by its key.

use std::cell::RefCell;
use std::fmt;
use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::str::FromStr;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use samavaya_db::{Database, FromRow};

use crate::backend::Backend;
use crate::db::{Builder, Record};
use crate::error::{Error, Result};
use crate::query::Reader;
use crate::sql::ast::{self, Cast, Compare};

/// Decodes an item from a row.
type Decode<T, DB> = fn(&<DB as Database>::Row) -> std::result::Result<T, samavaya_db::Error>;

fn decode_row<T, DB: Backend>(row: &DB::Row) -> std::result::Result<T, samavaya_db::Error>
where
    T: for<'r> FromRow<'r, DB::Row>,
{
    T::from_row(row)
}

fn per_page_error() -> Error {
    Error::InvalidQuery("a page holds at least one row")
}

// Paginators.

/// A page of a query's rows by page number, with the total number of rows: from
/// [`paginate`](crate::db::Builder::paginate), or [`new`](Self::new) for rows read another way.
#[derive(Debug, Clone, PartialEq)]
pub struct Paginator<T> {
    items: Vec<T>,
    total: u64,
    per_page: u64,
    current_page: u64,
}

impl<T> Paginator<T> {
    /// A page of `items`, page `current_page` (from 1) of pages of `per_page` among `total`
    /// rows.
    pub fn new(items: Vec<T>, total: u64, per_page: u64, current_page: u64) -> Self {
        Self {
            items,
            total,
            per_page: per_page.max(1),
            current_page: current_page.max(1),
        }
    }

    /// The page's items.
    pub fn items(&self) -> &[T] {
        &self.items
    }

    /// The page's items, owned.
    pub fn into_items(self) -> Vec<T> {
        self.items
    }

    /// The number of items on the page.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the page has no items.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The number of rows across all pages.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// The most items a page holds.
    pub fn per_page(&self) -> u64 {
        self.per_page
    }

    /// The page's number, from 1.
    pub fn current_page(&self) -> u64 {
        self.current_page
    }

    /// The number of the last page: 1 when there are no rows.
    pub fn last_page(&self) -> u64 {
        self.total.div_ceil(self.per_page).max(1)
    }

    /// Whether this is the first page.
    pub fn on_first_page(&self) -> bool {
        self.current_page == 1
    }

    /// Whether a page follows this one.
    pub fn has_more_pages(&self) -> bool {
        self.current_page < self.last_page()
    }

    /// The number of the page before, if any.
    pub fn previous_page(&self) -> Option<u64> {
        (self.current_page > 1).then(|| self.current_page - 1)
    }

    /// The number of the page after, if any.
    pub fn next_page(&self) -> Option<u64> {
        self.has_more_pages().then(|| self.current_page + 1)
    }

    /// The position of the page's first item among all rows, from 1; `None` for an empty page.
    /// The JSON form calls it `from`.
    pub fn first_item(&self) -> Option<u64> {
        (!self.items.is_empty()).then(|| (self.current_page - 1) * self.per_page + 1)
    }

    /// The position of the page's last item among all rows; `None` for an empty page. The
    /// JSON form calls it `to`.
    pub fn last_item(&self) -> Option<u64> {
        self.first_item().map(|from| from + self.items.len() as u64 - 1)
    }

    /// The same page with each item converted by `f`.
    pub fn map<U>(self, f: impl FnMut(T) -> U) -> Paginator<U> {
        Paginator {
            items: self.items.into_iter().map(f).collect(),
            total: self.total,
            per_page: self.per_page,
            current_page: self.current_page,
        }
    }
}

/// A page of a query's rows by page number, knowing only whether another page follows: from
/// [`simple_paginate`](crate::db::Builder::simple_paginate), which doesn't count the rows.
#[derive(Debug, Clone, PartialEq)]
pub struct SimplePaginator<T> {
    items: Vec<T>,
    per_page: u64,
    current_page: u64,
    has_more: bool,
}

impl<T> SimplePaginator<T> {
    /// A page of `items`, page `current_page` (from 1) of pages of `per_page`, which another
    /// page follows if `has_more`.
    pub fn new(items: Vec<T>, per_page: u64, current_page: u64, has_more: bool) -> Self {
        Self {
            items,
            per_page: per_page.max(1),
            current_page: current_page.max(1),
            has_more,
        }
    }

    /// The page's items.
    pub fn items(&self) -> &[T] {
        &self.items
    }

    /// The page's items, owned.
    pub fn into_items(self) -> Vec<T> {
        self.items
    }

    /// The number of items on the page.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the page has no items.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The most items a page holds.
    pub fn per_page(&self) -> u64 {
        self.per_page
    }

    /// The page's number, from 1.
    pub fn current_page(&self) -> u64 {
        self.current_page
    }

    /// Whether this is the first page.
    pub fn on_first_page(&self) -> bool {
        self.current_page == 1
    }

    /// Whether a page follows this one.
    pub fn has_more_pages(&self) -> bool {
        self.has_more
    }

    /// The number of the page before, if any.
    pub fn previous_page(&self) -> Option<u64> {
        (self.current_page > 1).then(|| self.current_page - 1)
    }

    /// The number of the page after, if any.
    pub fn next_page(&self) -> Option<u64> {
        self.has_more.then(|| self.current_page + 1)
    }

    /// The position of the page's first item among all rows, from 1; `None` for an empty page.
    /// The JSON form calls it `from`.
    pub fn first_item(&self) -> Option<u64> {
        (!self.items.is_empty()).then(|| (self.current_page - 1) * self.per_page + 1)
    }

    /// The position of the page's last item among all rows; `None` for an empty page. The
    /// JSON form calls it `to`.
    pub fn last_item(&self) -> Option<u64> {
        self.first_item().map(|from| from + self.items.len() as u64 - 1)
    }

    /// The same page with each item converted by `f`.
    pub fn map<U>(self, f: impl FnMut(T) -> U) -> SimplePaginator<U> {
        SimplePaginator {
            items: self.items.into_iter().map(f).collect(),
            per_page: self.per_page,
            current_page: self.current_page,
            has_more: self.has_more,
        }
    }
}

/// A page of a query's rows after (or before) a cursor: from
/// [`cursor_paginate`](crate::db::Builder::cursor_paginate).
#[derive(Debug, Clone, PartialEq)]
pub struct CursorPaginator<T> {
    items: Vec<T>,
    per_page: u64,
    next: Option<Cursor>,
    previous: Option<Cursor>,
}

impl<T> CursorPaginator<T> {
    /// A page of `items` of pages of `per_page`, with the cursors of the pages around it.
    pub fn new(items: Vec<T>, per_page: u64, next: Option<Cursor>, previous: Option<Cursor>) -> Self {
        Self {
            items,
            per_page: per_page.max(1),
            next,
            previous,
        }
    }

    /// The page's items.
    pub fn items(&self) -> &[T] {
        &self.items
    }

    /// The page's items, owned.
    pub fn into_items(self) -> Vec<T> {
        self.items
    }

    /// The number of items on the page.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the page has no items.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The most items a page holds.
    pub fn per_page(&self) -> u64 {
        self.per_page
    }

    /// The cursor of the page after, if one follows.
    pub fn next_cursor(&self) -> Option<&Cursor> {
        self.next.as_ref()
    }

    /// The cursor of the page before, if this isn't the first page.
    pub fn previous_cursor(&self) -> Option<&Cursor> {
        self.previous.as_ref()
    }

    /// Whether this is the first page.
    pub fn on_first_page(&self) -> bool {
        self.previous.is_none()
    }

    /// Whether a page follows this one.
    pub fn has_more_pages(&self) -> bool {
        self.next.is_some()
    }

    /// The same page with each item converted by `f`.
    pub fn map<U>(self, f: impl FnMut(T) -> U) -> CursorPaginator<U> {
        CursorPaginator {
            items: self.items.into_iter().map(f).collect(),
            per_page: self.per_page,
            next: self.next,
            previous: self.previous,
        }
    }
}

macro_rules! iterate {
    ($($paginator:ident),*) => {$(
        impl<T> IntoIterator for $paginator<T> {
            type Item = T;
            type IntoIter = std::vec::IntoIter<T>;

            fn into_iter(self) -> Self::IntoIter {
                self.items.into_iter()
            }
        }

        impl<'a, T> IntoIterator for &'a $paginator<T> {
            type Item = &'a T;
            type IntoIter = std::slice::Iter<'a, T>;

            fn into_iter(self) -> Self::IntoIter {
                self.items.iter()
            }
        }
    )*};
}

iterate!(Paginator, SimplePaginator, CursorPaginator);

// Serialization.

/// The JSON for a page, without the URLs, which the framework adds beside it:
/// `current_page`, `data`, `from`, `last_page`, `per_page`, `to` and `total`. `from` and `to`
/// are `null` on an empty page.
#[cfg(feature = "serde")]
#[cfg_attr(docsrs, doc(cfg(feature = "serde")))]
impl<T: serde::Serialize> serde::Serialize for Paginator<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;

        let mut page = serializer.serialize_struct("Paginator", 7)?;
        page.serialize_field("current_page", &self.current_page)?;
        page.serialize_field("data", &self.items)?;
        page.serialize_field("from", &self.first_item())?;
        page.serialize_field("last_page", &self.last_page())?;
        page.serialize_field("per_page", &self.per_page)?;
        page.serialize_field("to", &self.last_item())?;
        page.serialize_field("total", &self.total)?;
        page.end()
    }
}

/// The JSON for a page, without the URLs, which the framework adds beside it:
/// `current_page`, `data`, `from`, `per_page` and `to`. `from` and `to` are `null` on an empty
/// page.
#[cfg(feature = "serde")]
#[cfg_attr(docsrs, doc(cfg(feature = "serde")))]
impl<T: serde::Serialize> serde::Serialize for SimplePaginator<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;

        let mut page = serializer.serialize_struct("SimplePaginator", 5)?;
        page.serialize_field("current_page", &self.current_page)?;
        page.serialize_field("data", &self.items)?;
        page.serialize_field("from", &self.first_item())?;
        page.serialize_field("per_page", &self.per_page)?;
        page.serialize_field("to", &self.last_item())?;
        page.end()
    }
}

/// The JSON for a page, without the URLs, which the framework adds beside it: `data`,
/// `per_page`, `next_cursor` and `prev_cursor`, the cursors as their text or `null`.
#[cfg(feature = "serde")]
#[cfg_attr(docsrs, doc(cfg(feature = "serde")))]
impl<T: serde::Serialize> serde::Serialize for CursorPaginator<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;

        let mut page = serializer.serialize_struct("CursorPaginator", 4)?;
        page.serialize_field("data", &self.items)?;
        page.serialize_field("per_page", &self.per_page)?;
        page.serialize_field("next_cursor", &self.next.as_ref().map(Cursor::encode))?;
        page.serialize_field("prev_cursor", &self.previous.as_ref().map(Cursor::encode))?;
        page.end()
    }
}

// Cursors.

/// Where a cursor-paginated page starts: the ordered columns' values of the row it follows (or
/// precedes, for the page before). It travels as opaque, URL-safe text: [`Display`](fmt::Display)
/// writes it and [`FromStr`] or [`decode`](Self::decode) reads it back.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Cursor {
    backward: bool,
    values: Vec<CursorValue>,
}

/// An ordered column's value: integers as such, other values as the database prints them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum CursorValue {
    Int(i64),
    Text(String),
}

impl Cursor {
    /// Whether the cursor points to the page before its row rather than the page after.
    pub fn points_to_previous(&self) -> bool {
        self.backward
    }

    /// The cursor as URL-safe text.
    pub fn encode(&self) -> String {
        let mut bytes = vec![if self.backward { b'p' } else { b'n' }];
        for value in &self.values {
            match value {
                CursorValue::Int(int) => {
                    bytes.push(b'i');
                    bytes.extend_from_slice(&int.to_be_bytes());
                }
                CursorValue::Text(text) => {
                    bytes.push(b's');
                    bytes.extend_from_slice(&u32::try_from(text.len()).unwrap_or(u32::MAX).to_be_bytes());
                    bytes.extend_from_slice(text.as_bytes());
                }
            }
        }
        URL_SAFE_NO_PAD.encode(bytes)
    }

    /// Reads a cursor [`encode`](Self::encode) wrote.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidCursor`] if `text` isn't one.
    pub fn decode(text: &str) -> Result<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(text).map_err(|_| Error::InvalidCursor)?;
        let (direction, mut rest) = bytes.split_first().ok_or(Error::InvalidCursor)?;
        let backward = match direction {
            b'n' => false,
            b'p' => true,
            _ => return Err(Error::InvalidCursor),
        };
        let mut values = Vec::new();
        while let Some((tag, tail)) = rest.split_first() {
            match tag {
                b'i' => {
                    let (int, tail) = tail.split_first_chunk::<8>().ok_or(Error::InvalidCursor)?;
                    values.push(CursorValue::Int(i64::from_be_bytes(*int)));
                    rest = tail;
                }
                b's' => {
                    let (len, tail) = tail.split_first_chunk::<4>().ok_or(Error::InvalidCursor)?;
                    let len = u32::from_be_bytes(*len) as usize;
                    if tail.len() < len {
                        return Err(Error::InvalidCursor);
                    }
                    let (text, tail) = tail.split_at(len);
                    let text = String::from_utf8(text.to_vec()).map_err(|_| Error::InvalidCursor)?;
                    values.push(CursorValue::Text(text));
                    rest = tail;
                }
                _ => return Err(Error::InvalidCursor),
            }
        }
        if values.is_empty() {
            return Err(Error::InvalidCursor);
        }
        Ok(Self { backward, values })
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}

impl FromStr for Cursor {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        Self::decode(text)
    }
}

/// A cursor to start a page from: a [`Cursor`], its text (`&str`, `String`), or an `Option` of
/// either, where `None` (or empty text) means the first page.
pub trait IntoCursor {
    #[doc(hidden)]
    fn __into_cursor(self) -> Result<Option<Cursor>>;
}

impl IntoCursor for Cursor {
    fn __into_cursor(self) -> Result<Option<Cursor>> {
        Ok(Some(self))
    }
}

impl IntoCursor for &Cursor {
    fn __into_cursor(self) -> Result<Option<Cursor>> {
        Ok(Some(self.clone()))
    }
}

impl IntoCursor for &str {
    fn __into_cursor(self) -> Result<Option<Cursor>> {
        if self.is_empty() {
            Ok(None)
        } else {
            Cursor::decode(self).map(Some)
        }
    }
}

impl IntoCursor for String {
    fn __into_cursor(self) -> Result<Option<Cursor>> {
        self.as_str().__into_cursor()
    }
}

impl IntoCursor for &String {
    fn __into_cursor(self) -> Result<Option<Cursor>> {
        self.as_str().__into_cursor()
    }
}

impl<C: IntoCursor> IntoCursor for Option<C> {
    fn __into_cursor(self) -> Result<Option<Cursor>> {
        match self {
            Some(cursor) => cursor.__into_cursor(),
            None => Ok(None),
        }
    }
}

// Reading pages.

/// A page by number to read: from [`paginate`](crate::db::Builder::paginate). Set the page
/// with [`page`](Self::page), then await it.
#[must_use = "a page does nothing until awaited"]
pub struct Paginate<T, DB: Backend> {
    query: Builder<T, DB>,
    reader: Option<Reader<T, DB>>,
    decode: Decode<T, DB>,
    per_page: u64,
    page: u64,
}

impl<T, DB: Backend> fmt::Debug for Paginate<T, DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Paginate")
            .field("query", &self.query)
            .field("per_page", &self.per_page)
            .field("page", &self.page)
            .finish_non_exhaustive()
    }
}

impl<T: 'static, DB: Backend> Paginate<T, DB> {
    fn new(query: Builder<T, DB>, reader: Option<Reader<T, DB>>, decode: Decode<T, DB>, per_page: u64) -> Self {
        let mut query = query;
        query.select.limit = None;
        query.select.offset = None;
        Self {
            query,
            reader,
            decode,
            per_page,
            page: 1,
        }
    }

    /// Reads page `page`, from 1; `None` (the default) or 0 reads the first.
    pub fn page(mut self, page: impl Into<Option<u64>>) -> Self {
        self.page = page.into().unwrap_or(1).max(1);
        self
    }

    /// The rows of the page, and one more when `extra`.
    async fn read(&self, total: Option<u64>, extra: bool) -> Result<Vec<T>> {
        let offset = (self.page - 1).saturating_mul(self.per_page);
        if total.is_some_and(|total| offset >= total) {
            return Ok(Vec::new());
        }
        let mut select = self.query.select.clone();
        select.limit = Some(self.per_page + u64::from(extra));
        select.offset = Some(offset).filter(|&offset| offset > 0);
        self.query.read_records(select, self.reader, self.decode).await
    }

    async fn paginate(self) -> Result<Paginator<T>> {
        if self.per_page == 0 {
            return Err(per_page_error());
        }
        let total = self.query.count().await?;
        let items = self.read(Some(total), false).await?;
        Ok(Paginator::new(items, total, self.per_page, self.page))
    }

    async fn simple_paginate(self) -> Result<SimplePaginator<T>> {
        if self.per_page == 0 {
            return Err(per_page_error());
        }
        let mut items = self.read(None, true).await?;
        let has_more = items.len() as u64 > self.per_page;
        items.truncate(self.per_page as usize);
        Ok(SimplePaginator::new(items, self.per_page, self.page, has_more))
    }
}

impl<T: 'static, DB: Backend> IntoFuture for Paginate<T, DB> {
    type Output = Result<Paginator<T>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output>>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.paginate())
    }
}

/// A page by number to read without counting the rows: from
/// [`simple_paginate`](crate::db::Builder::simple_paginate). Set the page with
/// [`page`](Self::page), then await it.
#[must_use = "a page does nothing until awaited"]
pub struct SimplePaginate<T, DB: Backend>(Paginate<T, DB>);

impl<T, DB: Backend> fmt::Debug for SimplePaginate<T, DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SimplePaginate").field(&self.0).finish()
    }
}

impl<T: 'static, DB: Backend> SimplePaginate<T, DB> {
    /// Reads page `page`, from 1; `None` (the default) or 0 reads the first.
    pub fn page(self, page: impl Into<Option<u64>>) -> Self {
        Self(self.0.page(page))
    }
}

impl<T: 'static, DB: Backend> IntoFuture for SimplePaginate<T, DB> {
    type Output = Result<SimplePaginator<T>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output>>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.0.simple_paginate())
    }
}

/// A page after a cursor to read: from
/// [`cursor_paginate`](crate::db::Builder::cursor_paginate). Set the cursor with
/// [`cursor`](Self::cursor), then await it.
#[must_use = "a page does nothing until awaited"]
pub struct CursorPaginate<T, DB: Backend> {
    query: Builder<T, DB>,
    reader: Option<Reader<T, DB>>,
    decode: Decode<T, DB>,
    per_page: u64,
    cursor: Result<Option<Cursor>>,
}

impl<T, DB: Backend> fmt::Debug for CursorPaginate<T, DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CursorPaginate")
            .field("query", &self.query)
            .field("per_page", &self.per_page)
            .field("cursor", &self.cursor)
            .finish_non_exhaustive()
    }
}

impl<T: 'static, DB: Backend> CursorPaginate<T, DB> {
    /// Reads the page `cursor` points to; `None` (the default) reads the first.
    ///
    /// Text that isn't a cursor fails the read with [`Error::InvalidCursor`].
    pub fn cursor(mut self, cursor: impl IntoCursor) -> Self {
        self.cursor = cursor.__into_cursor();
        self
    }

    async fn run(self) -> Result<CursorPaginator<T>> {
        let Self {
            query,
            reader,
            decode,
            per_page,
            cursor,
        } = self;
        if per_page == 0 {
            return Err(per_page_error());
        }
        let cursor = cursor?;

        let mut order = query.select.order_by.clone();
        if order.is_empty() {
            let Some((table, key)) = reader.map(|reader| reader.key) else {
                return Err(Error::InvalidQuery(
                    "`cursor_paginate` needs an order: add `order_by`, ending with a unique column",
                ));
            };
            order.push(ast::Order {
                expr: ast::Expr::Column(ast::ColumnRef::new(Some(table.into()), key)),
                descending: false,
            });
        }

        let backward = cursor.as_ref().is_some_and(|cursor| cursor.backward);
        let mut select = query.select.clone();
        if let Some(cursor) = &cursor {
            if cursor.values.len() != order.len() {
                return Err(Error::InvalidCursor);
            }
            let values = cursor.values.iter().map(|value| match value {
                CursorValue::Int(int) => ast::Expr::Value(DB::int(*int)),
                CursorValue::Text(text) => ast::Expr::Value(DB::text(text.clone())),
            });
            select.filter.push(beyond(&order, values.collect(), backward));
        }
        select.order_by = order
            .iter()
            .map(|order| ast::Order {
                expr: order.expr.clone(),
                descending: order.descending != backward,
            })
            .collect();
        select.limit = Some(per_page + 1);
        select.offset = None;
        if select.columns.is_empty() {
            // No columns selects `*`, which the cursor's columns must not replace.
            select.columns.push(ast::Selection {
                expr: ast::Expr::All(None),
                alias: None,
            });
        }
        for (i, order) in order.iter().enumerate() {
            select.columns.push(ast::Selection {
                expr: order.expr.clone(),
                alias: Some(format!("__cursor_{i}").into()),
            });
            select.columns.push(ast::Selection {
                expr: ast::Expr::Cast(Box::new(order.expr.clone()), Cast::Text),
                alias: Some(format!("__cursor_text_{i}").into()),
            });
        }

        // Each row's ordered values, read as the rows are decoded.
        let count = order.len();
        let values = RefCell::new(Vec::new());
        let mut items = query
            .read_records(select, reader, |row| {
                values.borrow_mut().push(cursor_values::<DB>(row, count)?);
                decode(row)
            })
            .await?;
        let mut values = values.into_inner();

        let more = items.len() as u64 > per_page;
        items.truncate(per_page as usize);
        values.truncate(per_page as usize);
        if backward {
            items.reverse();
            values.reverse();
        }

        let at = |values: Option<&Vec<CursorValue>>, backward: bool| {
            values.map(|values| Cursor {
                backward,
                values: values.clone(),
            })
        };
        let (next, previous) = if backward {
            (
                at(values.last(), false),
                if more { at(values.first(), true) } else { None },
            )
        } else {
            (
                if more { at(values.last(), false) } else { None },
                if cursor.is_some() {
                    at(values.first(), true)
                } else {
                    None
                },
            )
        };
        Ok(CursorPaginator::new(items, per_page, next, previous))
    }
}

impl<T: 'static, DB: Backend> IntoFuture for CursorPaginate<T, DB> {
    type Output = Result<CursorPaginator<T>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output>>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

/// The rows past the cursor's `values` in `order` (before them, when `backward`): `a > x OR
/// (a = x AND b > y) ..`, with `<` for descending columns.
fn beyond<V: Clone>(order: &[ast::Order<V>], values: Vec<ast::Expr<V>>, backward: bool) -> ast::Condition<V> {
    let mut any = Vec::with_capacity(order.len());
    for k in 0..order.len() {
        let mut all: Vec<ast::Condition<V>> = (0..k)
            .map(|j| ast::Condition::Compare(order[j].expr.clone(), Compare::Eq, values[j].clone()))
            .collect();
        let op = if order[k].descending == backward {
            Compare::Gt
        } else {
            Compare::Lt
        };
        all.push(ast::Condition::Compare(order[k].expr.clone(), op, values[k].clone()));
        any.push(ast::Condition::All(all));
    }
    ast::Condition::Any(any)
}

/// The ordered columns' values of `row`: integers as such, other values as text.
fn cursor_values<DB: Backend>(
    row: &DB::Row,
    count: usize,
) -> std::result::Result<Vec<CursorValue>, samavaya_db::Error> {
    (0..count)
        .map(|i| match DB::get_i64(row, &format!("__cursor_{i}")) {
            Ok(int) => Ok(CursorValue::Int(int)),
            Err(_) => DB::get_text(row, &format!("__cursor_text_{i}")).map(CursorValue::Text),
        })
        .collect()
}

// Starting pages from queries.

impl<DB: Backend> Builder<(), DB> {
    /// Reads a page of rows decoded as `T`, `per_page` to a page, and counts the rows of all
    /// pages: `paginate::<User>(15).page(2).await`. Order the query, so pages don't overlap.
    pub fn paginate<T>(&self, per_page: u64) -> Paginate<T, DB>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        Paginate::new(self.clone().retype(), None, decode_row::<T, DB>, per_page)
    }

    /// Reads a page of rows decoded as `T` without counting the rows: the paginator knows only
    /// whether another page follows.
    pub fn simple_paginate<T>(&self, per_page: u64) -> SimplePaginate<T, DB>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        SimplePaginate(Paginate::new(
            self.clone().retype(),
            None,
            decode_row::<T, DB>,
            per_page,
        ))
    }

    /// Reads the page of rows decoded as `T` after a cursor (the first page without one). The
    /// query's order must identify each row, and its ordered columns can't be `NULL`.
    pub fn cursor_paginate<T>(&self, per_page: u64) -> CursorPaginate<T, DB>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        CursorPaginate {
            query: self.clone().retype(),
            reader: None,
            decode: decode_row::<T, DB>,
            per_page,
            cursor: Ok(None),
        }
    }
}

impl<M: Record + 'static, DB: Backend> Builder<M, DB> {
    /// Reads a page of rows, `per_page` to a page, and counts the rows of all pages:
    /// `Post::query().order_by(Post::id).paginate(15).page(2).await`. A model query loads its
    /// eager relations for the page. Order the query, so pages don't overlap.
    pub fn paginate(&self, per_page: u64) -> Paginate<M, DB>
    where
        M: for<'r> FromRow<'r, DB::Row>,
    {
        Paginate::new(self.clone(), M::__reader::<DB>(), decode_row::<M, DB>, per_page)
    }

    /// Reads a page of rows without counting the rows: the paginator knows only whether another
    /// page follows.
    pub fn simple_paginate(&self, per_page: u64) -> SimplePaginate<M, DB>
    where
        M: for<'r> FromRow<'r, DB::Row>,
    {
        SimplePaginate(Paginate::new(
            self.clone(),
            M::__reader::<DB>(),
            decode_row::<M, DB>,
            per_page,
        ))
    }

    /// Reads the page of rows after a cursor (the first page without one). The query's order
    /// must identify each row, and its ordered columns can't be `NULL`; a model query without
    /// an order is ordered by its key.
    pub fn cursor_paginate(&self, per_page: u64) -> CursorPaginate<M, DB>
    where
        M: for<'r> FromRow<'r, DB::Row>,
    {
        CursorPaginate {
            query: self.clone(),
            reader: M::__reader::<DB>(),
            decode: decode_row::<M, DB>,
            per_page,
            cursor: Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cursor, CursorValue, Paginator};

    #[test]
    fn cursors_round_trip_as_url_safe_text() {
        let cursor = Cursor {
            backward: true,
            values: vec![
                CursorValue::Text("2026-12-10 05:04:30+00".into()),
                CursorValue::Int(-42),
            ],
        };
        let text = cursor.encode();
        assert!(
            text.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_eq!(text.parse::<Cursor>().unwrap(), cursor);
        assert!(Cursor::decode("not a cursor").is_err());
        assert!(Cursor::decode("").is_err());
    }

    #[test]
    fn paginators_compute_their_position() {
        let page = Paginator::new(vec![16, 17], 17, 15, 2);
        assert_eq!(
            (page.last_page(), page.first_item(), page.last_item()),
            (2, Some(16), Some(17))
        );
        assert_eq!(
            (page.previous_page(), page.next_page(), page.has_more_pages()),
            (Some(1), None, false)
        );
        let empty = Paginator::<i32>::new(Vec::new(), 0, 15, 1);
        assert_eq!(
            (empty.last_page(), empty.first_item(), empty.has_more_pages()),
            (1, None, false)
        );
    }
}
