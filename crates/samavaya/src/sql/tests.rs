//! SQL snapshots per dialect. They need no database server.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite"))]

use samavaya_db::any::{Any, AnyArguments, AnyKind};
use samavaya_db::{Arguments, Encode, Type};

use crate::backend::Dialect;
use crate::sql::ast::*;
use crate::sql::compile::like_to_glob;
use crate::sql::{CompileError, Value, compile};

type V = Value<Any>;

/// The SQL for `dialect`, and the number of values bound.
fn compile_for(statement: &Statement<V>, dialect: Dialect) -> Result<(String, usize), CompileError> {
    let kind = match dialect {
        Dialect::Postgres => AnyKind::Postgres,
        Dialect::MySql | Dialect::MariaDb => AnyKind::MySql,
        Dialect::Sqlite => AnyKind::Sqlite,
    };
    let mut arguments = AnyArguments::for_kind(kind);
    let sql = compile::<Any>(statement, dialect, &mut arguments)?;
    Ok((sql, arguments.len()))
}

fn sql(statement: &Statement<V>, dialect: Dialect) -> String {
    compile_for(statement, dialect)
        .unwrap_or_else(|e| panic!("{dialect}: {e}"))
        .0
}

/// Checks the SQL for every dialect, with MariaDB expected to match MySQL.
fn check(statement: &Statement<V>, postgres: &str, mysql: &str, sqlite: &str) {
    check4(statement, postgres, mysql, mysql, sqlite);
}

fn check4(statement: &Statement<V>, postgres: &str, mysql: &str, mariadb: &str, sqlite: &str) {
    assert_eq!(sql(statement, Dialect::Postgres), postgres, "Postgres");
    assert_eq!(sql(statement, Dialect::MySql), mysql, "MySQL");
    assert_eq!(sql(statement, Dialect::MariaDb), mariadb, "MariaDB");
    assert_eq!(sql(statement, Dialect::Sqlite), sqlite, "SQLite");
}

fn unsupported(statement: &Statement<V>, dialect: Dialect) -> &'static str {
    match compile_for(statement, dialect) {
        Err(CompileError::Unsupported { what, dialect: d }) if d == dialect => what,
        other => panic!("{dialect}: expected unsupported, got {other:?}"),
    }
}

fn invalid(statement: &Statement<V>, dialect: Dialect) -> &'static str {
    match compile_for(statement, dialect) {
        Err(CompileError::Invalid(why)) => why,
        other => panic!("{dialect}: expected invalid, got {other:?}"),
    }
}

// Tree shorthands.

fn col(table: &'static str, name: &'static str) -> Expr<V> {
    Expr::Column(ColumnRef::new(Some(table.into()), name))
}

fn bare(name: &'static str) -> Expr<V> {
    Expr::Column(ColumnRef::new(None, name))
}

fn val<T: Encode<Any> + Type<Any> + 'static>(value: T) -> Expr<V> {
    Expr::Value(Value::new(value))
}

fn cmp(left: Expr<V>, op: Compare, right: Expr<V>) -> Condition<V> {
    Condition::Compare(left, op, right)
}

fn eq(left: Expr<V>, right: Expr<V>) -> Condition<V> {
    cmp(left, Compare::Eq, right)
}

fn select(table: &'static str) -> Select<V> {
    Select::from(Source::Table(Table::new(table)))
}

fn query(select: Select<V>) -> Statement<V> {
    Statement::Query(Query::Select(Box::new(select)))
}

fn sub(select: Select<V>) -> Box<Query<V>> {
    Box::new(Query::Select(Box::new(select)))
}

fn sel(expr: Expr<V>) -> Selection<V> {
    Selection { expr, alias: None }
}

fn func(function: Function, args: Vec<Expr<V>>) -> Expr<V> {
    Expr::Function(function, args)
}

// Selects.

#[test]
fn quotes_identifiers_for_each_dialect() {
    let mut s = Select::from(Source::Table(Table::new("users").alias("u")));
    s.columns = vec![
        sel(col("u", "id")),
        Selection {
            expr: col("u", "na\"me`"),
            alias: Some("n".into()),
        },
    ];
    check(
        &query(s),
        r#"SELECT "u"."id", "u"."na""me`" AS "n" FROM "users" AS "u""#,
        r#"SELECT `u`.`id`, `u`.`na"me``` AS `n` FROM `users` AS `u`"#,
        r#"SELECT "u"."id", "u"."na""me`" AS "n" FROM "users" AS "u""#,
    );
}

#[test]
fn parenthesizes_combined_conditions_and_numbers_placeholders() {
    let mut s = select("posts");
    s.filter = vec![
        eq(col("posts", "published"), val(true)),
        Condition::Any(vec![
            eq(col("posts", "status"), val("featured".to_owned())),
            Condition::All(vec![
                cmp(col("posts", "votes"), Compare::Ge, val(50_i64)),
                cmp(col("posts", "created_at"), Compare::Gt, val("2026-01-01".to_owned())),
            ]),
        ]),
    ];
    check(
        &query(s.clone()),
        r#"SELECT * FROM "posts" WHERE "posts"."published" = $1 AND ("posts"."status" = $2 OR ("posts"."votes" >= $3 AND "posts"."created_at" > $4))"#,
        "SELECT * FROM `posts` WHERE `posts`.`published` = ? AND (`posts`.`status` = ? OR (`posts`.`votes` >= ? AND `posts`.`created_at` > ?))",
        r#"SELECT * FROM "posts" WHERE "posts"."published" = ? AND ("posts"."status" = ? OR ("posts"."votes" >= ? AND "posts"."created_at" > ?))"#,
    );
    assert_eq!(compile_for(&query(s), Dialect::Postgres).unwrap().1, 4);
}

#[test]
fn numbers_placeholders_in_text_order_across_clauses() {
    let mut s = select("orders");
    s.columns = vec![Selection {
        expr: Expr::Arithmetic(
            Box::new(col("orders", "total")),
            Arithmetic::Multiply,
            Box::new(val(2_i64)),
        ),
        alias: Some("double".into()),
    }];
    s.joins = vec![Join {
        kind: JoinKind::Left,
        source: Source::Table(Table::new("refunds").alias("r")),
        on: Some(Condition::All(vec![
            eq(col("r", "order_id"), col("orders", "id")),
            eq(col("r", "status"), val("approved".to_owned())),
        ])),
    }];
    s.filter = vec![cmp(col("orders", "total"), Compare::Gt, val(10_i64))];
    s.group_by = vec![col("orders", "user_id")];
    s.having = vec![cmp(
        Expr::Aggregate(Aggregate::Count, Box::new(Expr::All(None))),
        Compare::Gt,
        val(3_i64),
    )];
    let statement = query(s);
    assert_eq!(
        sql(&statement, Dialect::Postgres),
        r#"SELECT ("orders"."total" * $1) AS "double" FROM "orders" LEFT JOIN "refunds" AS "r" ON "r"."order_id" = "orders"."id" AND "r"."status" = $2 WHERE "orders"."total" > $3 GROUP BY "orders"."user_id" HAVING COUNT(*) > $4"#
    );
    assert_eq!(compile_for(&statement, Dialect::Sqlite).unwrap().1, 4);
}

#[test]
fn limits_and_offsets() {
    let mut s = select("users");
    s.limit = Some(15);
    s.offset = Some(30);
    check(
        &query(s.clone()),
        r#"SELECT * FROM "users" LIMIT 15 OFFSET 30"#,
        "SELECT * FROM `users` LIMIT 15 OFFSET 30",
        r#"SELECT * FROM "users" LIMIT 15 OFFSET 30"#,
    );
    s.limit = None;
    check(
        &query(s),
        r#"SELECT * FROM "users" OFFSET 30"#,
        "SELECT * FROM `users` LIMIT 18446744073709551615 OFFSET 30",
        r#"SELECT * FROM "users" LIMIT -1 OFFSET 30"#,
    );
}

#[test]
fn in_lists_match_nothing_when_empty() {
    let mut s = select("users");
    s.filter = vec![Condition::In {
        expr: col("users", "id"),
        list: InList::Values(vec![]),
        negated: false,
    }];
    assert_eq!(
        sql(&query(s.clone()), Dialect::Postgres),
        r#"SELECT * FROM "users" WHERE 1 = 0"#
    );
    s.filter = vec![Condition::In {
        expr: col("users", "id"),
        list: InList::Values(vec![]),
        negated: true,
    }];
    assert_eq!(
        sql(&query(s.clone()), Dialect::MySql),
        "SELECT * FROM `users` WHERE 1 = 1"
    );

    s.filter = vec![Condition::In {
        expr: col("users", "id"),
        list: InList::Values(vec![val(3_i64), val(7_i64)]),
        negated: true,
    }];
    assert_eq!(
        sql(&query(s.clone()), Dialect::Postgres),
        r#"SELECT * FROM "users" WHERE "users"."id" NOT IN ($1, $2)"#
    );

    let mut following = select("follows");
    following.columns = vec![sel(col("follows", "followed_id"))];
    following.filter = vec![eq(col("follows", "follower_id"), val(1_i64))];
    s.filter = vec![Condition::In {
        expr: col("users", "id"),
        list: InList::Query(sub(following)),
        negated: false,
    }];
    assert_eq!(
        sql(&query(s), Dialect::Sqlite),
        r#"SELECT * FROM "users" WHERE "users"."id" IN (SELECT "follows"."followed_id" FROM "follows" WHERE "follows"."follower_id" = ?)"#
    );
}

#[test]
fn key_lists_bind_one_array_on_postgres() {
    use crate::backend::sealed::Sealed;

    for (keys, array) in [
        (vec![val(3_i64), val(7_i64)], Any::key_array(&[3_i64, 7])),
        (
            vec![val("a".to_owned()), val("b\"c".to_owned())],
            Any::key_array(&["a".to_owned(), "b\"c".to_owned()]),
        ),
    ] {
        let mut s = select("users");
        s.filter = vec![Condition::In {
            expr: col("users", "id"),
            list: InList::Keys { array, values: keys },
            negated: false,
        }];
        let statement = query(s);
        assert_eq!(
            compile_for(&statement, Dialect::Postgres).unwrap(),
            (r#"SELECT * FROM "users" WHERE "users"."id" = ANY($1)"#.to_owned(), 1)
        );
        assert_eq!(
            compile_for(&statement, Dialect::MySql).unwrap(),
            ("SELECT * FROM `users` WHERE `users`.`id` IN (?, ?)".to_owned(), 2)
        );
        assert_eq!(
            compile_for(&statement, Dialect::Sqlite).unwrap(),
            (r#"SELECT * FROM "users" WHERE "users"."id" IN (?, ?)"#.to_owned(), 2)
        );
    }
}

#[test]
fn null_between_and_distinct_from() {
    let mut s = select("t");
    s.filter = vec![
        Condition::Null {
            expr: bare("a"),
            negated: true,
        },
        Condition::Between {
            expr: bare("b"),
            low: val(1_i64),
            high: bare("c"),
            negated: false,
        },
        Condition::DistinctFrom {
            left: bare("d"),
            right: val(2_i64),
            negated: false,
        },
        Condition::DistinctFrom {
            left: bare("e"),
            right: Expr::Null,
            negated: true,
        },
    ];
    check(
        &query(s),
        r#"SELECT * FROM "t" WHERE "a" IS NOT NULL AND "b" BETWEEN $1 AND "c" AND "d" IS DISTINCT FROM $2 AND "e" IS NOT DISTINCT FROM NULL"#,
        "SELECT * FROM `t` WHERE `a` IS NOT NULL AND `b` BETWEEN ? AND `c` AND NOT (`d` <=> ?) AND `e` <=> NULL",
        r#"SELECT * FROM "t" WHERE "a" IS NOT NULL AND "b" BETWEEN ? AND "c" AND "d" IS NOT ? AND "e" IS NULL"#,
    );
}

#[test]
fn like_is_case_insensitive_unless_asked() {
    let like = |kind, case_sensitive, negated| {
        let mut s = select("users");
        s.filter = vec![Condition::Like {
            expr: col("users", "email"),
            pattern: LikePattern {
                text: "50%_off".to_owned(),
                kind,
            },
            case_sensitive,
            negated,
        }];
        query(s)
    };
    check(
        &like(LikeKind::Prefix, false, false),
        r#"SELECT * FROM "users" WHERE "users"."email" ILIKE $1"#,
        "SELECT * FROM `users` WHERE `users`.`email` LIKE ?",
        r#"SELECT * FROM "users" WHERE "users"."email" LIKE ? ESCAPE '\'"#,
    );
    check(
        &like(LikeKind::Pattern, true, true),
        r#"SELECT * FROM "users" WHERE "users"."email" NOT LIKE $1"#,
        "SELECT * FROM `users` WHERE CAST(`users`.`email` AS BINARY) NOT LIKE CAST(? AS BINARY)",
        r#"SELECT * FROM "users" WHERE "users"."email" NOT GLOB ?"#,
    );
}

#[test]
fn like_patterns_escape_literal_text() {
    let pattern = |text: &str, kind| {
        crate::sql::compile::like_pattern(&LikePattern {
            text: text.to_owned(),
            kind,
        })
    };
    assert_eq!(pattern("50%_off\\", LikeKind::Prefix), "50\\%\\_off\\\\%");
    assert_eq!(pattern("a", LikeKind::Suffix), "%a");
    assert_eq!(pattern("a", LikeKind::Contains), "%a%");
    assert_eq!(pattern("a%b\\%", LikeKind::Pattern), "a%b\\%");
}

#[test]
fn like_patterns_translate_to_glob() {
    assert_eq!(like_to_glob("50\\%\\_off%"), "50%_off*");
    assert_eq!(like_to_glob("a_b"), "a?b");
    assert_eq!(like_to_glob("*?[x]"), "[*][?][[]x]");
    assert_eq!(like_to_glob("trailing\\"), "trailing\\");
}

#[test]
fn exists_subqueries_and_case() {
    let mut orders = select("orders");
    orders.filter = vec![eq(col("orders", "user_id"), col("users", "id"))];
    let mut latest = select("logins");
    latest.columns = vec![sel(Expr::Aggregate(
        Aggregate::Max,
        Box::new(col("logins", "created_at")),
    ))];
    latest.filter = vec![eq(col("logins", "user_id"), col("users", "id"))];

    let mut s = select("users");
    s.columns = vec![
        Selection {
            expr: Expr::Subquery(sub(latest)),
            alias: Some("last_login".into()),
        },
        Selection {
            expr: Expr::Case(
                vec![(
                    cmp(col("users", "votes"), Compare::Gt, val(10_i64)),
                    val("high".to_owned()),
                )],
                Some(Box::new(val("low".to_owned()))),
            ),
            alias: Some("band".into()),
        },
    ];
    s.filter = vec![Condition::Exists {
        query: sub(orders),
        negated: false,
    }];
    assert_eq!(
        sql(&query(s), Dialect::Postgres),
        r#"SELECT (SELECT MAX("logins"."created_at") FROM "logins" WHERE "logins"."user_id" = "users"."id") AS "last_login", CASE WHEN "users"."votes" > $1 THEN $2 ELSE $3 END AS "band" FROM "users" WHERE EXISTS (SELECT * FROM "orders" WHERE "orders"."user_id" = "users"."id")"#
    );
}

#[test]
fn joins_need_conditions_except_cross_joins() {
    let mut s = select("sizes");
    s.joins = vec![Join {
        kind: JoinKind::Cross,
        source: Source::Table(Table::new("colors")),
        on: None,
    }];
    assert_eq!(
        sql(&query(s.clone()), Dialect::MySql),
        "SELECT * FROM `sizes` CROSS JOIN `colors`"
    );

    s.joins[0].kind = JoinKind::Inner;
    assert_eq!(invalid(&query(s), Dialect::Postgres), "a join needs a condition");
}

#[test]
fn derived_tables_and_count_distinct() {
    let mut latest = select("posts");
    latest.columns = vec![
        sel(col("posts", "user_id")),
        Selection {
            expr: Expr::Aggregate(Aggregate::CountDistinct, Box::new(col("posts", "tag"))),
            alias: Some("tags".into()),
        },
    ];
    latest.group_by = vec![col("posts", "user_id")];
    let s = Select::from(Source::Subquery(sub(latest), "latest".into()));
    assert_eq!(
        sql(&query(s), Dialect::Sqlite),
        r#"SELECT * FROM (SELECT "posts"."user_id", COUNT(DISTINCT "posts"."tag") AS "tags" FROM "posts" GROUP BY "posts"."user_id") AS "latest""#
    );
}

#[test]
fn distinct_on_is_postgres_only() {
    let mut s = select("events");
    s.distinct = Distinct::On(vec![col("events", "user_id")]);
    s.order_by = vec![
        Order {
            expr: col("events", "user_id"),
            descending: false,
        },
        Order {
            expr: col("events", "at"),
            descending: true,
        },
    ];
    let statement = query(s);
    assert_eq!(
        sql(&statement, Dialect::Postgres),
        r#"SELECT DISTINCT ON ("events"."user_id") * FROM "events" ORDER BY "events"."user_id", "events"."at" DESC"#
    );
    assert_eq!(unsupported(&statement, Dialect::MySql), "DISTINCT ON");
    assert_eq!(unsupported(&statement, Dialect::Sqlite), "DISTINCT ON");
}

#[test]
fn row_locks_per_dialect() {
    let mut s = select("exports");
    s.limit = Some(1);
    s.lock = Some(Lock {
        mode: LockMode::Update,
        wait: LockWait::SkipLocked,
        of: Vec::new(),
    });
    check(
        &query(s.clone()),
        r#"SELECT * FROM "exports" LIMIT 1 FOR UPDATE SKIP LOCKED"#,
        "SELECT * FROM `exports` LIMIT 1 FOR UPDATE SKIP LOCKED",
        r#"SELECT * FROM "exports" LIMIT 1"#,
    );
    s.lock = Some(Lock {
        mode: LockMode::Share,
        wait: LockWait::NoWait,
        of: Vec::new(),
    });
    check4(
        &query(s),
        r#"SELECT * FROM "exports" LIMIT 1 FOR SHARE NOWAIT"#,
        "SELECT * FROM `exports` LIMIT 1 FOR SHARE NOWAIT",
        "SELECT * FROM `exports` LIMIT 1 LOCK IN SHARE MODE NOWAIT",
        r#"SELECT * FROM "exports" LIMIT 1"#,
    );
}

#[test]
fn unions_wrap_members_where_sqlite_needs_it() {
    let mut largest = select("orders");
    largest.order_by = vec![Order {
        expr: col("orders", "total"),
        descending: true,
    }];
    largest.limit = Some(3);
    let smallest = select("refunds");
    let union = Union {
        first: largest,
        rest: vec![(true, smallest)],
        order_by: vec![Order {
            expr: bare("total"),
            descending: false,
        }],
        limit: Some(5),
        offset: None,
    };
    let statement = Statement::Query(Query::Union(Box::new(union)));
    check(
        &statement,
        r#"(SELECT * FROM "orders" ORDER BY "orders"."total" DESC LIMIT 3) UNION ALL (SELECT * FROM "refunds") ORDER BY "total" LIMIT 5"#,
        "(SELECT * FROM `orders` ORDER BY `orders`.`total` DESC LIMIT 3) UNION ALL (SELECT * FROM `refunds`) ORDER BY `total` LIMIT 5",
        r#"SELECT * FROM (SELECT * FROM "orders" ORDER BY "orders"."total" DESC LIMIT 3) UNION ALL SELECT * FROM "refunds" ORDER BY "total" LIMIT 5"#,
    );
}

// JSON and dates.

#[test]
fn json_paths_per_dialect() {
    let options = || Box::new(col("users", "options"));
    let mut s = select("users");
    s.columns = vec![sel(Expr::Json {
        target: options(),
        path: vec![JsonKey::Key("languages".into()), JsonKey::Index(0)],
        as_text: true,
    })];
    s.filter = vec![
        Condition::JsonContains {
            target: Expr::Json {
                target: options(),
                path: vec![JsonKey::Key("tags".into())],
                as_text: false,
            },
            value: val("[\"en\"]".to_owned()),
        },
        Condition::JsonHasKey {
            target: col("users", "options"),
            path: vec![JsonKey::Key("theme".into())],
        },
        cmp(
            func(
                Function::JsonLength,
                vec![Expr::Json {
                    target: options(),
                    path: vec![JsonKey::Key("tags".into())],
                    as_text: false,
                }],
            ),
            Compare::Gt,
            val(1_i64),
        ),
    ];
    let statement = query(s);
    assert_eq!(
        sql(&statement, Dialect::Postgres),
        r#"SELECT ("users"."options" -> 'languages' ->> 0) FROM "users" WHERE (CAST(("users"."options" -> 'tags') AS jsonb) @> CAST($1 AS jsonb)) AND (CAST("users"."options" AS jsonb) #> '{"theme"}') IS NOT NULL AND jsonb_array_length(CAST(("users"."options" -> 'tags') AS jsonb)) > $2"#
    );
    let mysql = r#"SELECT JSON_UNQUOTE(JSON_EXTRACT(`users`.`options`, '$."languages"[0]')) FROM `users` WHERE JSON_CONTAINS(JSON_EXTRACT(`users`.`options`, '$."tags"'), ?) AND JSON_CONTAINS_PATH(`users`.`options`, 'one', '$."theme"') AND JSON_LENGTH(JSON_EXTRACT(`users`.`options`, '$."tags"')) > ?"#;
    assert_eq!(sql(&statement, Dialect::MySql), mysql);
    assert_eq!(sql(&statement, Dialect::MariaDb), mysql);
}

#[test]
fn json_on_sqlite() {
    let mut s = select("users");
    s.columns = vec![sel(Expr::Json {
        target: Box::new(bare("options")),
        path: vec![JsonKey::Key("a".into()), JsonKey::Index(2)],
        as_text: true,
    })];
    s.filter = vec![Condition::JsonHasKey {
        target: bare("options"),
        path: vec![JsonKey::Key("theme".into())],
    }];
    assert_eq!(
        sql(&query(s), Dialect::Sqlite),
        r#"SELECT json_extract("options", '$."a"[2]') FROM "users" WHERE json_type("options", '$."theme"') IS NOT NULL"#
    );

    let mut contains = select("users");
    contains.filter = vec![Condition::JsonContains {
        target: bare("options"),
        value: val("1".to_owned()),
    }];
    assert_eq!(unsupported(&query(contains), Dialect::Sqlite), "JSON containment");
}

#[test]
fn json_keys_are_escaped_as_literals() {
    let mut s = select("t");
    s.columns = vec![
        sel(Expr::Json {
            target: Box::new(bare("j")),
            path: vec![JsonKey::Key("it's".into())],
            as_text: true,
        }),
        sel(Expr::Json {
            target: Box::new(bare("j")),
            path: vec![JsonKey::Key("a\"b\\".into())],
            as_text: false,
        }),
    ];
    check(
        &query(s),
        r#"SELECT ("j" ->> 'it''s'), ("j" -> 'a"b\') FROM "t""#,
        r#"SELECT JSON_UNQUOTE(JSON_EXTRACT(`j`, '$."it''s"')), JSON_EXTRACT(`j`, '$."a\\"b\\\\"') FROM `t`"#,
        r#"SELECT json_extract("j", '$."it''s"'), json_extract("j", '$."a\"b\\"') FROM "t""#,
    );
}

#[test]
fn date_parts_per_dialect() {
    let at = || col("orders", "created_at");
    let mut s = select("orders");
    s.columns = vec![
        sel(func(Function::Date, vec![at()])),
        sel(func(Function::Time, vec![at()])),
    ];
    s.filter = vec![
        eq(func(Function::Year, vec![at()]), val(2026_i64)),
        eq(func(Function::Month, vec![at()]), val(10_i64)),
        cmp(at(), Compare::Lt, func(Function::Now, vec![])),
    ];
    check(
        &query(s),
        r#"SELECT CAST("orders"."created_at" AS DATE), CAST("orders"."created_at" AS TIME) FROM "orders" WHERE CAST(EXTRACT(YEAR FROM "orders"."created_at") AS INTEGER) = $1 AND CAST(EXTRACT(MONTH FROM "orders"."created_at") AS INTEGER) = $2 AND "orders"."created_at" < CURRENT_TIMESTAMP"#,
        "SELECT DATE(`orders`.`created_at`), TIME(`orders`.`created_at`) FROM `orders` WHERE CAST(YEAR(`orders`.`created_at`) AS SIGNED) = ? AND CAST(MONTH(`orders`.`created_at`) AS SIGNED) = ? AND `orders`.`created_at` < CURRENT_TIMESTAMP",
        r#"SELECT date("orders"."created_at"), time("orders"."created_at") FROM "orders" WHERE CAST(strftime('%Y', "orders"."created_at") AS INTEGER) = ? AND CAST(strftime('%m', "orders"."created_at") AS INTEGER) = ? AND "orders"."created_at" < CURRENT_TIMESTAMP"#,
    );
}

#[test]
fn functions_that_differ_and_their_arity() {
    let mut s = select("quotes");
    s.columns = vec![sel(func(Function::Length, vec![bare("body")]))];
    s.order_by = vec![Order {
        expr: func(Function::Random, vec![]),
        descending: false,
    }];
    check(
        &query(s),
        r#"SELECT LENGTH("body") FROM "quotes" ORDER BY RANDOM()"#,
        "SELECT CHAR_LENGTH(`body`) FROM `quotes` ORDER BY RAND()",
        r#"SELECT LENGTH("body") FROM "quotes" ORDER BY RANDOM()"#,
    );

    let mut bad = select("quotes");
    bad.columns = vec![sel(func(Function::Coalesce, vec![]))];
    assert_eq!(
        invalid(&query(bad), Dialect::Postgres),
        "wrong number of function arguments"
    );
}

#[test]
fn raw_fragments_bind_values_and_lists() {
    let raw = Raw {
        parts: vec![
            RawPart::Sql("score * ".into()),
            RawPart::Value(Value::new(1.5_f64)),
            RawPart::Sql(" > 0 AND season IN (".into()),
            RawPart::List(vec![Value::new(2025_i64), Value::new(2026_i64)]),
            RawPart::Sql(")".into()),
        ],
    };
    let mut s = select("players");
    s.filter = vec![Condition::Expr(Expr::Raw(raw.clone()))];
    let statement = query(s);
    assert_eq!(
        sql(&statement, Dialect::Postgres),
        r#"SELECT * FROM "players" WHERE score * $1 > 0 AND season IN ($2, $3)"#
    );
    assert_eq!(compile_for(&statement, Dialect::MySql).unwrap().1, 3);

    let mut empty = select("players");
    empty.filter = vec![Condition::Expr(Expr::Raw(Raw {
        parts: vec![RawPart::List(vec![])],
    }))];
    assert_eq!(
        invalid(&query(empty), Dialect::Sqlite),
        "a list spread into raw SQL is empty"
    );
}

// Writes.

fn insert(columns: &[&'static str], rows: Vec<Vec<Expr<V>>>) -> Insert<V> {
    Insert {
        table: Table::new("flights"),
        columns: columns.iter().map(|c| (*c).into()).collect(),
        source: InsertSource::Values(rows),
        conflict: None,
        returning: Vec::new(),
    }
}

#[test]
fn inserts_rows_defaults_and_selects() {
    let statement = Statement::Insert(insert(
        &["departure", "price"],
        vec![
            vec![val("Oakland".to_owned()), val(99_i64)],
            vec![val("Chicago".to_owned()), Expr::Null],
        ],
    ));
    check(
        &statement,
        r#"INSERT INTO "flights" ("departure", "price") VALUES ($1, $2), ($3, NULL)"#,
        "INSERT INTO `flights` (`departure`, `price`) VALUES (?, ?), (?, NULL)",
        r#"INSERT INTO "flights" ("departure", "price") VALUES (?, ?), (?, NULL)"#,
    );

    let mut defaults = insert(&[], vec![]);
    defaults.source = InsertSource::Defaults;
    check(
        &Statement::Insert(defaults),
        r#"INSERT INTO "flights" DEFAULT VALUES"#,
        "INSERT INTO `flights` () VALUES ()",
        r#"INSERT INTO "flights" DEFAULT VALUES"#,
    );

    let mut from_query = insert(&["departure", "price"], vec![]);
    let mut cheap = select("fares");
    cheap.columns = vec![sel(bare("origin")), sel(bare("price"))];
    cheap.filter = vec![cmp(bare("price"), Compare::Lt, val(100_i64))];
    from_query.source = InsertSource::Query(sub(cheap));
    check(
        &Statement::Insert(from_query),
        r#"INSERT INTO "flights" ("departure", "price") SELECT "origin", "price" FROM "fares" WHERE "price" < $1"#,
        "INSERT INTO `flights` (`departure`, `price`) SELECT `origin`, `price` FROM `fares` WHERE `price` < ?",
        r#"INSERT INTO "flights" ("departure", "price") SELECT "origin", "price" FROM "fares" WHERE "price" < ?"#,
    );

    assert_eq!(
        invalid(&Statement::Insert(insert(&["a"], vec![])), Dialect::Postgres),
        "an insert needs at least one row"
    );
    assert_eq!(
        invalid(
            &Statement::Insert(insert(&["a", "b"], vec![vec![val(1_i64)]])),
            Dialect::MySql
        ),
        "an inserted row has a value per column"
    );
}

#[test]
fn upserts_per_dialect() {
    let mut upsert = insert(
        &["departure", "destination", "price"],
        vec![vec![
            val("Oakland".to_owned()),
            val("San Diego".to_owned()),
            val(99_i64),
        ]],
    );
    upsert.conflict = Some(Conflict {
        target: vec!["departure".into(), "destination".into()],
        action: ConflictAction::Update(vec![Assignment {
            column: "price".into(),
            path: vec![],
            value: Expr::Excluded("price".into()),
        }]),
    });
    check(
        &Statement::Insert(upsert.clone()),
        r#"INSERT INTO "flights" ("departure", "destination", "price") VALUES ($1, $2, $3) ON CONFLICT ("departure", "destination") DO UPDATE SET "price" = EXCLUDED."price""#,
        "INSERT INTO `flights` (`departure`, `destination`, `price`) VALUES (?, ?, ?) ON DUPLICATE KEY UPDATE `price` = VALUES(`price`)",
        r#"INSERT INTO "flights" ("departure", "destination", "price") VALUES (?, ?, ?) ON CONFLICT ("departure", "destination") DO UPDATE SET "price" = excluded."price""#,
    );

    // Postgres and SQLite need the unique columns; MySQL uses every unique index.
    upsert.conflict.as_mut().unwrap().target.clear();
    assert_eq!(
        invalid(&Statement::Insert(upsert.clone()), Dialect::Sqlite),
        "an upsert needs its unique columns on this database"
    );
    assert!(
        sql(&Statement::Insert(upsert), Dialect::MySql).ends_with("ON DUPLICATE KEY UPDATE `price` = VALUES(`price`)")
    );
}

#[test]
fn inserts_that_ignore_duplicates() {
    let mut ignore = insert(&["id"], vec![vec![val(1_i64)]]);
    ignore.conflict = Some(Conflict {
        target: vec![],
        action: ConflictAction::Ignore,
    });
    check(
        &Statement::Insert(ignore.clone()),
        r#"INSERT INTO "flights" ("id") VALUES ($1) ON CONFLICT DO NOTHING"#,
        "INSERT IGNORE INTO `flights` (`id`) VALUES (?)",
        r#"INSERT INTO "flights" ("id") VALUES (?) ON CONFLICT DO NOTHING"#,
    );

    ignore.conflict.as_mut().unwrap().target = vec!["id".into()];
    check(
        &Statement::Insert(ignore),
        r#"INSERT INTO "flights" ("id") VALUES ($1) ON CONFLICT ("id") DO NOTHING"#,
        "INSERT INTO `flights` (`id`) VALUES (?) ON DUPLICATE KEY UPDATE `id` = `id`",
        r#"INSERT INTO "flights" ("id") VALUES (?) ON CONFLICT ("id") DO NOTHING"#,
    );
}

#[test]
fn inserts_that_replace_conflicting_rows() {
    let mut replace = insert(&["id", "price"], vec![vec![val(1_i64), val(99_i64)]]);
    replace.conflict = Some(Conflict {
        target: vec![],
        action: ConflictAction::Replace,
    });
    let statement = Statement::Insert(replace.clone());
    assert_eq!(
        sql(&statement, Dialect::MySql),
        "REPLACE INTO `flights` (`id`, `price`) VALUES (?, ?)"
    );
    assert_eq!(
        sql(&statement, Dialect::MariaDb),
        "REPLACE INTO `flights` (`id`, `price`) VALUES (?, ?)"
    );
    assert_eq!(
        sql(&statement, Dialect::Sqlite),
        r#"INSERT OR REPLACE INTO "flights" ("id", "price") VALUES (?, ?)"#
    );
    assert_eq!(unsupported(&statement, Dialect::Postgres), "INSERT OR REPLACE");

    // From a query, and returning rows where the database can.
    let mut cheap = select("fares");
    cheap.columns = vec![sel(bare("id")), sel(bare("price"))];
    replace.source = InsertSource::Query(sub(cheap));
    replace.returning = vec![sel(bare("id"))];
    let statement = Statement::Insert(replace);
    assert_eq!(
        sql(&statement, Dialect::MariaDb),
        "REPLACE INTO `flights` (`id`, `price`) SELECT `id`, `price` FROM `fares` RETURNING `id`"
    );
    assert_eq!(
        sql(&statement, Dialect::Sqlite),
        r#"INSERT OR REPLACE INTO "flights" ("id", "price") SELECT "id", "price" FROM "fares" RETURNING "id""#
    );
    assert_eq!(unsupported(&statement, Dialect::MySql), "RETURNING");
}

#[test]
fn index_hints_on_mysql_only() {
    let mut hinted = select("posts");
    IndexHint::add(&mut hinted.index_hints, IndexHintKind::Use, vec!["a".into()]);
    IndexHint::add(&mut hinted.index_hints, IndexHintKind::Ignore, vec!["PRIMARY".into()]);
    // Names merge into the earlier hint of their kind, once each; an empty list adds nothing.
    IndexHint::add(
        &mut hinted.index_hints,
        IndexHintKind::Use,
        vec!["b".into(), "a".into()],
    );
    IndexHint::add(&mut hinted.index_hints, IndexHintKind::Force, vec![]);
    hinted.filter = vec![eq(bare("user_id"), val(1_i64))];
    check(
        &query(hinted.clone()),
        r#"SELECT * FROM "posts" WHERE "user_id" = $1"#,
        "SELECT * FROM `posts` USE INDEX (`a`, `b`) IGNORE INDEX (`PRIMARY`) WHERE `user_id` = ?",
        r#"SELECT * FROM "posts" WHERE "user_id" = ?"#,
    );

    // After the alias, and on the query's own table only.
    let mut aliased = select("posts");
    aliased.from = Some(Source::Table(Table::new("posts").alias("p")));
    aliased.index_hints = hinted.index_hints.clone();
    aliased.joins = vec![Join {
        kind: JoinKind::Inner,
        source: Source::Table(Table::new("users")),
        on: Some(eq(col("users", "id"), col("p", "user_id"))),
    }];
    assert_eq!(
        sql(&query(aliased), Dialect::MySql),
        "SELECT * FROM `posts` AS `p` USE INDEX (`a`, `b`) IGNORE INDEX (`PRIMARY`) INNER JOIN `users` ON `users`.`id` = `p`.`user_id`"
    );

    // Kept inside a derived table.
    let mut outer = Select::from(Source::Subquery(sub(hinted.clone()), "t".into()));
    outer.columns = vec![sel(Expr::Aggregate(Aggregate::Count, Box::new(Expr::All(None))))];
    assert_eq!(
        sql(&query(outer), Dialect::MySql),
        "SELECT COUNT(*) FROM (SELECT * FROM `posts` USE INDEX (`a`, `b`) IGNORE INDEX (`PRIMARY`) WHERE `user_id` = ?) AS `t`"
    );

    // `USE` and `FORCE` replace each other, which MySQL rejects together.
    let mut hints = hinted.index_hints.clone();
    IndexHint::add(&mut hints, IndexHintKind::Force, vec!["c".into()]);
    assert_eq!(
        hints,
        [
            IndexHint {
                kind: IndexHintKind::Ignore,
                names: vec!["PRIMARY".into()],
            },
            IndexHint {
                kind: IndexHintKind::Force,
                names: vec!["c".into()],
            },
        ]
    );

    let update = Statement::Update(Update {
        table: Table::new("posts"),
        index_hints: vec![IndexHint {
            kind: IndexHintKind::Force,
            names: vec!["a".into()],
        }],
        set: vec![Assignment {
            column: "votes".into(),
            path: vec![],
            value: val(0_i64),
        }],
        filter: vec![],
        returning: vec![],
    });
    check(
        &update,
        r#"UPDATE "posts" SET "votes" = $1"#,
        "UPDATE `posts` FORCE INDEX (`a`) SET `votes` = ?",
        r#"UPDATE "posts" SET "votes" = ?"#,
    );
}

#[test]
fn returning_where_supported() {
    let mut returning = insert(&["name"], vec![vec![val("Taylor".to_owned())]]);
    returning.returning = vec![sel(bare("id"))];
    let statement = Statement::Insert(returning);
    assert_eq!(
        sql(&statement, Dialect::Postgres),
        r#"INSERT INTO "flights" ("name") VALUES ($1) RETURNING "id""#
    );
    assert_eq!(
        sql(&statement, Dialect::MariaDb),
        "INSERT INTO `flights` (`name`) VALUES (?) RETURNING `id`"
    );
    assert_eq!(
        sql(&statement, Dialect::Sqlite),
        r#"INSERT INTO "flights" ("name") VALUES (?) RETURNING "id""#
    );
    assert_eq!(unsupported(&statement, Dialect::MySql), "RETURNING");

    let update = Statement::Update(Update {
        table: Table::new("users"),
        index_hints: Vec::new(),
        set: vec![Assignment {
            column: "name".into(),
            path: vec![],
            value: val("x".to_owned()),
        }],
        filter: vec![],
        returning: vec![sel(bare("id"))],
    });
    assert_eq!(unsupported(&update, Dialect::MariaDb), "RETURNING on UPDATE");
    assert_eq!(unsupported(&update, Dialect::MySql), "RETURNING");
}

#[test]
fn updates_with_arithmetic_and_merged_json_paths() {
    let statement = Statement::Update(Update {
        table: Table::new("users"),
        index_hints: Vec::new(),
        set: vec![
            Assignment {
                column: "votes".into(),
                path: vec![],
                value: Expr::Arithmetic(Box::new(col("users", "votes")), Arithmetic::Add, Box::new(val(1_i64))),
            },
            Assignment {
                column: "options".into(),
                path: vec![JsonKey::Key("theme".into())],
                value: val("dark".to_owned()),
            },
            Assignment {
                column: "options".into(),
                path: vec![JsonKey::Key("a".into()), JsonKey::Index(0)],
                value: val(1_i64),
            },
        ],
        filter: vec![eq(col("users", "id"), val(7_i64))],
        returning: vec![],
    });
    check(
        &statement,
        r#"UPDATE "users" SET "votes" = ("users"."votes" + $1), "options" = jsonb_set(jsonb_set(CAST("options" AS jsonb), '{"theme"}', to_jsonb($2)), '{"a","0"}', to_jsonb($3)) WHERE "users"."id" = $4"#,
        r#"UPDATE `users` SET `votes` = (`users`.`votes` + ?), `options` = JSON_SET(`options`, '$."theme"', ?, '$."a"[0]', ?) WHERE `users`.`id` = ?"#,
        r#"UPDATE "users" SET "votes" = ("users"."votes" + ?), "options" = json_set("options", '$."theme"', ?, '$."a"[0]', ?) WHERE "users"."id" = ?"#,
    );

    let conflicting = Statement::Update(Update {
        table: Table::new("users"),
        index_hints: Vec::new(),
        set: vec![
            Assignment {
                column: "options".into(),
                path: vec![],
                value: val("{}".to_owned()),
            },
            Assignment {
                column: "options".into(),
                path: vec![JsonKey::Key("a".into())],
                value: val(1_i64),
            },
        ],
        filter: vec![],
        returning: vec![],
    });
    assert_eq!(
        invalid(&conflicting, Dialect::Postgres),
        "a column is assigned both whole and by JSON path"
    );
}

#[test]
fn deletes_with_conditions() {
    let statement = Statement::Delete(Delete {
        table: Table::new("users"),
        filter: vec![cmp(col("users", "votes"), Compare::Lt, val(10_i64))],
        returning: vec![],
    });
    check(
        &statement,
        r#"DELETE FROM "users" WHERE "users"."votes" < $1"#,
        "DELETE FROM `users` WHERE `users`.`votes` < ?",
        r#"DELETE FROM "users" WHERE "users"."votes" < ?"#,
    );
}

#[test]
fn casts_per_dialect() {
    let select = |cast| {
        let mut s = Select::from(Source::Table(Table::new("t")));
        s.columns = vec![Selection {
            expr: Expr::Cast(
                Box::new(Expr::Aggregate(
                    Aggregate::Sum,
                    Box::new(Expr::Column(ColumnRef::new(None, "n"))),
                )),
                cast,
            ),
            alias: None,
        }];
        Statement::Query(Query::Select(Box::new(s)))
    };
    check(
        &select(Cast::BigInt),
        r#"SELECT CAST(SUM("n") AS BIGINT) FROM "t""#,
        "SELECT CAST(SUM(`n`) AS SIGNED) FROM `t`",
        r#"SELECT CAST(SUM("n") AS INTEGER) FROM "t""#,
    );
    check(
        &select(Cast::Double),
        r#"SELECT CAST(SUM("n") AS DOUBLE PRECISION) FROM "t""#,
        "SELECT CAST(SUM(`n`) AS DOUBLE) FROM `t`",
        r#"SELECT CAST(SUM("n") AS REAL) FROM "t""#,
    );
    check(
        &select(Cast::Real),
        r#"SELECT CAST(SUM("n") AS REAL) FROM "t""#,
        "SELECT CAST(SUM(`n`) AS FLOAT) FROM `t`",
        r#"SELECT CAST(SUM("n") AS REAL) FROM "t""#,
    );
}

#[test]
fn truncate_is_a_delete_on_sqlite() {
    check(
        &Statement::Truncate(Table::new("users")),
        r#"TRUNCATE TABLE "users""#,
        "TRUNCATE TABLE `users`",
        r#"DELETE FROM "users""#,
    );
}

#[test]
fn names_include_subqueries_anywhere_in_the_tree() {
    let aliased = |alias: &'static str| Select::from(Source::Table(Table::new("posts").alias(alias)));
    let mut outer = select("users");
    outer.columns.push(sel(Expr::Raw(Raw {
        parts: vec![
            RawPart::Sql("1 + ".into()),
            RawPart::Expr(Box::new(Expr::Subquery(sub(aliased("in_raw"))))),
        ],
    })));
    outer.filter.push(Condition::Between {
        expr: Expr::Subquery(sub(aliased("in_between"))),
        low: val(1_i64),
        high: val(2_i64),
        negated: false,
    });

    let mut names = Vec::new();
    outer.names(&mut names);
    assert_eq!(names, ["users", "in_raw", "in_between"]);
}

#[test]
fn raw_selects_without_locks_are_reads() {
    let raw = |sql: &'static str| {
        Statement::<Value<Any>>::Raw(Raw {
            parts: vec![RawPart::Sql(sql.into())],
        })
    };
    for sql in [
        "SELECT * FROM users",
        "  select id from users where name = 'for'",
        "(SELECT 1) UNION (SELECT 2)",
        "SELECT updated_for FROM t",
    ] {
        assert!(raw(sql).is_read(), "{sql}");
    }
    for sql in [
        "INSERT INTO users DEFAULT VALUES",
        "WITH gone AS (DELETE FROM t RETURNING *) SELECT * FROM gone",
        "SELECT * FROM users FOR UPDATE",
        "select * from users for share skip locked",
        "SELECT * FROM users FOR NO KEY UPDATE",
        "SELECT * FROM users LOCK IN SHARE MODE",
        "SELECT * INTO copy FROM users",
        "UPDATE users SET name = 'select'",
    ] {
        assert!(!raw(sql).is_read(), "{sql}");
    }
}
