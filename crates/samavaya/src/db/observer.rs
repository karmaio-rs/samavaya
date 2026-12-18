//! Transaction observers (decision 0020): the outcome of a transaction or savepoint, for work
//! that must wait for it, such as a task spawned from inside it.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::future::poll_fn;
use std::rc::Rc;
use std::task::{Poll, Waker};

/// How a transaction or savepoint ended, before any [after-commit](super::after_commit) work
/// runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransactionOutcome {
    /// The outermost transaction committed, even if after-commit work then failed.
    Committed,
    /// The transaction or savepoint rolled back, or a level around it did: by
    /// [`rollback`](super::Transaction::rollback), an error from its closure, being dropped
    /// while open, or a commit the database refused.
    RolledBack,
    /// The connection failed while committing, so the database may or may not have committed.
    Unknown,
}

/// Observes the outcome of one transaction or savepoint, from
/// [`db::observe_transaction`](super::observe_transaction) or
/// [`Transaction::observe`](super::Transaction::observe). Cloning it observes the same level,
/// and keeping it doesn't keep the connection.
///
/// A savepoint's outcome follows the levels around it, as after-commit work does: committing
/// the savepoint leaves it pending until the outermost transaction commits, and a rollback of a
/// level around it rolls it back too.
#[derive(Clone)]
pub struct TransactionObserver {
    state: Rc<State>,
}

#[derive(Default)]
pub(crate) struct State {
    outcome: Cell<Option<TransactionOutcome>>,
    wakers: RefCell<Vec<Waker>>,
}

impl State {
    /// Settles the outcome, unless it already is, and wakes the tasks waiting for it.
    pub(crate) fn resolve(&self, outcome: TransactionOutcome) {
        if self.outcome.get().is_some() {
            return;
        }
        self.outcome.set(Some(outcome));
        for waker in self.wakers.take() {
            waker.wake();
        }
    }
}

impl TransactionObserver {
    /// An observer of a level still open, and the state that settles it.
    pub(crate) fn pending() -> (Self, Rc<State>) {
        let state = Rc::new(State::default());
        (Self { state: state.clone() }, state)
    }

    /// An observer of a level that already ended with `outcome`.
    pub(crate) fn settled(outcome: TransactionOutcome) -> Self {
        let state = State::default();
        state.outcome.set(Some(outcome));
        Self { state: Rc::new(state) }
    }

    /// The outcome, or `None` while the level, or the outermost transaction around a committed
    /// savepoint, is still open.
    pub fn outcome(&self) -> Option<TransactionOutcome> {
        self.state.outcome.get()
    }

    /// Waits for the outcome. It resolves when the outermost transaction commits, before its
    /// after-commit work runs, or when the level rolls back.
    ///
    /// Waiting inside the observed transaction's closure never resolves, since the transaction
    /// can't end until the closure returns: wait in a task of its own, such as one started with
    /// [`spawn_local`](karmaio::runtime::spawn_local).
    pub async fn wait(&self) -> TransactionOutcome {
        poll_fn(|cx| match self.state.outcome.get() {
            Some(outcome) => Poll::Ready(outcome),
            None => {
                let mut wakers = self.state.wakers.borrow_mut();
                if !wakers.iter().any(|waker| waker.will_wake(cx.waker())) {
                    wakers.push(cx.waker().clone());
                }
                Poll::Pending
            }
        })
        .await
    }
}

impl fmt::Debug for TransactionObserver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransactionObserver")
            .field("outcome", &self.outcome())
            .finish()
    }
}
