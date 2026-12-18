//! Offline tests for the migration advisory lock (E-02).
//!
//! A fake provider/connection exercises the engine's lock semantics without a
//! database server: lock acquisition before DDL, release after DDL, the
//! "already applied" skip when another instance holds the lock, and the
//! unlocked fallback when the provider does not implement the lock port.

use rust_ef::error::EFResult;
use rust_ef::migration::{
    IMigrationLock, Migration, MigrationDialect, MigrationEngine, MigrationLockOptions,
    MIGRATION_LOCK_NAME,
};
use rust_ef::provider::{DbValue, IAsyncConnection, IDatabaseProvider, ISqlGenerator};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Trivial SQL generator used by the fake provider.
struct FakeGenerator;

impl ISqlGenerator for FakeGenerator {
    fn insert(&self, _: &str, _: &[&str], _: bool) -> String {
        String::new()
    }
    fn update(&self, _: &str, _: &[&str], _: &str) -> String {
        String::new()
    }
    fn delete(&self, _: &str, _: &str) -> String {
        String::new()
    }
    fn create_table(&self, _: &str, _: &[(String, String)]) -> String {
        String::new()
    }
    fn drop_table(&self, _: &str) -> String {
        String::new()
    }
    fn pagination(&self, _: Option<usize>, _: Option<usize>) -> String {
        String::new()
    }
    fn parameter_placeholder(&self, _: usize) -> String {
        "?".to_string()
    }
    fn auto_increment_syntax(&self) -> &'static str {
        "INTEGER PRIMARY KEY"
    }
}

/// Records connection operations in execution order.
struct FakeConn {
    operations: Arc<Mutex<Vec<String>>>,
    acquire_result: bool,
    expose_lock: bool,
    applied: Arc<AtomicBool>,
    complete_on_timeout: bool,
}

impl FakeConn {
    fn new(
        operations: Arc<Mutex<Vec<String>>>,
        acquire_result: bool,
        expose_lock: bool,
        applied: Arc<AtomicBool>,
        complete_on_timeout: bool,
    ) -> Self {
        Self {
            operations,
            acquire_result,
            expose_lock,
            applied,
            complete_on_timeout,
        }
    }
}

#[async_trait::async_trait]
impl IAsyncConnection for FakeConn {
    async fn execute(&mut self, sql: &str, _params: &[DbValue]) -> EFResult<u64> {
        self.operations
            .lock()
            .expect("operations lock")
            .push(format!("execute:{sql}"));
        Ok(0)
    }

    async fn query(&mut self, _sql: &str, _params: &[DbValue]) -> EFResult<Vec<Vec<DbValue>>> {
        // A fake history read: `applied` simulates the migration being recorded
        // by another instance; empty means the migration is still pending.
        if self.applied.load(Ordering::SeqCst) {
            return Ok(vec![vec![
                DbValue::String("0001_Init".to_string()),
                DbValue::String("test".to_string()),
            ]]);
        }
        Ok(Vec::new())
    }

    async fn begin_transaction(&mut self) -> EFResult<()> {
        Ok(())
    }

    async fn commit_transaction(&mut self) -> EFResult<()> {
        Ok(())
    }

    async fn rollback_transaction(&mut self) -> EFResult<()> {
        Ok(())
    }

    async fn create_savepoint(&mut self, _name: &str) -> EFResult<()> {
        Ok(())
    }

    async fn release_savepoint(&mut self, _name: &str) -> EFResult<()> {
        Ok(())
    }

    async fn rollback_to_savepoint(&mut self, _name: &str) -> EFResult<()> {
        Ok(())
    }

    async fn set_transaction_isolation(
        &mut self,
        _level: rust_ef::provider::IsolationLevel,
    ) -> EFResult<()> {
        Ok(())
    }

    fn as_migration_lock(&mut self) -> Option<&mut dyn IMigrationLock> {
        self.expose_lock.then_some(self)
    }

    fn discard(self: Box<Self>) {}
}

#[async_trait::async_trait]
impl IMigrationLock for FakeConn {
    async fn try_acquire_migration_lock(
        &mut self,
        name: &str,
        _timeout: std::time::Duration,
    ) -> EFResult<bool> {
        self.operations
            .lock()
            .expect("operations lock")
            .push(format!("lock:{name}"));
        if !self.acquire_result && self.complete_on_timeout {
            // The other instance records the migration before our wait expires.
            self.applied.store(true, Ordering::SeqCst);
        }
        Ok(self.acquire_result)
    }

    async fn release_migration_lock(&mut self, name: &str) -> EFResult<()> {
        self.operations
            .lock()
            .expect("operations lock")
            .push(format!("unlock:{name}"));
        Ok(())
    }
}

struct FakeProvider {
    operations: Arc<Mutex<Vec<String>>>,
    ddl: Arc<Mutex<Vec<String>>>,
    acquire_result: bool,
    expose_lock: bool,
    applied: Arc<AtomicBool>,
    complete_on_timeout: bool,
}

impl FakeProvider {
    fn new(operations: Arc<Mutex<Vec<String>>>, acquire_result: bool, expose_lock: bool) -> Self {
        Self::build(operations, acquire_result, expose_lock, false, false)
    }

    fn completes_during_wait(operations: Arc<Mutex<Vec<String>>>) -> Self {
        Self::build(operations, false, true, false, true)
    }

    fn build(
        operations: Arc<Mutex<Vec<String>>>,
        acquire_result: bool,
        expose_lock: bool,
        applied: bool,
        complete_on_timeout: bool,
    ) -> Self {
        Self {
            operations,
            ddl: Arc::new(Mutex::new(Vec::new())),
            acquire_result,
            expose_lock,
            applied: Arc::new(AtomicBool::new(applied)),
            complete_on_timeout,
        }
    }
}

#[async_trait::async_trait]
impl IDatabaseProvider for FakeProvider {
    fn sql_generator(&self) -> &'static dyn ISqlGenerator {
        &FakeGenerator
    }

    async fn get_connection(&self) -> EFResult<Box<dyn IAsyncConnection>> {
        Ok(Box::new(FakeConn::new(
            self.operations.clone(),
            self.acquire_result,
            self.expose_lock,
            self.applied.clone(),
            self.complete_on_timeout,
        )))
    }

    async fn execute_migration_command(&self, sql: &str) -> EFResult<()> {
        self.ddl.lock().expect("ddl lock").push(sql.to_string());
        Ok(())
    }

    fn name(&self) -> &str {
        "fake"
    }

    fn migration_dialect(&self) -> MigrationDialect {
        MigrationDialect::Sqlite
    }
}

fn migration(id: &str, table: &str) -> Migration {
    Migration {
        id: id.to_string(),
        description: id.to_string(),
        up_sql: format!(
            "CREATE TABLE \"{table}\" (\"id\" INTEGER NOT NULL PRIMARY KEY);\n\
             INSERT INTO \"__ef_migrations_history\"(\"migration_id\", \"product_version\") \
             VALUES ('{{migration_id}}', 'test');\n"
        ),
        down_sql: format!("DROP TABLE IF EXISTS \"{table}\";\n"),
    }
}

#[tokio::test]
async fn apply_acquires_lock_executes_and_releases() {
    let operations = Arc::new(Mutex::new(Vec::new()));
    let provider = FakeProvider::new(operations.clone(), true, true);
    let engine = MigrationEngine::new(MigrationDialect::Sqlite);

    engine
        .apply(&provider, &migration("0001_Init", "t1"))
        .await
        .expect("apply succeeds");

    let operations = operations.lock().expect("operations lock").clone();
    let lock_count = operations
        .iter()
        .filter(|op| op.starts_with("lock:"))
        .count();
    let unlock_count = operations
        .iter()
        .filter(|op| op.starts_with("unlock:"))
        .count();
    assert_eq!(lock_count, 1);
    assert_eq!(unlock_count, 1);

    let first_lock = operations
        .iter()
        .position(|op| op.starts_with("lock:"))
        .expect("lock recorded");
    let first_execute = operations
        .iter()
        .position(|op| op.starts_with("execute:"))
        .expect("execute recorded");
    let last_unlock = operations
        .iter()
        .rposition(|op| op.starts_with("unlock:"))
        .expect("unlock recorded");
    assert!(first_lock < first_execute, "lock acquired before DDL");
    assert!(last_unlock > first_execute, "lock released after DDL");
}

#[tokio::test]
async fn apply_errors_when_lock_timed_out_and_migration_still_pending() {
    let operations = Arc::new(Mutex::new(Vec::new()));
    let provider = FakeProvider::new(operations.clone(), false, true);
    let engine = MigrationEngine::new(MigrationDialect::Sqlite);

    let error = engine
        .apply(&provider, &migration("0001_Init", "t1"))
        .await
        .expect_err("a lock timeout with an unrecorded migration must not report success");
    assert!(
        matches!(error, rust_ef::error::EFError::Migration(..)),
        "expected EFError::Migration, got {error:?}"
    );

    let operations = operations.lock().expect("operations lock").clone();
    assert!(
        !operations
            .iter()
            .any(|op| op.starts_with("execute:") && !op.contains("__ef_migrations_history")),
        "no migration DDL runs when the lock is held by another instance: {operations:?}"
    );
}

#[tokio::test]
async fn apply_skips_when_lock_timed_out_after_other_instance_recorded_it() {
    let operations = Arc::new(Mutex::new(Vec::new()));
    // Lock still held at timeout, but the other instance recorded the migration
    // while we waited: the migration is genuinely complete, so skip.
    let provider = FakeProvider::completes_during_wait(operations.clone());
    let engine = MigrationEngine::new(MigrationDialect::Sqlite);

    engine
        .apply(&provider, &migration("0001_Init", "t1"))
        .await
        .expect("an already recorded migration is skipped on lock timeout");

    let operations = operations.lock().expect("operations lock").clone();
    assert!(
        operations.iter().any(|op| op.starts_with("lock:")),
        "the timeout branch is exercised: {operations:?}"
    );
    assert!(
        !operations
            .iter()
            .any(|op| op.starts_with("execute:") && !op.contains("__ef_migrations_history")),
        "no migration DDL runs when the history row already exists: {operations:?}"
    );
}

#[tokio::test]
async fn apply_pending_treats_timeout_as_done_only_when_all_recorded() {
    let operations = Arc::new(Mutex::new(Vec::new()));
    let provider = FakeProvider::completes_during_wait(operations);
    let engine = MigrationEngine::new(MigrationDialect::Sqlite);

    // The fake only records "0001_Init": a batch containing 0002_AddIdx is
    // still pending after the timeout and must fail rather than return 0.
    let err = engine
        .apply_pending(
            &provider,
            &[migration("0001_Init", "t1"), migration("0002_AddIdx", "t2")],
        )
        .await
        .expect_err("an unrecorded migration in the batch must not be skipped as done");
    assert!(matches!(err, rust_ef::error::EFError::Migration(..)));
}

#[tokio::test]
async fn apply_pending_acquires_one_lock_for_the_whole_batch() {
    let operations = Arc::new(Mutex::new(Vec::new()));
    let provider = FakeProvider::new(operations.clone(), true, true);
    let engine = MigrationEngine::new(MigrationDialect::Sqlite);

    let migrations = vec![migration("0001_Init", "t1"), migration("0002_AddIdx", "t2")];
    let applied = engine
        .apply_pending(&provider, &migrations)
        .await
        .expect("apply_pending succeeds");

    assert_eq!(applied, 2);
    let operations = operations.lock().expect("operations lock").clone();

    let lock_count = operations
        .iter()
        .filter(|op| op.starts_with("lock:"))
        .count();
    let unlock_count = operations
        .iter()
        .filter(|op| op.starts_with("unlock:"))
        .count();
    assert_eq!(lock_count, 1, "the batch takes one advisory lock");
    assert_eq!(unlock_count, 1, "the batch releases one advisory lock");

    let first_lock = operations
        .iter()
        .position(|op| op.starts_with("lock:"))
        .expect("lock recorded");
    let last_unlock = operations
        .iter()
        .rposition(|op| op.starts_with("unlock:"))
        .expect("unlock recorded");
    let first_execute = operations
        .iter()
        .position(|op| op.starts_with("execute:"))
        .expect("execute recorded");
    assert!(first_lock < first_execute, "lock acquired before DDL");
    assert!(last_unlock > first_execute, "lock released after DDL");
}

#[tokio::test]
async fn disabled_lock_runs_the_unlocked_execution_path() {
    let operations = Arc::new(Mutex::new(Vec::new()));
    let provider = FakeProvider::new(operations.clone(), true, false);
    let engine = MigrationEngine::new(MigrationDialect::Sqlite);
    let options = MigrationLockOptions::disabled();

    engine
        .apply_with_options(&provider, &migration("0001_Init", "t1"), &options)
        .await
        .expect("apply succeeds without lock");

    // With the lock disabled, no lock/unlock operation is recorded; DDL runs
    // through the provider migration-command/connection path instead.
    let operations = operations.lock().expect("operations lock").clone();
    assert!(
        !operations
            .iter()
            .any(|op| op.starts_with("lock:") || op.starts_with("unlock:")),
        "disabled lock must not acquire the advisory lock: {operations:?}"
    );
    let ddl = provider.ddl.lock().expect("ddl lock");
    assert!(ddl
        .iter()
        .any(|sql| sql.contains("__ef_migrations_history")));
}

#[test]
fn lock_name_and_timeout_are_stable_defaults() {
    assert!(!MIGRATION_LOCK_NAME.is_empty());
    assert_eq!(
        MigrationLockOptions::default().timeout,
        std::time::Duration::from_secs(30)
    );
    assert!(MigrationLockOptions::default().enabled);
    assert!(!MigrationLockOptions::disabled().enabled);
}
