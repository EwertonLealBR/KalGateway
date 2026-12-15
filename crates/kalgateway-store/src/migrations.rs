/// Ordered schema migrations, applied by LibsqlStore::migrate.
///
/// Every file must be safe to replay: the SQL runs in one transaction and the
/// recorded version is written afterwards, so a crash in between must not
/// corrupt a retry.
pub const MIGRATIONS: &[(&str, &str)] = &[
    (
        "0001_init",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../migrations/0001_init.sql"
        )),
    ),
    (
        "0002_usage_and_limits",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../migrations/0002_usage_and_limits.sql"
        )),
    ),
    (
        "0003_gateway_access",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../migrations/0003_gateway_access.sql"
        )),
    ),
    (
        "0004_console_accounts",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../migrations/0004_console_accounts.sql"
        )),
    ),
    (
        "0005_budgets",
        include_str!("../../../migrations/0005_budgets.sql"),
    ),
    (
        "0006_policies",
        include_str!("../../../migrations/0006_policies.sql"),
    ),
];
