//! Real-database pool snapshot tests.
//!
//! These tests verify the provider exposes a low-cardinality pool metrics
//! snapshot (active / idle / waiting / acquire counts / last acquire latency)
//! against an actual MySQL or PostgreSQL instance. They **skip automatically**
//! when the required environment or connection file is absent; no secret is
//! printed or persisted.
//!
//! MySQL: `MYSQL_HOST`, `MYSQL_USER`, `MYSQL_PWD` (database `rust_ef_test`),
//! or `RUST_EF_MYSQL_URL`.
//! PostgreSQL: `RUST_EF_PG_URL`, otherwise the connection file referenced by
//! the host operator (read in-process only).

use rust_ef::provider::IDatabaseProvider;
use rust_ef_mysql::MySqlProvider;
use rust_ef_postgres::PostgresProvider;
use std::sync::Arc;

/// Minimal percent-encoding for a password embedded in a URI. Only characters
/// outside the unreserved set are escaped.
fn percent_encode(input: &str) -> String {
    const UNRESERVED: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if UNRESERVED.contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn mysql_url() -> Option<String> {
    if let Ok(url) = std::env::var("RUST_EF_MYSQL_URL") {
        return Some(url);
    }
    let host_raw = std::env::var("MYSQL_HOST").ok()?;
    let user = std::env::var("MYSQL_USER").ok()?;
    let pwd = std::env::var("MYSQL_PWD").ok()?;
    // `MYSQL_HOST` may already carry an explicit port (`host:port`); only
    // append the default 3306 when no port is present.
    let host_port = match host_raw.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => format!("{host}:{port}"),
        _ => format!("{host_raw}:3306"),
    };
    Some(format!(
        "mysql://{user}:{pwd}@{host_port}/rust_ef_test",
        pwd = percent_encode(&pwd)
    ))
}

/// Reads the PostgreSQL connection details from the operator-provided file.
///
/// The file is parsed in-process; the password is never logged, written to a
/// fixture, or committed. Returns `None` when the file is absent or any
/// required field is missing.
fn postgres_url() -> Option<String> {
    if let Ok(url) = std::env::var("RUST_EF_PG_URL") {
        return Some(url);
    }
    let path = r"D:\工作管理\个人资料\PostgreSQL连接信息.md";
    let text = std::fs::read_to_string(path).ok()?;

    let mut password: Option<String> = None;
    let mut host: Option<String> = None;
    let mut user: Option<String> = None;
    let mut dbname: Option<String> = None;

    for line in text.lines() {
        if let Some(start) = line.find("PGPASSWORD='") {
            let rest = &line[start + "PGPASSWORD='".len()..];
            if let Some(end) = rest.find('\'') {
                password = Some(rest[..end].to_string());
            }
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        for window in tokens.windows(2) {
            match window[0] {
                "-h" => host = Some(window[1].to_string()),
                "-U" => user = Some(window[1].to_string()),
                "-d" => dbname = Some(window[1].to_string()),
                _ => {}
            }
        }
    }

    let password = password?;
    let host = host?;
    let user = user?;
    let dbname = dbname.unwrap_or_else(|| "postgres".to_string());
    Some(format!(
        "postgresql://{user}:{pwd}@{host}:5432/{dbname}",
        pwd = percent_encode(&password)
    ))
}

#[tokio::test]
async fn test_mysql_pool_snapshot() {
    let Some(url) = mysql_url() else {
        eprintln!("skip test_mysql_pool_snapshot: MySQL env/URL not set");
        return;
    };

    let provider = Arc::new(
        MySqlProvider::new_insecure(&url)
            .await
            .expect("MySQL provider must build"),
    ) as Arc<dyn IDatabaseProvider>;

    let before = provider.pool_metrics().expect("MySQL exposes pool metrics");
    assert_eq!(before.provider, "MySQL");

    let _conn = provider
        .get_connection()
        .await
        .expect("MySQL connection acquire");

    let after = provider.pool_metrics().expect("MySQL exposes pool metrics");
    assert_eq!(after.acquire_total, 1);
    assert_eq!(after.acquire_timeout_total, 0);
    assert_eq!(after.acquire_failure_total, 0);
    assert!(after.active >= 1);
    assert!(after.last_acquire_latency_ms > 0);
}

#[tokio::test]
async fn test_postgres_pool_snapshot() {
    let Some(url) = postgres_url() else {
        eprintln!("skip test_postgres_pool_snapshot: PostgreSQL URL/connection file unavailable");
        return;
    };

    let provider =
        Arc::new(PostgresProvider::new_insecure(&url, 5).expect("Postgres provider must build"))
            as Arc<dyn IDatabaseProvider>;

    let before = provider
        .pool_metrics()
        .expect("PostgreSQL exposes pool metrics");
    assert_eq!(before.provider, "PostgreSQL");

    let _conn = provider
        .get_connection()
        .await
        .expect("PostgreSQL connection acquire");

    let after = provider
        .pool_metrics()
        .expect("PostgreSQL exposes pool metrics");
    assert_eq!(after.acquire_total, 1);
    assert_eq!(after.acquire_timeout_total, 0);
    assert_eq!(after.acquire_failure_total, 0);
    assert!(after.active >= 1);
    assert!(after.last_acquire_latency_ms > 0);
}
