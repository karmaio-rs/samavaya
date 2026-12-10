//! What the shared suite needs from `Any`: the target backend's own setup, behind `Any`.

/// Implements `Backend` for `Any`, connecting to `$target` (a concrete backend whose `Backend`
/// impl is in scope) through the `$variant` of `AnyConnectOptions`.
macro_rules! any_backend {
    ($target:ty, $variant:ident) => {
        impl crate::Backend for samavaya_db::any::Any {
            type Pool = samavaya_db::any::AnyPool;
            type PoolOptions = samavaya_db::any::AnyPoolOptions;

            fn pool_options() -> samavaya_db::any::AnyPoolOptions {
                samavaya_db::any::AnyPoolOptions::new()
            }

            fn create(name: &str) -> Option<samavaya_db::any::AnyConnectOptions> {
                <$target as crate::Backend>::create(name).map(samavaya_db::any::AnyConnectOptions::$variant)
            }

            fn destroy(name: &str) {
                <$target as crate::Backend>::destroy(name)
            }

            fn sql(text: &str) -> samavaya_db::AssertSqlSafe<String> {
                <$target as crate::Backend>::sql(text)
            }

            fn rows_affected(result: &samavaya_db::any::AnyQueryResult) -> u64 {
                samavaya_db::QueryResult::rows_affected(result)
            }

            const ID: &'static str = <$target as crate::Backend>::ID;
            const BLOB: &'static str = <$target as crate::Backend>::BLOB;
            const TEXT: &'static str = <$target as crate::Backend>::TEXT;
            const SLOW_QUERY: &'static str = <$target as crate::Backend>::SLOW_QUERY;
            const SLOW_FAILING_QUERY: &'static str = <$target as crate::Backend>::SLOW_FAILING_QUERY;
        }
    };
}
