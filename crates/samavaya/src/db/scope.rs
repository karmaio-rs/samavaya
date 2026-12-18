//! The ambient scope: which transactions a future's queries join, and its default connection.
//!
//! A scope is a chain of frames. [`run`] makes a frame current for each poll of a future, as
//! tokio's `task_local!` does, so karmaio needs no task-local storage of its own. Frames are
//! current only while the wrapped future is polled: a task spawned inside a scope does not
//! inherit it.

use std::cell::RefCell;
use std::collections::HashSet;
use std::future::poll_fn;
use std::pin::pin;
use std::rc::Rc;
use std::sync::Arc;

use super::transaction::Shared;

/// What a frame adds to the scope.
pub(crate) enum Kind {
    /// Queries without a connection use this one ([`using_connection`](super::using_connection)).
    Default(Arc<str>),
    /// Queries on the transaction's connection join it, at this level.
    Transaction { shared: Rc<Shared>, depth: usize },
    /// Model writes report no events (`model::without_events`).
    Quiet,
    /// Reads on a connection this scope has written to use its writer ([`db::sticky`](super::sticky)).
    Sticky(RefCell<HashSet<Arc<str>>>),
    /// Reads use the writer ([`db::read_from_writer`](super::read_from_writer)).
    Writer,
    /// A seeding run, which runs each seeder at most once.
    #[cfg(feature = "seeders")]
    Seeding(Rc<super::seeders::RunState>),
}

/// One link of a scope.
pub(crate) struct Frame {
    kind: Kind,
    parent: Option<Rc<Frame>>,
}

thread_local! {
    static CURRENT: RefCell<Option<Rc<Frame>>> = const { RefCell::new(None) };
}

/// Returns a frame that adds `kind` to the current scope.
pub(crate) fn push(kind: Kind) -> Rc<Frame> {
    Rc::new(Frame {
        kind,
        parent: CURRENT.with_borrow(Clone::clone),
    })
}

/// Runs `future` with `frame` as the current scope; `None` runs it outside any scope.
pub(crate) async fn run<F: Future>(frame: Option<Rc<Frame>>, future: F) -> F::Output {
    let mut future = pin!(future);

    poll_fn(|cx| {
        let _entered = Entered(CURRENT.replace(frame.clone()));
        future.as_mut().poll(cx)
    })
    .await
}

/// Restores the scope that was current before a poll, even if the poll panics.
struct Entered(Option<Rc<Frame>>);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0.take());
    }
}

/// Finds the innermost frame for which `f` returns something.
fn find<R>(mut f: impl FnMut(&Kind) -> Option<R>) -> Option<R> {
    CURRENT.with_borrow(|current| {
        let mut frame = current.as_deref();
        while let Some(f_) = frame {
            if let Some(found) = f(&f_.kind) {
                return Some(found);
            }
            frame = f_.parent.as_deref();
        }
        None
    })
}

/// Returns the transaction the scope has open on the connection `name`.
pub(crate) fn transaction_for(name: &str) -> Option<Rc<Shared>> {
    find(|kind| match kind {
        Kind::Transaction { shared, .. } if shared.name() == name => Some(shared.clone()),
        _ => None,
    })
}

/// Returns the innermost transaction in scope on any connection, and the level the scope runs.
pub(crate) fn innermost_transaction() -> Option<(Rc<Shared>, usize)> {
    find(|kind| match kind {
        Kind::Transaction { shared, depth } => Some((shared.clone(), *depth)),
        _ => None,
    })
}

/// Returns the default connection's name, if the scope sets one.
pub(crate) fn default_name() -> Option<Arc<str>> {
    find(|kind| match kind {
        Kind::Default(name) => Some(name.clone()),
        _ => None,
    })
}

/// Returns a scope with the current default connection and no transactions, for work that runs
/// after a commit.
pub(crate) fn without_transactions() -> Option<Rc<Frame>> {
    default_name().map(|name| {
        Rc::new(Frame {
            kind: Kind::Default(name),
            parent: None,
        })
    })
}

/// The seeding run the scope is in, if any.
#[cfg(feature = "seeders")]
pub(crate) fn seeding() -> Option<Rc<super::seeders::RunState>> {
    find(|kind| match kind {
        Kind::Seeding(run) => Some(run.clone()),
        _ => None,
    })
}

/// Whether model events are muted in the current scope.
pub(crate) fn is_quiet() -> bool {
    find(|kind| matches!(kind, Kind::Quiet).then_some(())).is_some()
}

/// Records a write to the connection `name` in the innermost sticky scope.
pub(crate) fn note_write(name: &Arc<str>) {
    find(|kind| match kind {
        Kind::Sticky(written) => {
            if !written.borrow().contains(name) {
                written.borrow_mut().insert(name.clone());
            }
            Some(())
        }
        _ => None,
    });
}

/// Whether reads on the connection `name` use its writer: inside `read_from_writer`, or inside a
/// sticky scope that has written to it.
pub(crate) fn reads_from_writer(name: &str) -> bool {
    find(|kind| match kind {
        Kind::Writer => Some(true),
        Kind::Sticky(written) => written.borrow().contains(name).then_some(true),
        _ => None,
    })
    .unwrap_or(false)
}
