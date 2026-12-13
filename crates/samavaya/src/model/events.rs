//! Model events, delivered to a sink the application installs (decision 0011).

use std::any::Any;
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use super::{Changes, Model};
use crate::db::scope::{self, Kind};
use crate::global::{Cached, Global};

/// A model was inserted.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Created<M> {
    /// The model as stored.
    pub model: M,
}

/// A model was updated.
#[non_exhaustive]
pub struct Updated<M: Model> {
    /// The model after the update.
    pub model: M,
    /// What changed.
    pub changes: Changes<M>,
}

/// A model was deleted, or soft-deleted.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Deleted<M> {
    /// The model as it was, or as soft-deleted, with `deleted_at` set.
    pub model: M,
}

/// A soft-deleting model was deleted for good, with `force_delete`. Follows its [`Deleted`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ForceDeleted<M> {
    /// The model as it was.
    pub model: M,
}

/// A soft-deleted model was restored.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Restored<M> {
    /// The model as restored.
    pub model: M,
}

impl<M: Model> Clone for Updated<M> {
    fn clone(&self) -> Self {
        Self {
            model: self.model.clone(),
            changes: self.changes.clone(),
        }
    }
}

impl<M: Model + fmt::Debug> fmt::Debug for Updated<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Updated")
            .field("model", &self.model)
            .field("changes", &self.changes)
            .finish()
    }
}

/// What happened to a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventKind {
    /// [`Created`].
    Created,
    /// [`Updated`].
    Updated,
    /// [`Deleted`].
    Deleted,
    /// [`ForceDeleted`].
    ForceDeleted,
    /// [`Restored`].
    Restored,
}

/// A model event, for an [`EventSink`]: a [`Created`], [`Updated`], [`Deleted`], [`ForceDeleted`] or
/// [`Restored`] of some model,
/// read with [`downcast_ref`](Self::downcast_ref).
#[derive(Clone)]
pub struct Event {
    kind: EventKind,
    model: &'static str,
    payload: Rc<dyn Any>,
}

impl Event {
    /// What happened.
    pub fn kind(&self) -> EventKind {
        self.kind
    }

    /// The model's struct name.
    pub fn model(&self) -> &'static str {
        self.model
    }

    /// The event as `E`, such as `Created<User>`, if it is one.
    pub fn downcast_ref<E: 'static>(&self) -> Option<&E> {
        self.payload.downcast_ref()
    }
}

impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Event")
            .field("kind", &self.kind)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// Where model events go: an application's event bus, such as kavi's. samavaya calls it for each
/// single-model write that isn't quiet.
pub trait EventSink: Send + Sync + 'static {
    /// Every event, as soon as its write is done, inside the write's transaction if there is one.
    /// For listeners whose own writes must join that transaction.
    fn dispatched(&self, event: &Event) {
        let _ = event;
    }

    /// Every event once the transaction around its write commits, or right away when there is
    /// none. Events of a write whose transaction rolls back never arrive here.
    fn committed(&self, event: &Event) {
        let _ = event;
    }
}

type Sink = Option<Arc<dyn EventSink>>;

thread_local! {
    static SINK_CACHE: RefCell<Cached<Sink>> = const { RefCell::new(Cached::new()) };
}

static SINK: Global<Sink, Sink> = Global::new(None, &SINK_CACHE, Clone::clone);

/// Installs `sink` for the whole process, replacing any before it.
pub fn set_event_sink(sink: impl EventSink) {
    SINK.update(|current| *current = Some(Arc::new(sink)));
}

/// Runs `future` without reporting model events. Hooks still run.
pub async fn without_events<F: Future>(future: F) -> F::Output {
    scope::run(Some(scope::push(Kind::Quiet)), future).await
}

fn dispatch(kind: EventKind, model: &'static str, payload: Rc<dyn Any>) {
    // This thread's copy, so no reference count is shared with other cores.
    let cached = SINK.get();
    let Some(sink) = cached.as_deref() else {
        return;
    };

    let event = Event { kind, model, payload };
    sink.dispatched(&event);
    match scope::innermost_transaction() {
        Some((shared, depth)) => shared.defer(depth, async move {
            if let Some(sink) = cached.as_deref() {
                sink.committed(&event);
            }
            Ok(())
        }),
        None => sink.committed(&event),
    }
}

/// Whether an event reported now would reach a sink: one is installed, and the scope isn't
/// quiet. Writes check it before cloning models for an event.
fn enabled() -> bool {
    !scope::is_quiet() && SINK.get().is_some()
}

pub(crate) fn created<M: Model>(model: &M) {
    if enabled() {
        dispatch(EventKind::Created, M::NAME, Rc::new(Created { model: model.clone() }));
    }
}

/// `model` after an update, and the columns that changed from `before`.
pub(crate) fn updated<M: Model>(model: &M, before: M, columns: Vec<&'static str>) {
    if enabled() {
        let changes = Changes {
            before,
            after: model.clone(),
            columns,
        };
        dispatch(
            EventKind::Updated,
            M::NAME,
            Rc::new(Updated {
                model: model.clone(),
                changes,
            }),
        );
    }
}

pub(crate) fn deleted<M: Model>(model: &M) {
    if enabled() {
        dispatch(EventKind::Deleted, M::NAME, Rc::new(Deleted { model: model.clone() }));
    }
}

pub(crate) fn force_deleted<M: Model>(model: &M) {
    if enabled() {
        dispatch(
            EventKind::ForceDeleted,
            M::NAME,
            Rc::new(ForceDeleted { model: model.clone() }),
        );
    }
}

pub(crate) fn restored<M: Model>(model: &M) {
    if enabled() {
        dispatch(EventKind::Restored, M::NAME, Rc::new(Restored { model: model.clone() }));
    }
}
