//! Seeders: async functions marked [`#[seeder]`](super::seeder) that fill a database with rows.
//!
//! A seeding run calls one seeder in a transaction on the default connection. Each seeder it
//! calls runs at most once in the run, and a failure rolls back the whole run.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::error::Error as StdError;
use std::fmt;
use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::scope::{self, Kind};
use crate::error::Error;

/// What a seeder's run returns, with its error type erased.
type Outcome = Result<(), Box<dyn StdError>>;

/// What a run calls as each seeder finishes.
type Report = Box<dyn FnMut(&Seeded)>;

/// A seeder, registered by [`#[seeder]`](super::seeder) for discovery. Not public API.
#[doc(hidden)]
pub struct __Seeder {
    pub crate_name: &'static str,
    pub name: &'static str,
    pub path: &'static str,
    pub default: bool,
    pub run: fn() -> Pin<Box<dyn Future<Output = Outcome>>>,
}

inventory::collect!(__Seeder);

#[doc(hidden)]
pub use inventory::submit as __submit;

impl fmt::Debug for __Seeder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Seeder")
            .field("name", &self.name)
            .field("path", &self.path)
            .field("default", &self.default)
            .finish_non_exhaustive()
    }
}

/// The seeders a seeding run can run by name: the [`#[seeder]`](super::seeder) functions of the
/// crates [`discover`](Self::discover) finds.
///
/// ```no_run
/// use samavaya::db::{Seeders, seeder};
///
/// #[seeder(default)]
/// async fn database() -> samavaya::Result<()> {
///     roles().await
/// }
///
/// #[seeder]
/// async fn roles() -> samavaya::Result<()> {
///     Ok(())
/// }
///
/// async fn example() -> Result<(), samavaya::db::SeedError> {
///     let mut seeders = Seeders::new();
///     seeders.discover(env!("CARGO_CRATE_NAME"));
///     seeders.validate()?;
///     // Runs `database`, which runs `roles`.
///     let seeded = seeders.run(None).await?;
///     Ok(())
/// }
/// ```
#[derive(Debug, Default)]
pub struct Seeders {
    seeders: BTreeMap<&'static str, &'static __Seeder>,
    discovered: HashSet<String>,
    conflicts: Vec<String>,
}

impl Seeders {
    /// No seeders, until [`discover`](Self::discover) adds some.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the seeders of the crate named `crate_name`, as `env!("CARGO_CRATE_NAME")` names it.
    /// Discovering a crate again does nothing.
    pub fn discover(&mut self, crate_name: &str) -> &mut Self {
        if self.discovered.insert(crate_name.to_owned()) {
            self.add(
                inventory::iter::<__Seeder>
                    .into_iter()
                    .filter(|seeder| seeder.crate_name == crate_name),
            );
        }
        self
    }

    fn add(&mut self, seeders: impl IntoIterator<Item = &'static __Seeder>) {
        let mut seeders: Vec<_> = seeders.into_iter().collect();
        seeders.sort_unstable_by_key(|seeder| seeder.path);
        for seeder in seeders {
            if let Some(previous) = self.seeders.insert(seeder.name, seeder) {
                self.conflicts.push(format!(
                    "seeder `{}` is defined by both `{}` and `{}`",
                    seeder.name, previous.path, seeder.path
                ));
            }
        }
    }

    /// Checks the seeders.
    ///
    /// # Errors
    ///
    /// When two seeders share a name, or more than one is `#[seeder(default)]`.
    pub fn validate(&self) -> Result<(), SeedError> {
        if let Some(conflict) = self.conflicts.first() {
            return Err(SeedError::Invalid(conflict.clone()));
        }
        let defaults: Vec<String> = self
            .seeders
            .values()
            .filter(|seeder| seeder.default)
            .map(|seeder| format!("`{}`", seeder.path))
            .collect();
        if defaults.len() > 1 {
            return Err(SeedError::Invalid(format!(
                "only one seeder may be `#[seeder(default)]`, but {} are",
                defaults.join(" and ")
            )));
        }
        Ok(())
    }

    /// The seeders' names, in order.
    pub fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.seeders.keys().copied()
    }

    /// The name of the `#[seeder(default)]` seeder, if there is one.
    pub fn default_name(&self) -> Option<&'static str> {
        self.seeders
            .values()
            .find(|seeder| seeder.default)
            .map(|seeder| seeder.name)
    }

    /// A run of the seeder named `name`, or of the default seeder for `None`. Await it to run
    /// the seeder in a transaction on the default connection, and get the seeders that ran, in
    /// the order they finished.
    pub fn run(&self, name: Option<&str>) -> SeedRun<'_> {
        SeedRun {
            seeders: self,
            name: name.map(str::to_owned),
            report: None,
        }
    }

    fn find(&self, name: Option<&str>) -> Result<&'static __Seeder, SeedError> {
        let found = match name {
            Some(name) => self.seeders.get(name),
            None => self.seeders.values().find(|seeder| seeder.default),
        };
        found.copied().ok_or_else(|| match name {
            _ if self.seeders.is_empty() => SeedError::NotFound(
                "there are no seeders; mark an async function with `#[seeder]`, and discover its crate".to_owned(),
            ),
            None => SeedError::NotFound("there's no default seeder; mark one with `#[seeder(default)]`".to_owned()),
            Some(name) => {
                let names: Vec<String> = self.names().map(|name| format!("`{name}`")).collect();
                SeedError::NotFound(format!(
                    "seeder `{name}` isn't defined; the seeders are {}",
                    names.join(", ")
                ))
            }
        })
    }
}

/// A seeding run, from [`Seeders::run`]. Await it to run.
#[must_use = "a seeding run does nothing until awaited"]
pub struct SeedRun<'a> {
    seeders: &'a Seeders,
    name: Option<String>,
    report: Option<Report>,
}

impl SeedRun<'_> {
    /// Calls `report` as each seeder finishes, the seeders it calls before it.
    pub fn on_seeded(mut self, report: impl FnMut(&Seeded) + 'static) -> Self {
        self.report = Some(Box::new(report));
        self
    }

    async fn run(self) -> Result<Vec<Seeded>, SeedError> {
        self.seeders.validate()?;
        let seeder = self.seeders.find(self.name.as_deref())?;
        let state = Rc::new(RunState {
            ran: RefCell::default(),
            seeded: RefCell::default(),
            report: RefCell::new(self.report),
        });
        let connection = super::default_connection()?;
        let tx = connection.begin().await?;
        super::transaction::run_with(tx, async |_| {
            // Inside the transaction's scope, so the seeders' queries join it.
            let frame = scope::push(Kind::Seeding(state.clone()));
            scope::run(Some(frame), (seeder.run)())
                .await
                .map_err(|source| SeedError::Failed {
                    seeder: seeder.name,
                    source,
                })
        })
        .await?;
        Ok(state.seeded.take())
    }
}

impl<'a> IntoFuture for SeedRun<'a> {
    type Output = Result<Vec<Seeded>, SeedError>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

impl fmt::Debug for SeedRun<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SeedRun")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A seeder that finished in a seeding run, and how long it took, the seeders it called
/// included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seeded {
    /// The seeder's name, as [`Seeders::run`] takes it.
    pub name: &'static str,
    /// How long it ran, the seeders it called included.
    pub duration: Duration,
}

/// Why a seeding run failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SeedError {
    /// No seeder has the name, or there's no default seeder.
    #[error("{0}")]
    NotFound(String),
    /// Two seeders share a name, or more than one is the default.
    #[error("{0}")]
    Invalid(String),
    /// A seeder failed, and the run rolled back: the seeder the run started from, and the error.
    #[error("seeder `{seeder}` failed: {source}")]
    Failed {
        /// The name of the seeder the run started from.
        seeder: &'static str,
        /// The error the failing seeder returned.
        source: Box<dyn StdError>,
    },
    /// The run's transaction couldn't begin or commit.
    #[error(transparent)]
    Database(#[from] Error),
}

/// The state of a seeding run, which its scope frame holds. Not public API.
pub(crate) struct RunState {
    /// The paths of the seeders started.
    ran: RefCell<HashSet<&'static str>>,
    seeded: RefCell<Vec<Seeded>>,
    report: RefCell<Option<Report>>,
}

/// A seeder, as `#[seeder]` describes it to its body's wrapper. Not public API.
#[doc(hidden)]
pub struct __Info {
    pub name: &'static str,
    pub path: &'static str,
    pub without_events: bool,
}

/// What a seeder returns: `Result<(), E>`, for an error type `E` a `Box<dyn Error>` can hold.
#[diagnostic::on_unimplemented(
    message = "a seeder returns `Result<(), E>`, not `{Self}`",
    label = "expected a `Result<(), E>`, such as `samavaya::Result<()>`"
)]
pub trait SeederResult {
    #[doc(hidden)]
    fn __ok() -> Self;

    #[doc(hidden)]
    fn __is_ok(&self) -> bool;

    #[doc(hidden)]
    fn __erase(self) -> Result<(), Box<dyn StdError>>;
}

impl<E: Into<Box<dyn StdError>>> SeederResult for Result<(), E> {
    fn __ok() -> Self {
        Ok(())
    }

    fn __is_ok(&self) -> bool {
        self.is_ok()
    }

    fn __erase(self) -> Result<(), Box<dyn StdError>> {
        self.map_err(Into::into)
    }
}

/// Runs a seeder's `body`: once per seeding run, timed, and with model events muted if it asks.
/// Outside a seeding run, it runs every time. Not public API.
#[doc(hidden)]
pub async fn __seed<R: SeederResult>(info: &'static __Info, body: impl Future<Output = R>) -> R {
    let run = scope::seeding();
    if let Some(run) = &run
        && !run.ran.borrow_mut().insert(info.path)
    {
        return R::__ok();
    }
    let started = Instant::now();
    let result = if info.without_events {
        crate::model::without_events(body).await
    } else {
        body.await
    };
    if let Some(run) = run
        && result.__is_ok()
    {
        let seeded = Seeded {
            name: info.name,
            duration: started.elapsed(),
        };
        if let Some(report) = run.report.borrow_mut().as_mut() {
            report(&seeded);
        }
        run.seeded.borrow_mut().push(seeded);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeder(name: &'static str, path: &'static str, default: bool) -> &'static __Seeder {
        Box::leak(Box::new(__Seeder {
            crate_name: "app",
            name,
            path,
            default,
            run: || Box::pin(async { Ok(()) }),
        }))
    }

    #[test]
    fn seeders_have_distinct_names_and_one_default() {
        let mut seeders = Seeders::new();
        seeders.add([
            seeder("roles", "app::seeders::roles", false),
            seeder("database", "app::seeders::database", true),
        ]);
        assert!(seeders.validate().is_ok());
        assert_eq!(seeders.names().collect::<Vec<_>>(), ["database", "roles"]);
        assert_eq!(seeders.default_name(), Some("database"));
        assert!(seeders.find(None).is_ok());
        let error = seeders.find(Some("posts")).unwrap_err().to_string();
        assert_eq!(
            error,
            "seeder `posts` isn't defined; the seeders are `database`, `roles`"
        );

        seeders.add([seeder("roles", "app::other::roles", false)]);
        let error = seeders.validate().unwrap_err().to_string();
        assert_eq!(
            error,
            "seeder `roles` is defined by both `app::seeders::roles` and `app::other::roles`"
        );

        let mut seeders = Seeders::new();
        seeders.add([seeder("a", "app::a", true), seeder("b", "app::b", true)]);
        let error = seeders.validate().unwrap_err().to_string();
        assert_eq!(
            error,
            "only one seeder may be `#[seeder(default)]`, but `app::a` and `app::b` are"
        );
        assert!(
            Seeders::new()
                .find(None)
                .unwrap_err()
                .to_string()
                .starts_with("there are no seeders")
        );
    }
}
