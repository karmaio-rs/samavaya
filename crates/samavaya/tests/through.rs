//! Through relations: queries that join the intermediate table, eager loads, one-of-many picks
//! across intermediate rows, conditions and aggregates, soft-deleted intermediate rows, and the
//! read-only error.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite", feature = "chrono"))]

use samavaya::db;
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::driver::types::chrono::{DateTime, Utc};
use samavaya::model::{HasMany, HasManyThrough, HasOneThrough, Load, Relation, create, model};
use samavaya::{Error, Result};

#[model(table = "th_projects")]
pub struct Project {
    pub id: i64,
    pub name: String,

    pub environments: HasMany<Environment>,
    #[samavaya(filter = Environment::name.eq("production"))]
    pub production_environments: HasMany<Environment>,
    #[samavaya(with_trashed)]
    pub every_environment: HasMany<Environment>,

    #[samavaya(through(Project::environments, Environment::deployments))]
    pub deployments: HasManyThrough<Deployment>,
    #[samavaya(through(Project::environments, Environment::deployments), filter = Deployment::status.eq("failed"))]
    pub failures: HasManyThrough<Deployment>,
    #[samavaya(through(Project::production_environments, Environment::deployments))]
    pub production_deployments: HasManyThrough<Deployment>,
    #[samavaya(through(Project::every_environment, Environment::deployments))]
    pub every_deployment: HasManyThrough<Deployment>,
    #[samavaya(through(Project::environments, Environment::deployments), latest_of_many)]
    pub latest_deployment: HasOneThrough<Option<Deployment>>,
    #[samavaya(
        through(Project::environments, Environment::deployments),
        of_many(Deployment::commit, min)
    )]
    pub first_commit: HasOneThrough<Option<Deployment>>,
}

#[model(table = "th_environments", soft_deletes)]
pub struct Environment {
    pub id: i64,
    pub project_id: i64,
    pub name: String,
    pub deleted_at: Option<DateTime<Utc>>,

    pub deployments: HasMany<Deployment>,
}

#[model(table = "th_deployments")]
pub struct Deployment {
    pub id: i64,
    pub environment_id: i64,
    pub commit: String,
    pub status: String,
}

/// A tree: the intermediate, parent and related tables are all one.
#[model(table = "th_categories")]
pub struct Category {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,

    #[samavaya(foreign_key = "parent_id")]
    pub children: HasMany<Category>,
    #[samavaya(through(Category::children, Category::children))]
    pub grandchildren: HasManyThrough<Category>,
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-through-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut targets = vec![("sqlite", format!("sqlite://{}?mode=rwc", path.display()))];
    if let Ok(url) = std::env::var("SAMAVAYA_POSTGRES_URL") {
        targets.push(("postgres", url));
    }
    if let Ok(url) = std::env::var("SAMAVAYA_MYSQL_URL") {
        targets.push(("mysql", url));
    }
    targets
}

const DROP: &str = "DROP TABLE IF EXISTS th_projects; DROP TABLE IF EXISTS th_environments; \
                    DROP TABLE IF EXISTS th_deployments; DROP TABLE IF EXISTS th_categories";

async fn execute(sql: String) -> Result<()> {
    samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(sql))
        .execute(&db::default_connection()?)
        .await?;
    Ok(())
}

#[test]
fn through_relations_join_the_intermediate_table() {
    for (kind, url) in targets() {
        run(async {
            let name = format!("through-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, scenario()).await;
            let _ = db::using_connection(&name, execute(DROP.to_owned())).await;
            db::unregister(&name).unwrap().close();
            if let Err(error) = result {
                panic!("{kind}: {error}");
            }
        });
    }
}

fn ids(deployments: &[Deployment]) -> Vec<i64> {
    deployments.iter().map(|deployment| deployment.id).collect()
}

async fn scenario() -> Result<()> {
    let (id, time) = match db::default_connection()?.kind() {
        AnyKind::Postgres => ("BIGSERIAL PRIMARY KEY", "TIMESTAMPTZ"),
        AnyKind::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "DATETIME(6)"),
        _ => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT"),
    };
    execute(
        format!(
            "{DROP}; \
         CREATE TABLE th_projects (id {id}, name VARCHAR(50) NOT NULL); \
         CREATE TABLE th_environments (id {id}, project_id BIGINT NOT NULL, name VARCHAR(50) NOT NULL, \
         deleted_at {time}); \
         CREATE TABLE th_deployments (id {id}, environment_id BIGINT NOT NULL, \"commit\" VARCHAR(50) NOT NULL, \
         status VARCHAR(20) NOT NULL); \
         CREATE TABLE th_categories (id {id}, parent_id BIGINT, name VARCHAR(50) NOT NULL)"
        )
        .replace(
            '"',
            if db::default_connection()?.kind() == AnyKind::MySql {
                "`"
            } else {
                "\""
            },
        ),
    )
    .await?;

    // Two projects; the first has three environments, one of them soft-deleted later.
    let app = create!(Project { name: "app" }).await?;
    let site = create!(Project { name: "site" }).await?;
    let empty = create!(Project { name: "empty" }).await?;
    let production = create!(Environment {
        project_id: app.id,
        name: "production"
    })
    .await?;
    let staging = create!(Environment {
        project_id: app.id,
        name: "staging"
    })
    .await?;
    let preview = create!(Environment {
        project_id: app.id,
        name: "preview"
    })
    .await?;
    let site_production = create!(Environment {
        project_id: site.id,
        name: "production"
    })
    .await?;
    let deploy = async |environment: &Environment, commit: &str, status: &str| {
        create!(environment.deployments() { commit, status }).await
    };
    let d1 = deploy(&production, "c3", "ok").await?;
    let d2 = deploy(&staging, "a1", "failed").await?;
    let d3 = deploy(&production, "b2", "ok").await?;
    let d4 = deploy(&preview, "d4", "ok").await?;
    let d5 = deploy(&site_production, "e5", "failed").await?;

    // The query joins the intermediate table, whose columns filter.
    assert_eq!(
        ids(&app.deployments().order_by(Deployment::id).get().await?),
        [d1.id, d2.id, d3.id, d4.id]
    );
    assert_eq!(
        ids(&app
            .deployments()
            .filter(Environment::name.eq("production"))
            .order_by(Deployment::id)
            .get()
            .await?),
        [d1.id, d3.id]
    );
    assert_eq!(ids(&app.failures().get().await?), [d2.id]);
    assert_eq!(app.production_deployments().count().await?, 2);
    assert_eq!(empty.deployments().count().await?, 0);
    let latest = app.latest_deployment().first().await?.expect("a latest deployment");
    assert_eq!(latest.id, d4.id);

    // Creates can't tell which environment owns a deployment.
    let error = create!(app.deployments() { environment_id: production.id, commit: "x", status: "ok" })
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            Error::ReadOnlyRelation {
                relation: "Project::deployments",
                through: "Environment::deployments"
            }
        ),
        "{error}"
    );
    assert_eq!(Deployment::query().count().await?, 5);

    // Eager loads: one batched query, constrained and limited per parent.
    let projects = Project::query()
        .order_by(Project::id)
        .with((
            Project::deployments.query(|q| q.order_by(Deployment::id)),
            Project::latest_deployment,
            Project::first_commit,
            Project::failures.query(|q| q.order_by(Deployment::id.desc()).limit(1)),
        ))
        .get()
        .await?;
    assert_eq!(ids(&projects[0].deployments), [d1.id, d2.id, d3.id, d4.id]);
    assert_eq!(ids(&projects[1].deployments), [d5.id]);
    assert!(projects[2].deployments.is_empty());
    assert_eq!(
        projects
            .iter()
            .map(|p| p.latest_deployment.as_ref().map(|d| d.id))
            .collect::<Vec<_>>(),
        [Some(d4.id), Some(d5.id), None]
    );
    assert_eq!(projects[0].first_commit.as_ref().map(|d| d.id), Some(d2.id));
    assert_eq!(ids(&projects[0].failures), [d2.id]);
    assert_eq!(ids(&projects[1].failures), [d5.id]);

    // Conditions, aggregates and joins.
    let failing = Project::query()
        .has(Project::failures)
        .order_by(Project::id)
        .get()
        .await?;
    assert_eq!(failing.iter().map(|p| p.id).collect::<Vec<_>>(), [app.id, site.id]);
    let without = Project::query().doesnt_have(Project::deployments).get().await?;
    assert_eq!(without.iter().map(|p| p.id).collect::<Vec<_>>(), [empty.id]);
    let projects = Project::query()
        .order_by(Project::id)
        .with_count(Project::deployments)
        .with_max(Project::deployments, Deployment::id)
        .get()
        .await?;
    assert_eq!(
        projects.iter().map(|p| p.deployments.count()).collect::<Vec<_>>(),
        [4, 1, 0]
    );
    assert_eq!(projects[0].deployments.max(Deployment::id), Some(d4.id));
    let mut loaded = Project::query().order_by(Project::id).get().await?;
    loaded.load_count(Project::failures).await?;
    assert_eq!(loaded.iter().map(|p| p.failures.count()).collect::<Vec<_>>(), [1, 1, 0]);
    let joined = Project::query()
        .join_relation(Project::deployments)
        .filter(Deployment::commit.eq("b2"))
        .get()
        .await?;
    assert_eq!(joined.iter().map(|p| p.id).collect::<Vec<_>>(), [app.id]);

    // A soft-deleted environment hides its deployments, unless the first relation has
    // `with_trashed`.
    Environment::query()
        .filter(Environment::id.eq(preview.id))
        .delete()
        .await?;
    assert_eq!(app.deployments().count().await?, 3);
    assert_eq!(app.latest_deployment().first().await?.map(|d| d.id), Some(d3.id));
    assert_eq!(app.every_deployment().count().await?, 4);
    let mut app = app;
    app.load((
        Project::deployments,
        Project::every_deployment,
        Project::latest_deployment,
    ))
    .await?;
    assert_eq!((app.deployments.len(), app.every_deployment.len()), (3, 4));
    assert_eq!(app.latest_deployment.as_ref().map(|d| d.id), Some(d3.id));

    // One table as parent, intermediate and related.
    let root = create!(Category { name: "root" }).await?;
    let a = create!(root.children() { name: "a" }).await?;
    let b = create!(root.children() { name: "b" }).await?;
    create!(a.children() { name: "a1" }).await?;
    create!(b.children() { name: "b1" }).await?;
    create!(b.children() { name: "b2" }).await?;
    let names = |categories: &[Category]| categories.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    assert_eq!(
        names(&root.grandchildren().order_by(Category::id).get().await?),
        ["a1", "b1", "b2"]
    );
    let categories = Category::query()
        .order_by(Category::id)
        .with(Category::grandchildren.query(|q| q.order_by(Category::id)))
        .with_count(Category::grandchildren)
        .get()
        .await?;
    assert_eq!(names(&categories[0].grandchildren), ["a1", "b1", "b2"]);
    assert_eq!(
        categories.iter().map(|c| c.grandchildren.count()).collect::<Vec<_>>(),
        [3, 0, 0, 0, 0, 0]
    );
    let grandparents = Category::query().has(Category::grandchildren).get().await?;
    assert_eq!(grandparents.iter().map(|c| c.id).collect::<Vec<_>>(), [root.id]);
    Ok(())
}
