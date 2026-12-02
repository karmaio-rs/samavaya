//! Combinators and a generator for streams of results, built on karmaio's [`Stream`].

use karmaio::io::Stream;

#[cfg(feature = "postgres")]
mod generator;

#[cfg(feature = "postgres")]
pub(crate) use generator::{TryAsyncStream, try_stream};

/// Collects every item of a stream of results, stopping at the first error.
pub(crate) async fn try_collect<S, T, E, C>(mut stream: S) -> Result<C, E>
where
    S: Stream<Item = Result<T, E>>,
    C: Default + Extend<T>,
{
    let mut collection = C::default();

    while let Some(item) = stream.next().await {
        collection.extend(Some(item?));
    }

    Ok(collection)
}

/// Maps each item of a stream.
pub(crate) fn map<S, F, U>(stream: S, f: F) -> Map<S, F>
where
    S: Stream,
    F: FnMut(S::Item) -> U,
{
    Map { stream, f }
}

/// Keeps the `Ok` values `f` maps to `Some`, and passes every error through.
pub(crate) fn filter_map_ok<S, F, T, U, E>(stream: S, f: F) -> FilterMapOk<S, F>
where
    S: Stream<Item = Result<T, E>>,
    F: FnMut(T) -> Option<U>,
{
    FilterMapOk { stream, f }
}

/// Stream returned by [`map`].
pub(crate) struct Map<S, F> {
    stream: S,
    f: F,
}

impl<S, F, U> Stream for Map<S, F>
where
    S: Stream,
    F: FnMut(S::Item) -> U,
{
    type Item = U;

    #[inline]
    async fn next(&mut self) -> Option<U> {
        self.stream.next().await.map(&mut self.f)
    }
}

/// Stream returned by [`filter_map_ok`].
pub(crate) struct FilterMapOk<S, F> {
    stream: S,
    f: F,
}

impl<S, F, T, U, E> Stream for FilterMapOk<S, F>
where
    S: Stream<Item = Result<T, E>>,
    F: FnMut(T) -> Option<U>,
{
    type Item = Result<U, E>;

    async fn next(&mut self) -> Option<Result<U, E>> {
        loop {
            match self.stream.next().await? {
                Ok(value) => {
                    if let Some(mapped) = (self.f)(value) {
                        return Some(Ok(mapped));
                    }
                }
                Err(error) => return Some(Err(error)),
            }
        }
    }
}
