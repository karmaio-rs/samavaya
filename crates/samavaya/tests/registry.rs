//! The registry's default connection. This binary has one test, since the default is
//! process-wide.

#![cfg(feature = "_sqlite")]

use samavaya::Error;
use samavaya::db;
use samavaya::driver::any::AnyPool;

fn pool() -> AnyPool {
    AnyPool::connect_lazy("sqlite::memory:").expect("pool")
}

#[test]
fn the_registry_tracks_the_default_connection() {
    karmaio::Runtime::new().expect("runtime").block_on(async {
        assert!(matches!(db::default_connection(), Err(Error::NoDefaultConnection)));
        assert!(matches!(db::begin().await, Err(Error::NoDefaultConnection)));

        // The first connection registered becomes the default.
        assert!(db::register("first", pool()).is_none());
        assert!(db::register("second", pool()).is_none());
        assert_eq!(db::default_connection().unwrap().name(), "first");

        assert!(matches!(db::set_default("missing"), Err(Error::UnknownConnection(name)) if name == "missing"));
        db::set_default("second").unwrap();
        assert_eq!(db::default_connection().unwrap().name(), "second");

        // Registering again replaces the pool and returns the old one; handles keep theirs.
        let held = db::connection("second").unwrap();
        let old = db::register("second", pool()).expect("replaced");
        assert!(!old.writer().is_closed());
        old.close();
        assert!(held.pool().is_closed());
        assert!(!db::connection("second").unwrap().pool().is_closed());

        // Other threads see changes too.
        std::thread::spawn(|| assert_eq!(db::default_connection().unwrap().name(), "second"))
            .join()
            .unwrap();

        // Removing the default leaves none.
        assert!(db::unregister("second").is_some());
        assert!(db::unregister("second").is_none());
        assert!(matches!(db::default_connection(), Err(Error::NoDefaultConnection)));
        assert!(matches!(db::connection("second"), Err(Error::UnknownConnection(_))));
        assert_eq!(db::connection("first").unwrap().name(), "first");
    });
}
