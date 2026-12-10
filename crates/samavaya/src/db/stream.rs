//! A generator for streams: a future that yields values through a [`Yielder`].
//!
//! The same helper as `samavaya-db`'s, which keeps its own private.

use std::{
    cell::Cell,
    future::{Future, poll_fn},
    pin::Pin,
    rc::Rc,
    task::Poll,
};

use karmaio::stream::Stream;

use samavaya_db::Error;

/// A stream driven by a future that yields values through a [`Yielder`].
///
/// Built with [`try_stream!`](crate::db::stream::try_stream). The stream ends when the future returns, and
/// yields the future's error as its last item.
pub(crate) struct TryAsyncStream<'a, T> {
    slot: Rc<Cell<Option<T>>>,
    future: Option<Generator<'a>>,
}

/// The future that drives a [`TryAsyncStream`].
type Generator<'a> = Pin<Box<dyn Future<Output = Result<(), Error>> + 'a>>;

impl<'a, T: 'a> TryAsyncStream<'a, T> {
    /// Creates a stream from the future `f` returns.
    pub(crate) fn new<F, Fut>(f: F) -> Self
    where
        F: FnOnce(Yielder<T>) -> Fut,
        Fut: Future<Output = Result<(), Error>> + 'a,
    {
        let slot = Rc::new(Cell::new(None));
        let future = f(Yielder { slot: slot.clone() });

        Self {
            slot,
            future: Some(Box::pin(future)),
        }
    }
}

impl<T> Stream for TryAsyncStream<'_, T> {
    type Item = Result<T, Error>;

    /// Runs the future until it yields a value or returns.
    ///
    /// Dropping this future between polls loses nothing: a yielded value is returned by the same
    /// poll that produced it.
    async fn next(&mut self) -> Option<Self::Item> {
        poll_fn(|cx| {
            let Some(future) = &mut self.future else {
                return Poll::Ready(None);
            };

            match future.as_mut().poll(cx) {
                Poll::Ready(result) => {
                    self.future = None;
                    Poll::Ready(result.err().map(Err))
                }
                Poll::Pending => self
                    .slot
                    .take()
                    .map_or(Poll::Pending, |value| Poll::Ready(Some(Ok(value)))),
            }
        })
        .await
    }
}

/// Hands values from a [`TryAsyncStream`]'s future to the stream.
pub(crate) struct Yielder<T> {
    slot: Rc<Cell<Option<T>>>,
}

impl<T> Yielder<T> {
    /// Yields `value` from the stream, suspending the future until the next item is requested.
    ///
    /// Must only be awaited directly by the stream's own future: it suspends without scheduling a
    /// wakeup, which only the stream's [`next`](Stream::next) handles.
    pub(crate) async fn r#yield(&self, value: T) {
        let replaced = self.slot.replace(Some(value));
        debug_assert!(replaced.is_none(), "a yielded value was not taken");

        let mut yielded = false;
        poll_fn(|_| {
            if yielded {
                Poll::Ready(())
            } else {
                yielded = true;
                Poll::Pending
            }
        })
        .await;
    }
}

/// Builds a [`TryAsyncStream`] from a block that can `r#yield!(value)` and use `?`.
macro_rules! try_stream {
    ($($block:tt)*) => {
        $crate::db::stream::TryAsyncStream::new(move |yielder| async move {
            // Keeps `yielder` inside this future, so it cannot be moved to another one.
            let yielder = &yielder;

            #[allow(unused_macros)]
            macro_rules! r#yield {
                ($v:expr) => {{
                    yielder.r#yield($v).await;
                }};
            }

            $($block)*
        })
    };
}

pub(crate) use try_stream;
