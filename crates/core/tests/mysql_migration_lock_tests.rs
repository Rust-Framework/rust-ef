//! Real-MySQL integration tests for the migration advisory lock (E-02) and
//! transient/unique error helpers (E-06).
//!
//! Set `RUST_EF_MYSQL_URL` to a disposable MySQL database; when the variable is
//! unset the tests skip (like `mysql_crud_tests.rs`). When it is set but the
//! server cannot be reached the tests fail loudly instead of producing a false
//! green. Run with `--test-threads=1` because the engine lock has one shared
//! name per database.
//!
//! ```powershell
//! $env:RUST_EF_MYSQL_URL = 'mysql://root:test@127.0.0.1:3306/rust_ef_test'
//! cargo +1.99.1 test -p rust-ef --test mysql_migration_lock_tests -- --test-threads=1
//! ```

use rust_ef::error::{retry_transient, EFError, EFErrorCode, RetryPolicy};
use rust_ef::migration::{
    Migration, MigrationDialect, MigrationEngine, MigrationLockOptions, MIGRATION_LOCK_NAME,
};
use rust_ef::provider::{DbValue, IDatabaseProvider};
use rust_ef_mysql::MySqlProvider;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// All tests in this file share the database-wide migration lock name and a
/// small test table namespace, so they serialize even if the test harness runs
/// them in parallel (`--test-threads=1` is still recommended for shared CI DBs).
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn mysql_url() -> Option<String> {
    std::env::var("RUST_EF_MYSQL_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
}

/// Drops tables left behind by an earlier failed run of this file. Only tables
/// under this file's dedicated prefixes are touched.
async fn cleanup_test_artifacts(provider: &MySqlProvider) {
    let mut conn = match provider.get_connection().await {
        Ok(conn) => conn,
        Err(_) => return,
    };
    let tables = conn
        .query(
            "SELECT table_name FROM information_schema.tables \
             WHERE table_schema = DATABASE() AND ( \
               table_name LIKE 'ef_lock_it_%' \
               OR table_name LIKE 'ef_lock_wait_%' \
               OR table_name LIKE 'ef_e06_it_%')",
            &[],
        )
        .await
        .unwrap_or_default();
    for row in tables {
        if let Some(DbValue::String(name)) = row.first() {
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                let _ = provider
                    .execute_migration_command(&format!("DROP TABLE IF EXISTS `{name}`"))
                    .await;
            }
        }
    }
    let _ = provider
        .execute_migration_command(
            "DELETE FROM `__ef_migrations_history` \
             WHERE `migration_id` LIKE 'it_lock_%' OR `migration_id` LIKE 'it_wait_%'",
        )
        .await;
}

fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    format!("{:x}_{:x}", std::process::id(), nanos & 0xffff_ffff)
}

async fn connect(url: &str) -> MySqlProvider {
    MySqlProvider::new_insecure(url)
        .await
        .expect("RUST_EF_MYSQL_URL is set but MySQL is unreachable")
}

fn migration_for(dialect_table: &str, migration_id: &str) -> Migration {
    Migration {
        id: migration_id.to_string(),
        description: migration_id.to_string(),
        up_sql: format!(
            "CREATE TABLE `{dialect_table}` (`id` INT NOT NULL PRIMARY KEY);\n\
             INSERT INTO `__ef_migrations_history` (`migration_id`, `product_version`) \
             VALUES ('{{migration_id}}', 'test');\n"
        ),
        down_sql: format!("DROP TABLE IF EXISTS `{dialect_table}`;\n"),
    }
}

async fn drop_table(provider: &MySqlProvider, table: &str) {
    let _ = provider
        .execute_migration_command(&format!("DROP TABLE IF EXISTS `{table}`"))
        .await;
}

async fn delete_history_row(provider: &MySqlProvider, migration_id: &str) {
    let _ = provider
        .execute_migration_command(&format!(
            "DELETE FROM `__ef_migrations_history` WHERE `migration_id` = '{migration_id}'"
        ))
        .await;
}

async fn history_count(provider: &MySqlProvider, migration_id: &str) -> i64 {
    let mut conn = provider.get_connection().await.expect("connection");
    let rows = conn
        .query(
            "SELECT COUNT(*) FROM `__ef_migrations_history` WHERE `migration_id` = ?",
            &[DbValue::String(migration_id.to_string())],
        )
        .await
        .expect("history count query");
    match rows.first().and_then(|row| row.first()) {
        Some(DbValue::I64(count)) => *count,
        Some(DbValue::I32(count)) => i64::from(*count),
        other => panic!("unexpected COUNT(*) value: {other:?}"),
    }
}

#[tokio::test]
async fn mysql_lock_is_connection_bound_times_out_and_releases() {
    let Some(url) = mysql_url() else {
        eprintln!(
            "skip mysql_lock_is_connection_bound_times_out_and_releases: RUST_EF_MYSQL_URL not set"
        );
        return;
    };
    let _serial = SERIAL.lock().await;
    let provider = connect(&url).await;
    cleanup_test_artifacts(&provider).await;
    let name = format!("rust_ef_it_{}", unique_suffix());
    assert!(name.len() <= 64, "MySQL lock names are limited to 64 chars");

    // 1. Instance A acquires the lock.
    let mut conn_a = provider.get_connection().await.expect("connection A");
    let acquired = conn_a
        .as_migration_lock()
        .expect("MySQL implements IMigrationLock")
        .try_acquire_migration_lock(&name, Duration::from_secs(2))
        .await
        .expect("GET_LOCK on A");
    assert!(acquired, "first instance acquires the free lock");

    // 2. Instance B waits (fractional timeout) and times out.
    let mut conn_b = provider.get_connection().await.expect("connection B");
    let started = Instant::now();
    let acquired_b = conn_b
        .as_migration_lock()
        .expect("lock port")
        .try_acquire_migration_lock(&name, Duration::from_millis(250))
        .await
        .expect("GET_LOCK on B");
    let waited = started.elapsed();
    assert!(
        !acquired_b,
        "second connection must not acquire a held lock"
    );
    // MySQL GET_LOCK rounds a 250 ms wait up to 1 whole second (fractional
    // timeouts are truncated to 0 by the server), but it must never return
    // immediately and must stay bounded.
    assert!(
        waited >= Duration::from_millis(800),
        "GET_LOCK must wait (sub-second timeout rounds up to 1s), waited {waited:?}"
    );
    assert!(
        waited < Duration::from_secs(3),
        "GET_LOCK must bound the wait, waited {waited:?}"
    );

    // 3. Release on A lets B acquire the same name.
    conn_a
        .as_migration_lock()
        .expect("lock port")
        .release_migration_lock(&name)
        .await
        .expect("RELEASE_LOCK on A");
    let acquired_b = conn_b
        .as_migration_lock()
        .expect("lock port")
        .try_acquire_migration_lock(&name, Duration::from_secs(2))
        .await
        .expect("GET_LOCK on B after release");
    assert!(acquired_b, "B acquires after A releases");
    conn_b
        .as_migration_lock()
        .expect("lock port")
        .release_migration_lock(&name)
        .await
        .expect("RELEASE_LOCK on B");

    // 4. Discarding the owning connection (physical close) releases the lock.
    let mut conn_c = provider.get_connection().await.expect("connection C");
    let acquired_c = conn_c
        .as_migration_lock()
        .expect("lock port")
        .try_acquire_migration_lock(&name, Duration::from_secs(2))
        .await
        .expect("GET_LOCK on C");
    assert!(acquired_c);
    conn_c.discard();

    let mut conn_d = provider.get_connection().await.expect("connection D");
    let acquired_d = conn_d
        .as_migration_lock()
        .expect("lock port")
        .try_acquire_migration_lock(&name, Duration::from_secs(2))
        .await
        .expect("GET_LOCK on D after drop");
    assert!(
        acquired_d,
        "a lock held on a discarded connection must be released server-side"
    );
    conn_d
        .as_migration_lock()
        .expect("lock port")
        .release_migration_lock(&name)
        .await
        .expect("RELEASE_LOCK on D");
}

#[tokio::test]
async fn mysql_engine_apply_is_mutually_exclusive_across_instances() {
    let Some(url) = mysql_url() else {
        eprintln!("skip mysql_engine_apply_is_mutually_exclusive_across_instances: RUST_EF_MYSQL_URL not set");
        return;
    };
    let suffix = unique_suffix();
    let table = format!("ef_lock_it_{suffix}");
    let migration_id = format!("it_lock_{suffix}");
    let _serial = SERIAL.lock().await;
    let provider_a = Arc::new(connect(&url).await);
    let provider_b = Arc::new(connect(&url).await);
    let probe = connect(&url).await;
    cleanup_test_artifacts(&probe).await;

    drop_table(&probe, &table).await;
    delete_history_row(&probe, &migration_id).await;

    let migration = migration_for(&table, &migration_id);
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let engine_a = MigrationEngine::new(MigrationDialect::MySql);
    let engine_b = MigrationEngine::new(MigrationDialect::MySql);

    let task_a = {
        let provider = provider_a.clone();
        let barrier = barrier.clone();
        let migration = migration.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            engine_a.apply(provider.as_ref(), &migration).await
        })
    };
    let task_b = {
        let provider = provider_b.clone();
        let barrier = barrier.clone();
        let migration = migration.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            engine_b.apply(provider.as_ref(), &migration).await
        })
    };
    let (result_a, result_b) = tokio::join!(task_a, task_b);
    let result_a = result_a.expect("task A joins");
    let result_b = result_b.expect("task B joins");
    assert!(result_a.is_ok(), "instance A apply failed: {result_a:?}");
    assert!(
        result_b.is_ok(),
        "instance B apply failed (race between history check and lock): {result_b:?}"
    );

    assert_eq!(
        history_count(&probe, &migration_id).await,
        1,
        "exactly one history row is recorded"
    );
    let mut conn = probe.get_connection().await.expect("probe connection");
    let rows = conn
        .query(
            "SELECT COUNT(*) FROM information_schema.tables \
             WHERE table_schema = DATABASE() AND table_name = ?",
            &[DbValue::String(table.clone())],
        )
        .await
        .expect("table existence query");
    assert_eq!(
        rows.first().and_then(|row| row.first()),
        Some(&DbValue::I64(1)),
        "the migrated table exists exactly once"
    );

    // The engine must have released the shared lock: a fresh provider (new
    // pool, different physical connections) acquires it immediately.
    let mut lock_conn = probe.get_connection().await.expect("lock probe");
    let acquired = lock_conn
        .as_migration_lock()
        .expect("lock port")
        .try_acquire_migration_lock(MIGRATION_LOCK_NAME, Duration::from_millis(500))
        .await
        .expect("GET_LOCK after apply");
    assert!(
        acquired,
        "migration lock must not leak back into the connection pool"
    );
    lock_conn
        .as_migration_lock()
        .expect("lock port")
        .release_migration_lock(MIGRATION_LOCK_NAME)
        .await
        .expect("release probe lock");

    drop_table(&probe, &table).await;
    delete_history_row(&probe, &migration_id).await;
}

#[tokio::test]
async fn mysql_engine_lock_timeout_errors_when_pending_and_skips_when_completed() {
    let Some(url) = mysql_url() else {
        eprintln!("skip mysql_engine_lock_timeout_errors_when_pending_and_skips_when_completed: RUST_EF_MYSQL_URL not set");
        return;
    };
    let suffix = unique_suffix();
    let table = format!("ef_lock_wait_{suffix}");
    let migration_id = format!("it_wait_{suffix}");
    let _serial = SERIAL.lock().await;
    let probe = connect(&url).await;
    let contender = connect(&url).await;
    cleanup_test_artifacts(&probe).await;
    drop_table(&probe, &table).await;
    delete_history_row(&probe, &migration_id).await;

    // Instance A holds the shared migration lock.
    let mut holder = probe.get_connection().await.expect("holder connection");
    let acquired = holder
        .as_migration_lock()
        .expect("lock port")
        .try_acquire_migration_lock(MIGRATION_LOCK_NAME, Duration::from_secs(2))
        .await
        .expect("holder GET_LOCK");
    assert!(acquired, "holder acquires the free migration lock");

    let migration = migration_for(&table, &migration_id);
    let engine = MigrationEngine::new(MigrationDialect::MySql);
    let short_wait = MigrationLockOptions {
        enabled: true,
        timeout: Duration::from_millis(250),
    };

    // Pending + timeout: must be an error, never a silent success.
    let started = Instant::now();
    let err = engine
        .apply_with_options(&contender, &migration, &short_wait)
        .await
        .expect_err("pending migration timed out on the lock must not report success");
    assert!(
        matches!(err, EFError::Migration(..)),
        "expected EFError::Migration, got {err:?}"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(150),
        "contender actually waited for the lock"
    );
    let mut conn = probe.get_connection().await.expect("probe connection");
    let rows = conn
        .query(
            "SELECT COUNT(*) FROM information_schema.tables \
             WHERE table_schema = DATABASE() AND table_name = ?",
            &[DbValue::String(table.clone())],
        )
        .await
        .expect("table existence query");
    assert_eq!(
        rows.first().and_then(|row| row.first()),
        Some(&DbValue::I64(0)),
        "the failed contender must not have created the table"
    );

    // Instance A applies the migration while still holding the lock (simulated
    // with the unlocked path on a third connection).
    engine
        .apply_with_options(&contender, &migration, &MigrationLockOptions::disabled())
        .await
        .expect("holder-side migration applies");

    // Now the timeout sees the recorded history row and skips as complete.
    engine
        .apply_with_options(&contender, &migration, &short_wait)
        .await
        .expect("an already recorded migration is skipped on lock timeout");

    holder
        .as_migration_lock()
        .expect("lock port")
        .release_migration_lock(MIGRATION_LOCK_NAME)
        .await
        .expect("holder RELEASE_LOCK");

    assert_eq!(history_count(&probe, &migration_id).await, 1);
    drop_table(&probe, &table).await;
    delete_history_row(&probe, &migration_id).await;
}

#[tokio::test]
async fn mysql_unique_violation_and_transient_retry() {
    let Some(url) = mysql_url() else {
        eprintln!("skip mysql_unique_violation_and_transient_retry: RUST_EF_MYSQL_URL not set");
        return;
    };
    let suffix = unique_suffix();
    let table = format!("ef_e06_it_{suffix}");
    let _serial = SERIAL.lock().await;
    let provider = Arc::new(connect(&url).await);
    cleanup_test_artifacts(&provider).await;

    provider
        .execute_migration_command(&format!(
            "CREATE TABLE `{table}` (\
             `id` INT NOT NULL PRIMARY KEY, \
             `code` VARCHAR(32) NOT NULL, \
             `note` VARCHAR(32) NULL, \
             UNIQUE KEY `ux_{suffix}_code` (`code`))"
        ))
        .await
        .expect("create fixture table");
    provider
        .execute_migration_command(&format!(
            "INSERT INTO `{table}` (`id`, `code`, `note`) VALUES (1, 'a', 'first'), (2, 'b', 'initial')"
        ))
        .await
        .expect("seed fixture rows");

    // --- UniqueViolation: typed, non-transient, mapped to 409 by AppError ---
    let unique = provider
        .execute_migration_command(&format!(
            "INSERT INTO `{table}` (`id`, `code`, `note`) VALUES (3, 'a', 'duplicate')"
        ))
        .await
        .expect_err("duplicate unique key must fail");
    match &unique {
        EFError::UniqueViolation {
            constraint,
            table: driver_table,
        } => {
            assert_eq!(
                constraint.as_deref(),
                Some(format!("ux_{suffix}_code").as_str()),
                "MySQL duplicate-entry message exposes the index name"
            );
            assert!(
                driver_table.as_deref().is_none_or(|name| name == table),
                "unexpected table metadata: {driver_table:?}"
            );
        }
        other => panic!("expected EFError::UniqueViolation, got {other:?}"),
    }
    assert_eq!(unique.code(), EFErrorCode::UniqueViolation);
    assert!(
        !unique.is_transient(),
        "unique violations are not transient"
    );
    let app_error: rust_core::AppError = unique.into();
    assert_eq!(app_error.status_code(), 409);

    // --- Real transient error: InnoDB lock wait timeout (MySQL 1205) ---
    let mut holder = provider.get_connection().await.expect("holder");
    holder.begin_transaction().await.expect("holder begin");
    let locked = holder
        .query(
            &format!("SELECT `id` FROM `{table}` WHERE `id` = 2 FOR UPDATE"),
            &[],
        )
        .await
        .expect("holder row lock");

    let mut blocked = provider.get_connection().await.expect("blocked");
    blocked
        .execute_ddl("SET SESSION innodb_lock_wait_timeout = 1")
        .await
        .expect("set lock wait timeout");
    blocked.begin_transaction().await.expect("blocked begin");
    let started = Instant::now();
    let transient = blocked
        .execute(
            &format!("UPDATE `{table}` SET `note` = ? WHERE `id` = ?"),
            &[DbValue::String("blocked".into()), DbValue::I64(2)],
        )
        .await
        .expect_err("row is locked by the holder transaction");
    let elapsed = started.elapsed();
    match &transient {
        EFError::Database(info, _) => {
            assert_eq!(
                info.code.as_deref(),
                Some("1205"),
                "MySQL lock wait timeout vendor code: {info:?}"
            );
        }
        other => panic!("expected EFError::Database(1205), got {other:?}"),
    }
    assert!(
        transient.is_transient(),
        "MySQL 1205 lock wait timeout must classify as transient"
    );
    assert!(
        elapsed >= Duration::from_millis(800),
        "the error came from a real lock wait, elapsed {elapsed:?}"
    );
    let _ = blocked.rollback_transaction().await;
    let _ = holder.rollback_transaction().await;

    // --- retry_transient against the real lock contention ---
    // Hold the row lock again and release it after 1.2 s; the first attempt
    // times out after 1 s (1205), the retry starts after a 700 ms backoff and
    // succeeds once the row lock is gone.
    let mut holder2 = provider.get_connection().await.expect("holder2");
    holder2.begin_transaction().await.expect("holder2 begin");
    let _ = holder2
        .query(
            &format!("SELECT `id` FROM `{table}` WHERE `id` = 2 FOR UPDATE"),
            &[],
        )
        .await
        .expect("holder2 row lock");
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let release_task = tokio::spawn(async move {
        let _ = release_rx.await;
        let _ = holder2.rollback_transaction().await;
    });

    let attempts = Arc::new(AtomicUsize::new(0));
    let provider_for_op = provider.clone();
    let table_for_op = table.clone();
    let attempts_for_op = attempts.clone();
    let mut release_signal = Some(release_tx);
    let op = move || {
        let provider = provider_for_op.clone();
        let table = table_for_op.clone();
        let attempts = attempts_for_op.clone();
        // Only the first attempt owns the signal: it releases the holder's
        // row lock after its own 1205 timeout, so the retry cannot race with a
        // wall-clock sleep.
        let release_signal = release_signal.take();
        async move {
            attempts.fetch_add(1, Ordering::SeqCst);
            let mut conn = provider.get_connection().await?;
            conn.execute_ddl("SET SESSION innodb_lock_wait_timeout = 1")
                .await?;
            conn.begin_transaction().await?;
            let result = conn
                .execute(
                    &format!("UPDATE `{table}` SET `note` = ? WHERE `id` = ?"),
                    &[DbValue::String("retried".into()), DbValue::I64(2)],
                )
                .await;
            match result {
                Ok(_) => {
                    conn.commit_transaction().await?;
                    Ok(())
                }
                Err(err) => {
                    let _ = conn.rollback_transaction().await;
                    if let Some(tx) = release_signal {
                        let _ = tx.send(());
                    }
                    Err(err)
                }
            }
        }
    };
    let policy = RetryPolicy::constant(3, Duration::from_millis(700));
    retry_transient(op, &policy)
        .await
        .expect("retry_transient succeeds after the row lock is released");
    release_task.await.expect("release task joins");
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        2,
        "the first attempt hit 1205 and exactly one retry succeeded"
    );

    let mut check = provider.get_connection().await.expect("check");
    let rows = check
        .query(&format!("SELECT `note` FROM `{table}` WHERE `id` = 2"), &[])
        .await
        .expect("read updated row");
    assert_eq!(
        rows.first().and_then(|row| row.first()),
        Some(&DbValue::String("retried".to_string()))
    );
    assert!(locked.len() == 1, "holder had locked one row");

    drop_table(&provider, &table).await;
}
