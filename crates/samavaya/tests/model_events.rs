//! Model events and the event sink. One test, since the sink is process-wide.

#![cfg(all(feature = "_sqlite", feature = "chrono"))]

use std::sync::Mutex;

use samavaya::db;
use samavaya::driver::any::AnyPool;
use samavaya::model::{
    Created, Deleted, Event, EventSink, Updated, create, model, set_event_sink, update, without_events,
};
use samavaya::{Error, Result};

#[model(table = "events_notes")]
pub struct Note {
    pub id: i64,
    pub body: String,
    #[samavaya(db_default)]
    pub stars: i64,
}

/// What the sink saw: `dispatched` and `committed` calls, described.
static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Recorder;

fn describe(event: &Event) -> String {
    if let Some(Created { model, .. }) = event.downcast_ref::<Created<Note>>() {
        return format!("created {}", model.body);
    }
    if let Some(updated) = event.downcast_ref::<Updated<Note>>() {
        let changes = &updated.changes;
        let body = if changes.has(Note::body) {
            format!(" body {} -> {}", changes.old(Note::body), changes.new(Note::body))
        } else {
            String::new()
        };
        return format!("updated {:?}{body}", changes.columns());
    }
    if let Some(Deleted { model, .. }) = event.downcast_ref::<Deleted<Note>>() {
        return format!("deleted {}", model.body);
    }
    format!("{:?} {}", event.kind(), event.model())
}

impl EventSink for Recorder {
    fn dispatched(&self, event: &Event) {
        SEEN.lock().unwrap().push(format!("dispatched: {}", describe(event)));
    }

    fn committed(&self, event: &Event) {
        SEEN.lock().unwrap().push(format!("committed: {}", describe(event)));
    }
}

fn take() -> Vec<String> {
    std::mem::take(&mut *SEEN.lock().unwrap())
}

#[test]
fn writes_report_events_to_the_sink() {
    karmaio::Runtime::new().unwrap().block_on(async {
        let path = std::env::temp_dir().join(format!("samavaya-events-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        db::register("events", AnyPool::connect(&format!("sqlite://{}?mode=rwc", path.display())).await.unwrap());
        db::query!("CREATE TABLE events_notes (id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT NOT NULL, stars BIGINT NOT NULL DEFAULT 0)")
            .execute()
            .await
            .unwrap();
        set_event_sink(Recorder);
        scenario().await.unwrap();
    });
}

async fn scenario() -> Result<()> {
    // Outside a transaction, both calls happen at once.
    let mut note = create!(Note { body: "first" }).await?;
    update!(note { body: "second", stars += 2 }).await?;
    assert_eq!(
        take(),
        [
            "dispatched: created first",
            "committed: created first",
            "dispatched: updated [\"body\", \"stars\"] body first -> second",
            "committed: updated [\"body\", \"stars\"] body first -> second",
        ]
    );

    // No change, quiet writes, muted scopes and bulk writes report nothing.
    update!(note { body: "second" }).await?;
    update!(note { stars += 1 }).quietly().await?;
    create!(Note { body: "quiet" }).quietly().await?;
    without_events(async { update!(note { body: "muted" }).await }).await?;
    update!(Note::query() { stars: 0 }).await?;
    assert_eq!(take(), [] as [String; 0]);

    // Inside a transaction, `committed` waits for the commit, and a rollback drops it.
    db::transaction(async |_| {
        create!(Note { body: "kept" }).await?;
        assert_eq!(take(), ["dispatched: created kept"]);
        Ok(())
    })
    .await?;
    assert_eq!(take(), ["committed: created kept"]);

    let rolled_back: Result<()> = db::transaction(async |_| {
        create!(Note { body: "lost" }).await?;
        Err(Error::other("roll back"))
    })
    .await;
    assert!(rolled_back.is_err());
    assert_eq!(take(), ["dispatched: created lost"]);

    note.delete().await?;
    assert_eq!(take(), ["dispatched: deleted muted", "committed: deleted muted"]);
    let quiet = Note::first_where(Note::body.eq("quiet")).await?.expect("quiet");
    quiet.delete_quietly().await?;
    assert_eq!(take(), [] as [String; 0]);
    Ok(())
}
