//! The ambient scope: which transactions a future's queries join, and its default connection.
//!
//! A scope is a chain of frames. [`run`] makes a frame current for each poll of a future, as
//! tokio's `task_local!` does, so karmaio needs no task-local storage of its own. Frames are
//! current only while the wrapped future is polled: a task spawned inside a scope does not
//! inherit it, unless it is spawned inside [`Scope::run`] with a captured scope.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt;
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
    /// A copy of a sticky frame, made when [`Scope::without_transactions`] rebuilds the frames
    /// above a transaction: it records writes into the original frame's set.
    StickyOf(Rc<Frame>),
    /// Reads use the writer ([`db::read_from_writer`](super::read_from_writer)).
    Writer,
    /// A seeding run, which runs each seeder at most once.
    #[cfg(feature = "seeders")]
    Seeding(Rc<super::seeders::RunState>),
}

impl Kind {
    /// The kind of a copy of `frame`, which shares its state.
    fn copy_of(frame: &Rc<Frame>) -> Self {
        match &frame.kind {
            Self::Default(name) => Self::Default(name.clone()),
            Self::Transaction { shared, depth } => Self::Transaction {
                shared: shared.clone(),
                depth: *depth,
            },
            Self::Quiet => Self::Quiet,
            Self::Sticky(_) => Self::StickyOf(frame.clone()),
            Self::StickyOf(original) => Self::StickyOf(original.clone()),
            Self::Writer => Self::Writer,
            #[cfg(feature = "seeders")]
            Self::Seeding(run) => Self::Seeding(run.clone()),
        }
    }

    /// The written-connections set of a sticky frame or a copy of one.
    fn written(&self) -> Option<&RefCell<HashSet<Arc<str>>>> {
        match self {
            Self::Sticky(written) => Some(written),
            Self::StickyOf(original) => original.kind.written(),
            _ => None,
        }
    }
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

/// A captured ambient scope: the default connection, transactions and other settings that
/// [`using_connection`](super::using_connection), [`transaction`](super::transaction),
/// [`sticky`](super::sticky) and the like set for the future they run.
///
/// A scope is set for each poll of the future it wraps, so a task spawned inside it starts
/// outside it. To carry the scope into a spawned task, capture it where the task is created and
/// run the task inside it:
///
/// ```rust,no_run
/// # async fn example() {
/// use samavaya::db::Scope;
///
/// let scope = Scope::current();
/// karmaio::runtime::spawn_local(scope.run(async {
///     // Queries here run on the default connection and in the transactions of the scope that
///     // spawned the task.
/// }));
/// # }
/// ```
///
/// A task that may outlive the transactions it was spawned in should run in
/// [`without_transactions`](Self::without_transactions) instead: a query that joins a
/// transaction which has finished fails.
///
/// A captured scope shares its state with the scope it was captured from, even without its
/// transactions: a write recorded by a [`sticky`](super::sticky) scope in one is seen by the
/// other.
#[derive(Clone, Default)]
pub struct Scope(Option<Rc<Frame>>);

impl Scope {
    /// Captures the scope current on this thread: inside a future that
    /// [`using_connection`](super::using_connection), [`transaction`](super::transaction) or
    /// [`Scope::run`] is polling, the scope it sets; outside any, an empty scope.
    #[must_use]
    pub fn current() -> Self {
        Self(CURRENT.with_borrow(Clone::clone))
    }

    /// Returns this scope without its transactions: queries in it run outside any transaction,
    /// and everything else the scope sets is kept.
    ///
    /// A scope with no transaction is returned as it is. Otherwise only the frames above the
    /// outermost transaction are copied; the rest of the scope is shared.
    #[must_use]
    pub fn without_transactions(&self) -> Self {
        let mut above = Vec::new();
        let mut kept = 0;
        let mut tail = None;
        let mut frame = self.0.as_ref();
        while let Some(f) = frame {
            if matches!(f.kind, Kind::Transaction { .. }) {
                kept = above.len();
                tail = Some(f.parent.clone());
            } else {
                above.push(f);
            }
            frame = f.parent.as_ref();
        }
        let Some(mut parent) = tail else {
            return self.clone();
        };
        for frame in above[..kept].iter().rev() {
            parent = Some(Rc::new(Frame {
                kind: Kind::copy_of(frame),
                parent,
            }));
        }
        Self(parent)
    }

    /// Runs `future` inside this scope, for each of its polls.
    #[must_use = "the future does nothing until awaited"]
    pub async fn run<F: Future>(self, future: F) -> F::Output {
        run(self.0, future).await
    }
}

impl fmt::Debug for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scope").finish_non_exhaustive()
    }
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
    find(|kind| {
        let written = kind.written()?;
        if !written.borrow().contains(name) {
            written.borrow_mut().insert(name.clone());
        }
        Some(())
    });
}

/// Whether reads on the connection `name` use its writer: inside `read_from_writer`, or inside a
/// sticky scope that has written to it.
pub(crate) fn reads_from_writer(name: &str) -> bool {
    find(|kind| match kind {
        Kind::Writer => Some(true),
        kind => kind.written()?.borrow().contains(name).then_some(true),
    })
    .unwrap_or(false)
}
