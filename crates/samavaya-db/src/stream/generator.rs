//! A generator for streams: a future that yields values through a [`Yielder`].

use std::{
    cell::Cell,
    future::{Future, poll_fn},
    pin::Pin,
    rc::Rc,
    task::Poll,
};

use karmaio::stream::Stream;

use crate::error::Error;

/// A stream driven by a future that yields values through a [`Yielder`].
///
/// Built with [`try_stream!`](crate::stream::try_stream). The stream ends when the future returns, and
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
        $crate::stream::TryAsyncStream::new(move |yielder| async move {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::try_collect;

    fn run<F: Future>(future: F) -> F::Output {
        karmaio::Runtime::new().expect("runtime").block_on(future)
    }

    fn numbers(fail_after: Option<u32>) -> TryAsyncStream<'static, u32> {
        TryAsyncStream::new(move |yielder| async move {
            for n in 1..=3 {
                if fail_after == Some(n) {
                    return Err(Error::Protocol("failed".to_owned()));
                }
                karmaio::time::sleep(std::time::Duration::from_millis(1)).await;
                yielder.r#yield(n).await;
            }
            Ok(())
        })
    }

    #[test]
    fn try_async_stream_yields_each_value_then_ends() {
        run(async {
            let values: Vec<u32> = try_collect(numbers(None)).await.expect("values");
            assert_eq!(values, [1, 2, 3]);
        });
    }

    #[test]
    fn try_async_stream_ends_with_the_futures_error() {
        run(async {
            let mut stream = numbers(Some(2));
            assert_eq!(stream.next().await.expect("first").expect("value"), 1);
            assert!(matches!(stream.next().await, Some(Err(Error::Protocol(_)))));
            assert!(stream.next().await.is_none());
        });
    }

    #[test]
    fn try_async_stream_keeps_its_place_when_next_is_dropped() {
        run(async {
            let mut stream = numbers(None);
            let stalled = karmaio::time::timeout(std::time::Duration::from_micros(1), stream.next()).await;
            let mut values: Vec<u32> = stalled.into_iter().flatten().map(|item| item.expect("value")).collect();
            while let Some(item) = stream.next().await {
                values.push(item.expect("value"));
            }
            assert_eq!(values, [1, 2, 3]);
        });
    }
}
