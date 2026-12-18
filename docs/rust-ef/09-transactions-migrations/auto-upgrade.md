# 自动升级流程（下一次迭代加字段）

结论：**可空列 / 带默认值的列可以全自动生成并应用**；完整链路需要三步（导出当前快照 → 生成迁移 → 应用迁移）。框架负责 diff 与 DDL，业务不再手写 `ALTER TABLE`。

> 2.3.0 的其它新入口（`ConnectionString` / `ProviderKind` / `introspect` / `bootstrap` 等）与兼容点见 [v2.3 迁移指南](../../v2.3-migration-guide.md)；2.5.0 的网络方言 diff 保真、只读 drift 与 CHECK 安全策略见 [v2.5 迁移指南](../../v2.5-migration-guide.md)，逐条破坏性说明见仓库根 CHANGELOG。

## 1. 应用内导出当前快照

Rust 没有运行时反射，独立 CLI 看不到应用通过 `inventory` 注册的实体，所以**快照必须由应用自己导出**。加一个很小的子命令或 `src/bin/snapshot.rs`：

```rust
use rust_ef::migration::{save_registered_snapshot, MigrationDialect};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    save_registered_snapshot(
        "current_snapshot.json",
        None,                        // 默认 context；keyed 库传 Some("logs")
        MigrationDialect::MySql,     // 与目标库一致（sqlite/postgres/mysql）
    )?;
    Ok(())
}
```

`save_registered_snapshot` 会遍历所有 `#[derive(EntityType)]` + `#[entity(T)]` 配置，生成与目标方言一致的快照（含索引/约束/默认值/注释/计算列）。

## 2. 生成迁移

```bash
cargo run --bin snapshot
rust-ef migration add AddOrderStock \
  --snapshot current_snapshot.json \
  --dir Migrations \
  --dialect mysql
```

- `Migrations/model_snapshot.json` 是**上一次**的基线；第一次运行时不存在，按全量建表生成。
- 生成后 CLI 会把 `current_snapshot.json` 写入 `Migrations/model_snapshot.json`，供下次 diff。
- 产物：`Migrations/AddOrderStock/up.sql`、`down.sql`，纳入版本控制并做 code review。

## 3. 应用迁移

生产启动时（EF Core `Database.Migrate()` 等价）：

```rust
let ctx = DbContext::from_options(&options)?;
let applied = ctx.migrate("Migrations").await?;
tracing::info!(applied, "database migrations applied");
```

或部署流水线执行：

```bash
rust-ef migration apply --connection "$DATABASE_URL" --dir Migrations
```

- 已应用记录在 `__ef_migrations_history`；重复执行是 no-op。
- PostgreSQL / SQLite：整个迁移脚本（含历史行）在**一个事务**里执行，失败自动回滚。
- MySQL：DDL 隐式提交，**无法整体回滚**；失败后迁移不会被记录，已提交的语句会保留，需要人工修复到一致状态再重试。
  引擎不伪造原子性：失败时返回的错误（`source` 为 `PartialMigrationFailure`）与错误消息都会逐条列出
  `executed`（已提交，按执行顺序）、`failed`（失败语句）和 `not_executed`（未执行）语句，
  据此可确定性地清理已创建对象或补跑剩余语句。同一语义适用于 `apply` / `revert` / `bootstrap`。
- 并发发布：迁移默认持方言咨询锁（MySQL `GET_LOCK` / PostgreSQL `pg_try_advisory_lock` +
  `pg_advisory_unlock`，SQLite 自身文件锁串行写），多实例同时启动时只有一个执行迁移；未抢到锁的实例
  等待后**在同一连接上重读 history**：确认本次迁移（或整批）已记录才跳过，仍待执行则返回迁移错误
  （不会把超时当成已完成而让实例在旧 schema 上启动）。持锁连接在执行 DDL 与读 history 期间不再向连接池借用第二个连接；
  任何错误路径都会释放锁，释放失败则关闭该连接以释放服务端会话锁。MySQL `GET_LOCK` 只接受整秒超时，不足 1 秒的等待会向上取整到 1 秒，
  不会退化为立即超时。PostgreSQL 的咨询锁为会话级：连接池归还连接前显式 `pg_advisory_unlock`，连接断开/丢弃时服务端自动释放。
  全新库上两个实例并发首次引导时，历史表 `CREATE TABLE IF NOT EXISTS` 可能在 `pg_type` 唯一索引上撞 23505；引擎对 PG 该类
  唯一冲突做一次有界重试（胜者已提交后第二条建表为 no-op），不再把良性竞态误报为迁移失败。测试/本地开发可用
  `rust-ef migration apply --no-lock` 关闭锁（整批迁移全部走无锁路径）；生产多实例部署不要关闭。
- 迁移 id 由 CLI 自动加 Unix 时间戳前缀，`load_all` 按 id 排序即创建顺序；`MigrationStore` 会拒绝 `../`、路径分隔符等不安全 id。

## 4. 各类变更的自动化程度

| 变更 | 自动生成 | 应用后效果 |
|---|---|---|
| 新增可空列 | ✅ `ADD COLUMN ... NULL` | 旧行 NULL |
| 新增带默认值列 | ✅ `ADD COLUMN ... DEFAULT ...` | 旧行取默认值 |
| 新增 NOT NULL 且无默认值 | ⚠️ 生成警告注释 + SQL | 非空表会失败；补 `has_default(...)` 或先回填 |
| 新增索引 / 唯一约束 | ✅ `CREATE [UNIQUE] INDEX` | 立即生效 |
| 新增 CHECK | ✅ PG/MySQL 建表内联或 `ADD CONSTRAINT` | SQLite 对既有表输出 warning（需重建表；运行时差分会自动重建，见第 7 节） |
| 新增 FK / 复合 FK | ✅ PG/MySQL `ADD CONSTRAINT` | SQLite 对既有表输出 warning（需重建表；运行时差分会自动重建，见第 7 节） |
| 修改列类型/精度/默认值/注释 | ✅ `ALTER COLUMN` / `MODIFY COLUMN` | SQLite 不支持类型变更（warning，需重建表；运行时差分会自动重建） |
| 删除列/表 | ⚠️ 生成警告注释 + SQL | **不可逆、数据丢失**；列重命名会被识别为删除+新增 |
| 数据回填 / 重命名 | ❌ | 写自定义 SQL 迁移（属于业务数据迁移） |

## 5. SQLite 的升级边界

SQLite 的 `ALTER TABLE` 能力有限：

- `ADD COLUMN` 支持，但 `NOT NULL` 必须带非空默认值；不能加 `PRIMARY KEY` / `UNIQUE` 列约束（`UNIQUE` 用 `CREATE UNIQUE INDEX` 代替，rust-ef 会这样做）。
- 既有表不能 `ADD/DROP CHECK`、`ADD/DROP FOREIGN KEY`；rust-ef 输出 `-- WARNING` 注释而不是非法 SQL。
- 修改列类型、删除带索引/约束的列需要重建表。

需要完整约束升级时，优先 PostgreSQL/MySQL；SQLite 场景用第 7 节的运行时差分（会自动重建表），或把 schema 变更安排在开发期重建。

## 7. 运行时差分（已装库升级，2.3.0+）

第 1–3 节是「导出快照 → 生成迁移文件 → 应用」的版本化流程。2.3.0 起还有一条**运行时**路径：
不生成迁移文件，而是把模型与**已装库的真实 schema**（provider 内省结果）比较，直接生成并应用 ALTER。
它适合安装器/启动自检：模型是唯一真相，已装库自动对齐。

```rust
use rust_ef::migration::{MigrationDialect, MigrationEngine};

let engine = MigrationEngine::new(MigrationDialect::Sqlite);
let model = ctx.model().build();                 // 或 create_snapshot(...) 得到的 ModelSnapshot
let live = provider.introspect().await?;         // 框架内省（EF-5，返回 Vec<rust_ef::schema::DbTable>）

let diff = engine.diff_metas(&model, &live);     // 或 engine.diff(&snapshot, &live)
if !diff.is_empty() {
    tracing::info!(report = %diff.report(), "runtime schema upgrade"); // 升级报告（含重建表清单/warnings）
    engine.apply_diff(&provider, &diff).await?;  // SQLite/PG 单事务；MySQL 逐条执行（DDL 隐式提交，非原子）
}
```

### 7.1 `MigrationDiff` 输出

| 字段 | 含义 |
|---|---|
| `statements: Vec<String>` | 按依赖顺序排好的可执行 SQL（建表 → SQLite 重建 → 加列 → 建索引 → 加约束） |
| `warnings: Vec<DiffWarning>` | 结构化警告：`severity`(info/warning) + `kind` + `table` + `message`，可直接写日志/升级报告 |
| `rebuilds: Vec<TableRebuild>` | SQLite 将重建的表：拷贝列、新列、无默认值的 NOT NULL 新列、触发器是否保留 |

辅助方法：`is_empty()`、`up_sql()`、`report()`（人类可读升级报告）、`rebuild_count()`、
`irreversible_items()`（不可逆项清单，报告里同样会列出）、`reverse(dialect)`（纯加性 diff 的反向计划，见 §7.6）、
`into_migration(id, dialect)`（转成带 `__ef_migrations_history` 记录的版本化 `Migration`，供已有 `apply` 流程使用；
**运行时 diff 没有自动 down**，对产物调用 `revert()` 会返回 typed error，需从备份恢复或另写带 down 的版本化迁移）。

**为什么 `diff` 不直接返回 `Migration`**：`Migration { id, description, up_sql, down_sql }` 是公开结构体，
外部代码大量用结构体字面量构造；在 2.3.0（minor）给它加 `warnings` 字段是破坏性变更。运行时差分也没有
版本化 id 和可靠 Down，因此用独立的 `MigrationDiff` 类型（只想走版本化流程时用 `into_migration`，其 `down` 不可执行）。

### 7.2 warnings 语义（不是「忽略」，是「明确报告」）

| kind | 含义 | 业务动作 |
|---|---|---|
| `skipped_removal` | 库里有、模型里没有的表/列/索引/约束，**不会被删除** | 记录；确需删除时写版本化迁移 |
| `constraint_not_introspected` | provider 无法内省 CHECK 约束（`DbTable.checks == None`），或服务器规范化后的 CHECK 表达式无法与模型逐字比对（2.5 起 PG/MySQL 都走这条安全路径） | 升级报告提示；不要假定约束已一致；确需改 CHECK 时写版本化迁移（运行时 diff **绝不** DROP CHECK） |
| `not_null_column_without_default` | 新增 NOT NULL 无默认列 | 加 `has_default` 或先回填 |
| `index_definition_mismatch` | 同名索引定义不同 | 版本化迁移 drop + create |
| `unsupported_change` | 方言不支持（MySQL 部分非唯一索引、SQLite 以外的 INCLUDE 等） | 按提示调整模型或改用支持的方言 |
| `manual_action` | 需要人工（PG 生成列改表达式、SQLite 重建会丢未声明列、触发器无法内省等） | 人工处理后再升级 |

> SQLite 的重建信息**不在 `warnings` 里**：将重建的表明细由 `MigrationDiff::rebuilds`（`TableRebuild`）提供——
> 拷贝列、新增列、无默认值的 NOT NULL 新列、触发器是否保留，可直接用于升级报告。

### 7.3 安全策略

- **只自动应用加法**：建表/加列/索引/唯一索引/CHECK/FK；删除类变更一律只告警，绝不自动执行。
- **不猜测未知内省**：`DbTable.checks/triggers` 为 `None` 表示「provider 没法内省」，此时不会重复添加约束，
  而是给出 `constraint_not_introspected`。
- **SQLite 重建表**：SQLite 不能 `ALTER` 约束/列类型，运行时差分用「影子表 + 拷数据 + 换名」重建
  （`__ef_rebuild_<table>`）：公共列 `INSERT ... SELECT` 复制、新列走默认值、重建模型索引并保留既有
  非模型索引、重建触发器。执行由 `apply_diff` 负责：**单事务** + 事务外 `PRAGMA foreign_keys=OFF` +
  commit 前 `PRAGMA foreign_key_check` + 任意失败整体回滚（不留影子表、不丢数据），结束后恢复原 PRAGMA。
- **预检**：重建表且有「新 NOT NULL 无默认列」而表非空时，`apply_diff` 在动库前返回 typed error。
- **拒绝丢数据**：库中存在模型中已删除的列时，拒绝自动重建（`manual_action`），因为重建会丢这些列的数据。

### 7.4 与版本化迁移的选择

| 场景 | 用法 |
|---|---|
| 安装器/升级自检、明确只做加法（加列/索引/约束） | `diff` + `apply_diff`（无需迁移文件） |
| 删除列/表、重命名、数据回填、需要历史记录 | 版本化迁移（1–3 节）；可先 `diff` 生成 SQL 参考 |
| 需要 `__ef_migrations_history` 记录 | `diff.into_migration("Upgrade_2026", dialect)` 后走 `apply`（产物的 `down` 不可执行，不能 `revert`；回退靠备份或另写版本化迁移） |

> 运行时差分不写 `__ef_migrations_history`；`apply_diff` 重复执行需要重新 diff（天然幂等：diff 为空即无操作）。

### 7.5 网络方言的 diff 保真与 drift 可见性（2.5.0）

2.5.0 修正了“正确的新建 MySQL/PG schema 被 diff 成大量 MODIFY / DROP CHECK”的上游缺陷，并补上只读 drift：

- **MySQL 内省保真**：列类型改用 `information_schema.columns.COLUMN_TYPE`（`varchar(64)`、`tinyint(1)`、
  `decimal(10,2)`、`datetime(6)` 等完整拼写），函数索引读取 `statistics.EXPRESSION`（MySQL 8.0.13+，
  旧版本自动回退到列查询）。比较时归一化整数显示宽度（`int(11)`）、`BOOLEAN`/`tinyint(1)`、`UNSIGNED`
  等版本差异，避免生成伪 `MODIFY`.
- **隐式默认值不算 drift**：自增/序列列（PG `nextval(...)`）与网络库上的服务端隐式默认值不再触发表结构变更。
- **CHECK 只读**：PG/MySQL 的 CHECK 表达式会被服务器改写（cast、`ANY(ARRAY[...])`、反引号、`_utf8mb4`），
  逐字不同**不等于**约束变了。运行时 diff 对网络方言只报 `constraint_not_introspected` info，
  不再生成 `DROP CONSTRAINT` / `DROP CHECK`；确需修改请走版本化迁移。
- **只读 drift 接入健康检查**（EF-DIFF-02）：

  ```rust
  let diff = engine.diff_metas(&model, &provider.introspect().await?);
  let summary = diff.summary();
  // summary.has_drift: statements 非空，或存在 severity=Warning 的“需处理”项
  // （info 级 skipped_removal / 表达式无法逐字验证不算 drift，避免健康检查长期红）
  // summary.tables: 涉及的 table（best-effort，来自 warnings/rebuilds）
  // summary.requires_manual_action: 是否有人工跟进项
  if summary.has_drift {
      tracing::warn!(report = %diff.report(), "schema drift detected");
  }
  // 只读：不调用 apply_diff，可直接挂到 /health/ready 或指标
  ```

  `diff` 本身不连库、不执行 DDL；先 `introspect()` 再 `diff`，把 `has_drift()`/`summary()` 导出到
  `/health/ready` 即可在模型变更后立刻看到“网络库静默落后”，而不是等业务查询失败。
  空结果验收：`bootstrap` 后立即 `introspect + diff_metas` 应没有 statements（仅可能有 info 级
  “表达式索引无法逐字比对”提示）。

### 7.6 反向计划：`reverse(dialect)`（2.4.0，EF-9 附加）

运行时 diff 的**反向计划仅在「纯加性」时存在**：删除表/列、改列（ALTER COLUMN / MODIFY COLUMN）、
SQLite 重建表都会丢失计划无法还原的信息（旧定义、旧数据），因此不会伪造 down 脚本。

```rust
let diff = engine.diff_metas(&model, &live);

// 1) 先看不可逆项：空 = 纯加性，可生成反向计划
let irreversible = diff.irreversible_items();
if irreversible.is_empty() {
    // 2) 反向语句（执行前请备份；反向计划本身也是一次 schema 变更）
    let reverse = diff.reverse(MigrationDialect::Sqlite)?;
    tracing::info!(sql = %reverse.up_sql(), "rollback plan");
    engine.apply_diff(&provider, &reverse).await?;
} else {
    tracing::warn!(?irreversible, "schema upgrade has no automatic inverse");
}
```

- **可逆（生成反向语句）**：`CREATE TABLE` → `DROP TABLE`、`ADD COLUMN` → `DROP COLUMN`、
  `CREATE [UNIQUE] INDEX` → `DROP INDEX`（MySQL 为 `DROP INDEX … ON …`）、
  `ADD CONSTRAINT`（FK/CHECK）→ 对应 `DROP CONSTRAINT` / `DROP FOREIGN KEY` / `DROP CHECK`、
  `CREATE SEQUENCE` → `DROP SEQUENCE`；语句按**逆序**输出（先删索引/约束，再删列/表）。
- **不可逆（`reverse()` 返回 typed `EFError::Migration`，消息里列出原因）**：
  `DROP …`、`ALTER COLUMN` / `MODIFY COLUMN`、表选项变更、SQLite 表重建、`manual_action` 警告，
  以及对**已存在对象**的注释变更（旧注释值未记录）。
- 注释类语句（`COMMENT ON …` / MySQL `ALTER TABLE … COMMENT = …`）在反向计划中省略：它们只出现在计划
  自己创建的表/列上，随对象一起消失。
- 实现按语句形状分类（语句由框架自己的 DDL 生成器产生，形状封闭），不修改 `MigrationDiff` 的公开字段，
  因此 2.4.0 是纯加法（不破坏结构体字面量构造）。
- `reverse()` 只保证「把本次加的加回来」，不处理库中已有但模型缺失的对象（这些仍由 `skipped_removal`
  警告报告、不会被删除）。


## 6. 最小验收

```bash
cargo test -p rust-ef --all-features --test migration_automation_tests
```

覆盖：

- 加列（默认值 + 可空自定义类型）→ 生成 `ALTER TABLE` → 应用后旧行取默认值；
- 迁移脚本失败在 SQLite 上原子回滚；
- `DbContext::migrate` 首次应用返回 1、重复执行返回 0。

## 红队审查记录（PostgreSQL 真库验证，2026-12-18）

> 本轮在远程 PostgreSQL 16.15 上补齐 E-02（迁移并发互斥锁）与 E-06（瞬时错误分类 / 有界重试）的真库证据。
> 连接串只经环境变量 `RUST_EF_PG_URL` 注入进程，不写入日志、文件、commit 或测试输出；未设置该变量时全部 PG 真库用例自动 skip，CI 不受影响。

### 已验证的风险点与默认行为

- **并发互斥**：两实例在同一库并发 `apply` 同一条迁移，history 仅记录 1 行，迁移表仅创建一次；
  用例结束后新连接能立即抢到咨询锁，证明锁未泄漏回连接池。
- **超时不冒充完成**：持锁者未释放时，竞争者在短超时后返回 `EFError::Migration`（待执行状态），
  不会在旧 schema 上误报成功；待迁移在竞争者等待期间被另一方记录后，再次获取锁则按已完成跳过。
- **唯一冲突分类**：重复唯一键落库映射为 `EFError::UniqueViolation`（SQLSTATE 23505），
  携带约束名与表名；判为**非瞬时**，经 `AppError` 映射为 409。
- **瞬时条件**：真实两事务相反加锁顺序触发死锁，服务端返回 `40P01`，分类为瞬时；
  行锁等待超时返回 `55P03`（`lock_not_available`），分类为瞬时；`retry_transient` 在
  持锁方释放后有界重试成功。重试只应作用于**幂等**操作（见错误模块文档）。
- **事务 / DDL 原子性**：PostgreSQL 整条迁移脚本（含 history 行）在单事务内执行，任意语句失败整体回滚。

### 本轮发现的缺陷与修复

- **`55P03` 漏判瞬时**：此前瞬时谓词只覆盖 SQLSTATE `08/40/57P0*` 与 MySQL `1205/1213`，
  PG 行/咨询锁等待超时（`55P03`）被当成非瞬时，与 MySQL 语义不一致。已把 `55P03` 纳入瞬时分类，
  并补离线断言。
- **历史表引导并发竞态**：全新库上两个实例并发首次引导时，`CREATE TABLE IF NOT EXISTS
  "__ef_migrations_history"` 可能在 `pg_type` 复合类型唯一索引上撞 23505（落选事务看不到对方
  已提交的建表）。引擎对 PostgreSQL 的该类唯一冲突做一次有界重试；重试时胜者已提交，第二条
  建表为 no-op。非 PG 方言与非唯一冲突仍按原路径抛出。

### 残留风险 / 本轮未验证

- **TLS / sslmode**：服务器侧 SSL 配置本轮未核查；`new_insecure()` 走明文，仅用于本地/测试，
  生产应保留默认 TLS。连接串中的 `sslmode=verify-ca/verify-full` 由 provider 在解析前剥离。
- **SERIALIZABLE 写冲突**：隔离级别可设为 `Serializable`，其 `40001` 序列化失败已被 SQLSTATE
  `40` 类瞬时覆盖，但本轮未构造该隔离级别下的真库用例。
- **第三方 provider**：未实现 `IMigrationLock` 端口的 provider 回退无锁执行路径；多实例并发
  部署需在外部保障串行化，或自行实现锁端口。
- **咨询锁键派生**：锁名经 FNV-1a 64 位哈希派生为 bigint；理论哈希碰撞概率可忽略，本轮未做
  异名同键冲突验证。
- **测试隔离**：真库用例只操作 `ef_pg_*` 前缀的测试表与 `it_pg_*` 前缀的 history 行，
  清理时不 DROP 非本测试创建的对象；既有业务表与历史行保持不动。
