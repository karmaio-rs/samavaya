//! Runs compiled statements against real databases, to check the SQL each dialect gets is valid.
//!
//! SQLite always runs; Postgres and MySQL (or MariaDB) run when `SAMAVAYA_POSTGRES_URL` and
//! `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite", feature = "json"))]

use samavaya_db::any::{Any, AnyConnection, AnyRow};
use samavaya_db::types::Json;
use samavaya_db::{AssertSqlSafe, Connection, Executor, Row};

use crate::backend::Dialect;
use crate::backend::sealed::Sealed;
use crate::sql::ast::*;
use crate::sql::{Value, compile};

type V = Value<Any>;

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

async fn exec(conn: &mut AnyConnection, statement: &Statement<V>) -> Vec<AnyRow> {
    let dialect = <Any as Sealed>::dialect(conn);
    let mut arguments = <Any as Sealed>::arguments(conn);
    let sql = compile::<Any>(statement, dialect, &mut arguments).unwrap_or_else(|e| panic!("{dialect}: {e}"));
    conn.fetch_all((AssertSqlSafe(sql.clone()), Some(arguments)))
        .await
        .unwrap_or_else(|e| panic!("{dialect}: {sql}: {e}"))
}

fn col(name: &'static str) -> Expr<V> {
    Expr::Column(ColumnRef::new(None, name))
}

fn val<T: samavaya_db::Encode<Any> + samavaya_db::Type<Any> + 'static>(value: T) -> Expr<V> {
    Expr::Value(Value::new(value))
}

fn eq(left: Expr<V>, right: Expr<V>) -> Condition<V> {
    Condition::Compare(left, Compare::Eq, right)
}

fn json(column: &'static str, path: &[&'static str], as_text: bool) -> Expr<V> {
    Expr::Json {
        target: Box::new(col(column)),
        path: path.iter().map(|k| JsonKey::Key((*k).into())).collect(),
        as_text,
    }
}

fn select(table: &str, columns: Vec<Expr<V>>, filter: Vec<Condition<V>>) -> Select<V> {
    let mut s = Select::from(Source::Table(Table::new(table.to_owned())));
    s.columns = columns
        .into_iter()
        .map(|expr| Selection { expr, alias: None })
        .collect();
    s.filter = filter;
    s
}

fn query(select: Select<V>) -> Statement<V> {
    Statement::Query(Query::Select(Box::new(select)))
}

async fn count(conn: &mut AnyConnection, table: &str, filter: Vec<Condition<V>>) -> i64 {
    let rows = exec(
        conn,
        &query(select(
            table,
            vec![Expr::Aggregate(Aggregate::Count, Box::new(Expr::All(None)))],
            filter,
        )),
    )
    .await;
    rows[0].try_get(0).expect("count")
}

/// One pass over the statement kinds the compiler writes.
async fn exercise(mut conn: AnyConnection, json_type: &str) {
    let dialect = <Any as Sealed>::dialect(&conn);
    let table = format!("samavaya_compile_{}", std::process::id());
    let t = || Table::new(table.clone());
    conn.execute(AssertSqlSafe(format!("DROP TABLE IF EXISTS {table}")))
        .await
        .expect("drop");
    conn.execute(AssertSqlSafe(format!(
        "CREATE TABLE {table} (id BIGINT PRIMARY KEY, name VARCHAR(50) NOT NULL, votes BIGINT NOT NULL, \
         options {json_type} NOT NULL, created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP)"
    )))
    .await
    .expect("create");

    // Inserts, an upsert that updates and one that ignores.
    let row = |id: i64, name: &str, votes: i64| {
        vec![
            val(id),
            val(name.to_owned()),
            val(votes),
            val(Json(serde_json::json!({"theme": "light", "tags": ["en"]}))),
        ]
    };
    let columns: Vec<Name> = vec!["id".into(), "name".into(), "votes".into(), "options".into()];
    let insert = |rows, conflict| {
        Statement::Insert(Insert {
            table: t(),
            columns: columns.clone(),
            source: InsertSource::Values(rows),
            conflict,
            returning: vec![],
        })
    };
    exec(&mut conn, &insert(vec![row(1, "apple", 10), row(2, "Banana", 3)], None)).await;
    exec(
        &mut conn,
        &insert(
            vec![row(1, "apple", 99)],
            Some(Conflict {
                target: vec!["id".into()],
                action: ConflictAction::Update(vec![Assignment {
                    column: "votes".into(),
                    path: vec![],
                    value: Expr::Excluded("votes".into()),
                }]),
            }),
        ),
    )
    .await;
    exec(
        &mut conn,
        &insert(
            vec![row(2, "dup", 0)],
            Some(Conflict {
                target: vec!["id".into()],
                action: ConflictAction::Ignore,
            }),
        ),
    )
    .await;
    assert_eq!(
        count(&mut conn, &table, vec![eq(col("votes"), val(99_i64))]).await,
        1,
        "{dialect}: upsert"
    );
    assert_eq!(
        count(&mut conn, &table, vec![eq(col("name"), val("Banana".to_owned()))]).await,
        1,
        "{dialect}: ignore"
    );

    // `LIKE`, case-insensitive by default.
    let like = |text: &str, case_sensitive| Condition::Like {
        expr: col("name"),
        pattern: LikePattern {
            text: text.to_owned(),
            kind: LikeKind::Prefix,
        },
        case_sensitive,
        negated: false,
    };
    assert_eq!(
        count(&mut conn, &table, vec![like("AP", false)]).await,
        1,
        "{dialect}: ILIKE"
    );
    assert_eq!(
        count(&mut conn, &table, vec![like("AP", true)]).await,
        0,
        "{dialect}: case-sensitive LIKE"
    );
    assert_eq!(
        count(&mut conn, &table, vec![like("ap", true)]).await,
        1,
        "{dialect}: case-sensitive LIKE"
    );

    // JSON.
    assert_eq!(
        count(
            &mut conn,
            &table,
            vec![eq(json("options", &["theme"], true), val("light".to_owned()))]
        )
        .await,
        2,
        "{dialect}: ->>"
    );
    assert_eq!(
        count(
            &mut conn,
            &table,
            vec![Condition::JsonHasKey {
                target: col("options"),
                path: vec![JsonKey::Key("tags".into())]
            }]
        )
        .await,
        2,
        "{dialect}: has key"
    );
    assert_eq!(
        count(
            &mut conn,
            &table,
            vec![Condition::Compare(
                Expr::Function(Function::JsonLength, vec![json("options", &["tags"], false)]),
                Compare::Eq,
                val(1_i64)
            )]
        )
        .await,
        2,
        "{dialect}: length"
    );
    if dialect != Dialect::Sqlite {
        assert_eq!(
            count(
                &mut conn,
                &table,
                vec![Condition::JsonContains {
                    target: json("options", &["tags"], false),
                    value: val("[\"en\"]".to_owned())
                }]
            )
            .await,
            2,
            "{dialect}: contains"
        );
    }

    // Dates, distinct-from, offsets, unions and locks.
    let year = |e| Expr::Function(Function::Year, vec![e]);
    assert_eq!(
        count(
            &mut conn,
            &table,
            vec![eq(year(col("created_at")), year(Expr::Function(Function::Now, vec![])))]
        )
        .await,
        2,
        "{dialect}: year"
    );
    assert_eq!(
        count(
            &mut conn,
            &table,
            vec![Condition::DistinctFrom {
                left: col("votes"),
                right: val(3_i64),
                negated: false
            }]
        )
        .await,
        1,
        "{dialect}: distinct"
    );

    let mut paged = select(&table, vec![col("id")], vec![]);
    paged.order_by = vec![Order {
        expr: col("id"),
        descending: false,
    }];
    paged.offset = Some(1);
    let rows = exec(&mut conn, &query(paged.clone())).await;
    assert_eq!(rows.len(), 1, "{dialect}: offset");

    paged.limit = Some(1);
    paged.offset = None;
    let union = Union {
        first: paged.clone(),
        rest: vec![(true, paged.clone())],
        order_by: vec![],
        limit: None,
        offset: None,
    };
    assert_eq!(
        exec(&mut conn, &Statement::Query(Query::Union(Box::new(union))))
            .await
            .len(),
        2,
        "{dialect}: union"
    );

    let mut tx = Connection::begin(&mut conn).await.expect("begin");
    let mut locked = paged.clone();
    locked.order_by.clear();
    locked.lock = Some(Lock {
        mode: LockMode::Update,
        wait: LockWait::NoWait,
        of: Vec::new(),
    });
    let dialect_tx = <Any as Sealed>::dialect(&tx);
    let mut arguments = <Any as Sealed>::arguments(&tx);
    let sql = compile::<Any>(&query(locked), dialect_tx, &mut arguments).expect("compile");
    tx.fetch_all((AssertSqlSafe(sql.clone()), Some(arguments)))
        .await
        .unwrap_or_else(|e| panic!("{dialect}: {sql}: {e}"));
    tx.commit().await.expect("commit");

    // Updates with arithmetic and merged JSON paths.
    exec(
        &mut conn,
        &Statement::Update(Update {
            table: t(),
            index_hints: Vec::new(),
            set: vec![
                Assignment {
                    column: "votes".into(),
                    path: vec![],
                    value: Expr::Arithmetic(Box::new(col("votes")), Arithmetic::Add, Box::new(val(1_i64))),
                },
                Assignment {
                    column: "options".into(),
                    path: vec![JsonKey::Key("theme".into())],
                    value: val("dark".to_owned()),
                },
                Assignment {
                    column: "options".into(),
                    path: vec![JsonKey::Key("level".into())],
                    value: val(7_i64),
                },
            ],
            filter: vec![eq(col("id"), val(2_i64))],
            returning: vec![],
        }),
    )
    .await;
    assert_eq!(
        count(&mut conn, &table, vec![eq(col("votes"), val(4_i64))]).await,
        1,
        "{dialect}: arithmetic"
    );
    assert_eq!(
        count(
            &mut conn,
            &table,
            vec![eq(json("options", &["theme"], true), val("dark".to_owned()))]
        )
        .await,
        1,
        "{dialect}: json_set"
    );
    // Extracted numbers are text on Postgres and MySQL, and numbers on SQLite.
    let seven = if dialect == Dialect::Sqlite {
        val(7_i64)
    } else {
        val("7".to_owned())
    };
    assert_eq!(
        count(&mut conn, &table, vec![eq(json("options", &["level"], true), seven)]).await,
        1,
        "{dialect}: json_set number"
    );

    // Deletes, returning the rows where the dialect can.
    let mut delete = Delete {
        table: t(),
        filter: vec![eq(col("id"), val(1_i64))],
        returning: vec![],
    };
    if dialect != Dialect::MySql {
        delete.returning = vec![Selection {
            expr: col("name"),
            alias: None,
        }];
    }
    let rows = exec(&mut conn, &Statement::Delete(delete)).await;
    if dialect != Dialect::MySql {
        assert_eq!(
            rows[0].try_get::<String, _>(0).expect("name"),
            "apple",
            "{dialect}: returning"
        );
    }
    assert_eq!(count(&mut conn, &table, vec![]).await, 1, "{dialect}: delete");

    conn.execute(AssertSqlSafe(format!("DROP TABLE {table}")))
        .await
        .expect("drop");
    conn.close().await.expect("close");
}

#[test]
fn compiled_sql_runs_on_sqlite() {
    run(async {
        exercise(
            AnyConnection::connect("sqlite::memory:").await.expect("connect"),
            "TEXT",
        )
        .await
    });
}

#[test]
fn compiled_sql_runs_on_postgres() {
    let Ok(url) = std::env::var("SAMAVAYA_POSTGRES_URL") else {
        return;
    };
    run(async move { exercise(AnyConnection::connect(&url).await.expect("connect"), "JSON").await });
}

#[test]
fn compiled_sql_runs_on_mysql() {
    let Ok(url) = std::env::var("SAMAVAYA_MYSQL_URL") else {
        return;
    };
    run(async move { exercise(AnyConnection::connect(&url).await.expect("connect"), "JSON").await });
}
