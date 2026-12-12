//! The SQL builder queries compile to, per dialect. They need no database server.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite"))]

use crate::backend::Dialect;
use crate::db::{self, Builder, col, exists, raw, sub};

fn sql<M>(query: &Builder<M>, dialect: Dialect) -> String {
    query.to_sql(dialect).unwrap_or_else(|e| panic!("{dialect}: {e}"))
}

/// Checks the SQL for Postgres, MySQL (and MariaDB) and SQLite.
fn check<M>(query: Builder<M>, postgres: &str, mysql: &str, sqlite: &str) {
    assert_eq!(sql(&query, Dialect::Postgres), postgres, "Postgres");
    assert_eq!(sql(&query, Dialect::MySql), mysql, "MySQL");
    assert_eq!(sql(&query, Dialect::MariaDb), mysql, "MariaDB");
    assert_eq!(sql(&query, Dialect::Sqlite), sqlite, "SQLite");
}

#[test]
fn names_parse_tables_columns_aliases_and_json_paths() {
    check(
        db::table("app.users as u")
            .select(["u.id", "name as author", "u.*"])
            .filter(col("options->theme").eq("dark")),
        r#"SELECT "u"."id", "name" AS "author", "u".* FROM "app"."users" AS "u" WHERE ("options" ->> 'theme') = $1"#,
        "SELECT `u`.`id`, `name` AS `author`, `u`.* FROM `app`.`users` AS `u` WHERE JSON_UNQUOTE(JSON_EXTRACT(`options`, '$.\"theme\"')) = ?",
        r#"SELECT "u"."id", "name" AS "author", "u".* FROM "app"."users" AS "u" WHERE json_extract("options", '$."theme"') = ?"#,
    );
}

#[test]
fn conditions_combine_with_operators() {
    check(
        db::table("users").filter((col("votes").gt(100) | col("name").starts_with("T")) & !col("banned").eq(true)),
        r#"SELECT * FROM "users" WHERE ("votes" > $1 OR "name" ILIKE $2) AND NOT ("banned" = $3)"#,
        "SELECT * FROM `users` WHERE (`votes` > ? OR `name` LIKE ?) AND NOT (`banned` = ?)",
        r#"SELECT * FROM "users" WHERE ("votes" > ? OR "name" LIKE ? ESCAPE '\') AND NOT ("banned" = ?)"#,
    );
}

#[test]
fn joins_grouping_ordering_and_limits() {
    check(
        db::table("users")
            .select((col("users.name"), col("posts.id").count().alias("posts")))
            .left_join("posts", col("posts.user_id").eq(col("users.id")))
            .group_by(["users.name"])
            .having(col("posts.id").count().ge(2))
            .order_by(col("posts").desc())
            .order_by("users.name")
            .limit(10)
            .offset(20),
        r#"SELECT "users"."name", COUNT("posts"."id") AS "posts" FROM "users" LEFT JOIN "posts" ON "posts"."user_id" = "users"."id" GROUP BY "users"."name" HAVING COUNT("posts"."id") >= $1 ORDER BY "posts" DESC, "users"."name" LIMIT 10 OFFSET 20"#,
        "SELECT `users`.`name`, COUNT(`posts`.`id`) AS `posts` FROM `users` LEFT JOIN `posts` ON `posts`.`user_id` = `users`.`id` GROUP BY `users`.`name` HAVING COUNT(`posts`.`id`) >= ? ORDER BY `posts` DESC, `users`.`name` LIMIT 10 OFFSET 20",
        r#"SELECT "users"."name", COUNT("posts"."id") AS "posts" FROM "users" LEFT JOIN "posts" ON "posts"."user_id" = "users"."id" GROUP BY "users"."name" HAVING COUNT("posts"."id") >= ? ORDER BY "posts" DESC, "users"."name" LIMIT 10 OFFSET 20"#,
    );
}

#[test]
fn subqueries_in_lists_exists_and_sources() {
    let active = db::table("logins")
        .select(["user_id"])
        .filter(col("at").gt(raw("CURRENT_DATE")));
    check(
        db::table(sub(db::table("users").filter(col("votes").gt(1)), "u"))
            .filter(col("u.id").is_in(active))
            .filter(exists(db::table("posts").filter(col("posts.user_id").eq(col("u.id"))))),
        r#"SELECT * FROM (SELECT * FROM "users" WHERE "votes" > $1) AS "u" WHERE "u"."id" IN (SELECT "user_id" FROM "logins" WHERE "at" > CURRENT_DATE) AND EXISTS (SELECT * FROM "posts" WHERE "posts"."user_id" = "u"."id")"#,
        "SELECT * FROM (SELECT * FROM `users` WHERE `votes` > ?) AS `u` WHERE `u`.`id` IN (SELECT `user_id` FROM `logins` WHERE `at` > CURRENT_DATE) AND EXISTS (SELECT * FROM `posts` WHERE `posts`.`user_id` = `u`.`id`)",
        r#"SELECT * FROM (SELECT * FROM "users" WHERE "votes" > ?) AS "u" WHERE "u"."id" IN (SELECT "user_id" FROM "logins" WHERE "at" > CURRENT_DATE) AND EXISTS (SELECT * FROM "posts" WHERE "posts"."user_id" = "u"."id")"#,
    );
}

#[test]
fn unions_are_read_as_a_derived_table() {
    let names = |table: &str| db::table(table).select(["name"]);
    let all = db::union([names("users"), names("admins"), names("guests")])
        .order_by("name")
        .limit(5);
    check(
        all,
        r#"SELECT * FROM ((SELECT "name" FROM "users") UNION (SELECT "name" FROM "admins") UNION (SELECT "name" FROM "guests")) AS "union" ORDER BY "name" LIMIT 5"#,
        "SELECT * FROM ((SELECT `name` FROM `users`) UNION (SELECT `name` FROM `admins`) UNION (SELECT `name` FROM `guests`)) AS `union` ORDER BY `name` LIMIT 5",
        r#"SELECT * FROM (SELECT "name" FROM "users" UNION SELECT "name" FROM "admins" UNION SELECT "name" FROM "guests") AS "union" ORDER BY "name" LIMIT 5"#,
    );
}

#[test]
fn when_and_when_some_apply_clauses_conditionally() {
    let query = |search: Option<&str>, only_active: bool| {
        db::table("users")
            .when(only_active, |q| q.filter(col("active").eq(true)))
            .when_some(search, |q, text| q.filter(col("name").contains(text)))
    };
    assert_eq!(sql(&query(None, false), Dialect::Postgres), r#"SELECT * FROM "users""#);
    assert_eq!(
        sql(&query(Some("a_b"), true), Dialect::Postgres),
        r#"SELECT * FROM "users" WHERE "active" = $1 AND "name" ILIKE $2"#
    );
}

#[test]
fn row_locks_and_their_waits() {
    check(
        db::table("jobs").limit(1).lock_for_update().skip_locked(),
        r#"SELECT * FROM "jobs" LIMIT 1 FOR UPDATE SKIP LOCKED"#,
        "SELECT * FROM `jobs` LIMIT 1 FOR UPDATE SKIP LOCKED",
        r#"SELECT * FROM "jobs" LIMIT 1"#,
    );
}

#[test]
fn narrowed_queries_compile_for_their_backend() {
    use samavaya_db::postgres::Postgres;

    let query = db::table("events")
        .filter(col("year").eq(2026))
        .narrow::<Postgres>()
        .filter(col("tags").eq(vec!["rust".to_owned()]));
    assert_eq!(
        query.to_sql(Dialect::Postgres).unwrap(),
        r#"SELECT * FROM "events" WHERE "year" = $1 AND "tags" = $2"#
    );
}

#[cfg(feature = "chrono")]
mod typed_expressions {
    use samavaya_db::types::chrono::{DateTime, Utc};

    use super::check;
    use crate::db::{self, Builder, Column};

    struct Post;

    const ID: Column<Post, i64> = Column::new("posts", "id");
    const USER_ID: Column<Post, i64> = Column::new("posts", "user_id");
    const VOTES: Column<Post, i32> = Column::new("posts", "votes");
    const TITLE: Column<Post, String> = Column::new("posts", "title");
    const SUBTITLE: Column<Post, Option<String>> = Column::new("posts", "subtitle");
    const CREATED_AT: Column<Post, DateTime<Utc>> = Column::new("posts", "created_at");

    /// A user's id, post count, vote sum, average and maximum.
    type Totals = (i64, i64, Option<i64>, Option<f64>, Option<i32>);

    #[test]
    fn aggregates_are_typed_and_widened() {
        let query: Builder<Totals> = db::table("posts")
            .select((USER_ID, ID.count(), VOTES.sum(), VOTES.avg(), VOTES.max()))
            .group_by([USER_ID])
            .having(ID.count().gt(5));
        check(
            query,
            r#"SELECT "posts"."user_id", COUNT("posts"."id"), CAST(SUM("posts"."votes") AS BIGINT), CAST(AVG("posts"."votes") AS DOUBLE PRECISION), MAX("posts"."votes") FROM "posts" GROUP BY "posts"."user_id" HAVING COUNT("posts"."id") > $1"#,
            "SELECT `posts`.`user_id`, COUNT(`posts`.`id`), CAST(SUM(`posts`.`votes`) AS SIGNED), CAST(AVG(`posts`.`votes`) AS DOUBLE), MAX(`posts`.`votes`) FROM `posts` GROUP BY `posts`.`user_id` HAVING COUNT(`posts`.`id`) > ?",
            r#"SELECT "posts"."user_id", COUNT("posts"."id"), CAST(SUM("posts"."votes") AS INTEGER), CAST(AVG("posts"."votes") AS REAL), MAX("posts"."votes") FROM "posts" GROUP BY "posts"."user_id" HAVING COUNT("posts"."id") > ?"#,
        );
    }

    #[test]
    fn arithmetic_divides_integers_with_div_on_mysql() {
        let query: Builder<(i32, i32)> = db::table("posts")
            .select((VOTES.add(1) * 2, VOTES.div(3)))
            .filter(VOTES.rem(2).eq(0));
        check(
            query,
            r#"SELECT (("posts"."votes" + $1) * $2), ("posts"."votes" / $3) FROM "posts" WHERE ("posts"."votes" % $4) = $5"#,
            "SELECT ((`posts`.`votes` + ?) * ?), (`posts`.`votes` DIV ?) FROM `posts` WHERE (`posts`.`votes` % ?) = ?",
            r#"SELECT (("posts"."votes" + ?) * ?), ("posts"."votes" / ?) FROM "posts" WHERE ("posts"."votes" % ?) = ?"#,
        );
    }

    #[test]
    fn date_parts_and_text_functions() {
        let query: Builder<(i32, String, i64, String)> = db::table("posts")
            .select((CREATED_AT.year(), TITLE.lower(), TITLE.length(), SUBTITLE.or(TITLE)))
            .filter(CREATED_AT.month().between(1, 6) & SUBTITLE.upper().starts_with("A"))
            .order_by(CREATED_AT.day().desc());
        check(
            query,
            r#"SELECT CAST(EXTRACT(YEAR FROM "posts"."created_at") AS INTEGER), LOWER("posts"."title"), CAST(LENGTH("posts"."title") AS BIGINT), COALESCE("posts"."subtitle", "posts"."title") FROM "posts" WHERE CAST(EXTRACT(MONTH FROM "posts"."created_at") AS INTEGER) BETWEEN $1 AND $2 AND UPPER("posts"."subtitle") ILIKE $3 ORDER BY CAST(EXTRACT(DAY FROM "posts"."created_at") AS INTEGER) DESC"#,
            "SELECT CAST(YEAR(`posts`.`created_at`) AS SIGNED), LOWER(`posts`.`title`), CAST(CHAR_LENGTH(`posts`.`title`) AS SIGNED), COALESCE(`posts`.`subtitle`, `posts`.`title`) FROM `posts` WHERE CAST(MONTH(`posts`.`created_at`) AS SIGNED) BETWEEN ? AND ? AND UPPER(`posts`.`subtitle`) LIKE ? ORDER BY CAST(DAY(`posts`.`created_at`) AS SIGNED) DESC",
            r#"SELECT CAST(strftime('%Y', "posts"."created_at") AS INTEGER), LOWER("posts"."title"), CAST(LENGTH("posts"."title") AS INTEGER), COALESCE("posts"."subtitle", "posts"."title") FROM "posts" WHERE CAST(strftime('%m', "posts"."created_at") AS INTEGER) BETWEEN ? AND ? AND UPPER("posts"."subtitle") LIKE ? ESCAPE '\' ORDER BY CAST(strftime('%d', "posts"."created_at") AS INTEGER) DESC"#,
        );
    }

    #[test]
    fn negated_ranges_and_case_sensitive_matches() {
        let query: Builder<()> = db::table("posts")
            .filter(VOTES.not_between(1, 5) & VOTES.add(1).not_between(2, 3) & TITLE.lower().like_case_sensitive("a%"));
        check(
            query,
            r#"SELECT * FROM "posts" WHERE "posts"."votes" NOT BETWEEN $1 AND $2 AND ("posts"."votes" + $3) NOT BETWEEN $4 AND $5 AND LOWER("posts"."title") LIKE $6"#,
            "SELECT * FROM `posts` WHERE `posts`.`votes` NOT BETWEEN ? AND ? AND (`posts`.`votes` + ?) NOT BETWEEN ? AND ? AND CAST(LOWER(`posts`.`title`) AS BINARY) LIKE CAST(? AS BINARY)",
            r#"SELECT * FROM "posts" WHERE "posts"."votes" NOT BETWEEN ? AND ? AND ("posts"."votes" + ?) NOT BETWEEN ? AND ? AND LOWER("posts"."title") GLOB ?"#,
        );
    }

    #[test]
    fn tuples_with_an_untyped_element_are_untyped() {
        let query: Builder<()> = db::table("posts").select((USER_ID, "title", ID.count()));
        check(
            query,
            r#"SELECT "posts"."user_id", "title", COUNT("posts"."id") FROM "posts""#,
            "SELECT `posts`.`user_id`, `title`, COUNT(`posts`.`id`) FROM `posts`",
            r#"SELECT "posts"."user_id", "title", COUNT("posts"."id") FROM "posts""#,
        );
    }
}
