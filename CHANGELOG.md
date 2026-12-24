# Changelog

All notable changes to **rust-ef** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

> 注：IDbContext trait 已在后续版本中移除，本文档中相关内容仅作历史记录。

---

## [2.14.0] — 2026-12-24 — 每 DbContext 查询计数（R3 剩余缺口）

> 一句话：池级 `slow_query_total` 只能看超阈值的慢查询，无法回答"这个接口发出了几条读、几条写"。本版本在 `DbContext` 上补齐按上下文分离读/写语句的计数器，供请求级查询预算与 N+1 回归断言使用；不新增异步观察端口，不触碰共享 provider 的池指标。

#### English

##### Added

- **Per-`DbContext` query statement counters.** `DbContext::query_stats(&self) -> QueryStats` returns a snapshot that separates reads from writes: `select_count` counts `IAsyncConnection::query` calls (ORM reads, including `include` / navigation batch loads and internal readback SELECTs); `execute_count` counts `execute` calls (INSERT / UPDATE / DELETE and bulk DML). `reset_query_stats(&mut self)` resets both counters, intended for tests and benchmarks.
- **Session-level aggregation.** The counters live on the `Session` owned by one `DbContext`. Every connection handed out by `Session::get_connection` — the transaction `SessionConnection` and the pooled out-of-transaction connection — shares one `Arc<AtomicU64>` pair; `SessionProvider::get_connection` routes through the same path. Begin / commit / rollback / savepoint / isolation control statements and migration DDL are not counted.
- **Independent of tracing and pool metrics.** The counters are relaxed `AtomicU64` increments: no heap allocation, logging, `Vec`, or string on the hot path, and they compile and run with or without the `tracing` feature. They do not reuse the provider's `PoolMetricsRecorder` and do not feed `PoolMetricsSnapshot` (e.g. `slow_query_total`). `QueryStats` is `Copy` / `Debug` / `PartialEq` / `Eq` / `Default` with public `select_count` / `execute_count` fields, re-exported from `rust_ef::observability` and the prelude.
- **Provider bookkeeping stays out of the counters.** Migration DDL, seed data and migration-history probes are issued through the session's raw write provider, so `ensure_created` / `bootstrap` / `apply_pending` / `ensure_deleted` never add to request-level counters. `SessionProvider::pool_metrics()` now forwards the underlying provider snapshot, keeping pool metrics observable through `ctx.provider()` without the counters writing to them. Covered paths: ORM reads, `include` batch loads, raw SQL reads (`sql_query` / `sql_query_rows`), `save_changes`, `execute_update` / `execute_delete`, batch INSERT, transaction commit and rollback, and concurrent contexts.

##### Compatibility

- Purely additive: no existing public struct gains a field and no enum gains a variant; existing `match` expressions and default behavior are unchanged. The wrapper fully delegates the `IAsyncConnection` surface — including the tracing-gated `set_slow_query_threshold`, `discard`, migration lock, and DDL methods — so the three providers keep identical behavior.

#### 简体中文

##### 新增

- **每 `DbContext` 查询语句计数**：`DbContext::query_stats(&self) -> QueryStats` 返回只读/写分离的快照。`select_count` 统计 `IAsyncConnection::query` 调用次数（ORM 读取，含 `include` / 导航批量加载与内部回填 SELECT）；`execute_count` 统计 `execute` 调用次数（INSERT / UPDATE / DELETE 与批量 DML）。`reset_query_stats(&mut self)` 重置两个计数器，供测试与基准使用。
- **会话层汇聚**：计数器挂在单个 `DbContext` 持有的 `Session` 上。`Session::get_connection` 发出的每条连接——事务内 `SessionConnection` 与事务外池连接——共享同一对 `Arc<AtomicU64>`；`SessionProvider::get_connection` 走同一路径。`begin` / `commit` / `rollback` / savepoint / 隔离级别等控制语句与迁移 DDL 不计入。
- **独立于 tracing 与池指标**：计数为 Relaxed `AtomicU64` 递增，热路径无堆分配、无日志、无 `Vec`、无字符串；编译与运行均不依赖 `tracing` feature。不复用 provider 的 `PoolMetricsRecorder`，不写入 `PoolMetricsSnapshot`（如 `slow_query_total`）。`QueryStats` 为 `Copy` / `Debug` / `PartialEq` / `Eq` / `Default`，公开 `select_count` / `execute_count` 字段，并从 `rust_ef::observability` 与 prelude 导出。
- **provider 簿记语句不计入请求计数**：迁移 DDL、种子数据与迁移历史探测经会话的原始写 provider 执行，`ensure_created` / `bootstrap` / `apply_pending` / `ensure_deleted` 不会增加请求级计数器。`SessionProvider::pool_metrics()` 现在转发底层 provider 快照，`ctx.provider()` 可观测池指标且计数器不会写入其中。已覆盖路径：ORM 读取、`include` 批量加载、raw SQL 读取（`sql_query` / `sql_query_rows`）、`save_changes`、`execute_update` / `execute_delete`、批量 INSERT、事务提交与回滚、并发上下文。

##### 兼容性

- 纯增量：既有公开结构体不加字段、枚举不加变体；既有 `match` 与默认行为不变。包装层完整委托 `IAsyncConnection` 全部方法（含 tracing feature 门控的 `set_slow_query_threshold`、`discard`、迁移锁与 DDL 方法），三个 provider 行为保持一致。

---

## [2.13.0] — 2026-12-18 — 迁移生产化：连接池/指标、模型分区、迁移门控与并发锁

> 一句话：统一各 provider 的连接池配置旋钮，补齐低基数池指标与慢查询脱敏；打通共享表白名单的自动推导，并把启动门控的最小版本从等值匹配修正为语义化版本比较。未启用新能力时既有行为保持不变，公开结构体不加字段、枚举不加变体，不新增依赖/传输。

### Added

- **统一连接池配置与指标（E-05，R-14）**
  - `observability::PoolOptions`：`max_connections` / `min_connections` / `acquire_timeout` / `idle_timeout` / `max_lifetime` / `test_before_acquire`，缺省对齐旧行为；MySQL / PostgreSQL / SQLite 各自映射到驱动池构建器，不支持的旋钮被驱动忽略。
  - `observability::PoolMetricsSnapshot` / `PoolMetricsRecorder` / `AcquireOutcome` / `IPoolMetrics` / `NoopPoolMetrics`：`active` / `idle` / `waiting` / 获取次数 / 超时 / 失败 / 慢查询计数 / 末次获取延迟；标签只含静态 provider 名，保证低基数；未注入端口时默认 no-op。
  - `IDatabaseProvider::pool_metrics()`：默认返回 `None`，有池 provider 输出当前快照；provider 构建完成后输出一条 `info` 启动摘要（provider、上限、活动、空闲、等待）。
  - 慢查询经 `QueryGuard` 计时计数；日志中的字符串字面量替换为 `?`，超长截断 200 字符并追加 `…`，避免绑定值泄露。
- **共享表白名单自动推导（E-01 遗留）**
  - 实体 `#[shared]` 属性登记到保留上下文键 `shared`；`derive_shared_tables` / `derive_shared_tables_from_registrations` 从共享实体推导跨模型白名单，新增 `validate_partition_references_auto` / `require_partition_isolated_auto`，调用方不再手工传表名。原有显式白名单入口保留兼容。
- **min_version 版本比较（E-04 遗留）**
  - `migration::parse_version` / `compare_version` / `min_version_satisfied`：semver-like 解析与区间比较（`v` 前缀忽略、分量补零、正式 > 预发布、`+` 构建元数据忽略）；请求版本可解析时，已应用版本不可解析跳过且不误判满足；请求值不可解析时回退旧的等值匹配；空版本永不满足。

### Fixed

- **PostgreSQL 混合类型批量 UPDATE**：`SET col = CASE pk WHEN $1 THEN $2 END` 会把数值参数推断为 `text`（SQLSTATE 42804）。新增加性 `ISqlGenerator::supports_batch_update()`（默认 `true`），`PostgresSqlGenerator` 覆写为 `false` 并回退逐行 `UPDATE`；由 rust-webx outbox/inbox 真库生命周期测试验证。

### 兼容性

- 公开 API 只加不改：未给既有公开结构体加字段、未给既有公开枚举加变体；新增类型与方法均为增量，既有 `match` 与默认迁移/启动/池行为不变。
- 未配置池上限、未接入指标端口、未标记共享实体时，既有获取连接、迁移门控与分区校验路径行为保持原样。

---

## [2.12.0] — 2026-12-16 — 启动建表一步到位：`bootstrap()` 幂等

> 一句话：下游把 `bootstrap()` 放进服务启动路径后发现重复调用会报 "table already exists"，
> 只能在业务里加哨兵表判断是否已初始化（模型新增表/索引后哨兵会漏建）。2.12 让
> `bootstrap()` 先内省再只建缺失对象，启动时无条件调用即可。

### Changed

- **`DbContext::bootstrap()` / `MigrationEngine::bootstrap()` / `bootstrap_with_seed()` 幂等**：
  执行前内省当前库，按对象（表、单列索引、声明索引、外键、CHECK）过滤已存在的项，只对缺失对象生成并执行 DDL。
  - 新库：一次调用建全量 schema（表 + 索引 + 外键）并插入 `has_data` 种子；
  - 重启：已存在的表与数据保持不变，重复调用为 no-op；无需业务维护哨兵表/安装标记表；
  - 模型后续新增实体/索引：下次启动自动补齐；
  - 已有表的列结构不会被修改（升级仍走 `migrate` / 迁移引擎）；
  - 未实现 `introspect` 的第三方 provider 回退到旧的"空库严格建表"行为。
- 文档：`migrations-seed.md` / `ensure-created-deleted.md` 更新幂等语义。

### Fixed

- **空模型报错不再建议无效的 `discover_entities()`**（该方法已是 no-op）：改为说明实体按链接期发现，
  并给出集成测试只建库、不引用实体 crate 时的处理方式（`use <entity_crate> as _;` 或 `ctx.set::<T>()`）。
- 文档：`auto-registration.md` 补充"只建库的集成测试不引用实体 crate 时注册表为空"的说明。

---

### 模型分区、在线迁移风险、启动门控与 UoW 钩子（E-01 / E-03 / E-04 / E-07）

> 一句话：拆分服务后需要按域隔离模型、在上线前识别高风险 DDL、启动时按迁移版本/漂移控制就绪，并让"业务写 + outbox 入队 + inbox 标记"落在同一事务。本次在 rust-ef core 与 CLI 补齐增量公开 API；未启用新能力时既有迁移/启动行为保持不变，公开结构体不加字段、枚举不加变体。

### Added

- **命名模型分区与按服务迁移（E-01，R-04）**
  - `model_partition` 模块：按 `#[context(key)]` 归属把实体归入命名服务模型（`ServiceModel`）；跨模型的外键/导航引用在构建/校验期汇总为 `EFError::ModelValidation`，提示改为外部 ID 列；声明为共享表（读模型/种子表）的实体可被其他模型引用。
  - `require_partition_isolated` / `validate_partition_references` / `build_models` / `metas_for_model` / `ModelEntry` 公开入口；`SharedModel` 跨边界引用白名单由调用方按配置传入。
  - CLI：`migration add --model <center|im|agg>` 按域解析模型快照路径；`migration ddl --model` 标注所属模型；`migration drift-check` 复用现有 snapshot/diff 对活库做只读漂移检查，存在漂移时以非零退出码返回。
- **在线迁移阶段与风险（E-03，R-04）**
  - `MigrationPhase`（`expand` / `migrate` / `contract`）标注计划条目；`MigrationRisk` / `RiskKind` / `RiskSeverity` 静态风险分类。
  - 静态启发式识别：带默认值/非空的加列、DROP 对象、缺索引外键、表锁 DDL、列类型改写、MySQL 隐式提交；不解析完整 SQL、不估算表规模，风险项为人工复核提示而非安全性证明。
  - CLI `migration apply --plan` 输出分类计划与风险报告（不执行）；高风险项默认拒绝，`--allow-risky` 显式放行。
- **启动迁移门控（E-04，R-04、R-11）**
  - `MigrationGate` / `MigrationGateConfig` / `MigrationGateReport` 与 `IReadinessProbe` 端口：校验最小已应用迁移版本、按快照内省比对活库漂移；门控只读、不自动应用 diff；未达标时就绪为 false，存活探针不受影响。
  - rust-ef 不硬依赖 Web 框架：`IReadinessProbe` 为可注入评估端口，宿主侧适配器映射到 Web 就绪贡献者；CLI `migration gate` 可直接评估并以非零退出码反映未就绪。
- **事务 UnitOfWork 钩子（E-07，R-05、R-14）**
  - `TxnHookRegistry` / `IUnitOfWork` / `TxnHook`：事务提交成功后跑 after-commit 钩子（如 outbox 发布），回滚后跑 after-rollback 钩子；`DbContext::on_committed` / `on_rollback` / `register_after_commit` / `register_after_rollback` 公开注册点。
  - 业务写、outbox 入队、inbox 标记通过同一上下文/同一事务提交；钩子在事务已决后执行，不在钩子内写库。消息/表结构归 W-15 outbox-ef 适配器，本路不修改 rust-webx。

### 兼容性

- 公开 API 只加不改：未给既有公开结构体加字段、未给既有公开枚举加变体；新增类型与方法均为增量，既有 `match` 与默认迁移/启动行为不变。
- 门控与风险分析均为只读/纯计算；未配置最小版本、未传快照、未启用 `--plan`/`--allow-risky` 时，既有 `apply`/`migrate` 路径行为保持原样。

---

### 迁移并发互斥锁 + 瞬时错误分类与有界重试（E-02 / E-06）

> 一句话：多实例同时启动时 schema 升级可能互相踩锁（DDL 冲突、history 竞态），临时连接
> 失败也缺少稳定的重试分类。本次补上迁移咨询锁端口与方言实现、稳定的瞬时错误判定和
> 有界重试助手；全部为增量公开 API，不破坏既有匹配与语义。

### Added

- **迁移并发互斥锁（E-02）**
  - 核心端口 `IMigrationLock` 与 `MigrationLockOptions`：`apply` / `apply_pending`
    默认持锁；CLI `migration apply --no-lock` 仅测试/本地开发使用。
  - MySQL `GET_LOCK(name, timeout)` / `RELEASE_LOCK(name)`，锁绑定在 provider 持有的
    同一连接上，断连自动释放；PostgreSQL `pg_try_advisory_lock` /
    `pg_advisory_unlock`（FNV-1a 64 位键）；SQLite 自身文件锁串行化写，端口为空实现。
  - 等待超时不再无条件视为完成：锁获取失败时在**同一持锁连接**上重读 history，
    仅当本次迁移（或整批）已记录才跳过；仍待执行则返回 `EFError::Migration`，
    避免实例在未迁移的 schema 上误报成功。整批迁移只取一次锁，DDL 与 history 的
    读写都在持锁连接上进行（连接池上限为 1 也不会因再借连接而死锁）；任何错误路径
    都释放锁，释放失败则丢弃（关闭）该连接以释放服务端会话锁。
  - MySQL `GET_LOCK` 超时按整秒传递（服务端会截断小数）：不足 1 秒的等待向上取整，
    不会退化为立即超时；`RELEASE_LOCK` 返回未持有时视为释放失败。
  - `apply_pending_with_options` 禁用锁时真正走无锁路径（不再逐条回落到默认加锁的
    `apply`）。
  - 锁端口经 `IAsyncConnection::as_migration_lock()` 暴露，默认 `None`，第三方 provider
    不受影响；MySQL DDL 经 `execute_ddl()` 文本协议在持锁连接上执行。
- **瞬时错误分类与有界重试（E-06）**
  - `EFError::is_transient()`：稳定分类 MySQL `1205/1213`、连接重置、SQLSTATE
    `08/40/57P0*`、PostgreSQL `55P03`（`lock_not_available`，行/咨询锁等待超时，与
    MySQL `1205` 同义）与 `40P01`（死锁）、SQLite busy/locked；唯一键冲突、校验、
    配置、类型转换、语句语法等判为非瞬时。
  - `RetryPolicy`（`no_retry` / `constant` / `exponential`，默认不重试）与
    `retry_transient(op, policy)`：仅重试瞬时错误，尝试次数与退避有界，非瞬时错误立即
    返回。
  - `UniqueViolation` 类型化冲突（既有变体，本次随分类核对并补充离线覆盖）。
- **真实 MySQL 集成测试**（`crates/core/tests/mysql_migration_lock_tests.rs`，需
  `RUST_EF_MYSQL_URL`，未设置时跳过）：同连接绑定/等待超时/释放与断开释放、两实例并发
  `apply` 恰执行一次且不泄漏池内锁、等待超时（待执行报错 / 已完成跳过）、真实
  `UniqueViolation`、真实 InnoDB 1205 锁等待超时的 `is_transient()` 与 `retry_transient` 重试。
- **真实 PostgreSQL 集成测试**（`crates/core/tests/postgres_migration_lock_tests.rs`，需
  `RUST_EF_PG_URL`，未设置时跳过）：咨询锁同连接绑定/等待超时/释放与断连释放、两实例并发
  `apply` 恰执行一次且不泄漏池内锁、等待超时（待执行报错 / 已完成跳过）、真实
  `UniqueViolation`（23505，约束名 + 表名）、真实死锁 `40P01` 判为瞬时、真实行锁等待
  超时 `55P03` 判为瞬时并由 `retry_transient` 有界重试成功。

### Fixed

- **PG 历史表引导并发竞态**：全新库上两个实例并发首次 `apply` 时，`CREATE TABLE IF NOT
  EXISTS "__ef_migrations_history"` 可能在 `pg_type` 复合类型唯一索引上撞 23505（落选事务
  看不到对方已提交的建表）。`ensure_history_table` 对 PostgreSQL 的该类唯一冲突做一次
  有界重试：重试时建表已由胜者提交，第二条 `CREATE IF NOT EXISTS` 为 no-op；非 PG 与非
  唯一冲突仍按原路径抛出。

### 兼容性

- 公开 API 只加不改：`EFError` 未新增/删除变体；`IAsyncConnection` 新方法均带默认实现；
  新增类型/方法均为增量，既有 `match` 与语义不受影响。

---

### CI：同级 `rust-dix` 检出（无 crate 变更）

> 一句话：`crates/core` 用 `path = "../rust-dix/crates/core"` 引用兄弟仓库，而 CI 只
> checkout 了 rust-ef 自己——所以自 rust-dix 拆仓起，**每一个** job 都在
> `cargo metadata` 阶段以 `failed to load manifest for dependency rust-core` 失败，
> `v2.11.0` 的发布流水线也因此没跑到 publish（crate 是手工按依赖序发布的）。

### Fixed（CI）

- 新增组合 action `.github/actions/prepare-siblings`：把
  `Rust-Framework/rust-dix` clone 到 `$GITHUB_WORKSPACE` 的同级目录（即
  `../rust-dix`），并在 `rust-core` 版本落到 `0.1.x` 之外时直接报错。`ci.yml` 的
  8 个 job 与 `publish.yml` 的 4 个 job 都在 `actions/checkout` 之后调用它。
- 格式门禁改为只检查本仓 crate（`cargo metadata --no-deps` 的包名逐个 `-p`）：
  `cargo fmt --all` 会连带格式化 `../rust-dix`，用兄弟仓库的格式偏差卡本仓 CI 是错的。
- `cargo-semver-checks` 在 CI 里固定为 `0.52.0`：门禁一旦跑起来，0.51 → 0.52 新增的
  `enum_variant_added` 立刻把 2.7–2.9 期间给 `BoolExpr` 加变体（`Filter` / `Raw` /
  `Exists` / `InSubquery` …）判为 major 破坏——这是 2.9.0 已文档化的同一处破坏（该枚举
  正是为此在 2.9.0 标了 `#[non_exhaustive]`），不是 2.11 的回归。已在
  `[workspace.metadata.cargo-semver-checks.lints]` 追加该 lint 并写明理由；固定版本是为了
  让门禁的 lint 集合不再随工具升级而静默变化。
- `docs/RELEASE.md` 补上"`rust-dix` 必须同级"的前置条件与新的 fmt 命令。

---

## [2.11.0] — 2026-12-15 — 运行时标识符统一加引号（保留字表名/列名可用）

> 一句话：2.10 的 DDL 与写路径给标识符加了引号，运行时的 `FROM` / `JOIN` /
> `WHERE` / `GROUP BY` / `ORDER BY` 却没有。于是 `user`、`grant`、`order` 这类
> PostgreSQL 保留字……建得出来、读不出来，下游只能把物理表名改成 `identity_user` /
> `access_grant`。这是框架缺陷，2.11 从根上修掉，并把"引用"收敛成一条规则。

### Fixed（框架缺陷）

- **运行期标识符全部走 `quote_identifier`**：基表 `FROM`、`JOIN` 的表名与 `ON`
  两侧的表/列、`SELECT` 投影列与别名、聚合列、`GROUP BY`、`ORDER BY`、`WHERE`
  列。此前只有 DDL、写路径、CTE 名与子查询引用加引号，基表与列名裸输出，撞上
  保留字即不可用；混合大小写名则会"建表成功、查询失败"。
- **写路径的同类空档一并补齐**：批量 `UPDATE`（`ExecuteUpdateBuilder`）的表名与
  `SET` 列名、批量 `DELETE` 的 `DELETE FROM`、保存管线自建的 PK 回填 / 置 NULL /
  级联 `DELETE`、M2M 关联行 `INSERT`。只修读路径会让"表名叫 `user`"只对读成立、
  对写/删/级联不成立，比不改更难排查。
- **占位符方言化**：上述自建语句此前硬编码 `?`，在 PostgreSQL（要求 `$n`）上必然
  失败；现在与 SQL 文本同源生成。
- **DDL 转义补齐**：`MigrationDialect::quote` 原先不转义内嵌引号，而
  `quote_identifier` 转义；两者现在共用同一条规则。

### Changed

- 新增 `provider::QuoteStyle`（`ANSI` / `MYSQL`）：切开限定名、加倍内嵌定界符的
  算法只有一份，方言差异只剩"用哪对定界符"。
- `ISqlGenerator::quote_identifier` 由必需方法变为默认方法，新增
  `quote_style()`（默认 ANSI）。PG/SQLite 不再各写一份引用代码，MySQL 只声明反引号。
- `MigrationDialect` 新增 `quote_style()`；迁移仍不依赖 `ISqlGenerator`，离线生成
  脚本的能力不变。
- 删除 `JoinSpec::left_table_is_cte`：所有标识符都引用之后，CTE 引用与基表引用渲染
  完全一致，2.9 遗留的"同一类标识符两种行为"分支消失。
- `group_by`（`QueryBuilder` 与 `SelectQueryBuilder`）补上
  `debug_assert_identifier_columns`：它是最后一个没有断言"入参是标识符"的运行期入口。
- `QuoteStyle` 在 debug 构建拒绝"已被引号包裹"的入参（`"""user"""` 会指向另一个
  关系），把 2.10 时代的手工加引号绕过暴露在开发期。

### Removed（BREAKING）

- `ISqlGenerator::select()`：全仓零调用，却是第二套"看起来正确"的 SELECT 组装
  逻辑，留着就会再次与查询编译器漂移。读懂 `to_sql()` 即可，无需它。
- `cascade::m2m_insert_sql` 新增 `gen: &dyn ISqlGenerator` 首参（此前裸拼标识符与
  `?` 占位符）。

### Migration

- `to_sql()` 的输出文本带引号；依赖 SQL 文本断言的测试与日志匹配需同步（执行语义
  不变，见 `docs/v2.11-migration-guide.md`）。
- 不要再给传给运行期 API 的标识符手工加引号（debug 构建会断言拒绝）。
- SQLite 的 DQS 例外：加了引号的列名写错会退化成字符串常量而不是报错，靠
  `debug_assert_identifier` 与"标识符只来自代码常量"的既有约束兜底。

### 顺带修复

- `dbcontext_options_service_tests` 对齐 rust-dix 1.2：`IServiceResolverExt::resolve_arc`
  已改名为 `resolve`，此前该测试目标在 rust-dix ≥ 1.2 下无法编译。

## [2.10.0] — 2026-12-03 — 命名简化（order_by_field → order_by）

> 注意：本次为破坏性改名（移除旧名 `order_by_field` 等）。按 SemVer 建议主版本升级；
> 本项目按维护者决定采用 minor 版本。依赖 `rust-ef = "2.9"` 的项目在 `cargo update`
> 升到 2.10 后，需将 `order_by_field*` 调用改为 `order_by*` / `then_by*`。

### Changed（BREAKING）
- `QueryBuilder` 类型化排序方法去掉冗余的 `_field` 后缀：
  - `order_by_field` → `order_by`
  - `order_by_field_desc` → `order_by_desc`
  - `then_by_field` → `then_by`
  - `then_by_field_desc` → `then_by_desc`
- 全部调用点、宏展开、文档、测试与示例已同步。类型安全仍来自 `Field<T, V>` 参数签名（`Sortable` 约束不变）。
- 保留 `order_by_raw` / `order_by_desc_raw`：`linq!` 宏依赖其 unchecked 能力，用于聚合别名与表达式排序，属功能需求而非兼容别名。

### Not changed（核实为必要语义，非冗余）
- `get_owned` / `get_async` / `get_keyed` 等后缀表达所有权、异步与键控语义。
- `to_list_rows` / `select_items` 的 `rows` / `items` 表示不同返回形态。
- `public_detail()` 为跨 crate 的客户端可见文本安全契约，非简单别名。

## [2.9.1] — 2026-11-24 — 下游反馈修复：驱动错误分类、事务错误映射、upsert 增量、Predicate 集合种子

> **English** · **简体中文**
>
> Maintenance release for the rust-xazgo stack (pairs with rust-webx 2.9.1). It closes the
> rust-ef items reported by RXStudio: provider/transport failures no longer collapse into
> `EFError::Query` (which a Web boundary maps to `400`), `use_transaction` can now compose with an
> application error type without making rust-ef depend on rust-webx, counter rows get a single-
> statement atomic upsert-increment, and the host can share one `Arc<DbContextOptions>` with durable
> components such as `EfIdempotencyStore`. One small breaking rename is included: the unchecked
> string ordering entries `order_by`/`order_by_desc` are now `order_by_raw`/`order_by_desc_raw`, and
> the typed `order_by*` methods are the primary ordering API. No public type was removed;
> `ISqlGenerator` only gains a default method.

#### English

##### Added

- **Driver-error classification in every provider.** PostgreSQL, MySQL and SQLite now map transport/
  connection failures (closed connection, I/O, TLS, protocol, pool timeout/closed, worker crash,
  SQLite `busy`/`locked`/`io`/`cannot open`/`disk full`) to `EFError::Connection`, and value
  encoding/decoding failures (`WrongType`/`WasNull`, `ColumnDecode`/`Decode`/`Encode`/`TypeNotFound`,
  SQLite conversion/range/UTF-8) to `EFError::TypeConversion`. `Query` is reserved for statement
  generation and projection-shape failures. Unique violations stay `UniqueViolation`. Before this
  release a lost connection reached a Web boundary as a non-retryable `400`; it is now a retryable
  `503`. The remaining `Query` bucket (PostgreSQL's private error `Kind`, SQLite code 1) is
  documented in the provider modules instead of being guessed.
- **`use_transaction_generic` / `use_transaction_map_err`.** The transaction closure no longer has
  to return `EFResult`: a generic entry accepts `Result<T, E>` where `E: From<EFError>`, and the
  `map_err` variant accepts a mapper for callers whose error type does not implement `From` (the
  2.x Web adapter: `use_transaction_map_err(webx_ef::map_ef_error, ..)`). Transaction start/commit
  failures go through the mapper; a closure `Err` is rolled back and returned verbatim. rust-ef
  still does not depend on rust-webx.
- **`DbContext::upsert_increment(entity, increment_columns)`.** Extends the existing upsert path
  with one semantic switch: on conflict, the listed columns are incremented from the inserted row
  (`c = c + EXCLUDED.c`, MySQL `VALUES(c)`) while the other non-key columns keep plain-upsert
  overwrite semantics. One statement, one bind per value, no read-modify-write. Model the counter
  row with a composite primary key (e.g. `(tenant_id, metric)`); the conflict target is the primary
  key, as for `upsert`.
- **Typed column handles (`Field<E, V>`)** — `#[derive(EntityType)]` now emits one `Field`
  constant per persisted scalar field, named after the Rust field and carrying the physical
  column name (`Order::created_at`, including `#[column("legacy")]` renames). `QueryBuilder` gains
  `order_by` / `order_by_desc` / `then_by` / `then_by_desc`, so ordering can
  be written without a string:
  `query.order_by(Order::created_at).then_by_desc(Order::id)`. The constructor is
  doc-hidden; typos and renamed fields now fail at compile time. `order_by*` requires
  `Sortable`: implemented for integers/floats/bool/char/String, `Option<T: Sortable>`, and the
  feature-gated `chrono`/`uuid`/`decimal` types; blobs (`Vec<u8>`) and JSON values are rejected at
  compile time (a `compile_fail` doc test covers it). 2.9.1 removes the ambiguous string entry: the
  string ordering methods are now explicitly `order_by_raw` / `order_by_desc_raw` (the unchecked
  entry used by `linq!` expansion and projection-alias ordering), while `order_by*` is the
  primary ordering API. `column!` keeps returning `&str`.
- **`impl From<EFError> for rust_core::AppError`.** The persistence boundary now converts into
  the shared carrier without a Web adapter: business errors (`NotFound`/`ModelValidation`/
  `ConcurrencyConflict`) keep their message; driver-derived payloads (`Query`/`TypeConversion`/
  `UniqueViolation`) get fixed client text and leave SQL/column/constraint details in the operator
  detail; transient conditions (`Connection`/`Transaction`, and `Database` with SQLSTATE 08/40/
  57P0x, MySQL 1205/1213 or SQLite busy/locked) become a retryable `503`; everything else is a
  hidden `500`. `database_error_is_transient` is exported as the single classification source.
- **`add_dbcontext` publishes its `Arc<DbContextOptions>` as a DI singleton**, and
  `add_dbcontext_with_options(options)` is the low-level entry for hosts that build the options
  themselves. Durable components (`rust-webx-ef::idempotency::EfIdempotencyStore`, outbox
  dispatchers, background workers) can resolve the same options — same provider/pool and metadata
  cache — instead of building a second options instance.
- **`QueryBuilder::to_page(&PagedRequest) -> EFResult<PagedResult<T>>`** — the offset-pagination
  terminal returns the `rust_core::PagedResult` envelope **directly** (there is no tuple variant
  and no `count: bool` switch). The result fields are inlined on the page structure (there is no
  nested `operation`): `{success,status,message,items,total}`, defaulting to
  `success=true/status=0/message="ok"`, with `with_status`/`with_message` overrides on the
  endpoint. It runs `COUNT(*)` on a clone with
  `ORDER BY`/`skip`/`take` removed (same FROM/JOIN/WHERE, so the total matches the page filter) and
  then fetches `skip(offset).take(page_size)`. `QueryBuilder` now implements `Clone` manually so
  forking a builder no longer requires `T: Clone`. Requires `rust-core` (publish it first); returned
  entities are mapped to DTOs with `PagedResult::map_items`. The `count` and page statements are not
  one snapshot; wrap the call in a transaction when the two must agree under concurrent writes.
- **`DbContext::edit(entity, f)`** — the "load detached → modify → save" path without the
  attach-ordering footgun. `edit` attaches the entity (capturing the original snapshot), then
  applies `f` to the **tracked** copy, so a following `detect_changes()` marks only the columns
  `f` changed and `save_changes()` UPDATEd only those columns. It neither saves nor detects on its
  own, keeping the caller's transaction boundary. If a row with the same key is already tracked,
  the closure runs on the tracked instance and no second tracker entry is created.

##### Changed

- The provider error tables above change the `EFError` variant returned for driver-local failures;
  the Web mapping is documented in `rust-webx-ef` and the migration is source-compatible (code that
  matched `EFError::Query` for a connection loss should now handle the retryable `Connection`).
- `docs/rust-ef/08-bulk-operations/execute-update.md` now documents the DML/`ChangeTracker` state
  machine (DML bypasses the tracker, uses the active transaction implicitly, and needs
  `clear_tracking()` before a retry after a unique violation); `manual-transactions.md` documents
  `use_transaction_map_err` for downstream error types.
- `PagedResult` follows rust-core 0.1's flattened contract: the outcome fields
  (`success`/`status`/`message`) are inlined on the page structure, with no nested `operation`.

#### 简体中文

##### 新增

- **所有 provider 的驱动错误分类**：PostgreSQL/MySQL/SQLite 把传输/连接失败（连接关闭、I/O、
  TLS、协议、池超时/关闭、worker 崩溃、SQLite `busy`/`locked`/`io`/`cannot open`/`disk full`）
  归 `EFError::Connection`，把值编码/解码失败归 `EFError::TypeConversion`；`Query` 只留给语句生成
  与投影形状错误，唯一约束仍提升为 `UniqueViolation`。修复前"查询途中断线"到 Web 边界是不可重试
  的 `400`，现在是可重试 `503`；剩余 `Query` 桶（PostgreSQL 私有 `Kind`、SQLite code 1）在
  provider 模块文档里写明，不猜。
- **`use_transaction_generic` / `use_transaction_map_err`**：事务闭包不再必须返回 `EFResult`；
  泛型入口接受 `Result<T,E>`（`E: From<EFError>`），`map_err` 版本供不实现 `From` 的下游错误类型
  使用（2.x Web 适配层写法：`use_transaction_map_err(webx_ef::map_ef_error, ..)`）。事务
  start/commit 错误经 mapper；闭包 `Err` 先回滚再原样返回。rust-ef 仍不依赖 rust-webx。
- **`DbContext::upsert_increment(entity, increment_columns)`**：扩展现有 upsert 路径，冲突时把
  指定列按插入行做增量（`c = c + EXCLUDED.c`，MySQL `VALUES(c)`），其余非键列保持覆盖语义。
  一条语句、每个值只绑定一次、无读-改-写。计数行请用复合主键（如 `(tenant_id, metric)`）；
  冲突目标与 `upsert` 一样是主键。
- **类型化列句柄 `Field<E, V>`**：`#[derive(EntityType)]` 为每个持久化标量字段生成一个 `Field`
  常量（字段名命名，携带物理列名，`#[column("legacy")]` 改名不影响调用点），`QueryBuilder` 新增
  `order_by` / `order_by_desc` / `then_by` / `then_by_desc`：
  `query.order_by(Order::created_at).then_by_desc(Order::id)`。构造器 doc-hidden；
  拼错/改名在编译期失败。`order_by*` 要求 `Sortable`：整数/浮点/bool/char/String、
  `Option<T: Sortable>` 与 feature-gated 的 `chrono`/`uuid`/`decimal` 类型可用；blob（`Vec<u8>`）
  与 JSON 值在编译期被拒绝（`compile_fail` 文档测试覆盖）。2.9.1 已移除歧义入口：字符串排序方法
  改为显式 `order_by_raw` / `order_by_desc_raw`（不做类型校验，供 `linq!` 展开与投影别名排序使
  用），主入口是 `order_by*`；`column!` 仍返回 `&str`。
- **`impl From<EFError> for rust_core::AppError`**：持久层边界直接转成共享载体，不再需要 Web
  适配层。业务错误（`NotFound`/`ModelValidation`/`ConcurrencyConflict`）保留文案；驱动派生载荷
  （`Query`/`TypeConversion`/`UniqueViolation`）用固定客户端文案，SQL/列/约束名只进 operator
  detail；瞬态条件（`Connection`/`Transaction`，以及 SQLSTATE 08/40/57P0x、MySQL 1205/1213、
  SQLite busy/locked 的 `Database`）→ 可重试 503；其余 → 隐藏 500。
  `database_error_is_transient` 作为唯一分类入口导出。
- **`add_dbcontext` 把构建出的 `Arc<DbContextOptions>` 发布为 DI 单例**，
  `add_dbcontext_with_options(options)` 是宿主自建 options 的低层入口。durable 组件
  （`rust-webx-ef::idempotency::EfIdempotencyStore`、outbox dispatcher、后台 worker）可以解析
  同一份 options（同一 provider/pool 与 metadata cache），不再自建第二份。
- **`QueryBuilder::to_page(&PagedRequest) -> EFResult<PagedResult<T>>`**：偏移分页终端
  **直接返回** `rust_core::PagedResult` 信封（没有 tuple 版本、没有 `count: bool` 开关）。结果
  字段直接内联在页结构上（无嵌套 `operation`）：`{success,status,message,items,total}`，默认
  `success=true/status=0/message="ok"`，端点可用 `with_status`/`with_message` 覆盖。它先在
  克隆上清掉 `ORDER BY`/`skip`/`take` 再 `COUNT(*)`（FROM/JOIN/WHERE 不变，total 与列表同
  过滤），然后取 `skip(offset).take(page_size)`。`QueryBuilder` 改为手写 `Clone`，分页不再
  要求 `T: Clone`。需要先发布 `rust-core`；返回的是实体页，端点用 `PagedResult::map_items`
  映射 DTO。count 与本页不是同一快照；并发写入下需要一致时请包显式事务。
- **`DbContext::edit(entity, f)`**：消除「先改、后 attach 导致 `detect_changes()` 失效」的
  脚手架。`edit` 先 attach（拍下原始快照），再把**跟踪副本**交给 `f` 修改；之后
  `detect_changes()` 只把 `f` 改过的列标脏，`save_changes()` 也只 UPDATE 这些列。它不自动
  detect、不自动 save，事务边界仍由调用方控制。主键相同的行已在跟踪时，`f` 作用于已跟踪
  实例，不会产生第二条跟踪条目。

##### 变更

- 上述 provider 分类会改变驱动本地错误返回的 `EFError` 变体；Web 映射见 `rust-webx-ef` 文档，
  源码兼容（原来按 `EFError::Query` 处理连接断开的代码应改为处理可重试的 `Connection`）。
- `docs/rust-ef/08-bulk-operations/execute-update.md` 补「DML 与 ChangeTracker 状态机」（DML
  绕过 tracker、隐式使用活动事务、唯一冲突后重试前 `clear_tracking()`）；
  `manual-transactions.md` 补下游错误类型的 `use_transaction_map_err` 配方。
- `PagedResult` 随 rust-core 0.1 扁平化契约：结果字段（`success`/`status`/`message`）内联在页
  结构上，无嵌套 `operation`。

## [2.9.0] — 2026-11-24 — 报表查询与集合写：类型化分组聚合、表达式更新、复合 JOIN、结果行物化

> **English** · **简体中文**
>
> Minor release, released in pair with **rust-webx 2.9.0** (the two are
> version-locked for the rust-xazgo service stack; make sure both crates move
> together). Reporting queries can now be expressed end-to-end in the object
> API (GROUP BY + aggregates + `COALESCE`/`CASE` + typed rows), bulk updates can
> assign column expressions (`col = col + ?`), JOINs support composite and chained
> ON keys, and projection/raw-SQL results materialize into plain structs and tuples
> without a keyless entity.
>
> **Breaking (documented, low-impact):** direct struct-literal construction of
> `JoinSpec` and `QueryState` changed (both are now `#[non_exhaustive]`, with
> `JoinSpec::new` / `QueryState::new` as constructors), the dedicated
> `HavingExpr` and `ColumnExpr` enums were removed (HAVING is a `BoolExpr`, SET
> expressions are `SqlExpr`; both names remain as compatibility aliases), the
> deprecated `set_column_internal` alias was removed, `IRow`/`IFromRow` were
> unified, `compile_sql()` is now fallible (`EFResult<(String, Vec<DbValue>)>`)
> and `ExecuteUpdateBuilder::params()` is fallible, `QueryState::parameters` /
> `QueryState::params()` were removed (use `try_compile_with` /
> `compile_sql_with`), and CTE names/columns are now quoted in generated SQL;
> see the **Breaking** section below. All builder APIs are additive.

#### English

**Breaking**

- **`JoinSpec` fields changed and the type is now `#[non_exhaustive]`** — from
  `{ join_type, table, on_clause }` to `{ kind: JoinKind, table: String, keys: Vec<JoinKey> }`,
  constructed through the new `JoinSpec::new(kind, table, keys)` (or the builders
  below). Build joins through `QueryBuilder::{join, join_from}` (or the `linq!`
  clauses); the legacy `*_join_internal` entry points still generate
  byte-identical SQL. Code that constructed `JoinSpec` literals must adopt
  `JoinSpec::new`.
- **`QueryState` public shape changed and the type is now `#[non_exhaustive]`.**
  The SELECT-list state is now the single `SelectList` enum (public type,
  private `QueryState` field) and the struct gained two private invariant
  fields (`validation_error`, `from_changed_after_join`), so `QueryState` can
  no longer be built with a struct literal — use `QueryState::new(table)`. Removed public fields are
  replaced by accessor methods: `projected_columns` → `projected_columns()`,
  `is_count` → `is_count()`, `is_exists` → `is_exists()`, `aggregate` /
  `aggregate_column` → `aggregate()`; typed projections are read with
  `projections()` and built through the query builders (`select_items`,
  `group_by`, …). Framework terminals are unchanged.
- **`HavingExpr` / `ColumnExpr` enums removed — one expression core.**
  `HavingExpr` is now a compatibility alias for `BoolExpr`; build HAVING
  conditions with `BoolExpr::aggregate_compare(agg, column, op, value)` /
  `BoolExpr::aggregate_compare_agg(...)` (the `linq!(having ...)` macro emits
  these directly). `ColumnExpr` is an alias for `SqlExpr`; `set_column_expr`
  accepts a `SqlExpr` and validates at compile time that it uses only
  columns/literals/`+`/`-` (aggregates/`COALESCE`/`CASE` are typed
  `EFError::Configuration` errors). Code matching the removed enum variants must
  move to the `BoolExpr`/`SqlExpr` constructors. `BoolExpr` is
  `#[non_exhaustive]` and retains the `Compare { left, op, right }` variant.
- **CTE names and columns are quoted in generated SQL.** Framework-generated
  identifiers now go through `quote_identifier` uniformly (`WITH "name" (...)
  AS ...`), and a `FROM` that names a declared CTE is quoted the same way
  (`FROM "name"`); caller-supplied non-CTE FROM/table names stay code constants
  emitted as provided. SQL-shape assertions that matched `WITH name AS` or a
  CTE `FROM name` must expect the quoted form; execution is unchanged.
- **`ExecuteUpdateBuilder::set_column_internal` removed.** The alias has been
  `#[deprecated]` since 2.3.0 (“renamed to `set_column`, kept for one release”);
  use `set_column` (or `set_column_expr` for expression right-hand sides).
- **`IRow` / `IFromRow` merged.** `row::IRow` is now the single
  row-materialization trait and no longer has `IEntityType` as a supertrait, so
  entities, `#[derive(FromRow)]` structs and 1..=12 tuples all implement it
  (`from_row` is canonical, `from_values` stays as an alias). Entities get their
  impl from `#[derive(EntityType)]` (the old blanket
  `impl<T: IFromRow> IRow for T` is gone); `entity::IFromRow` remains as a
  compatibility alias (`pub use`). Code with a bare `T: IFromRow` bound that
  relied on entity members (e.g. `entity_meta()`, `from_row_named`) must add an
  explicit `T: IEntityType` bound; no longer implied are also
  `Send + Sync + 'static`.
- **`QueryState::parameters` and `QueryState::params()` removed.** The
  2.6 `pub parameters: Vec<DbValue>` field and the `params()` accessor are gone
  (in 2.6 `params()` returned WHERE + HAVING values that were registered when
  each clause was added). Parameters are now produced by the same single pass
  that emits the SQL placeholders: use `try_compile_with(gen)` for the checked
  SQL + full parameter vector (`CTE → SELECT projections → WHERE → HAVING →
  set operations`), `compile_sql_with::<T>(gen)` when correlated subqueries
  must be resolved first, or `where_params()` for just the WHERE values.
  `all_params()` / `to_sql_with()` remain as compatibility wrappers. Generated
  SQL and every built-in terminal are unchanged.
- **`compile_sql()` is checked and returns `EFResult<(String, Vec<DbValue>)>`.**
  In 2.6 `QueryBuilder::compile_sql()` returned the tuple directly and
  parameters were re-derived from the accumulated `QueryState`; it now validates
  the query state and emits SQL + parameters in one pass, so an invalid state
  (e.g. `SELECT *` with `GROUP BY`) surfaces as a typed `EFError::Configuration`
  instead of unchecked SQL. Add `?` at call sites.
  `SelectQueryBuilder::compile_sql()` (new in 2.9) ships with the same checked
  signature, and `ExecuteUpdateBuilder::compile_sql()` compiles SET → WHERE
  parameter order in one pass as well.
- **`ExecuteUpdateBuilder::params()` returns `EFResult<Vec<DbValue>>`.** The 2.6
  accessor returned `Vec<DbValue>` and re-derived parameters independently of the
  SQL pass, so an invalid builder (no SET column) silently produced an empty
  vector. It now delegates to `compile_sql()` and returns the typed error;
  `compile_sql()` (SQL + parameters) or `execute()` are the canonical entry
  points, while `params()` remains for callers that only need the values.

**Added — single expression core and metadata sharing**

- **`BoolExpr::aggregate_compare` / `aggregate_compare_agg`** — public
  constructors for the HAVING lowering that replace the removed `HavingExpr`
  enum; `linq!(having ...)` uses them directly.
- **`DbContext` shares process-level metadata** — every context created from the
  same options now shares `Arc<BuiltMetadata>` (entity metas, model metas,
  configs and the configured build output) and copies on the first Fluent API
  mutation. `set::<T>()` reuses the shared configured model instead of cloning
  the whole vector, which removes the per-request metadata clone for
  short-lived contexts such as the idempotency store. New
  `DbContext::shares_metadata_with` (`#[doc(hidden)]`) exposes the invariant for
  the regression test.

**Added — typed report projections**

- **`query::SelectItem` / `query::SqlExpr`** — provider-neutral SELECT-list
  expressions: columns, `SUM/AVG/MIN/MAX/COUNT` aggregates (`COUNT(*)`,
  `COUNT(col)`), `COALESCE(expr, ?)`, `CASE WHEN <filter> THEN <expr> ... END`,
  bound literals, and `+`/`-` arithmetic. `SelectItem` carries the output alias
  (defaults: the column name, `sum_<column>`, `count`, ...; override with
  `.alias(...)`). Parameters are bound and ordered with the rest of the query.
- **`SelectQueryBuilder` report terminal** — `group_by`, `select_item`,
  `select_items`, `having`, `order_by`, `order_by_desc`, `take`, `skip`,
  `distinct`, and `to_list_rows::<R: IRow>()`; the existing `to_list` /
  `to_list_typed_1..4` terminals are unchanged. A grouped report returns one
  typed row per group; `linq!(...; group_by ...; select (key, sum(col), count()))`
  works with the aggregate items in the `select` tuple.
- **`QueryBuilder` runtime entry points** — `group_by(&[&str])`,
  `select(&[&str])`, `select_items(&[SelectItem])` for dynamically assembled
  reports (the `linq!` macro remains the typed surface). `SelectQueryBuilder`
  also gained `compile_sql()` for parity with `QueryBuilder` (SQL + bound
  parameters in text order, for logging/SQL-shape assertions).

**Added — exact aggregate types**

- **`sum_as::<V>()`, `sum_i64()`, `avg_as::<V>()`** — aggregates decode into the
  caller's type through `TryFrom<DbValue>`; integer minor units and `Decimal`
  totals no longer pass through `f64`. Empty/NULL input yields the target type's
  zero (the EF-17 neutral-value rule). `sum()`/`avg()` keep returning `f64` for
  compatibility; `linq!(...; sum_i64 amount)` is the new macro terminal.
  PostgreSQL `SUM(bigint)` / `AVG(int)` return `NUMERIC`: whole-number cells now
  decode into integer targets (a fractional value decoded into `i64` is a typed
  `TypeConversion`, never a silent truncation), and `f64`/`Decimal` targets accept
  the fractional result.

**Added — typed result rows without an entity**

- **`row::IRow`**, **`row::materialize_rows`**, tuple impls for 1..=12 elements,
  **`#[derive(FromRow)]`**, and **`DbContext::sql_query_rows::<R: IRow>()`** —
  report/raw-SQL rows materialize positionally into plain structs and tuples;
  entities implement `IRow` through the `#[derive(EntityType)]`-generated impl
  (`entity::IFromRow` is kept as a compatibility alias path). A cell
  can be SQL `NULL`: every supported cell type has an `Option<T>` decoding (`NULL`
  -> `None`), so LEFT JOIN misses and nullable report columns map directly.
  The mapping is strictly positional: a longer row is rejected too (a drifted
  `SELECT` list must not be silently truncated). `sql_query::<T>` (entity) is
  unchanged.

**Added — composite and chained JOIN**

- **`JoinKind` / `JoinKey` / `JoinSpec`** expose the ON clause as equality keys
  (`ON a.x = b.x AND a.y = b.y`), and `QueryBuilder::join::<J>(kind, on)` /
  `join_from::<J, L>(kind, on)` build typed joins whose table names come from the
  entity types (chained joins continue from a previously joined table).
- **`QueryBuilder::filter_joined::<J>(predicate)`** qualifies a typed predicate
  with `J`'s table so joined-table filters no longer need hand-written column
  strings.
- **`linq!`** joins accept `a.x == b.x && a.y == b.y` composite conditions and
  consecutive join clauses form a chain; the legacy `*_join_internal` entry points
  keep their exact SQL.
- Known boundaries (documented): self-joins are not aliased (use raw SQL +
  `IRow`), a join that starts from a CTE must use `join_from` for the second
  hop, and `from` must precede the join clauses because a JOIN resolves its
  left table from the current FROM when it is added. A keyless non-CROSS JOIN
  now compiles to `ON 1 = 1` (a cross product) instead of a dangling `ON`.

**Added — expression updates**

- **`query::SqlExpr`（`ColumnExpr` 为兼容别名）+ `ExecuteUpdateBuilder::{set_column_expr, increment,
  decrement}`** — set-based `UPDATE ... SET col = col + ?` / `col = ? - col`
  without raw SQL. `linq!` expands `set b.col, b.col + 1`, `b.col - x`, or
  `b.col, other.col` to the expression form; plain values keep the old
  `set_column` path. One statement, so it composes with the version/CAS
  `WHERE` guard.

**Changed**

- **Raw SQL fragments use a placeholder lexer; DML filter values are collected in the
  same pass as the SQL.** `?`/`$N` inside string literals, quoted identifiers,
  dollar-quoted strings and comments no longer count as placeholders; `??` escapes a
  literal `?` (e.g. PostgreSQL `jsonb ?`). Batch UPDATE/DELETE now compile each filter
  once (portable `?` providers) or per statement (PostgreSQL `$N`) while collecting its
  values in the same traversal, so SQL text and bound values cannot drift.
- **HAVING parameters are derived from the stored `HavingExpr` nodes during the
  single compile pass** (instead of being appended when the clause is
  registered). Generated SQL and parameter vectors are unchanged for existing
  `linq!` usage and now stay correct when a filter is added after a HAVING
  clause. Full parameter order is documented as
  CTE → SELECT projections → WHERE → HAVING → set operations.
- **Grouped/HAVING queries are rejected at entity terminals.** `to_list` /
  `count` on a `QueryBuilder` with `group_bys`/`havings` now return a typed
  configuration error instead of generating `SELECT * ... GROUP BY` (invalid on
  PostgreSQL/MySQL and non-deterministic on SQLite). Use `select_items(...)` +
  `to_list_rows` / `to_list_typed_*`.
- **`select(...)` columns and `select_item(s)` compose.** Typed projection items
  absorb a preceding plain column list instead of silently dropping it, and an
  empty `select_items(&[])` is rejected in debug builds.
- **Rust/PostgreSQL/MySQL aggregate decoding hardened:** MySQL now decodes
  `NEWDECIMAL` (`SUM(BIGINT)` / `AVG(INT)` / DECIMAL columns) instead of falling
  through to `NULL` (which silently produced `0`); PostgreSQL binds integer /
  float parameters for `NUMERIC`- and `TEXT`-inferred slots (COALESCE fallback,
  constant projection, CASE result, HAVING bounds); set-operation operands get
  their `$N` placeholders renumbered after the main query on PostgreSQL.
- **Keyless non-CROSS JOIN compiles to `ON 1 = 1`** instead of a dangling `ON`;
  runtime `join`/`join_from` debug-assert non-empty keys.
- **Runtime identifier APIs fail loudly in debug builds.** `SelectItem`
  column/alias/aggregate arguments, `order_by(_desc)`, `ColumnExpr::column` and
  join keys are checked with `debug_assert!` when they are not SQL identifiers
  (values must still never be passed as identifiers; see the security sections
  in the typed-projection/JOIN docs).
- **New introspection/parity helpers:** `SelectQueryBuilder::compile_sql`,
  `SelectQueryBuilder::state`, `SelectItem::{expression, alias_name}`,
  `QueryState::compile_sql_with::<T>`.

**Verification**

- `cargo test --workspace --all-features` green (existing suites + new suites:
  grouped projections 16, typed aggregates 9, row mapping 12, composite/chained
  JOIN 15, expression updates 9, `linq!` additions 13, projection subqueries 2,
  nullable rows 3, parameter order 6, `DbValue` conversions 6).
- Real MySQL/PostgreSQL `#[ignore]` parity tests cover NUMERIC/NEWDECIMAL
  decoding, grouped projections (COALESCE/HAVING/ORDER BY), and expression
  updates; they run in the CI real-database job (no local server required).
- SQL-shape assertions for SQLite/MySQL `?` and PostgreSQL `$N` placeholders,
  parameter-order assertions, and SQLite end-to-end execution for every new
  capability; `cargo clippy --workspace --all-targets --all-features -D warnings`
  and rustdoc `-D warnings` clean.

**Migration**

- Additive for the documented builders; see
  [v2.9 migration guide](docs/v2.9-migration-guide.md) for the documented
  source-level shape changes and for replacing the last report/`col = col + 1` raw SQL.

#### 简体中文

**新增 — 单一表达式核心与元数据共享**

- **`BoolExpr::aggregate_compare` / `aggregate_compare_agg`**：HAVING 下推的公开
  构造器，替代已删除的 `HavingExpr` 枚举；`linq!(having ...)` 直接生成。
- **`DbContext` 共享进程级元数据**：同一 options 创建的上下文共享
  `Arc<BuiltMetadata>`（实体元数据/模型元数据/configs 及已配置的 build 输出），首次
  Fluent API 变更时才复制；`set::<T>()` 复用共享的已配置模型，不再复制整份向量，
  短生命周期上下文（如幂等 store）的每请求元数据复制因此消除。
  `DbContext::shares_metadata_with`（`#[doc(hidden)]`）供回归测试断言该不变量。

**新增 — 类型化报表投影**

- **`query::SelectItem` / `query::SqlExpr`**：provider 中立的 SELECT 表达式——
  列、`SUM/AVG/MIN/MAX/COUNT`（含 `COUNT(*)`/`COUNT(col)`）、`COALESCE(expr, ?)`、
  `CASE WHEN <条件> THEN <表达式> ... END`、绑定常量、`+`/`-` 算术；`SelectItem`
  带输出别名（默认列名末段 / `sum_<列>` / `count` 等，可 `.alias(...)` 覆盖），
  参数按 SQL 文本顺序绑定。
- **`SelectQueryBuilder` 报表终端**：`group_by`、`select_item(s)`、`having`、
  `order_by(_desc)`、`take`、`skip`、`distinct`、`to_list_rows::<R: IRow>()`；
  既有 `to_list`/`to_list_typed_1..4` 不变。分组报表每组返回一行类型化结果，
  `linq!(...; group_by ...; select (键, sum(列), count()))` 可直接使用。
- **`QueryBuilder` 运行时入口**：`group_by(&[&str])`、`select(&[&str])`、
  `select_items(&[SelectItem])`，用于动态拼装报表；`linq!` 仍是类型化主入口。
  `SelectQueryBuilder` 补齐 `compile_sql()`（与 `QueryBuilder` 一致，返回 SQL +
  文本顺序的参数，便于日志/SQL 形状断言）。

**新增 — 精确聚合类型**

- **`sum_as::<V>()` / `sum_i64()` / `avg_as::<V>()`**：聚合结果按调用方类型
  `TryFrom<DbValue>` 解码，金额最小单位/库存整数/`Decimal` 不再经过 `f64`；
  空集/NULL 返回目标类型的 0（沿用 EF-17 中性值规则）。`sum()`/`avg()` 仍返回
  `f64` 以兼容；`linq!(...; sum_i64 amount)` 为新的宏终端。

**新增 — 非实体结果行**

- **`row::IRow`**、**`row::materialize_rows`**、1..=12 元组实现、
  **`#[derive(FromRow)]`**、**`DbContext::sql_query_rows::<R: IRow>()`**：
  报表/原生 SQL 结果按位置物化为普通结构体或元组；实体由
  `#[derive(EntityType)]` 生成 `IRow` 实现（`entity::IFromRow` 保留为兼容别名路径）。
  `sql_query::<T>`（实体）不变。

**新增 — 复合键与链式 JOIN**

- **`JoinKind` / `JoinKey` / `JoinSpec`**：ON 子句表达为等值键列表
  （`ON a.x = b.x AND a.y = b.y`）；`QueryBuilder::join::<J>(kind, on)` /
  `join_from::<J, L>(kind, on)` 由实体类型自动取表名，链式连接从上一跳表继续。
- **`QueryBuilder::filter_joined::<J>(predicate)`**：把 typed 谓词的列限定为
  `J` 的表名，被 join 表过滤不再手写列名字符串。
- **`linq!`** 的 join 支持 `a.x == b.x && a.y == b.y` 复合条件，连续多个 join
  子句即链式连接；旧 `*_join_internal` 生成的 SQL 逐字符不变。
- 已知边界（已写入文档）：同表自连接没有别名（用原生 SQL + `IRow`）；从 CTE
  起步的 join 第二跳需显式 `join_from`；`from` 子句必须写在 join 之前（JOIN 在添加时解析
  当前 FROM 作为左表）。无 ON 键的非 CROSS JOIN 现在编译为 `ON 1 = 1`（叉积），不再产生
  悬空 `ON`。

**新增 — 表达式更新**

- **`query::SqlExpr`（`ColumnExpr` 为兼容别名）+ `ExecuteUpdateBuilder::{set_column_expr, increment,
  decrement}`**：一条语句完成 `SET col = col + ?` / `col = ? - col`，可与
  版本号/CAS 的 `WHERE` 守卫组合；`linq!` 把 `set b.col, b.col + 1`、
  `b.col - x`、`b.col, other.col` 展开为表达式形式，普通值仍走 `set_column`。

**破坏性变更（单一表达式核心/标识符）**

- **`HavingExpr` / `ColumnExpr` 枚举删除**：`HavingExpr` 成为 `BoolExpr` 兼容
  别名（HAVING 用 `BoolExpr::aggregate_compare(_agg)` 构造）；`ColumnExpr` 成为
  `SqlExpr` 兼容别名，`set_column_expr` 编译期只允许列/字面量/`+`/`-`
  （聚合/COALESCE/CASE 返回 typed error）。匹配旧枚举变体的代码改用
  `BoolExpr`/`SqlExpr` 构造器。
- **CTE 名与列名在生成 SQL 中加引号**（`WITH "name" ("col") AS ...`）；`FROM`
  引用已声明的 CTE 时同样加引号（`FROM "name"`），调用方提供的非 CTE FROM/表名
  仍按代码常量原样输出。依赖 `to_sql()` 文本的断言需同步更新，执行语义不变。

**破坏性变更**

- **`QueryBuilder::compile_sql` 改为校验后返回 `EFResult<(String, Vec<DbValue>)>`**：
  2.6 直接返回 `(String, Vec<DbValue>)`，且参数从累积的 `QueryState` 再派生；现在
  校验查询状态并在同一遍编译中产出 SQL 与参数，非法状态（如 `SELECT *` 与
  `GROUP BY` 并存）返回 typed `EFError::Configuration`，不再生成未校验 SQL。
  调用点补 `?`。`SelectQueryBuilder::compile_sql`（2.9 新增）使用同样的校验后签名；
  `ExecuteUpdateBuilder::compile_sql()` 同样为单遍校验（SET → WHERE 参数顺序）。
- **`ExecuteUpdateBuilder::params()` 改为返回 `EFResult<Vec<DbValue>>`**：2.6 的
  `Vec<DbValue>` 版本与 SQL 生成各自独立推导参数，非法 builder（无 SET 列）会静默
  返回空向量；现在内部走 `compile_sql()` 并返回 typed error。规范入口为
  `compile_sql()`（SQL + 参数）或 `execute()`，`params()` 保留给只需要参数值的调用点。
- **`QueryState::parameters` 字段与 `QueryState::params()` 方法已完全删除**：
  2.6 的 `pub parameters: Vec<DbValue>` 字段与 `params()` 访问器在 2.9 删除（2.6 的
  `params()` 返回「注册子句时累积」的 WHERE+HAVING 混合参数）。参数由生成 SQL
  占位符的同一次单遍编译产出：SQL + 完整参数用 `try_compile_with(gen)` 或
  `compile_sql_with::<T>(gen)`（先解析相关子查询），只取 WHERE 参数用
  `where_params()`；`all_params()` / `to_sql_with()` 保留为兼容包装。
- **`JoinSpec` 公开字段改为 `{ kind: JoinKind, table: String, keys: Vec<JoinKey> }`**
  （原 `{ join_type, table, on_clause }`），并标记 `#[non_exhaustive]`：
  经新增的 `JoinSpec::new(kind, table, keys)`（或下述 builder）构造。旧内部方法的
  生成 SQL 不变。
- **`QueryState` 公开形状变化并标记 `#[non_exhaustive]`**：SELECT 形态收敛为单一 `SelectList` 公开枚举
  `SelectList`，并新增 `validation_error` / `from_changed_after_join` 两个私有
  不变量字段，因此 `QueryState` 不能再结构体字面量构造（改用
  `QueryState::new(table)`）。被移除的公开字段改由同名访问器读取：
  `projected_columns` → `projected_columns()`、`is_count` → `is_count()`、
  `is_exists` → `is_exists()`、`aggregate`/`aggregate_column` → `aggregate()`；
  类型化投影用 `projections()` 读取、经 builder（`select_items`/`group_by` …）
  构造。框架终端行为不变。
- **`BoolExpr` / `HavingExpr` 标记 `#[non_exhaustive]`**；`BoolExpr` 另新增
  `Compare { left, op, right }` 变体（HAVING 下推与列算术谓词使用）。
  下游穷举 `match` 需补 `_` 通配分支；这次一次性破坏换取后续 AST 变体新增
  不再破坏 SemVer。
- **移除 `ExecuteUpdateBuilder::set_column_internal`**：该别名自 2.3.0 起
  `#[deprecated]`（“更名 `set_column`，保留一个版本”），2.9 正式删除；
  改用 `set_column`（表达式右侧用 `set_column_expr`）。
- **`IRow` / `IFromRow` 合并**：`row::IRow` 成为唯一行物化 trait，不再以
  `IEntityType` 为 supertrait，实体、`#[derive(FromRow)]` 结构体与 1..=12 元组
  都直接实现（`from_row` 为规范入口、`from_values` 为别名）。实体改为由
  `#[derive(EntityType)]` 生成 `impl IRow`（原 blanket
  `impl<T: IFromRow> IRow for T` 不再存在）；`entity::IFromRow` 保留为兼容别名
  （`pub use`）。只有 `T: IFromRow` 裸 bound 且调用实体成员（`entity_meta()`、
  `from_row_named`）的下游代码需补显式 `T: IEntityType`；`Send + Sync + 'static`
  也不再隐含。

**变更**

- **HAVING 参数改为在单遍编译时从 `HavingExpr` 节点现场收集**
  （不再在注册子句时写入 `parameters` 字段）。既有 `linq!` 用法的 SQL 与参数向量
  不变，且「先 having 后 filter」的 builder 用法不再错位；完整参数顺序固定为
  CTE → SELECT 投影 → WHERE → HAVING → 集合运算。

**验证**

- `cargo test --workspace --all-features` 全绿（既有套件 + 91 个新测试：分组投影
  16、类型化聚合 9、行物化 12、复合/链式 JOIN 15、表达式更新 9、`linq!` 新增
  语法 13、投影子查询 2、可空行 3、参数顺序 6、`DbValue` 转换 6）。
- 每项新能力都有 SQL 形状断言（SQLite/MySQL `?` 与 PostgreSQL `$N`）、参数顺序
  断言与 SQLite 实跑；`cargo clippy --workspace --all-targets --all-features
  -D warnings`、rustdoc `-D warnings` 干净。

**迁移**

- 文档中的 builder 用法均为加法；已文档化的源码级形状变化与「删掉最后几条报表/
  `col = col + 1` 原生 SQL」的步骤见
  [v2.9 迁移指南](docs/v2.9-migration-guide.md)。

---

## [2.6.0] — 2026-11-21 — 删除 webx feature：ORM 与 Web 框架彻底解耦

> **English** · **简体中文**
>
> Breaking change within 2.x: the optional `webx` feature is removed, so `rust-ef`
> no longer depends on a web framework. Map `EFError` at the application boundary
> (`map_ef_error` + `EfResultExt::map_ef`, for example in `common_mapper.rs`).

#### English

**Breaking**

- **`webx` feature (XR-1) removed.** `rust-ef` no longer depends on `rust-webx-core`,
  even optionally. The dependency inverted the layering (an ORM depending on a web
  framework) and was pinned to `^1.2`, which resolves a 1.x core while rust-webx is
  2.5.0; the `impl From<EFError> for webx::Error` therefore never applied to the
  current `webx::Error`. Map `EFError` at the application boundary
  (`common_mapper::map_ef_error` + `EfResultExt::map_ef`, call sites `.map_ef()?`)
  as the rust-webx reference applications do.

**Migration**

- Drop `features = ["webx"]` from the `rust-ef` dependency, implement the shared
  mapping in the application, and replace `?` on EF results with `.map_ef()?`.
  The `compat/webx-core-shim` workaround and its `[patch.crates-io]` entry can be
  deleted. See `docs/v2.6-migration-guide.md`.

#### 简体中文

**破坏性变更**

- **移除 `webx` feature（XR-1）**：`rust-ef` 不再依赖 `rust-webx-core`（含可选依赖）。
  该依赖让 ORM 反向依赖 Web 框架，且版本固定在 `^1.2`——解析出 1.x core，而当前
  rust-webx 是 2.5.0，`impl From<EFError> for webx::Error` 对 2.5 的 `Error` 不生效。
  错误映射回到应用边界（`common_mapper::map_ef_error` + `EfResultExt::map_ef`，
  调用点 `.map_ef()?`），与 rust-webx 参考应用一致。

**迁移**

- 从 `rust-ef` 依赖中删除 `features = ["webx"]`，在应用侧实现统一映射，并把 EF 错误的
  `?` 改为 `.map_ef()?`；针对旧 1.x 依赖的 `compat/webx-core-shim` 与
  `[patch.crates-io]` 可一并删除。详见 `docs/v2.6-migration-guide.md`。

---

## [2.5.1] — 2026-11-14 — 网络 diff 保真补丁（首个发布的 2.5 版本）

> **English** · **简体中文**
>
> Patch release for the 2.5 line. The `v2.5.0` tag was cut but its publish
> preflight failed on real PostgreSQL (see below) before any crate reached
> crates.io, so `2.5.1` is the first published 2.5 release. No public API change.

#### English

**Fixed**

- **EF-DIFF-01 — PostgreSQL integer/float precision no longer causes false `ALTER`.**
  `information_schema` reports `numeric_precision` for `INTEGER`/`BIGINT`/`REAL`/`DOUBLE
  PRECISION` (32/64/24/53); only `NUMERIC`/`DECIMAL` carry precision in the type spelling.
  The runtime diff compared `integer` with `integer(32,0)` and emitted a spurious
  `ALTER COLUMN ... TYPE` / `SET NOT NULL` / `DROP DEFAULT` for every such column.
- **EF-DIFF-01 — PostgreSQL `TEXT` with a declared `max_length` no longer looks modified.**
  A custom enum mapped to `TEXT` keeps `text` even when `max_length` is declared (the
  length only selects `VARCHAR(n)` on MySQL); the comparison no longer appends
  `(32)` to `text`.
- **EF-DIFF-01 — PostgreSQL temporal precision is compared correctly.** Introspection now
  reads `information_schema.columns.datetime_precision` (not `numeric_precision`) and
  treats the default `timestamp(6)` as `timestamp`, while still detecting an explicit
  different precision such as `timestamp(3)`.
- **Real-database parity test isolation.** The provider-smoke job runs the provider
  example before the parity tests on the same database; the tests now use dedicated
  `parity_*` tables and a dedicated migration id, so they assert their own schema.

**Verification**

- `provider_parity_tests --ignored` on MySQL 8 + PostgreSQL 16: generated schema
  introspects and diffs back to **zero statements**; mixed expression index,
  custom-enum `VARCHAR(32)` index, long auto names, structured driver errors and
  unverifiable CHECK safety are asserted on the real servers.
- PostgreSQL `DbValue::Null` INSERT and UPDATE matrix, plus NUMERIC read/write,
  remain covered by `postgres_null_binding --ignored`.

#### 简体中文

**修复**

- **EF-DIFF-01 — PG 整数/浮点精度不再误判**：`information_schema` 对
  `INTEGER/BIGINT/REAL/DOUBLE PRECISION` 也报告 `numeric_precision`（32/64/24/53），
  只有 `NUMERIC/DECIMAL` 才把它写进类型；运行期 diff 曾把 `integer` 与
  `integer(32,0)` 比较，给每列生成伪 `ALTER COLUMN ... TYPE` / `SET NOT NULL` / `DROP DEFAULT`。
- **EF-DIFF-01 — PG `TEXT` + `max_length` 不再误判**：自定义枚举在 PG 映射为 `TEXT`，
  即使声明 `max_length`（该长度只用于 MySQL 选择 `VARCHAR(n)`），比较也不再拼成 `text(32)`。
- **EF-DIFF-01 — PG 时间精度正确比较**：内省改读 `datetime_precision`（而非
  `numeric_precision`），默认 `timestamp(6)` 与 `timestamp` 等价，显式不同精度（如
  `timestamp(3)`）仍能识别。
- **真库 parity 测试隔离**：provider-smoke 先跑 example 再跑 parity 测试，测试改用
  独立的 `parity_*` 表与迁移 id，避免复用 example 的旧 schema。

**验证**

- MySQL 8 + PostgreSQL 16 上 `provider_parity_tests --ignored`：生成 schema 反内省后
  `diff` **零语句**；混合表达式索引、枚举 `VARCHAR(32)` 索引、超长自动名、结构化驱动错误、
  不可逐字验证的 CHECK 安全路径均在真库断言。
- PostgreSQL `DbValue::Null` 的 INSERT/UPDATE 矩阵与 NUMERIC 读写由
  `postgres_null_binding --ignored` 覆盖。

---

## [2.5.0] — 2026-11-14 — 上游真库缺陷修复：PG NULL、MySQL DDL、网络 diff、诊断、连接串

> **English** · **简体中文**
>
> Defect-fix release driven by the 2026-11-14 Travel real-database verification
> (MySQL 8.0.22, PostgreSQL 16, SQLite). Correctly-used MySQL/PostgreSQL paths no
> longer need application-side workarounds: PostgreSQL binds NULL for every
> nullable type, MySQL indexes enum/expression columns, network `bootstrap →
> introspect → diff` no longer produces spurious `MODIFY`/`DROP CHECK`, driver
> errors keep SQLSTATE/SQL, and connection-string/TLS construction is consistent.
> Additive public API; the documented behaviour changes are listed under
> Compatibility.

#### English

**Fixed**

- **EF-PG-01 (P0) — typed NULL binding.** `DbValue::Null` is serialized as a real
  untyped NULL (`IsNull::Yes`) instead of `None::<String>`, so `None` can be written to
  nullable `BIGINT/INTEGER/SMALLINT/NUMERIC/BOOLEAN/DATE/TIMESTAMP/TIMESTAMPTZ/UUID/BYTEA`
  columns. `error serializing parameter N` is gone; regression
  `postgres_null_binding` (ignored, live PG) writes and reads back NULL for every type.
- **NUMERIC read/write.** The PostgreSQL provider now binds `DbValue::Decimal` natively
  and decodes non-NULL `NUMERIC` cells through `rust_decimal` (`db-tokio-postgres`), instead
  of (a) binding a string that the binary protocol rejects for a NUMERIC slot and (b)
  silently materializing non-NULL NUMERIC cells as `DbValue::Null` (indistinguishable from
  a SQL NULL).
- **EF-MYSQL-01 (P1) — indexable enum columns.** On MySQL, a custom/contract type with
  `max_length(n)` (or an explicit `TEXT` + `max_length`) now renders `VARCHAR(n)`
  (`CHAR(n)` for fixed-length) instead of unbounded `TEXT`, so ordinary/composite indexes
  build without error 1170. PostgreSQL/SQLite keep `TEXT`.
- **EF-MYSQL-02 (P1) — mixed expression indexes.** `has_index_expression` classifies bare
  identifiers as columns and everything else as expressions: `(tenant_id, (coalesce(...)))`
  instead of `((tenant_id), ...)` (MySQL 8 error 3762).
- **EF-DDL-01 (P1) — portable identifier names.** All auto-derived index/foreign-key names
  (including single-column `ix_<table>_<col>` and FK names) are sanitized to 63 bytes with a
  deterministic 32-bit hash suffix; explicit `has_name` still wins. No MySQL 1059, no
  PostgreSQL silent truncation, stable across runs.
- **EF-DIFF-01 (P1) — network diff fidelity.** MySQL introspection reads
  `COLUMN_TYPE` (full `varchar(64)`/`tinyint(1)`/`decimal(10,2)`/`datetime(6)` spelling) and
  functional-index `EXPRESSION` (with a pre-8.0.13 fallback); comparison normalizes integer
  display widths, BOOLEAN, UNSIGNED, server-canonicalized defaults, identifier quotes, casts,
  charset introducers and redundant parentheses. Implicit defaults on auto-increment columns
  and live-only server defaults are not drift. PostgreSQL/MySQL never emit
  `DROP CHECK`/`DROP CONSTRAINT` from a textual expression mismatch — they report
  `constraint_not_introspected` info instead. A freshly bootstrapped schema diffs to zero
  statements.
- **EF-ERR-01 (P2) — structured driver errors.** New boxed `EFError::Database(DatabaseErrorInfo)`
  keeps SQLSTATE, vendor code, message/detail/hint, table/column/constraint and the failing
  SQL (≤512 chars, `Display` includes them) for PostgreSQL, MySQL and SQLite. Unique
  violations stay `EFError::UniqueViolation`. `webx` maps `Database` to 500 with
  `public_detail() = None`.
- **EF-PG-02 (P2) — TLS defaults/API consistency.** `use_postgres` / `PostgresProvider::new`
  now honor `sslmode`: absent means TLS required, `disable`/`allow` select plaintext,
  `verify-*` are handled by the provider instead of being rejected by `tokio_postgres`.
  `use_mysql` / `MySqlProvider::new` likewise honor an explicit `ssl-mode` (new
  `MySqlTlsMode::Preferred`) instead of always overriding it; absent means TLS required.

**Added**

- **EF-DIFF-02 (P2) — read-only drift reporting.** `MigrationDiff::has_drift()`,
  `summary()` (`DiffSummary`), `drift_tables()`. Drift is strict: pending statements or
  actionable (`Warning`) warnings; info-level “extra object” / “expression not comparable
  verbatim” notes do not turn a readiness probe red. No DDL is executed.
- **EF-CONN-01 (P2) — ADO.NET connection strings.**
  `ConnectionString::parse_ado(input, protocol)` and `parse_auto(...)` support
  `source/server/host/data source/address`, `uid/user/user id/username`, `pwd/password`,
  `database/initial catalog`, quoted values, `;` in quoted values, trailing/doubled
  semicolons, `host:port` / `[IPv6]:port`, `port=`, and `sslmode`/`ssl-mode` normalization.
  ADO → `build()` → `parse()` round-trips.
- **EF-DDL-02 (P2) — portable CHECK builder.** `rust_ef::check_expr::CheckExpr`
  (`in_list`, `not_in_list`, `exactly_one_of`, `at_most_one_of`, `at_least_one_of`,
  `all_not_null`, `between`, `non_negative`, `positive`, `all_of`, `any_of`, `raw`) plus
  `EntityTypeBuilder::has_check_expr` / `PropertyBuilder::has_check_expr`. Raw `has_check`
  expressions get generation-time dialect validation
  (`MigrationEngine::validate_check_expression`) with `-- WARNING` comments in DDL.
- **Provider capability matrix.** `rust_ef::migration::provider_capabilities(dialect)` /
  `ProviderCapabilities` / `SupportLevel` describe enum columns, expression/partial/INCLUDE
  indexes, CHECK, table options, comments, generated columns, composite FKs and ALTER COLUMN
  per dialect.
- **CLI dry run.** `rust-ef migration ddl --snapshot <file> [--dialect all|sqlite|postgres|mysql] [--out <file>]`
  renders the code-first DDL, report and capability matrix without a database;
  `rust-ef migration capabilities [--dialect ...]` prints the matrix.
- **CI.** New optional `db-integration` job runs the ignored MySQL/PostgreSQL parity tests
  and the PostgreSQL NULL-binding matrix against service containers.

**Compatibility**

- `EFError` gained a `Database(Box<DatabaseErrorInfo>, Option<BoxError>)` variant:
  exhaustive `match EFError` needs a `_ => ...` arm (the enum is still not
  `#[non_exhaustive]`). The payload is boxed so `EFError` stays small
  (`clippy::result_large_err`).
- Auto-derived names longer than 63 bytes now truncate + hash. Databases created with the
  old longer names get an informational `skipped_removal` for the old index (never a DROP);
  add an explicit `has_name` with the old name or write a versioned rename if strict parity
  is required.
- MySQL `DbColumn::data_type` is now `COLUMN_TYPE` (full spelling); dispatch on it by
  containment (as scaffold does), not equality.
- Runtime diff no longer drops CHECK constraints on PostgreSQL/MySQL; change them through a
  versioned migration.
- `MySqlTlsMode` gained `Preferred`; exhaustive matches need one more arm.
- Application-side workarounds made obsolete: the enum `code_first_model_for` VARCHAR patch,
  the mixed-expression-index `cast(concat_ws(...))` collapse, explicit long index names, and
  “skip runtime diff on network providers”.

#### 简体中文

**修复**

- **EF-PG-01（P0）**：`DbValue::Null` 以真正的无类型 NULL 绑定，`None` 可写入任意可空
  `BIGINT/INTEGER/SMALLINT/NUMERIC/BOOLEAN/DATE/TIMESTAMP/TIMESTAMPTZ/UUID/BYTEA`；新增真库回归
  `postgres_null_binding`。
- **NUMERIC 读写**：PostgreSQL `DbValue::Decimal` 以原生 NUMERIC 绑定；非空 `NUMERIC`
  通过 `rust_decimal` 解码为 `DbValue::Decimal`，不再因字符串参数被二进制协议拒绝，
  也不再静默变成 `DbValue::Null`。
- **EF-MYSQL-01（P1）**：自定义枚举/新类型 + `max_length(n)` 在 MySQL 生成 `VARCHAR(n)`
  （定长 `CHAR(n)`），可建普通/复合索引；PG/SQLite 保持 `TEXT`。
- **EF-MYSQL-02（P1）**：`has_index_expression` 裸标识符按列、其余按表达式，混合索引不再生成
  `((tenant_id), ...)`（MySQL 3762）。
- **EF-DDL-01（P1）**：自动索引/外键名统一 63 字节 + 稳定哈希截断，显式 `has_name` 优先。
- **EF-DIFF-01（P1）**：MySQL 内省改用 `COLUMN_TYPE` 全拼写并读取函数索引 `EXPRESSION`
  （旧版本回退）；列类型/默认值/CHECK/表达式索引按方言归一化；网络方言不再生成
  `DROP CHECK`；`bootstrap` 后 `introspect + diff` 无语句。
- **EF-ERR-01（P2）**：新增 boxed `EFError::Database(DatabaseErrorInfo)`，保留
  SQLSTATE/厂商码/message/detail/hint/table/column/constraint/失败 SQL（≤512 字符）；
  唯一冲突仍为 `UniqueViolation`；`webx` 映射为 500 且不泄露。
- **EF-PG-02（P2）**：`use_postgres`/`PostgresProvider::new` 按 URL `sslmode` 决定 TLS：
  缺省要求 TLS，`disable`/`allow` 明文，`verify-*` 由 provider 处理；`use_mysql` 同样尊重
  URL `ssl-mode`（新增 `MySqlTlsMode::Preferred`），缺省要求 TLS。

**新增**

- **EF-DIFF-02（P2）**：`MigrationDiff::has_drift()` / `summary()` / `drift_tables()`，
  只读 drift 可接 `/health/ready`；info 级“无法逐字验证”不算 drift。
- **EF-CONN-01（P2）**：`ConnectionString::parse_ado` / `parse_auto` 支持 ADO.NET 键值串
  （别名、引号值、引号内分号、尾随/重复分号、host:port、`[IPv6]:port`、TLS 归一），
  ADO → `build()` → `parse()` 往返。
- **EF-DDL-02（P2）**：`CheckExpr` 可移植 CHECK 构造器 + `has_check_expr`；
  `validate_check_expression` 在生成期标记已知方言陷阱。
- **能力矩阵**：`provider_capabilities(dialect)` / `ProviderCapabilities` / `SupportLevel`。
- **CLI**：`migration ddl`（三方言 dry-run，不连库）与 `migration capabilities`。
- **CI**：可选 `db-integration` job，跑 MySQL/PG ignored 真库用例与 PG NULL 矩阵。

**兼容性**

- `EFError` 新增 `Database` 变体（payload 已 box），下游穷举 `match` 补 `_ => ...`。
- 超过 63 字节的自动名改为截断 + 哈希；旧库同名索引只会报 `skipped_removal` info，不会 DROP。
- MySQL `DbColumn::data_type` 变为 `COLUMN_TYPE` 全拼写（按包含关系匹配）。
- 运行时 diff 不再 DROP PG/MySQL CHECK（改 CHECK 走版本化迁移）。
- `MySqlTlsMode` 新增 `Preferred`，穷举 match 补分支。
- 应用侧规避可移除：枚举 `code_first_model_for` 补丁、表达式索引折叠、超长索引名 `has_name`、
  网络 provider 跳过运行期 diff。

---

## [2.4.0] — 2026-11-13 — 依赖图外键边、聚合空集中性值、运行时 diff 反向计划

> **English** · **简体中文**
>
> Additive release for the 2.3 public API: no signature removed or changed, and
> `MigrationDiff` keeps its fields (struct literals stay compatible). Two behaviour fixes
> (EF-16 insertion order, EF-17 empty-set aggregates) and one new optional feature
> (`webx`, zero cost unless enabled).

#### English

**Fixed**

- **EF-16 — save order for single-sided relationships.** `DependencyGraph::build` now
  derives type-level dependencies from three metadata sources: `HasMany`/`ManyToMany`
  (existing), `BelongsTo` navigations (new — the declaring entity is the dependent, so the
  edge is reversed relative to `HasMany`), and foreign-key metadata (new: scalar
  `#[foreign_key(Target)]` and `has_foreign_key` composite keys, reverse-looked-up from the
  referenced table name, excluding views/keyless entities). A child that declares the
  relationship twice gets one deduplicated edge. `tx.add(User) + tx.add(Member)` with only
  `#[foreign_key(User)]`/`BelongsTo<User>` (no `HasMany<Member>` on the parent) now inserts
  the parent first in one `save_changes()`. Self references/cycles keep the existing
  ignore/fallback strategy; `HasOne` does not add an edge (its FK lives on the other side).
- **EF-17 — aggregates over empty input.** `linq!(…; sum col)` / `avg` now normalise the SQL
  `NULL` cell of an empty result set (or an all-`NULL` column) to the neutral value `0.0`
  instead of failing with `EFError::TypeConversion("SUM result is not f64")`. Non-empty
  results, SQL text, signatures and error text are unchanged; `min`/`max` still return
  `None` and `count` is untouched.

**Added**

- **EF-9 supplement — `MigrationDiff::reverse(dialect)`.** Purely additive runtime diffs
  can render a reverse plan (`CREATE TABLE`→`DROP TABLE`, `ADD COLUMN`→`DROP COLUMN`,
  `CREATE INDEX`→`DROP INDEX`, `ADD CONSTRAINT`→the matching drop, `CREATE SEQUENCE`→
  `DROP SEQUENCE`, in reverse order). Diffs with drops, column changes, table rebuilds,
  `manual_action` warnings or comment changes on pre-existing objects return a typed
  `EFError::Migration` that lists the irreversible items.
- **`MigrationDiff::irreversible_items()`**; `report()` now ends with an `irreversible
  items` section so an upgrade report states what cannot be rolled back automatically.
- **Optional `webx` feature (XR-1)**: `impl From<EFError> for rust_webx_core::error::Error`
  plus `rust_ef::webx::map_ef_error`, so a web handler can `?`-propagate an `EFError` into
  `ActionResult<T>`. Default off (no dependency in the default build); enable with
  `rust-ef = { version = "2.4", features = ["webx"] }`. Mapping: `NotFound` 404,
  `ModelValidation`/`Query`/`TypeConversion` 400, `ConcurrencyConflict`/`UniqueViolation`
  409 (driver constraint/table metadata is never exposed), `Connection`/`Transaction` 503,
  `Migration`/`Configuration`/`Provider`/`ChangeTracking`/`Other` 500 with `public_detail()`
  `None`. The `From` impl cannot live in a separate crate (orphan rule E0117); a future
  shared cross-framework crate belongs in a `rust-core` crate under the Rust-Framework
  organisation.

**Compatibility**

- `EFError` stays **not** `#[non_exhaustive]` in 2.4 (adding it is a breaking change for
  exhaustive downstream matches); it is scheduled for 3.0. The `webx` mapping matches all
  13 variants exhaustively, so a future variant fails compilation instead of being
  silently mis-mapped.
- Docs: relationship save order (EF-16), aggregate empty-set semantics (EF-17), runtime
  reverse plans/irreversible items (EF-9) and the `webx` feature.

#### 简体中文

**修复**

- **EF-16 — 单侧关系声明的同批保存顺序**：`DependencyGraph::build` 现在从三类元数据推导
  类型级依赖：`HasMany`/`ManyToMany`（原有）、`BelongsTo` 导航（新增，方向与 `HasMany` 相反）、
  外键元数据（新增：标量 `#[foreign_key(Target)]` 与 `has_foreign_key` 复合键，按被引用表名
  反查 principal，排除 view/keyless）。同一对类型重复声明只保留一条去重边。仅子侧声明
  `#[foreign_key(User)]`/`BelongsTo<User>`（父侧无 `HasMany<Member>`）时，单次
  `save_changes()` 也会先插父行。自引用/环沿用既有忽略/降级；`HasOne` 不加边。
- **EF-17 — 空集聚合**：`sum`/`avg` 对空结果集（或全 `NULL` 列）的 SQL `NULL` 单元格在结果层
  归一为中性值 `0.0`，不再报 `EFError::TypeConversion("SUM result is not f64")`；非空结果、
  SQL 文本、签名、错误文案均不变；`min`/`max` 仍 `None`，`count` 不受影响。

**新增**

- **EF-9 附加 — `MigrationDiff::reverse(dialect)`**：纯加性运行时 diff 可生成逆序反向计划；
  含删除/改列/表重建/`manual_action`/已有对象注释变更时返回 typed `EFError::Migration`
  并列出不可逆项。
- **`MigrationDiff::irreversible_items()`**；`report()` 末尾新增 `irreversible items` 段。
- **可选 `webx` feature（XR-1）**：`impl From<EFError> for rust_webx_core::Error` +
  `rust_ef::webx::map_ef_error`，Web Handler 里 `?` 可直接把 `EFError` 传播进
  `ActionResult<T>`；默认关闭、零依赖。映射：404/400/409/503/500（唯一冲突不泄露
  constraint/table，5xx 走 `public_detail() = None`）。`From` 不能放在独立 crate
  （孤儿规则 E0117）；未来如需跨框架公共库，另立 `rust-core` 归 Rust-Framework 组织。

**兼容性**

- `EFError` 在 2.4 仍**不是** `#[non_exhaustive]`（对下游穷举 match 属破坏性变更），推迟到
  3.0；`webx` 映射穷举 13 个变体，未来新增变体会编译失败而不是被静默误映射。

## [2.3.0] — 2026-11-13 — 运行时升级闭环、安装可脚本化、错误与查询模型化

> **English** · **简体中文**
>
> Additive release for the 2.2 public API. Two behavior changes to note:
> EF-12 now infers `NOT NULL` from the Rust field type (`Option<T>` is nullable,
> everything else is required) unless explicitly overridden; EF-10 changes the
> *order* of statements in generated scripts (same semantics, dependency-safe).

#### Compatibility notes (read first)

- `EFError` is **not** `#[non_exhaustive]`; the new `UniqueViolation` variant makes an exhaustive
  `match` on `EFError` a compile error — add a `_ => ...` arm when upgrading (same shape as the
  `ConcurrencyConflict` variant added in 2.2).
- The canonical schema DTO is now `rust_ef::schema::DbTable` (table + columns/indexes/foreign
  keys/checks/triggers). `rust_ef_mysql::DbTable` and `rust_ef_postgres::DbTable` are kept as
  re-exports for source compatibility, but a struct literal written against the old 2-field
  `DbTable { name, columns }` must move to the new type.
- `Migration` keeps its fields (struct-literal construction is not broken); runtime differences
  use the new `MigrationDiff`, and `into_migration()` bridges it into the history-based flow.
- `IDatabaseProvider::introspect()` is additive with a default implementation returning a typed
  error, so third-party providers keep compiling.

### English

#### Added — runtime model diff and upgrades (EF-9)

- **`MigrationEngine::diff` / `diff_metas`** compares the model snapshot with the
  live schema introspected by the provider and returns
  `MigrationDiff { statements, warnings, rebuilds }`. `apply_diff` executes it.
- **SQLite table rebuild**: constraints SQLite cannot `ALTER` in place (composite
  FK, CHECK, changed nullability) are applied through a shadow-table rebuild
  (`__ef_rebuild_<table>` → copy common columns → rename → recreate
  indexes/triggers) inside one transaction, with `PRAGMA foreign_keys` disabled
  outside the transaction, a `foreign_key_check` before commit, and a typed
  pre-check for new `NOT NULL` columns without defaults. A failed plan rolls back
  completely (no half-applied schema, no leftover shadow table).
- `rebuilds` reports the copied columns, the new columns and the triggers kept,
  so an installer can show an upgrade report instead of guessing.

#### Added — install/bootstrap without migration history (EF-8, EF-11)

- **`MigrationEngine::bootstrap`** creates the full schema (tables, indexes,
  constraints) on an empty database without creating or writing
  `__ef_migrations_history`; `UpScriptMode` selects the script variant.
- **Model-declared seed data**: `SeedData` + `bootstrap_with_seed` +
  `DbContext::bootstrap()` give one install path (`bootstrap → seed`) instead of
  the caller assembling `EntitySnapshot`s by hand.

#### Added — schema introspection on every provider (EF-5)

- `IDatabaseProvider::introspect()` (default implementation returns a typed
  error for third-party providers) returns `rust_ef::schema::DbTable`;
  `DbContext::provider().introspect()` works directly. SQLite implements it with
  `sqlite_master` + `PRAGMA table_info/index_list/index_info`; MySQL and
  PostgreSQL reuse their existing introspection and now sit behind the same trait.

#### Added — connection and provider primitives (EF-15)

- `ConnectionString` (`parse`/`build`/`validate`, percent-encoded userinfo,
  typed port/scheme errors, PG `sslmode` / MySQL `ssl-mode` allow-lists) and
  `ProviderKind` (`sqlite`/`mysql`/`postgres`, URL schemes, default ports,
  migration dialect).

#### Added — typed uniqueness errors (EF-2)

- `EFError::UniqueViolation { constraint, table }`; SQLite (2067/1555), MySQL
  (1062) and PostgreSQL (23505) map driver errors to it, so callers branch on a
  variant instead of sniffing messages.

#### Added — save interceptor with mutable entities, audit filler (EF-7)

- `ISaveChangesInterceptor::on_saving_mut(&mut MutableSaveChangesContext)` runs
  before change detection inside the save transaction, so an interceptor can set
  `updated_at`/`updated_by`/`version` and have them persisted in the same
  transaction. The read-only interceptor API is unchanged.
- `IAuditable` + `IClock`/`SystemClock` + `IAuditActor` + `AuditInterceptor`
  (`.track::<T>()`) — the minimal framework-side filler Travel used to hand-code.

#### Added — query and materialization (EF-1, EF-3, EF-6)

- `linq!` compiles `.contains()` as `IN` before extracting the receiver, so the
  IN receiver may be any collection expression (`ids`, `self.ids`,
  `make_ids()`, `&ids[..]`), not only a field path (EF-1).
- `ExecuteUpdateBuilder::set_column` is public and semver-covered; the old
  `set_column_internal` stays as a deprecated alias for one release (EF-3).
- `IFromRow::from_row_named(&[(name, DbValue)])` materializes by column name;
  the derive emits it and `materialize_entities_named` uses it, so reordered
  columns/views cannot silently shift values (EF-6).

#### Added — provider smoke examples and CI (EF-14)

- `examples/providers` runs `generate → apply → introspect` against SQLite,
  MySQL and PostgreSQL with one command; a CI `provider-smoke` job starts MySQL
  and PostgreSQL services; real-database parity tests are `#[ignore]`d for local
  runs and documented in the example README.

#### Changed

- **EF-12**: `#[entity]` derives requiredness from the Rust field type
  (`Option<T>` → nullable, other scalars → `NOT NULL`); explicit
  `#[required]`/`.is_required()`/`.is_nullable()` still win. Existing installed
  databases are unaffected, but a previously exported snapshot diffed against a
  re-derived model will report nullable→NOT NULL; re-export the snapshot and
  review the first migration (see `docs/.../auto-upgrade.md`).
- **EF-10**: generated scripts are grouped by dependency
  (`CREATE TABLE → CREATE INDEX → ADD CONSTRAINT`, plus drop/alter sections).
  Semantics are unchanged; MySQL no longer fails when an FK references an index
  created later in the script.
- **EF-13**: a partial MySQL migration failure (`PartialMigrationFailure`) lists
  executed/failed/not-executed statements in the error, making deterministic
  cleanup possible. MySQL DDL is still non-transactional — that is now documented
  instead of implied.
- **EF-4**: `SqliteOptions::foreign_keys(true)` forces `PRAGMA foreign_keys=ON`
  on every acquired connection (same init path as WAL/busy_timeout); bundled
  SQLite may already default to ON, this makes it explicit and build-independent.
- Macro-generated paths now resolve the crate's real dependency name
  (`proc-macro-crate`), so `ef = { package = "rust-ef" }` works without
  `extern crate ef as rust_ef;` (MACRO-1).
- `rust-dix` requirement raised to `1.0` (macro crate-name resolution, trait-object
  `instance<T: ?Sized>`, fallible typed factory resolution).

#### Docs

- `auto-upgrade.md` (runtime diff/bootstrap), `migrations-seed.md`
  (model-declared seeds), and the provider example README (installer API map).

### 简体中文

#### 新增
- **EF-9 运行时差量升级**：`MigrationEngine::diff/diff_metas`（模型 ↔ 活库 schema）→
  `MigrationDiff{statements,warnings,rebuilds}`，`apply_diff` 执行；SQLite 用影子表重建
  实现无法原地 ALTER 的约束（单事务、事务外 FK OFF、提交前 foreign_key_check、失败全回滚、
  NOT NULL 无默认预检）；PG/MySQL 走原生 ALTER 并给出结构化 warnings/rebuilds。
- **EF-8/EF-11 安装闭环**：`bootstrap` 空库建全量 schema 且不建/不写迁移历史表；
  `SeedData` + `bootstrap_with_seed` + `DbContext::bootstrap()` 一条 `bootstrap→seed` 路径。
- **EF-5 统一内省**：`IDatabaseProvider::introspect()`（第三方 provider 默认 typed error）
  返回 `schema::DbTable`，`DbContext::provider().introspect()` 可直接用；SQLite 补齐实现。
- **EF-15**：`ConnectionString`（parse/build/validate、百分号编码、typed 错误、SSL 白名单）
  与 `ProviderKind`（URL scheme/default port/migration dialect）。
- **EF-2**：`EFError::UniqueViolation{constraint,table}`，三方言错误码映射。
- **EF-7 + 审计填充**：`on_saving_mut(&mut MutableSaveChangesContext)`（变更检测前、同事务）
  + `IAuditable`/`IClock`/`IAuditActor`/`AuditInterceptor`，业务可删手写审计赋值。
- **EF-1/EF-3/EF-6**：`contains` 的 IN 形态支持任意集合表达式；`set_column` 公开且 semver
  覆盖（旧名 deprecated 别名保留一版）；`from_row_named` 按列名物化（防静默错位）。
- **EF-14**：`examples/providers` 一命令跑三方言 + CI services 冒烟 + `#[ignore]` 真库测试。

#### 变更（必读）
- **EF-12 行为变更**：非 Option 标量推断为 NOT NULL；已装库不受影响，但旧快照对新模型 diff
  会报「可空→NOT NULL」，请重导 `model_snapshot.json` 并 review 首个迁移。
- **EF-10**：生成脚本按依赖分段（语义不变；MySQL FK 引用索引不再顺序失败）。
- **EF-13**：MySQL 部分失败时 `PartialMigrationFailure` 逐条列出已执行/失败/未执行语句；
  引擎级非原子语义改为文档固定。
- **EF-4**：`SqliteOptions::foreign_keys(true)` 显式打开连接级 FK（与 WAL 同一 acquire 路径）。
- **MACRO-1**：宏展开按真实依赖名解析，`ef = { package = "rust-ef" }` 改名后无需 extern 垫片。

#### 兼容性说明
- `EFError` 未加 `#[non_exhaustive]`，新增 `UniqueViolation` 变体对下游穷举 `match` 是
  名义上的编译期破坏（与 2.2 的 `ConcurrencyConflict` 同型）；升级时补一个 `_ => ...` 分支即可。
- `schema::DbTable/DbColumn` 为内省 DTO，新增字段对结构体字面量构造者是名义破坏；正常使用
  introspection 的调用方不受影响。
- `Migration` 结构体未加字段（避免破坏字面量构造）：差量结果使用新的 `MigrationDiff`。

## [2.2.0] — 2026-11-12 — 数据库级约束、EFCore 实体配置对齐与可组合条件

> **English** · **简体中文**

### English

#### 1. Database-level constraints & migration automation

##### Added — model-level DDL constraints

- **Declarative indexes**: `EntityTypeBuilder::has_index(&[cols])` now emits one
  composite index instead of degrading to single-column indexes. The returned
  `IndexBuilder` supports `.is_unique()`, `.has_name(name)`, and
  `.has_filter(linq!(|x: T| ...))` (partial index).
- **Partial indexes**: PostgreSQL/SQLite emit `... WHERE <predicate>`. MySQL has
  no partial indexes, so a filtered **unique** index is emulated with a
  functional `CASE WHEN <predicate> THEN <col> END` unique index; a filtered
  non-unique index is skipped with a warning comment instead of producing
  invalid SQL.
- **Expression indexes**: `has_index_expression(&["coalesce(channel_id, '')"])`
  (`.is_unique()` supported).
- **Composite foreign keys**: `has_foreign_key(&[cols], Ref::TABLE, &[ref_cols])`
  with `.on_delete(...)` / `.has_name(...)`.
- **Scalar `#[foreign_key(Target)]` now participates in DDL**: it generates a
  single-column FK to `Target`'s primary key (previously only the `FK_<Target>`
  constant was generated).
- **CHECK constraints**: `entity.has_check(name, sql)` and
  `property_named(col).has_check(sql)` (auto-named `CK_<table>_<column>`), emitted
  inline in `CREATE TABLE` for PostgreSQL/MySQL/SQLite.
- **Column defaults**: `property_named(col).has_default(sql)` emits `DEFAULT`
  in `CREATE TABLE`, `ADD COLUMN`, and `ALTER COLUMN` (PG `SET/DROP DEFAULT`,
  MySQL `MODIFY COLUMN`).
- **MySQL table options**: `entity.engine("InnoDB").charset("utf8mb4").collate("utf8mb4_bin")`.
  MySQL DDL always emits `ENGINE`/`DEFAULT CHARSET` (defaults `InnoDB`/`utf8mb4`).
- **`Option<T>` inner type mapping**: `Option<String>` + `max_length` now maps to
  `VARCHAR(n)` (indexable on MySQL) instead of `TEXT`; `Option<Uuid>` /
  `Option<Decimal>` map to their inner types.
- **Migration diffing** covers declared indexes, composite FKs, CHECK
  constraints, column defaults, and MySQL table options; Down migrations restore
  dropped index/CHECK/FK definitions.
- **SQLite migration scripts** emit foreign keys inline in `CREATE TABLE`
  (SQLite cannot `ALTER TABLE ADD CONSTRAINT`).

##### Fixed

- **rust-ef-mysql**: `cell_to_db_value` probed `uuid::Uuid` before `String`;
  sqlx-mysql's UUID decoder accepts *any* 16-byte slice, so 16-character
  `VARCHAR` values were silently decoded as UUIDs (36-char text). `String` is
  now probed first; UUID columns (`CHAR(36)`) parse back via
  `TryFrom<DbValue> for Uuid`.
- PostgreSQL `ALTER COLUMN` now syncs column defaults (`SET DEFAULT` /
  `DROP DEFAULT`) instead of leaving them stale.
- Migration snapshots now round-trip `max_length`, column defaults, indexes,
  FKs, CHECKs, and table options (serde_json-based snapshot IO).
- **Partial-index filter literals** (`has_filter(...)`) are rendered correctly on
  every dialect: MySQL backslashes are escaped inside string literals,
  PostgreSQL `bytea` values use `decode('<hex>', 'hex')` (its `X'..'` is a *bit*
  string), floats always keep a decimal point, and non-finite floats,
  value-less conditions and subquery nodes are rejected instead of emitting
  invalid or silently-broadened predicates.
- **Migration script splitting** understands quoted literals (doubled `''` and
  MySQL `\` escapes), `--` line comments, `/* */` block comments and PostgreSQL
  `$tag$ … $tag$` bodies, so a `;` inside any of them no longer truncates the
  statement. DDL comments now share the same dialect-aware string quoting as
  index predicates (one helper, no duplicated escaping).

##### Notes / compatibility

- `EntityTypeMeta` gained `indexes`, `foreign_keys`, `checks`, and
  `table_options`; manual struct literals must add
  `..EntityTypeMeta::default()`.
- `SnapshotColumn` gained `default_value`; `SnapshotEntityType` gained
  `indexes` / `foreign_keys` / `checks` / `table_options`.
- `EntityTypeBuilder::has_index` now returns `IndexBuilder<'_ , T>` instead of
  `&mut Self` (call sites that used it as a statement are unaffected).
- `ensure_created` still creates tables + seeds only; it does **not** create
  standalone indexes or foreign keys. Use `MigrationEngine::generate` + `apply`
  for the full constraint set.


#### 2. EFCore entity configuration parity

##### Added — EntityTypeBuilder / PropertyBuilder parity

- **`HasColumnType`**: `#[column_type("...")]` / `property_named(...).has_column_type("...")`
  emits the column type verbatim (e.g. `JSON`, `MEDIUMTEXT`, `ENUM(...)`).
- **`HasPrecision`**: `#[precision(p, s)]` / `.has_precision(p, s)` maps
  `Decimal` to `DECIMAL(p,s)`/`NUMERIC(p,s)` and temporal types to
  `DATETIME(p)`/`TIMESTAMP(p)`.
- **`IsFixedLength`**: `#[fixed_length]` / `.is_fixed_length()` → `CHAR(n)`.
- **`HasCollation`**: `#[collation("...")]` / `.has_collation("...")` → column
  `COLLATE` before nullability.
- **`HasComment`**: `#[comment("...")]` / `.has_comment("...")` for columns and
  `#[table("t", comment = "...")]` / `entity.has_comment("...")` for tables
  (MySQL inline/ALTER, PostgreSQL `COMMENT ON`, SQLite ignored).
- **`HasComputedColumnSql`**: `#[computed("expr", stored)]` /
  `.has_computed_column_sql("expr").is_stored()` emits
  `GENERATED ALWAYS AS (...)`; computed columns are automatically excluded from
  INSERT/UPDATE.
- **`HasAlternateKey`**: `entity.has_alternate_key(&[cols])` → unique
  `ak_<table>_<cols>` index usable as an FK target.
- **`ToView` / `HasNoKey` / `ToTable(schema)`**: `#[table("v", view)]`,
  `#[keyless]`, `#[table("t", schema = "...")]` and Fluent `to_view` /
  `has_no_key` / `to_schema`. Views are excluded from table DDL; dotted
  schema-qualified names are quoted per part by all dialects/providers.
- **`Ignore`**: `entity.ignore("field")`.
- **`IsConcurrencyToken` / `IsNullable` via Fluent**:
  `.is_concurrency_token()` / `.is_optional()`.
- **`HasIndex(...).IncludeProperties`**: `.include(&[...])` → PostgreSQL
  `INCLUDE (...)`; MySQL/SQLite emit a warning and create the index without it.
- **`#[derive(DbEnum)]`**: string-backed enum conversion equivalent to
  `HasConversion<string>()` — generates `From<Enum> for DbValue`,
  `TryFrom<DbValue> for Enum`, `as_str()` and `from_db_str()`; supports
  `#[db_value("...")]` per variant.

##### Migration / snapshot / automated upgrade

- **Snapshot export helper**: `build_registered_snapshot` / `save_registered_snapshot`
  build a snapshot from inventory-registered entities (the CLI cannot see the
  application model), enabling `rust-ef migration add --snapshot ...`.
- **`DbContext::migrate(dir)`**: EF Core `Database.Migrate()` equivalent —
  loads `up.sql`/`down.sql` pairs and applies pending migrations.
- **Atomic scripts** (PostgreSQL/SQLite): a migration's statements and history
  row run in one transaction; a failure rolls back. MySQL remains statement-by-
  statement because DDL implicitly commits.
- **`generate_from_snapshot`**: the CLI diffs snapshots directly (preserves
  rendered partial-index predicates and other snapshot-only details).
- SQLite upgrade safety: adding/dropping FK or CHECK on an existing table emits
  a `-- WARNING` comment instead of invalid `ALTER TABLE` SQL; `DROP
  COLUMN`/`DROP TABLE` and unsafe `ADD COLUMN ... NOT NULL` (no default) are
  flagged in comments.
- `split_sql_statements` now respects single-quoted literals (`;` inside
  defaults/comments/CHECK expressions) and strips `--` comments.
- Snapshot JSON now round-trips column type, precision/scale, fixed length,
  collation, comments, computed columns, `INCLUDE`, `is_view`, `is_keyless` and
  table comments.
- Diff/DDL emit table-comment changes, computed-column changes (PostgreSQL
  warns to drop/re-add) and per-part quoting for `schema.table`.
- `ensure_deleted` no longer drops views.

##### Notes / compatibility

- `EntityTypeMeta` gained `is_view`, `is_keyless`, `comment`;
  `PropertyMeta` gained `column_type`, `precision`, `scale`, `is_fixed_length`,
  `collation`, `comment`, `computed_sql`, `computed_stored`, `default_value`
  (column defaults now live on the property instead of a side table);
  `SnapshotColumn` / `SnapshotEntityType` / `SnapshotIndex` gained matching
  fields. Manual struct literals need the new fields (or
  `..EntityTypeMeta::default()`).
- `#[derive(DbEnum)]` requires the enum to also derive `Default` (the
  `EntityType` row parser falls back to `Default` for unknown values).
- See the full parity matrix in `docs/rust-ef/03-entity-design/efcore-parity.md`.


#### 3. Composable predicates & the single condition compiler

##### Breaking

- **`linq!` conditions no longer take a `filter` keyword.** `linq!(filter |b: T| ...)` is now `linq!(|b: T| ...)`: a bare condition closure is the predicate form. It returns `Predicate<T>` instead of `BoolExpr`; APIs that take an expression were widened to `impl Into<BoolExpr>` (`DbSet::set_query_filter`, `with_cte_typed` / `with_recursive_cte_typed`) and `ModelBuilder::has_query_filter` takes `impl Into<Predicate<T>>`, so `has_query_filter(linq!(|b: Blog| ...))` also infers `T` now. Code that annotated the result (`let e: BoolExpr = linq!(...)`) must use `.into_expr()`.
- **`QueryBuilder::filter` / `DbSet::filter` take a predicate, not a closure.** The signature is `filter(impl Into<Predicate<T>>)`; hand-written `FnOnce(QueryBuilder<T>) -> QueryBuilder<T>` closures are no longer accepted. `where_` (introduced while this feature was in development, never released) was folded into `filter`.
- **The source-less `=> order` sugar is gone.** `linq!(|b: T| cond => b.col)` now fails with a hint; use `linq!(ctx.set::<T>(), |b: T| cond => b.col)` or the `; order_by b.col` clause. The sugar still works when a source is present.
- **The undocumented type-first forms are gone.** `linq!(Blog, |b| ...)` and `linq!(Blog, b.rating > 5)` are rejected; write `linq!(|b: Blog| ...)` (predicate) or carry an explicit source (`linq!(ctx.set::<Blog>(); ...)`). The error names the correct form.
- **The old method-chain condition compiler is gone.** Every condition is compiled by one boolean compiler and applied through `QueryBuilder::filter` — one AST, one encoder. Removed (internal or `#[doc(hidden)]`): `QueryBuilder::{filter_column, filter_not, filter_in, filter_not_in, filter_is_null, filter_is_not_null, filter_between, filter_like, filter_not_like, or_where, where_exists_internal, where_in_subquery_internal, having_internal}`, `QueryState::filters`, `QueryState::append_filter`, and `compile::{build_where_clauses, build_where_clause_with_offset, filters_to_and_expr}`.
- **SQL shape changes** (semantics unchanged): `!b.flag` emits `NOT (flag = ?)` instead of `flag = ?`; every condition is emitted as one parenthesized tree, so `OR` groups nested on the right of `&&` keep their parentheses (they used to bind to the whole left-hand side).
- **`FilterCondition::new` is `#[doc(hidden)]`.** Conditions that bind values must be built with `FilterCondition::with_values` (or `linq!(|b: T| ...)`); `FilterCondition::new` remains for value-less operators such as `IS NULL`.

##### Added

- **`Predicate<T>` — composable WHERE predicates (EF Core `PredicateBuilder` style).** `and` / `or` / `not`, `always()` / `never()` identity seeds that never leak `1=1` / `1=0` into the SQL, plus `and_opt` / `or_opt` for optional filters and `is_always` / `is_never` for guards. `QueryBuilder::filter` appends a predicate with `AND` (a bare `BoolExpr` is accepted too) and registers its values in tree order, so `count()` and the page query share one condition set. `into_expr()` and the `BoolExpr ⇄ Predicate<T>` conversions bridge APIs that take an expression.
- **Fail-fast on value-less conditions.** Applying a self-contained `BoolExpr` whose parameter count exceeds its carried values (only possible with a hand-built `FilterCondition::new`) panics with a message pointing at `linq!(|b: T| ...)` / `with_values`, instead of handing the driver a `?` with nothing to bind.
- **`execute_update` resolves correlated subqueries** exactly like `to_sql` / `count` / `execute_delete` (it used to emit `FROM ""`), and returns a configuration error when no `set` column was added.

##### Fixed

- **`x.contains(y)` misclassified a variable argument as a column.** `linq!` treated *any* path argument as a column reference, so `b.url.contains(keyword)` compiled to `url IN (<value expression>)` and failed to compile — the common keyword-search pattern. `.contains()` is now `IN` only when the argument is a field reference (`ids.contains(b.id)`) and `LIKE` otherwise.
- **The condition form's `IN` used the receiver as the column.** `linq!(|b: T| ids.contains(b.id))` now emits `b.id IN (...)`, not `ids IN (...)`.
- **`a && (b || c)` lost the grouping.** The condition chain appended an `OR` group with "OR with everything accumulated so far", so an `OR` on the right of `&&` bound to the whole left-hand side (`((a AND b) OR c)`). Such groups are now compiled as a self-contained predicate and `AND`-ed in.
- **An empty `IN` list emitted `col IN ()`**, which is invalid SQL. It now emits `1 = 0` — an empty candidate set matches no row — so optional ID filters can be passed through without a length check.


### 简体中文

#### 1. 数据库级约束与迁移自动化

##### 新增 — 模型层数据库约束

- **声明式索引**：`EntityTypeBuilder::has_index(&[cols])` 现在生成一个复合索引
  （不再退化为多个单列索引）；返回的 `IndexBuilder` 支持 `.is_unique()`、
  `.has_name(name)`、`.has_filter(linq!(|x: T| ...))`（部分索引）。
- **部分索引**：PostgreSQL/SQLite 生成 `... WHERE <predicate>`；MySQL 没有部分
  索引，过滤的 **UNIQUE** 索引用函数索引
  `(CASE WHEN <predicate> THEN <col> END)` 模拟，过滤的普通索引输出 warning
  注释并跳过（而不是生成非法 SQL）。
- **表达式索引**：`has_index_expression(&["coalesce(channel_id, '')"])`（支持
  `.is_unique()`）。
- **复合外键**：`has_foreign_key(&[cols], Ref::TABLE, &[ref_cols])`，可链式
  `.on_delete(...)` / `.has_name(...)`。
- **标量 `#[foreign_key(Target)]` 参与 DDL**：生成指向 `Target` 主键的单列
  FK（此前只生成 `FK_<Target>` 常量）。
- **CHECK 约束**：`entity.has_check(name, sql)` 与
  `property_named(col).has_check(sql)`（自动命名 `CK_<table>_<column>`），在
  `CREATE TABLE` 内联（PG/MySQL/SQLite）。
- **列默认值**：`property_named(col).has_default(sql)` 在 `CREATE TABLE`、
  `ADD COLUMN`、`ALTER COLUMN` 中生成 `DEFAULT`（PG `SET/DROP DEFAULT`，
  MySQL `MODIFY COLUMN`）。
- **MySQL 表选项**：`entity.engine("InnoDB").charset("utf8mb4").collate("utf8mb4_bin")`；
  MySQL DDL 始终显式输出 `ENGINE`/`DEFAULT CHARSET`（默认 `InnoDB`/`utf8mb4`）。
- **`Option<T>` 内层类型映射**：`Option<String>` + `max_length` 现在生成
  `VARCHAR(n)`（MySQL 可建索引），不再退化为 `TEXT`；`Option<Uuid>` /
  `Option<Decimal>` 同样按内层类型映射。
- **迁移差分**覆盖声明式索引、复合外键、CHECK、列默认值与 MySQL 表选项；
  Down 迁移会按旧定义重建被删除的索引/CHECK/FK。
- **SQLite 迁移脚本**把外键内联到 `CREATE TABLE`（SQLite 不支持
  `ALTER TABLE ADD CONSTRAINT`）。

##### 修复

- **rust-ef-mysql**：`cell_to_db_value` 先探测 `uuid::Uuid` 再探测 `String`；
  sqlx-mysql 的 UUID 解码接受任意 16 字节切片，导致 16 字符 `VARCHAR`
  被静默解码成 UUID（36 字符文本）。现在先探测 `String`；UUID 列（`CHAR(36)`）
  通过 `TryFrom<DbValue> for Uuid` 无损还原。
- PostgreSQL `ALTER COLUMN` 现在同步列默认值（`SET DEFAULT` / `DROP DEFAULT`），
  不再保留旧默认值。
- 迁移快照现在完整往返 `max_length`、列默认值、索引、外键、CHECK 与表选项
  （基于 serde_json 的快照 IO）。
- **部分索引过滤条件字面量**（`has_filter(...)`）在各方言正确渲染：MySQL 字符串中的
  反斜杠转义、PostgreSQL `bytea` 改用 `decode('<hex>', 'hex')`（其 `X'..'` 是位串）、
  浮点字面量始终带小数点；非有限浮点、无值条件与子查询节点会被拒绝，而不是生成
  非法 SQL 或静默放宽索引条件。
- **迁移脚本切分**能正确识别引号字面量（`''` 双写与 MySQL `\` 转义）、`--` 行注释、
  `/* */` 块注释与 PostgreSQL `$tag$ … $tag$` 函数体，其中的 `;` 不再截断语句；
  DDL 注释与索引谓词共用同一套按方言转义的字符串字面量（单一实现，无重复转义逻辑）。

##### 注意 / 兼容性

- `EntityTypeMeta` 新增 `indexes`、`foreign_keys`、`checks`、`table_options`；
  手写结构体字面量需补 `..EntityTypeMeta::default()`。
- `SnapshotColumn` 新增 `default_value`；`SnapshotEntityType` 新增
  `indexes` / `foreign_keys` / `checks` / `table_options`。
- `EntityTypeBuilder::has_index` 返回 `IndexBuilder<'_, T>`（作为语句调用的
  现有代码不受影响）。
- `ensure_created` 仍只建表 + 种子，**不生成**独立索引与外键；完整约束请用
  `MigrationEngine::generate` + `apply`。

---

#### 2. EFCore 实体配置对齐

##### 新增 — EntityTypeBuilder / PropertyBuilder 对齐

- **`HasColumnType`**：`#[column_type("...")]` / `.has_column_type("...")` 原样输出列类型
  （`JSON`、`MEDIUMTEXT`、`ENUM(...)` 等）。
- **`HasPrecision`**：`#[precision(p, s)]` / `.has_precision(p, s)`；Decimal →
  `DECIMAL(p,s)`/`NUMERIC(p,s)`，时间类型 → `DATETIME(p)`/`TIMESTAMP(p)`。
- **`IsFixedLength`**：`#[fixed_length]` / `.is_fixed_length()` → `CHAR(n)`。
- **`HasCollation`**：`#[collation("...")]` / `.has_collation("...")`，列级
  `COLLATE` 放在可空性之前。
- **`HasComment`**：列 `#[comment("...")]` / `.has_comment("...")`；表
  `#[table("t", comment = "...")]` / `entity.has_comment("...")`（MySQL 内联/
  ALTER，PG `COMMENT ON`，SQLite 忽略）。
- **`HasComputedColumnSql`**：`#[computed("expr", stored)]` /
  `.has_computed_column_sql("expr").is_stored()` 生成
  `GENERATED ALWAYS AS (...)`；计算列自动从 INSERT/UPDATE 排除。
- **`HasAlternateKey`**：`entity.has_alternate_key(&[cols])` → 唯一索引
  `ak_<table>_<cols>`，可作为外键引用目标。
- **`ToView` / `HasNoKey` / `ToTable(schema)`**：`#[table("v", view)]`、
  `#[keyless]`、`#[table("t", schema = "...")]` 与 Fluent `to_view` /
  `has_no_key` / `to_schema`。视图不参与建表 DDL；`schema.table` 由各方言/
  Provider 分段引用。
- **`Ignore`**：`entity.ignore("field")`。
- **Fluent 并发/可空**：`.is_concurrency_token()` / `.is_optional()`。
- **`HasIndex(...).IncludeProperties`**：`.include(&[...])` → PostgreSQL
  `INCLUDE (...)`；MySQL/SQLite 输出 warning 并忽略 include。
- **`#[derive(DbEnum)]`**：字符串枚举映射（等价 `HasConversion<string>()`），生成
  `From<Enum> for DbValue`、`TryFrom<DbValue> for Enum`、`as_str()`、
  `from_db_str()`，支持 `#[db_value("...")]`。

##### 迁移 / 快照 / 自动升级

- **快照导出助手**：`build_registered_snapshot` / `save_registered_snapshot`
  从 inventory 注册的实体生成快照（CLI 看不到应用模型），打通
  `rust-ef migration add --snapshot ...`。
- **`DbContext::migrate(dir)`**：等价 EF Core `Database.Migrate()`，加载
  `up.sql`/`down.sql` 并应用待执行迁移。
- **脚本原子性**（PostgreSQL/SQLite）：一次迁移的全部语句 + 历史行在同一事务
  执行，失败回滚；MySQL DDL 隐式提交，仍逐条执行。
- **`generate_from_snapshot`**：CLI 直接对快照做 diff（保留已渲染的部分索引
  谓词等仅存在于快照的字段）。
- SQLite 升级安全：对既有表增删 FK/CHECK 输出 `-- WARNING` 注释而不是非法
  `ALTER TABLE`；`DROP COLUMN`/`DROP TABLE` 与无默认值的 `ADD COLUMN ...
  NOT NULL` 会输出警告注释。
- `split_sql_statements` 尊重单引号字符串（默认值/注释/CHECK 中的 `;`），并
  移除 `--` 注释。
- 快照完整往返列类型、精度/标度、定长、排序规则、注释、计算列、INCLUDE、
  `is_view`、`is_keyless` 与表注释。
- 差分/DDL 支持表注释变更、计算列变更（PostgreSQL 输出 drop/re-add 警告）与
  `schema.table` 分段引用。
- `ensure_deleted` 不再删除视图。

##### 注意 / 兼容性

- `EntityTypeMeta` 新增 `is_view`、`is_keyless`、`comment`；`PropertyMeta` 新增
  `column_type`、`precision`、`scale`、`is_fixed_length`、`collation`、`comment`、
  `computed_sql`、`computed_stored`、`default_value`（列默认值改挂到属性上，移除
  侧表 `column_defaults`）；`SnapshotColumn` / `SnapshotEntityType` /
  `SnapshotIndex` 同步新增字段；手写结构体字面量需补齐（或
  `..EntityTypeMeta::default()`）。
- `#[derive(DbEnum)]` 要求枚举同时 `derive(Default)`（行解析兜底）。
- 完整对照见 `docs/rust-ef/03-entity-design/efcore-parity.md`。

---


#### 3. 可组合谓词与单一条件编译器

##### 破坏性变更

- **`linq!` 条件形式不再需要 `filter` 关键字。** `linq!(filter |b: T| ...)` 改为 `linq!(|b: T| ...)`：裸条件闭包就是谓词形式。它返回 `Predicate<T>` 而不是 `BoolExpr`；接收表达式的 API 放宽为 `impl Into<BoolExpr>`（`DbSet::set_query_filter`、`with_cte_typed` / `with_recursive_cte_typed`），`ModelBuilder::has_query_filter` 改为接收 `impl Into<Predicate<T>>`，因此 `has_query_filter(linq!(|b: Blog| ...))` 还能自动推断 `T`。显式标注过类型的代码（`let e: BoolExpr = linq!(...)`）改为 `.into_expr()`。
- **`QueryBuilder::filter` / `DbSet::filter` 接收谓词而不是闭包。** 签名为 `filter(impl Into<Predicate<T>>)`；手写的 `FnOnce(QueryBuilder<T>) -> QueryBuilder<T>` 闭包不再接受。开发期引入、未发布的 `where_` 已并入 `filter`。
- **无 source 的 `=> order` 糖移除。** `linq!(|b: T| cond => b.col)` 会给出提示并报错；改用 `linq!(ctx.set::<T>(), |b: T| cond => b.col)` 或 `; order_by b.col` 子句。带 source 时该糖照旧可用。
- **未文档化的「类型在前」形式移除。** `linq!(Blog, |b| ...)` 与 `linq!(Blog, b.rating > 5)` 现在报错；请写 `linq!(|b: Blog| ...)`（谓词）或带显式 source（`linq!(ctx.set::<Blog>(); ...)`）。错误信息会给出正确写法。
- **旧的方法链条件编译器已移除。** 所有条件都由同一个布尔编译器编译、经 `QueryBuilder::filter` 应用——一份 AST、一个编码器。删除（内部或 `#[doc(hidden)]`）：`QueryBuilder::{filter_column, filter_not, filter_in, filter_not_in, filter_is_null, filter_is_not_null, filter_between, filter_like, filter_not_like, or_where, where_exists_internal, where_in_subquery_internal, having_internal}`、`QueryState::filters`、`QueryState::append_filter`，以及 `compile::{build_where_clauses, build_where_clause_with_offset, filters_to_and_expr}`。
- **SQL 形态变化**（语义不变）：`!b.flag` 生成 `NOT (flag = ?)` 而非 `flag = ?`；所有条件按表达式树整体加括号，`&&` 右侧的 `OR` 组不再被提升到整条条件。
- **`FilterCondition::new` 标记为 `#[doc(hidden)]`。** 带绑定值的条件请用 `FilterCondition::with_values`（或 `linq!(|b: T| ...)`）；`FilterCondition::new` 仅保留给 `IS NULL` 这类无值算子。

##### 新增

- **`Predicate<T>`：可组合的 WHERE 谓词（对齐 EF Core `PredicateBuilder`）。** 提供 `and` / `or` / `not`、`always()` / `never()` 恒等起点（不会把 `1=1` / `1=0` 写入 SQL），以及可选条件的 `and_opt` / `or_opt` 与状态判断 `is_always` / `is_never`。`QueryBuilder::filter` 以 `AND` 追加谓词（也接受裸 `BoolExpr`），按表达式树顺序登记绑定值，因此 `count()` 与列表查询共用同一套条件。`into_expr()` 与 `BoolExpr ⇄ Predicate<T>` 互转负责与接收表达式的 API 衔接。
- **无值条件 fail-fast。** 自包含 `BoolExpr` 的参数个数大于其携带值个数时（只可能由手写 `FilterCondition::new` 造成），`apply_query_filter` 直接带明确信息 panic，而不是把一个没有值的 `?` 交给驱动。
- **`execute_update` 解析相关子查询**，与 `to_sql` / `count` / `execute_delete` 一致（此前会生成 `FROM ""`）；未添加 `set` 列时返回配置错误。

##### 修复

- **`x.contains(y)` 把变量参数误判成列名。** `linq!` 把任何路径参数都当成列引用，导致 `b.url.contains(keyword)` 编译成 `url IN (<值表达式>)` 而编译失败——这正是最常见的关键字搜索写法。现在只有参数是字段引用（`ids.contains(b.id)`）时才生成 `IN`，否则生成 `LIKE`。
- **条件形式的 `IN` 用错了列。** `linq!(|b: T| ids.contains(b.id))` 现在生成 `b.id IN (...)`，而不是 `ids IN (...)`。
- **`a && (b || c)` 丢失括号分组。** 条件链用「与已有条件整体 OR」来拼 `OR` 组，导致 `&&` 右侧的 `OR` 组绑到了整个左侧（`((a AND b) OR c)`）。这类分组现在编译成自包含谓词再 `AND` 进来。
- **空的 `IN` 列表会生成 `col IN ()`**（非法 SQL）。现在生成 `1 = 0`——空候选集不匹配任何行——可选 ID 过滤条件可以直接传入，不必先判空。

## [2.1.0] — 2026-11-11 — rust-dix 0.10：MEDI scope、类型化 key、动态上下文与异步初始化

> **English** · **简体中文**

### English

#### Breaking

- **DI dependency**: `rust-dix 0.7` → `0.10`. rust-ef 2.1 requires `rust-dix ^0.10`;
  the 0.7–0.9 container types are not compatible, so applications must upgrade in
  lockstep (0.9 → 0.10 is source-compatible).
- **Strict scope validation** (MEDI `ValidateScopes`, default since 0.8): resolving
  the Scoped `DbContext` from the root provider returns
  `RdiError::ScopedFromRootProvider`. Use `provider.scope()` for shared
  resolution, or owned resolution (`get_owned` / `get_keyed_owned` /
  `#[inject(owned)]`), which remains allowed from the root because the instance
  is caller-owned. Temporary escape hatch:
  `ServiceCollection::build_with(ServiceProviderOptions::lenient())`.
- **MEDI registration semantics**: last-registration-wins; `get_all` excludes
  keyed registrations (rust-ef does not rely on it). `try_add_*` keeps `TryAdd`.
- **`RdiError` is `#[non_exhaustive]`** (new variants include
  `ScopedFromRootProvider`, `ProviderDisposed`, `ScopeDisposed`,
  `SyncSingletonDependsOnAsyncService`, `AsyncServiceRequiresGetAsync`).
- **MSRV**: Rust **1.95** (rust-dix 0.10 baseline).
- **`add_dbcontext_keyed` signature**: now accepts
  `impl IDbContextKey + Into<ServiceKey>`. Typed enum keys register a typed
  `ServiceKey`; `&str`/`String` keys remain source-compatible and register as
  string keys. Explicit function pointers or parameter type annotations may need
  adjusting.

#### Added — DI / context features

- **Typed context keys**: `IDbContextKey` plus `DbContextResolver`
  (`get_owned_context` / `get_context`) give compile-time-safe keyed
  registration/resolution while the entity model keeps its stable string identity
  (`#[context("...")]`). `#[derive(DbContextKey)]` implements the official
  rust-dix 0.10 extension contract `From<Key> for ServiceKey`, so rust-dix 0.10
  macro key expressions work end-to-end:
  `#[inject(owned, key = Db::Read)]` resolves the same typed key used by
  `add_dbcontext_keyed(Db::Read, ...)`.
- **Dynamic keyed contexts (rust-dix `AnyKey`)**: `add_dbcontext_anykey(|key,
  options| ...)` registers one fallback for every requested key. Options and the
  connection pool are cached per requested key in a **bounded LRU** (default 256
  keys; `add_dbcontext_anykey_with_capacity` overrides it), reused across scopes;
  exact-key registrations take precedence; AnyKey contexts use the default entity
  model (tenant isolation belongs in query filters). Security: map requested keys
  through an allow-list/tenant table; never interpolate them into SQL or
  connection strings.
- **Async provider initialization**: `add_dbcontext_async` and
  `add_dbcontext_keyed_async` defer provider creation to `build_async().await`
  and surface failures as typed `RdiError` instead of a registration-time panic.
  An optional `DbContextOptionsBuilder::async_preflight` hook runs after the pool
  is created (e.g. async `SELECT 1`) and aborts startup on error. The `DbContext`
  remains a synchronous Scoped service, so owned injection is unchanged; a sync
  `build()` with async registrations returns
  `RdiError::AsyncServiceRequiresBuildAsync`.
- `rust_ef::di` re-exports `ServiceProviderOptions` and `ServiceKey`; all library
  crates opt into `#![forbid(unsafe_code)]` and the repository ships `SECURITY.md`.

#### Added — engineering / security baseline

- CI: RustSec `cargo audit` (replaces the `rustsec/audit-check` action), MSRV
  1.95 job, `rustdoc -D warnings`, and a single-`rust-dix`-version check.
- Publish workflow: version/tag preflight, fmt/clippy/tests/package checks,
  RustSec audit gate, dependency-order publishing with idempotent retries and
  crates.io visibility waits.
- Tests: typed keys (derive + macro `key = Expr` handler injection) and
  entity-model selection, AnyKey per-key isolation/caching, bounded-LRU eviction
  and exact-key precedence, async registration/preflight and typed failure paths,
  `String`/`ServiceKey` compatibility, strict/lenient scope, disposal.
- Docs: crate READMEs rewritten for the current API, `docs/v2.1-migration-guide.md`,
  `docs/rust-dix-0.10-adoption.md`, release checklist, rust-dix 0.10 handbook notes.

#### Migration from 2.0

- Upgrade `rust-dix` to 0.10 and the toolchain to Rust 1.95.
- Replace root `provider.get::<DbContext>()` with `provider.scope()` (shared) or
  `get_owned()` (owned); see `docs/v2.1-migration-guide.md`.
- Typed keys (use `#[derive(DbContextKey)]`), AnyKey and async registration are
  additive; existing string-keyed registration, owned handler patterns and query
  behavior are unchanged.

### 简体中文

#### 破坏性变更

- **DI 依赖**：`rust-dix 0.7` → `0.10`。rust-ef 2.1 要求 `rust-dix ^0.10`；
  0.7–0.9 的容器类型互不兼容，应用必须同步升级（0.9→0.10 源码兼容）。
- **严格 scope 校验**（MEDI `ValidateScopes`，0.8 起默认）：从根 provider 解析
  Scoped `DbContext` 返回 `RdiError::ScopedFromRootProvider`。共享解析请在
  `provider.scope()` 内进行；owned 解析（`get_owned` / `get_keyed_owned` /
  `#[inject(owned)]`）仍可从根解析（实例归调用方所有）。迁移期逃生门：
  `ServiceCollection::build_with(ServiceProviderOptions::lenient())`。
- **MEDI 注册语义**：后注册优先；`get_all` 不再包含 keyed 注册（rust-ef 不依赖）；
  `try_add_*` 保持 `TryAdd` 语义。
- **`RdiError` 标记 `#[non_exhaustive]`**（新增 `ScopedFromRootProvider`、
  `ProviderDisposed`、`ScopeDisposed`、`SyncSingletonDependsOnAsyncService`、
  `AsyncServiceRequiresGetAsync` 等变体）。
- **MSRV**：Rust **1.95**（rust-dix 0.10 基线）。
- **`add_dbcontext_keyed` 签名**：改为接受 `impl IDbContextKey + Into<ServiceKey>`。
  typed enum key 注册为 typed `ServiceKey`；`&str`/`String` 保持源码兼容（仍是 string key）。
  显式函数指针/参数类型标注可能需要调整。

#### 新增 —— DI / 上下文能力

- **类型化 context key**：`IDbContextKey` + `DbContextResolver`
  （`get_owned_context` / `get_context`），keyed 注册/解析获得编译期安全，实体模型
  仍使用稳定字符串（`#[context("...")]`）。`#[derive(DbContextKey)]` 实现 rust-dix 0.10
  官方扩展契约 `From<Key> for ServiceKey`，因此 0.10 的宏 key 表达式可端到端使用：
  `#[inject(owned, key = Db::Read)]` 与 `add_dbcontext_keyed(Db::Read, ...)` 使用同一个
  typed key。
- **动态 keyed 上下文（rust-dix `AnyKey`）**：
  `add_dbcontext_anykey(|key, options| ...)` 为一个兜底注册服务任意 key；options 与
  连接池按请求 key 缓存（有界 LRU，默认 256 个 key，
  `add_dbcontext_anykey_with_capacity` 可调），跨 scope 复用；精确 key 注册优先；
  AnyKey 上下文使用默认实体模型（租户隔离由查询过滤器负责）。安全提示：请求 key 必须
  经白名单/租户表映射，禁止直接拼入 SQL 或连接串。
- **异步 provider 初始化**：`add_dbcontext_async` 与
  `add_dbcontext_keyed_async` 把 provider 创建推迟到 `build_async().await`，失败以
  类型化 `RdiError` 返回（不再在注册期 panic）；可选
  `DbContextOptionsBuilder::async_preflight` 在连接池创建后执行异步自检，失败中止启动。
  `DbContext` 仍是同步 Scoped 服务，owned 注入方式不变；同步 `build()` 遇到异步注册
  返回 `RdiError::AsyncServiceRequiresBuildAsync`。
- `rust_ef::di` 重新导出 `ServiceProviderOptions` 与 `ServiceKey`；全部库 crate 启用
  `#![forbid(unsafe_code)]`，仓库新增 `SECURITY.md`。

#### 新增 —— 工程与安全基线

- CI：RustSec `cargo audit`（替代 `rustsec/audit-check` action）、MSRV 1.95 job、
  `rustdoc -D warnings`、单一 rust-dix 版本检查。
- 发布工作流：版本/tag preflight、fmt/clippy/test/package 检查、RustSec 审计门禁、
  依赖顺序发布 + 幂等重试 + crates.io 可见性等待。
- 测试：类型化 key（派生 + Handler 宏 key 表达式注入）与实体模型选择、AnyKey
  隔离/缓存/有界 LRU 淘汰/精确 key 优先级、异步注册/async preflight 与类型化失败路径、
  `String`/`ServiceKey` 兼容、严格/lenient scope、释放。
- 文档：各 crate README 按当前 API 重写、`docs/v2.1-migration-guide.md`、
  `docs/rust-dix-0.10-adoption.md`、发布清单、rust-dix 0.10 手册说明。

#### 从 2.0 迁移

- 升级 `rust-dix` 到 0.10、工具链到 Rust 1.95。
- 根解析 `provider.get::<DbContext>()` 改为 `provider.scope()`（共享）或
  `get_owned()`（owned）；详见 `docs/v2.1-migration-guide.md`。
- 类型化 key（使用 `#[derive(DbContextKey)]`）、AnyKey、异步注册均为新增能力；既有字符串
  key 注册、owned Handler 模式与查询行为不变。

## [2.0.1] — 2026-11-09 — Database driver security upgrade

### English

#### Security

- **MySQL driver: sqlx 0.8.0 → 0.9.0.** Fixes RUSTSEC-2024-0363 / GHSA-xmrp-424f-vfpx (binary-protocol length truncation could let an oversized value be reinterpreted as protocol commands).
- **SQLite driver: rusqlite 0.31 → 0.41.1 (libsqlite3-sys 0.39.1).** The bundled engine is SQLite 3.54.0, fixing RUSTSEC-2026-0459 / CVE-2026-119375 (uninitialized page-cache memory when a mismatched `-wal` sibling is opened).
- **RSA auth backend upgraded to `rsa` 0.10.0.** sqlx 0.9 makes RSA password auth opt-in; the provider enables the `rsa` feature so MySQL 8's `caching_sha2_password` keeps working over plaintext (local dev/tests). `sqlx-mysql 0.9` accepts `rsa >= 0.10.0-rc.18`, which resolves to the fixed `rsa 0.10.0`; RUSTSEC-2023-0071 (Marvin timing attack) no longer applies.
- **Removed unmaintained `paste`** (RUSTSEC-2024-0436) by dropping the sqlx umbrella crate.
- Audit result: **0 advisories across 290 locked packages** (previously 5 advisories across 330 packages, including `libsqlite3-sys 0.28` and `sqlx 0.8.0`).

#### Changed

- The MySQL provider now depends on `sqlx-core` / `sqlx-mysql` 0.9 directly instead of the `sqlx` umbrella. The umbrella resolves its optional SQLite driver into the lock graph even with `default-features = false`, which conflicts with rusqlite's `libsqlite3-sys 0.39` over `links = "sqlite3"`; depending on the driver crate keeps both providers on their fixed native libraries and removes unused drivers from the build.
- Enabled the `rsa` backend on `sqlx-mysql` (resolves to `rsa 0.10.0`) so plaintext MySQL 8 authentication via `caching_sha2_password` is not silently lost; TLS remains the secure-by-default transport.
- Provider-generated dynamic SQL is wrapped in `AssertSqlSafe` (sqlx 0.9 requirement); runtime values remain bound parameters, identifiers still come from compile-time entity metadata.
- The SQLite provider now ships a small `r2d2::ManageConnection` implementation in `pool_strategy.rs` and no longer depends on `r2d2_sqlite`. The latest `r2d2_sqlite` (0.35) pins rusqlite 0.40 / libsqlite3-sys 0.38, which is affected by RUSTSEC-2026-0459; the manager only opens the file and leaves WAL/busy-timeout setup to the existing customizer.
- PostgreSQL/MySQL integration tests now panic when a configured `RUST_EF_PG_URL` / `RUST_EF_MYSQL_URL` cannot be reached instead of printing `skip` and returning. A broken CI service container can no longer produce a false-green test job.
- PostgreSQL provider dependencies were already current and are unchanged: `tokio-postgres 0.7.18`, `deadpool-postgres 0.14.2`, `postgres-native-tls 0.5.3`, `native-tls 0.2.18`.

#### Compatibility

- `MySqlProvider::from_pool` and `DbContextOptionsBuilderExt::use_mysql_with_pool` now use `sqlx-mysql 0.9`'s `MySqlPool` / `MySqlPoolOptions`. If an application builds a pool with `sqlx 0.8` and passes it to these optional APIs, align the application's `sqlx` dependency to 0.9. No other public API or query behavior changed.
- New MSRV floor inherited from sqlx 0.9: Rust 1.94; the workspace and all crates now declare `rust-version = "1.94"`.

#### Verified

- `cargo audit --file Cargo.lock`: 0 vulnerabilities (RustSec advisory DB, 1429 advisories).
- `cargo test --workspace --all-features -- --skip postgres --skip mysql`: 370 passed, 0 failed, 18 ignored.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`: 0 warnings.
- `cargo fmt --all -- --check`: pass.
- `cargo bench --workspace --no-run`: all benchmarks compile.

### 简体中文

#### 安全

- **MySQL 驱动：sqlx 0.8.0 → 0.9.0。** 修复 RUSTSEC-2024-0363 / GHSA-xmrp-424f-vfpx（二进制协议长度截断，超大值可能被解释为协议命令）。
- **SQLite 驱动：rusqlite 0.31 → 0.41.1（libsqlite3-sys 0.39.1）。** 内置 SQLite 3.54.0，修复 RUSTSEC-2026-0459 / CVE-2026-119375（打开页大小不匹配的 `-wal` 伴随文件时可能返回未初始化的页缓存内存）。
- **RSA 后端从 `rsa` 0.9 升级到 `rsa` 0.10.0。** sqlx 0.9 将 RSA 密码认证改为可选；provider 启用 `rsa` feature，使 MySQL 8 的 `caching_sha2_password` 在明文连接（本地开发/测试）下继续可用。`sqlx-mysql 0.9` 接受 `rsa >= 0.10.0-rc.18`，实际解析到已修复的 `rsa 0.10.0`；RUSTSEC-2023-0071（Marvin 时序攻击）不再适用。
- **移除不再维护的 `paste`**（RUSTSEC-2024-0436），不再依赖 sqlx umbrella。
- 审计结果：**290 个锁定依赖 0 个漏洞**（升级前 330 个依赖中 5 个漏洞，含 `libsqlite3-sys 0.28` 与 `sqlx 0.8.0`）。

#### 变更

- MySQL provider 直接从 `sqlx-core` / `sqlx-mysql` 0.9 取驱动，不再使用 `sqlx` umbrella。umbrella 即使关闭默认 feature 也会把可选 SQLite 驱动纳入锁定图，与 rusqlite 的 `libsqlite3-sys 0.39` 在 `links = "sqlite3"` 上冲突；直接依赖驱动 crate 可让两个 provider 各自使用已修复的原生库，并把无用驱动移出构建。
- 启用 `sqlx-mysql` 的 `rsa` 后端（解析到 `rsa 0.10.0`），避免明文 MySQL 8 `caching_sha2_password` 认证能力静默丢失；TLS 仍是默认的安全传输方式。
- provider 生成的动态 SQL 使用 `AssertSqlSafe` 包装（sqlx 0.9 要求）；运行时值仍走绑定参数，标识符仍来自编译期实体元数据。
- SQLite provider 在 `pool_strategy.rs` 内实现了一个很小的 `r2d2::ManageConnection`，不再依赖 `r2d2_sqlite`。最新 `r2d2_sqlite`（0.35）仍锁定 rusqlite 0.40 / libsqlite3-sys 0.38（受 RUSTSEC-2026-0459 影响）；新 manager 只负责打开文件，WAL / busy-timeout 仍由现有 customizer 设置。
- PostgreSQL/MySQL 集成测试在配置了 `RUST_EF_PG_URL` / `RUST_EF_MYSQL_URL` 但连接失败时改为 panic，不再打印 `skip` 后返回；CI 数据库服务异常不会再产生假绿。
- PostgreSQL provider 依赖本已是最新，保持不变：`tokio-postgres 0.7.18`、`deadpool-postgres 0.14.2`、`postgres-native-tls 0.5.3`、`native-tls 0.2.18`。

#### 兼容性

- `MySqlProvider::from_pool` 与 `DbContextOptionsBuilderExt::use_mysql_with_pool` 现在使用 `sqlx-mysql 0.9` 的 `MySqlPool` / `MySqlPoolOptions`。如果应用用 `sqlx 0.8` 构建连接池并传给这两个可选 API，请把应用的 `sqlx` 依赖对齐到 0.9。其余公共 API 与查询行为不变。
- 继承 sqlx 0.9 的 MSRV：Rust 1.94；workspace 与所有 crate 现已声明 `rust-version = "1.94"`。

#### 验证

- `cargo audit --file Cargo.lock`：0 漏洞（RustSec 1429 条公告库）。
- `cargo test --workspace --all-features -- --skip postgres --skip mysql`：370 通过，0 失败，18 忽略。
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`：0 warning。
- `cargo fmt --all -- --check`：通过。
- `cargo bench --workspace --no-run`：全部基准编译通过。

## [2.0.0] — 2026-10-22 — EF Core-style transactions

### English

#### Breaking

- **`begin_transaction` is now context-scoped**: it returns an `ITransaction` and registers the transaction on the `DbContext`, matching EF Core's `IDbContextTransaction` / `CurrentTransaction` model. Queries, navigation loading, bulk DML, raw SQL and `save_changes()` all join it; nothing is committed until `commit()` is called. The previous standalone behavior (queries and `save_changes()` ignored the handle) is removed.
- **Removed `DbContext::transaction` / `transaction_with`**: use `begin_transaction` / `begin_transaction_with` and explicit `commit()` / `rollback()`, or `use_transaction` for the `Ok`-commit / `Err`-rollback closure form.
- **Removed `TxOutcome`**: a business rollback now calls `txn.rollback().await?` and returns the business value directly. This removes the extra three-state transaction concept.
- **`ITransaction::is_scoped` and `DbTransaction::new` removed**: all transactions returned by `DbContext` are scoped; `DbTransaction` handles are created only by the context.
- **`DbContext::transaction_mut` removed**: use the handle returned by `begin_transaction` for savepoints/isolation; `use_transaction` no longer exposes an ambient handle.
- **`IAsyncConnection::discard` added**: custom providers must implement it to close a connection (forcing DB rollback) when a transaction is dropped unfinished or commit/rollback fails.
- **`save_changes()` inside `begin_transaction` no longer self-commits**: it flushes to the active transaction and uses a savepoint, like `use_transaction`.

#### Reliability

- **Drop never returns an open transaction to the pool**: dropping an unfinished transaction synchronously discards the connection when idle (MySQL/PostgreSQL close it; SQLite runs ROLLBACK); if a statement is in flight, a background task rolls back and discards. `SharedTxn::drop` is a final fallback when the runtime is gone.
- **Failed COMMIT/ROLLBACK discards the connection**: the transaction state may be unknown after an error, so the connection is closed instead of being recycled.
- **Drop captures the runtime**: a transaction handle stores the Tokio runtime at begin time, so dropping it outside a Tokio context can still schedule the busy-path rollback (best effort; `panic = "abort"` cannot run `Drop`).

#### Migration from 1.x

```rust
// 1.x
let result = ctx.transaction(|ctx| Box::pin(async move {
    // ...
    Ok(TxOutcome::Rollback(BizResult::Rejected))
})).await?;

// 2.0
let txn = ctx.begin_transaction().await?;
// ...
txn.rollback().await?;
ctx.clear_tracking();
let result = BizResult::Rejected;
```

- Replace `transaction` with `begin_transaction` + `commit` / `rollback`.
- Replace `transaction_with(level, ...)` with `begin_transaction_with(level)`.
- Replace `TxOutcome::Commit(v)` with `txn.commit().await?` then return `v`.
- Replace `TxOutcome::Rollback(v)` with `txn.rollback().await?`, `ctx.clear_tracking()`, then return `v`.
- Existing `use_transaction` code continues to work: `Ok` commits, `Err` rolls back.

### 简体中文

#### 破坏性变更

- **`begin_transaction` 改为上下文作用域**：返回 `ITransaction`，并把事务注册到 `DbContext`，与 EF Core 的 `IDbContextTransaction` / `CurrentTransaction` 对齐。查询、导航加载、批量 DML、raw SQL 与 `save_changes()` 都会加入；只有调用 `commit()` 才提交。旧的 standalone 行为（查询和 `save_changes()` 不加入句柄）已移除。
- **移除 `DbContext::transaction` / `transaction_with`**：改用 `begin_transaction` / `begin_transaction_with` 显式 `commit()` / `rollback()`，或保留 `use_transaction` 的 `Ok` 提交 / `Err` 回滚闭包形式。
- **移除 `TxOutcome`**：业务回滚改为 `txn.rollback().await?` 后直接返回业务值，去掉额外的三态事务概念。
- **移除 `ITransaction::is_scoped` 与 `DbTransaction::new`**：`DbContext` 返回的事务全部是作用域事务；`DbTransaction` 句柄只由 context 创建。
- **移除 `DbContext::transaction_mut`**：savepoint/isolation 直接使用 `begin_transaction` 返回的句柄；`use_transaction` 不再暴露 ambient 句柄。
- **新增 `IAsyncConnection::discard`**：自定义 provider 必须实现，用于事务未完成即 drop 或 commit/rollback 失败时关闭连接、强制数据库回滚。
- **`begin_transaction` 内的 `save_changes()` 不再自行提交**：只 flush 到当前事务并通过 savepoint 保护，与 `use_transaction` 一致。

#### 可靠性

- **未完成事务的 Drop 不会把开启的事务放回连接池**：连接空闲时同步 `discard`（MySQL/PostgreSQL 关闭连接，SQLite 执行 ROLLBACK）；有语句正在使用时，后台任务 rollback + discard。`SharedTxn::drop` 是 runtime 已关闭时的最终兜底。
- **COMMIT/ROLLBACK 失败会 discard 连接**：错误后事务状态可能不确定，连接直接关闭，不复用。
- **Drop 捕获 runtime**：事务句柄在 begin 时保存 Tokio runtime，因此在非 Tokio 上下文 drop 仍可调度忙路径回滚（best effort；`panic = "abort"` 无法执行 Drop）。

#### 从 1.x 迁移

```rust
// 1.x
let result = ctx.transaction(|ctx| Box::pin(async move {
    // ...
    Ok(TxOutcome::Rollback(BizResult::Rejected))
})).await?;

// 2.0
let txn = ctx.begin_transaction().await?;
// ...
txn.rollback().await?;
ctx.clear_tracking();
let result = BizResult::Rejected;
```

- `transaction` → `begin_transaction` + `commit` / `rollback`；
- `transaction_with(level, ...)` → `begin_transaction_with(level)`；
- `TxOutcome::Commit(v)` → `txn.commit().await?` 后返回 `v`；
- `TxOutcome::Rollback(v)` → `txn.rollback().await?`、`ctx.clear_tracking()` 后返回 `v`；
- 原有 `use_transaction` 代码保持可用：`Ok` 提交，`Err` 回滚。

## [1.9.0] — 2026-10-21 — Transaction completeness & keyed read/write separation

### English

#### Fixed

- **Transaction scope**: statements issued inside `use_transaction` now share the transaction's connection. Previously only the DML executed by `save_changes` joined the ambient transaction; high-level queries, navigation/lazy loading, `sql_query`, `execute_update` and `execute_delete` acquired separate pooled connections. As a result, a query could not observe the handler's uncommitted writes, and bulk DML committed immediately outside the transaction (so it could not be rolled back).
- **Savepoint per scoped save**: `save_changes()` inside `use_transaction` / `transaction` wraps its DML in a savepoint and rolls back to it on failure, leaving the outer transaction usable (matching EF Core). Standalone `begin_transaction` handles keep the legacy behavior.
- **No-op save fast path**: `save_changes()` with nothing pending returns `{ added: 0, updated: 0, deleted: 0 }` without opening a transaction or savepoint.
- **SQLite pool acquisition**: pooled connection acquisition now runs on `spawn_blocking`, so a saturated write pool does not block Tokio workers. The default acquisition timeout remains 30s (r2d2's historical default) and is configurable via `SqliteOptions::pool_acquire_timeout`.
- **MySQL text protocol**: transaction control (`START TRANSACTION`, `SET TRANSACTION`, `COMMIT`, `ROLLBACK`, savepoints) and DDL now use `sqlx::raw_sql`; MySQL 8.4 rejects these statements through the prepared-statement protocol (error 1295).
- **Migration primary keys**: primary-key columns are always emitted as `NOT NULL` (SQL primary keys cannot be nullable), and MySQL `AUTO_INCREMENT` is placed after the nullability clause. Fixes MySQL error 1171 and PostgreSQL `SERIAL NULL` primary keys.
- **Aggregate decoding**: MySQL `COUNT(*)`/`BIGINT` values are decoded as `i64` before the bool candidate, and PostgreSQL row conversion tries the actual Rust type instead of trusting a column OID, avoiding `Row::get` panics on integer/aggregate columns.
- **Numeric parameters**: MySQL only decodes `TINYINT` as bool (so IDs are not corrupted), and PostgreSQL numeric parameters adapt to the server-inferred type, so `double precision` columns can be compared with integer literals.

#### Added

- **`DbContext::transaction` + `TxOutcome`**: handler-level unit of work. The closure returns `TxOutcome::Commit(value)` or `TxOutcome::Rollback(value)`; both yield `Ok(value)`, while `Err` still rolls back and propagates. `Rollback` also detaches tracked entities.
- **`DbContext::clear_tracking`**: detaches every tracked entity and clears the change tracker.
- **Drop-rolls-back**: dropping a transaction handle without committing rolls it back on a background task (best effort; requires a Tokio runtime).
- **Isolation at transaction start**: `begin_transaction_with` / `use_transaction_with` / `transaction_with` apply the isolation level before the first statement. MySQL sets it before `START TRANSACTION`; PostgreSQL applies it after `BEGIN` but before any query; SQLite accepts only `Serializable`.
- **Options APIs for all providers**: `use_sqlite_with(path, |o| ...)`, `use_mysql_with(cs, |o| ...)`, `use_postgres_with(cs, |o| ...)`. Each delegate configures a provider-specific options builder (pool size, TLS, SQLite acquisition timeout), so new features can be added without more `use_*` methods. Existing `use_*` / `use_*_with_pool` / `use_*_with_tls` methods are unchanged.
- **Keyed shared entity model**: `use_default_entity_model()` lets read/write replica contexts share the default entity model instead of being filtered by `#[context(key)]`.

#### Changed

- **`use_transaction` behavior**: queries, navigation loading, `sql_query`, `execute_update` and `execute_delete` now join the ambient transaction. `begin_transaction` remains a standalone handle (queries and `save_changes()` do not join it) for backward compatibility; use `transaction` for a context-scoped unit of work.
- **Isolation semantics**: `set_isolation` keeps its legacy provider-specific behavior (SQLite PRAGMA, MySQL `SET TRANSACTION`, PostgreSQL). The new `*_with` entry points are the portable, validated way to set isolation at transaction start.
- **Read/write separation recipe**: documented as two keyed `DbContext`s (EF Core style); no `use_*_read_write` API. Pool sizing for the write context uses the provider's delegate (e.g. `use_sqlite_with(..., |o| o.max_pool_size(1))`, `use_mysql_with(..., |o| o.max_pool_size(1))`, `use_postgres_with(..., |o| o.pool_size(1))`).

### 简体中文

#### 修复

- **事务覆盖范围**：`use_transaction` 内的所有语句现在共享事务连接。此前只有 `save_changes` 执行的 DML 加入环境事务；查询、导航/懒加载、`sql_query`、`execute_update` 与 `execute_delete` 会各自从连接池取新连接，导致查询读不到本事务未提交的写，批量 DML 也会立即提交、无法随事务回滚。
- **作用域内每次 save 使用 savepoint**：`use_transaction` / `transaction` 内的 `save_changes()` 会把本次 DML 包在 savepoint 中，失败时回滚到该 savepoint，外层事务仍可继续（与 EF Core 一致）。独立的 `begin_transaction` 句柄保持旧行为。
- **空保存快速路径**：没有待保存变更时，`save_changes()` 直接返回 `{ added: 0, updated: 0, deleted: 0 }`，不开启事务或 savepoint。
- **SQLite 池获取**：连接池获取改为 `spawn_blocking`，写池饱和时不会阻塞 Tokio worker；默认超时保持 r2d2 历史的 30s，可通过 `SqliteOptions::pool_acquire_timeout` 配置。
- **MySQL 文本协议**：事务控制（`START TRANSACTION`、`SET TRANSACTION`、`COMMIT`、`ROLLBACK`、savepoint）与 DDL 改用 `sqlx::raw_sql`；MySQL 8.4 的预处理协议会拒绝这些语句（错误 1295）。
- **迁移主键**：主键列始终生成 `NOT NULL`（SQL 主键不能为 NULL），MySQL 的 `AUTO_INCREMENT` 放在可空性之后。修复 MySQL 错误 1171 与 PostgreSQL 的 `SERIAL NULL` 主键。
- **聚合值解码**：MySQL 的 `COUNT(*)`/`BIGINT` 先按 `i64` 解码，再尝试 bool；PostgreSQL 行转换按实际 Rust 类型尝试，而不是只信任列 OID，避免整数/聚合列触发 `Row::get` panic。
- **数值参数**：MySQL 只有 `TINYINT` 才按 bool 解码（避免 ID 被破坏）；PostgreSQL 数值参数按服务端推断的类型适配，`double precision` 列可以和整数字面量比较。

#### 新增

- **`DbContext::transaction` + `TxOutcome`**：以 handler 为单位的工作单元。闭包返回 `TxOutcome::Commit(value)` 或 `TxOutcome::Rollback(value)`，两者都向外返回 `Ok(value)`；`Err` 仍会回滚并传播。`Rollback` 同时 detach 所有跟踪实体。
- **`DbContext::clear_tracking`**：detach 所有跟踪实体并清空 ChangeTracker。
- **Drop 自动回滚**：未提交就 drop 的事务句柄会在后台任务中回滚（best effort，需要 Tokio runtime）。
- **事务开始时指定隔离级别**：`begin_transaction_with` / `use_transaction_with` / `transaction_with` 在首条语句前应用隔离级别。MySQL 在 `START TRANSACTION` 前设置；PostgreSQL 在 `BEGIN` 后、首条查询前设置；SQLite 只接受 `Serializable`。
- **所有 provider 的 options API**：`use_sqlite_with(path, |o| ...)`、`use_mysql_with(cs, |o| ...)`、`use_postgres_with(cs, |o| ...)`。delegate 配置各 provider 的 options（池大小、TLS、SQLite 获取超时），后续扩展无需新增 `use_*` 方法。原有 `use_*` / `use_*_with_pool` / `use_*_with_tls` 保持不变。
- **Keyed 共享实体模型**：`use_default_entity_model()` 让读写副本 context 共享默认实体模型，而不是按 `#[context(key)]` 过滤。

#### 变更

- **`use_transaction` 行为**：查询、导航、`sql_query`、`execute_update`、`execute_delete` 现在加入环境事务。`begin_transaction` 保持独立句柄语义（查询和 `save_changes()` 不加入），以兼容旧代码；需要上下文级工作单元时使用 `transaction`。
- **隔离级别语义**：`set_isolation` 保留各 provider 的旧行为（SQLite PRAGMA、MySQL `SET TRANSACTION`、PostgreSQL）；新的 `*_with` 入口是跨库、经过校验的隔离级别设置方式。
- **读写分离方式**：文档改为 EF Core 推荐的 keyed 双 `DbContext`；不新增 `use_*_read_write` 方法。写 context 的池大小通过各 provider 的 delegate 设置（如 `use_sqlite_with(..., |o| o.max_pool_size(1))`、`use_mysql_with(..., |o| o.max_pool_size(1))`、`use_postgres_with(..., |o| o.pool_size(1))`）。

---

## [1.8.4] — 2026-09-09 — Fix crates.io README mojibake

> **English** · **简体中文**

### English

#### Fixed

- **README / docs encoding**: replaced corrupted `U+FFFD` sequences in crate READMEs and Chinese docs with the intended `—` / `→` (and restored Chinese text), so crates.io no longer renders garbled `????` in package pages.

### 简体中文

#### 修复

- **README / 文档编码**：清除 crate README 与中文文档中的损坏字符 `U+FFFD`，恢复为正确的 `—` / `→` 与中文文案，修复 crates.io 页面 README 乱码。

## [1.8.3] — 2026-09-01 — EntityType String FK compile fix

> **English** · **简体中文**

### English

#### Fixed

- **`#[derive(EntityType)]`**: `set_foreign_key` codegen no longer emits `key as _` for non-integer FK fields (e.g. `String` / UUID). Cascade auto-increment fixup arms are generated only for integer FK types, restoring compile for String-keyed entities such as docbit.

### 简体中文

#### 修复

- **`#[derive(EntityType)]`**：非整数外键（如 `String`/UUID）不再生成 `i64 as _` 赋值；仅整数 FK 生成 cascade 回填臂，修复 docbit 等 String 主键实体的编译失败。

## [1.8.2] — 2026-09-01 — rust-dix 0.7

> **English** · **简体中文**

### English

#### Changed

- **DI**: depend on `rust-dix 0.7` (inject diagnostics, built-in `ScopeFactory`, stricter async `build()`).

### 简体中文

#### 变更

- **DI**：依赖升级到 `rust-dix 0.7`。

## [1.8.1] — 2026-08-16 — crates.io 再发布对齐 · Re-release alignment

> **English** · **简体中文**

### English

On top of 1.8.0 (ChangeTracker architecture redesign + EntitySnapshot), the `rust-ef`
crate family has been re-published to crates.io and is now managed under the
`Rust-Framework` organization.

### Changed

- **crates.io re-publish**: `rust-ef` / `rust-ef-macros` / `rust-ef-sqlite` /
  `rust-ef-postgres` / `rust-ef-mysql` aligned; repository metadata (`license`,
  `repository`) aligned with the GitHub repo.
- **Automated publishing**: new GitHub Actions `publish.yml` publishes crates in
  dependency order on `v*` tag push.
- **Docs landing page**: added `docs/README.md` bilingual navigation.

> Maintenance release; the runtime API is unchanged.

### 简体中文

v1.8.1 为发布维护迭代，在 1.8.0（ChangeTracker 架构重设计 + EntitySnapshot）基础上
将 `rust-ef` 全系 crate 重新发布到 crates.io，归入 `Rust-Framework` 组织统一管理。
不改变运行时 API。

### Changed

- **crates.io 再发布**：`rust-ef` / `rust-ef-macros` / `rust-ef-sqlite` / `rust-ef-postgres`
  / `rust-ef-mysql` 全系重新发布对齐；仓库元数据（`license`、`repository`）对齐 GitHub 仓库。
- **自动化发布**：新增 GitHub Actions `publish.yml`，推送 `v*` tag 时按依赖顺序自动发布。
- **文档落地页**：新增 `docs/README.md` 中英文档导航入口。

---

## [1.8.0] — 2026-07-10 — 深度性能优化迭代（ChangeTracker 架构重设计 + EntitySnapshot）

### Summary

v1.8.0 是深度性能优化迭代，包含两项架构级变更和一项分配瓶颈消除：

1. **EntitySnapshot 类型**（迭代 1）：`snapshot()` / `key_values()` 返回类型从
   `HashMap<String, DbValue>` 改为 `EntitySnapshot`（`Box<[(&'static str, DbValue)]>`），
   消除每次调用的 HashMap 分配 + N 个 String 键分配。22 个调用点全部适配。
2. **ChangeTracker 单一跟踪源**（迭代 2，**Breaking Change**）：跟踪状态从 `DbSet`
   内联移至 `ChangeTracker`，`DbSet` 仅持有 `entity + entry_id`。变更操作入口从
   `db_set.add()` 移至 `ctx.add::<T>()`，符合 EFCore 模式。
3. **sql_cache 移除**（迭代 3）：移除 per-row UPDATE 中命中率 ≈ 0% 的 `sql_cache`，
   消除每行 2 String + 1 Vec 键分配。

> **迁移指南**：详见 [`docs/v1.8-migration-guide.md`](docs/v1.8-migration-guide.md)

### Added

- **`EntitySnapshot` 类型**（`crates/core/src/entity_snapshot.rs`）：不可变实体快照，
  内部用 `Box<[(&'static str, DbValue)]>`，单次堆分配，字段名为编译期 `&'static str`。
  - `get(field)` — O(n) 线性查找（典型 5-10 字段，性能影响可忽略）
  - `iter()` / `len()` / `is_empty()` — 不可变迭代器
  - `PartialEq` — 顺序无关比较
  - `From<Vec<(&'static str, DbValue)>>` / `Default` / `Debug` / `Clone`
  - 8 个单元测试覆盖构造、查找、迭代、等值比较、克隆

- **`DbContext` 变更操作方法**：`add` / `attach` / `update` / `upsert` /
  `remove_at` / `remove_all` / `load_all` — 统一在 `DbContext` 上调用，
  内部自动注册 `ChangeTracker` 状态。

- **`bench_snapshot.rs` 基准测试**：直接基准 `entity.snapshot()` 和
  `entity.key_values()` 的分配开销（5 字段 / 10 字段实体，批量 1000 实体）。

- **迁移指南**（`docs/v1.8-migration-guide.md`）：涵盖 DbContext API 变更、
  `snapshot()` / `key_values()` 返回类型变更、手动 `IEntitySnapshot` impl 迁移、
  正则表达式批量替换表。

### Changed — 架构重设计

#### 迭代 1（P1）：EntitySnapshot 类型

- **`entity.rs` trait 签名变更**：`IEntitySnapshot::snapshot()` 和
  `IGetKeyValues::key_values()` 返回类型 `HashMap<String, DbValue>` → `EntitySnapshot`
- **宏生成代码变更**（`macros/src/entity/gen.rs`）：`HashMap::new() + insert` →
  `EntitySnapshot::new(vec![...])`
- **22 个调用点适配**：`db_set.rs`、`executor_dml.rs`、`executor.rs`、
  `navigation_loader.rs`、`model_builder.rs`、`set_ops.rs` 等

#### 迭代 2（P1）：ChangeTracker 单一跟踪源

- **`tracking.rs` 重设计**：删除 `PropertySnapshot`（String-based 死代码）；
  `TrackerEntry` 改为 `{ id, type_id, type_name, state, original: Option<EntitySnapshot>,
  modified_properties, is_upsert }`，存储在 `HashMap<u64, TrackerEntry>`
- **`db_set.rs` 重设计**：`TrackedEntry<T>` → `DbSetEntry<T> { entity, entry_id }`，
  移除 `state` / `original` / `modified_properties` / `is_upsert` 字段
- **`set_ops.rs` 重设计**：`ErasedSetOps` 方法签名增加 `&ChangeTracker` /
  `&mut ChangeTracker` 参数；`SetOps<E>` impl 通过 `entry_id` join DbSet 与 tracker
- **`save_pipeline.rs` 更新**：所有 saver 方法调用传递 `&self.change_tracker`
- **`context.rs` 更新**：新增 `ctx.add::<T>()` / `ctx.attach::<T>()` /
  `ctx.update::<T>()` / `ctx.upsert::<T>()` / `ctx.remove_at::<T>()` /
  `ctx.remove_all::<T>()` / `ctx.load_all::<T>()`
- **`cascade.rs` 更新**：`resolve_delete_behavior` 移入（保持 set_ops.rs ≤500 行）

#### 迭代 3（P2）：sql_cache 移除

- **`executor_dml.rs`**：移除 `sql_cache: HashMap<(String, Vec<String>, String), String>`
  及 `use std::collections::HashMap` import；per-row UPDATE 直接调用
  `gen.update(table_name, &set_cols, &where_clause)`

### Removed

- **`save_one_set()` 函数**（`db_context/save_phases.rs`）：独立 `DbSet` 保存入口
  已移除，统一使用 `DbContext::save_changes()`
- **`PropertySnapshot` 结构体**（`tracking.rs`）：String-based 死代码
- **`track_entity()` / `detect_changes_with_properties()` / `update_snapshot()`**
  （`tracking.rs`）：String-based 死代码方法
- **`TrackedEntry<T>` 结构体**（`db_set.rs`）：被 `DbSetEntry<T>` 替代
- **`DbSet::add()` / `attach()` / `update()` / `upsert()` / `remove_at()` /
  `remove_all()` / `detect_changes()` / `load_all()` 方法**：移至 `DbContext`
- **`entries_with_state()` 方法**（`db_set.rs`）：通过 `change_tracker().entries()` 替代

### Breaking Changes

| 变更 | Before | After |
|------|--------|-------|
| 变更操作调用位置 | `ctx.set::<T>().add(e)` | `ctx.add::<T>(e)` |
| snapshot() 返回类型 | `HashMap<String, DbValue>` | `EntitySnapshot` |
| key_values() 返回类型 | `HashMap<String, DbValue>` | `EntitySnapshot` |
| save_one_set | `save_one_set(&mut conn, ...)` | `ctx.save_changes()` |
| ChangeTracker.track_entity | `track_entity(type_id, name, state)` | `track(type_id, name, state, None, false)` |
| ChangeTracker.accept_all_changes | `accept_all_changes()` | `accept_all_changes(&[])` |
| entries_with_state | `db_set.entries_with_state()` | `ctx.change_tracker().entries()` |

---

## [1.7.0] — 2026-07-10 — 性能优化迭代（热路径堆分配消除）

### Summary

v1.7.0 是性能优化迭代，外部 API 保持不变（仅新增 `DbValueKey` 公开类型与
`ISqlGenerator::uses_numbered_placeholders()` 带默认实现的方法）。针对代码审查中
识别的 6 处热路径堆分配瓶颈，通过 4 个迭代完成优化：导航加载热路径（`DbValueKey`
+ `hex::encode` 查表法）、SQL 构建缓冲区（`to_sql_with` + `update_batch`）、
保存管线（`scalar_props` 提升 + 过滤器 SQL 缓存）、基准测试补全。

### Added

- **`DbValueKey` 公开类型**（`crates/core/src/provider/db_value_key.rs`）：owned
  枚举，将 `DbValue` 规范化为可哈希形式，用作 `HashMap`/`HashSet` 键。
  - 整数变体（`I16`/`I32`/`I64`）统一为 `Int(i64)`，**零分配**（PK 最常见类型）
  - 浮点变体（`F32`/`F64`）经 `to_bits()` 统一为 `FloatBits(u64)`，零分配且 NaN
    哈希语义正确
  - `String`/`Bytes` 仍有一次 clone，但免去 `format!` 的格式串解析开销
  - feature-gated 变体严格对齐 `DbValue`（`chrono`/`uuid`/`decimal`）
  - 8 个单元测试覆盖整数/浮点/String/Bytes/Null/NaN/UUID/DateTime 转换与哈希一致性
  - 已通过 `provider/mod.rs` 的 `pub use` 导出

- **`ISqlGenerator::uses_numbered_placeholders()`**（`crates/core/src/provider/traits.rs`）：
  新增带默认实现的方法（`false`），标识 provider 是否使用编号占位符。
  - PostgreSQL `$N` → 覆写为 `true`
  - SQLite/MySQL `?` → 保持默认 `false`（占位符与索引无关）
  - 默认实现保证现有 provider 无需改动

- **基准测试**（`crates/core/benches/`）：
  - `bench_save.rs` — 批量 UPDATE（1000 实体 CASE WHEN）+ 批量 DELETE（1000 实体 IN 子句）
  - `bench_detect_changes.rs` — 500/1000 已跟踪实体（半数修改）的 `detect_changes`
  - 在 `crates/core/Cargo.toml` 注册两个 `[[bench]]` 入口

### Changed — 性能优化

#### 迭代 1（P1）：导航加载热路径

- **`navigation_loader.rs` 键类型迁移**：`db_value_key()` 返回类型 `String` → `DbValueKey`；
  `group_rows` / `group_join_rows` / `index_rows` 的 `HashMap<String, ...>` →
  `HashMap<DbValueKey, ...>`；`load_many_to_many` 去重 `HashSet<String>` →
  `HashSet<DbValueKey>`。消除整数 PK 场景的 `format!("{}", v)` 分配（50×10 include
  场景从 500 次分配降为 0）。

- **`db_value.rs` 的 `hex::encode` 查表法**：替换每字节 `format!("{:02x}", b)` 为
  `HEX_CHARS` 查表 + `String::with_capacity(bytes.len() * 2)` 单次分配。N 字节从
  N+1 次分配降为 1 次分配，且无 `format!` 机制开销。4 个单元测试验证输出一致性。

#### 迭代 2（P2）：SQL 构建缓冲区

- **`query/state.rs` 的 `to_sql_with()`**：替换链式 `format!()` 临时 String 为
  `String::with_capacity(256)` + `push_str`/`push(' ')`。CTE 前缀从
  `format!("{} {} {}", ...)` 改为预构建 prefix 缓冲区 + `sql.insert_str(0, &prefix)`。
  消除 SELECT/FROM/JOIN/WHERE/GROUP BY/HAVING/ORDER BY/LIMIT 等子句的中间 String 分配。

- **`provider/traits.rs` 的 `update_batch()`**：替换 `Vec<String>` 收集 + `format!`
  为直接缓冲区构建（`String::with_capacity(256 + set_columns.len() * row_count * 20)`
  + `push_str`）。CASE WHEN 片段直接写入缓冲区。

#### 迭代 3（P2）：保存管线

- **`executor_dml.rs` 的 `scalar_props` 提升**：`execute_updates_per_row` 和
  `execute_deletes_per_row` 中，将 `meta.mapped_scalar_properties().collect()` 从
  per-entity 循环内提升到循环外（使用 `entities[0].1` 的 meta）。同一调用中所有实体
  共享同一 `EntityTypeMeta`，避免每实体重复收集。

- **batch 路径过滤器 SQL 缓存**：`execute_updates` 和 `execute_deletes` 的 batch 路径
  中，当 `!gen.uses_numbered_placeholders()` 时（SQLite/MySQL），在 batch 循环外
  预编译 `compile_bool_expr` 结果供所有 batch 复用。PostgreSQL（`$N`）仍每 batch
  重编译（占位符编号与起始索引相关）。

### Compliance

- 所有 `.rs` 文件 ≤500 行（`db_value_key.rs` ~130 行）
- `provider/mod.rs` 仅添加 `mod db_value_key;` + `pub use db_value_key::DbValueKey;`
- `cargo check --workspace --all-features` 通过
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` 零警告
- `cargo fmt --all --check` 通过
- `cargo test --workspace --all-features` 全量通过
- 基准测试编译通过：`cargo bench -p rust-ef --bench bench_save --no-run`、
  `cargo bench -p rust-ef --bench bench_detect_changes --no-run`

---

## [1.6.0] — 2026-07-10 — 内部清理迭代（大文件拆分 + mod.rs 合规 + panic 收敛 + EFErrorCode）

### Summary

v1.6.0 是内部清理迭代，无新功能开发，外部 API 保持不变。涵盖 6 个迭代周期：
大文件拆分（core + macros + tests）、mod.rs 合规性修复、生产代码 panic 路径收敛、
EFErrorCode 错误码体系、MetadataCache 读锁优化、dead_code 清理。所有 `.rs` 文件
≤500 行，所有 `mod.rs` 仅含 `mod` 声明与 `pub use` 重导出。

### Added

- **EFErrorCode 错误码体系**（`crates/core/src/error.rs`）：新增 `EFErrorCode` 枚举
  （15 变体）和 `EFError::code()` 方法，支持程序化错误分类。按变体 + 消息模式匹配
  子类区分（如 `Connection` → `ConnectionRefused` / `ConnectionTimeout`）。已导出
  至 `prelude`。

### Changed

- **MetadataCache Mutex → RwLock**（`crates/core/src/metadata_cache.rs`）：读多写少
  场景从 `Mutex<HashMap>` 改为 `RwLock<HashMap>`。`get_or_build` 采用 double-check
  模式：`read()` 快速路径查缓存，miss 时降级 `write()` 构建 + 插入。Poison 恢复保留。

- **生产代码 panic 收敛**：生产代码 panic 从 57 处收敛至 11 处（目标 ≤20）。涉及
  `save_pipeline.rs`（30→0）、`save_phases.rs`（8→0）、`set_ops.rs`（4→0）、
  `transaction.rs`（3→1）、`context.rs`（2→1）、`navigation_loader.rs`（1→0）。
  剩余 11 处均为 API 受限方法（返回 `Self` / `String` / `&mut T`，无法改为 `Result`）。

- **dead_code 清理**：9 处 `#[allow(dead_code)]` 全部添加 `reason` 说明。
  - `macros/linq/ast.rs`（1 处）：`CrossJoin.param` 为未来 select-binding 保留
  - `core/tests/fk_on_delete_tests.rs`（8 处）：测试实体结构体为 `#[derive(EntityType)]`
    元数据生成存在，字段不在测试中实例化

### Internal Refactoring — 大文件拆分

**迭代 2（P0）**：删除 `migration.rs`（1569 行，已拆分为 `migration/` 目录）；
`db_context/mod.rs` 和 `tests/common/mod.rs` 合规性修复（业务代码提取到子文件）。

**迭代 3（P0）**：core crate 大文件拆分：
- `query/builder.rs`（1219 行）→ `query/builder/` 目录（6 文件）
- `provider.rs`（731 行）→ `provider/` 目录（3 文件）
- `change_executor.rs`（728 行）→ `change_executor/` 目录（3 文件）
- `query/ast.rs`（518 行）→ 降至 500 行以内

**迭代 4（P1）**：macros crate 大文件拆分：
- `macros/entity.rs`（979 行）→ `entity/` 目录（4 文件）
- `macros/linq/parse.rs`（963 行）→ `linq/parse/` 目录（3 文件）
- `macros/linq/compile.rs`（798 行）→ `linq/compile/` 目录（4 文件）

**迭代 5（P1）**：测试文件拆分：
- `cascade_save_tests.rs`（772 行）→ 4 文件 + `common/cascade_fixtures.rs`
- `navigation_perf_tests.rs`（742 行）→ 2 文件
- `having_pagination_dialect_tests.rs`（606 行）→ 2 文件 + `common/mock_generators.rs`

### Compliance

- 所有 `.rs` 文件 ≤500 行（验证通过）
- 所有 `mod.rs` ≤50 行且仅含 `mod` 声明与 `pub use` 重导出（12 文件全部合规）
- `cargo check --workspace --all-features` 通过
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` 零警告
- `cargo fmt --all --check` 通过
- `cargo test --workspace --all-features` 全量通过

---

## [1.5.3] — 2026-07-09 — 阻断性修复 + 死代码清理 + CI 加固

### Fixed

- **MySQL tracing 编译失败**：`crates/mysql/src/row_conversion.rs` 在 `--features tracing` 下
  缺少 `use sqlx::Column;`，导致 `c.name()` 调用编译失败。已将导入条件化为
  `#[cfg(feature = "tracing")] use sqlx::Column;`。
- **clippy `--all-features` 阻断**：修复 4 个仅在 `--all-features` 下暴露的 clippy 错误：
  - 移除 `ErasedSetOps` trait 中未使用的 `save` 和 `entry_count` 方法（死代码）
  - `SchemaChange::AlterColumn` 的 `old`/`new` 字段改为 `Box<SnapshotColumn>`（large_enum_variant）
  - `update_modified_phase` / `delete_deleted_phase` 添加 `#[allow(clippy::type_complexity)]`
- **测试文件未使用导入**：移除 3 个测试文件中的 `use rust_ef::db_set::IDbSet;`
- **代码格式**：运行 `cargo fmt --all` 修复全部格式偏差

### Removed

- **migration/ 死代码目录**：删除 `crates/core/src/migration/` 下 5 个未编译文件
  （types.rs / engine.rs / engine_sql.rs / engine_exec.rs / diff.rs，共 ~1,298 行）。
  这是一套未完成的重构，缺少 v1.5.2 的 `fk_on_delete` 支持，且引用不存在的
  `super::history` 模块，与 `migration.rs` 内联实现重复。

### Changed

- **CI 加固**：`.github/workflows/ci.yml` 新增 `cargo clippy --all-features` 步骤，
  sqlite 测试改为 `--all-features` 覆盖 tracing feature，防止类似 #1 的编译失败再次遗漏。
- **测试公共模块**：`crates/core/tests/common/mod.rs` 添加 `#![allow(dead_code)]`，
  因多 provider 测试目标共享该模块但各自只使用部分辅助函数。

---

## [1.5.2] — 2026-07-09 — 级联删除 + FK ON DELETE DDL（含未发布的 v1.6.0 生产硬化）

### Summary

v1.5.2 新增应用级与数据库级联删除能力，并包含此前未发布到 crates.io 的 v1.6.0
生产硬化全部改动（连接池单例化、Debug 脱敏、BoolExpr::raw 收窄、TLS 安全优先、
De-String 物化管道、属性级变更追踪、批量 INSERT 主键回填、Upsert API、Raw SQL
映射等——详见下方 [1.6.0] 条目）。从宏属性解析、元数据存储、应用级级联执行到
迁移 DDL 的 `ON DELETE` 子句生成，形成全链路一致的删除策略。新增 `#[on_delete]`
宏属性，支持 `Cascade` / `Restrict` / `SetNull` / `NoAction` 四种行为。

> 注：v1.6.0 曾作为 git tag 标记但未发布到 crates.io，其全部改动包含在 v1.5.2 中。

### Added — 应用级级联删除

新增 `#[on_delete]` 宏属性，在 `BelongsTo` 导航上配置删除行为：

```rust
#[derive(Debug, Clone, EntityType)]
struct Post {
    #[primary_key] #[auto_increment] id: i32,
    #[foreign_key(Blog)]
    #[on_delete(SetNull)]
    blog_id: Option<i32>,
    #[navigation] blog: BelongsTo<Blog>,
}
```

**应用级级联执行逻辑**（`crates/core/src/db_context.rs`）：
- 已加载子实体：标记为 `Deleted`，由 `save_changes` 统一提交
- 未加载子实体：直接执行批量 `DELETE` SQL
- `SetNull` 指令在 PK-based DELETE 之前执行，`Cascade` DELETE 在之后执行
- 多对多关联表自动级联清理

**默认行为推断**（`resolve_delete_behavior`，改为 `pub(crate)` 供迁移模块复用）：
- 多对多关系 → `Cascade`
- 非空外键（`i32`）→ `Cascade`
- 可空外键（`Option<T>`）→ `Restrict`

### Added — FK ON DELETE DDL 生成

迁移系统在生成外键约束时自动附加 `ON DELETE` 子句，确保数据库级约束与应用级
级联行为一致：

```sql
ALTER TABLE posts ADD CONSTRAINT fk_posts_blog_id_blogs
    FOREIGN KEY (blog_id) REFERENCES blogs (id) ON DELETE CASCADE;
```

**实现要点**（`crates/core/src/migration.rs`）：
- `DeleteBehavior::to_sql_clause()` 方法映射到 SQL 关键字
  （`CASCADE` / `RESTRICT` / `SET NULL` / `NO ACTION`）
- `fk_reference_for_property` 通过交叉引用 principal 的 `HasMany` 导航解析
  ON DELETE 子句（BelongsTo → `related_entity_meta()` → principal meta →
  匹配 `related_type_id` 的 HasMany → `resolve_delete_behavior`）
- `SchemaChange::AddForeignKey` 新增 `on_delete: Option<String>` 字段
- `SnapshotColumn` 新增 `fk_on_delete` 字段，支持 JSON 快照序列化往返
- `diff_foreign_keys` 检测 ON DELETE 子句变更并触发 FK 重建

### Fixed — 预存 bug：`foreign_key_field` 始终为 `None`

宏的 `extract_foreign_key_field_name`（`crates/macros/src/entity.rs` L857-859）
历史上始终返回 `None`，导致 `fk_reference_for_property` 无法匹配 BelongsTo
导航，FK 约束从未在 DDL 中生成。改为按 `fk_column`（列名）匹配后，FK 约束
可正常生成。

### Tests

- `cascade_save_tests.rs` — 12 个级联保存/删除测试（含自引用、多对多、
  反向排序、空 HasMany no-op、SetNull、未跟踪子实体）
- `fk_on_delete_tests.rs` — 6 个 ON DELETE DDL 测试：
  1. 必填 FK（`i32`）默认生成 `CASCADE`
  2. 可选 FK（`Option<i32>`）默认生成 `RESTRICT`
  3. 显式 `#[on_delete(SetNull)]` 生成 `SET NULL`
  4. 显式 `#[on_delete(NoAction)]` 生成 `NO ACTION`
  5. ON DELETE 子句变更触发 FK 重建（diff 检测）
  6. `fk_on_delete` 字段 JSON 序列化往返
- 全量回归：265 测试通过，0 回归（仅 8 个 PostgreSQL 测试因无服务器跳过）

### Changed

- `crates/core/src/relations.rs`：`DeleteBehavior` 新增 `to_sql_clause()` 方法
- `crates/core/src/db_context.rs`：`resolve_delete_behavior` 改为 `pub(crate)`
- `crates/core/src/metadata.rs`：`NavigationMeta` 新增 `delete_behavior` 字段
- `crates/macros/src/entity.rs`：BelongsTo 导航元数据生成支持 `#[on_delete]`
  属性解析（`extract_on_delete` 函数）
- `crates/core/src/migration.rs`：`fk_reference_for_property` 改为 3-tuple
  返回值，按 `fk_column` 匹配；新增 `resolve_fk_on_delete_clause` 函数

---

## [1.6.0-aborted] — 2026-07-09 — Production Hardening（4 P0 + 12 P1）

> **注**：此版本曾作为 git tag 标记但未发布到 crates.io，其全部改动已合并到 v1.5.2 中。
> v1.6.0 版本号于 2026-07-10 重新用于内部清理迭代发布（见上方 `[1.6.0]` 条目）。

### Summary

v1.6.0 是生产硬化迭代，修复 4 个 P0 阻塞项和 12 个 P1 改进项。涵盖连接管理、安全
默认值、类型系统物化、性能批量化、完整性 API 五大领域。**含破坏性变更**——详见
`docs/v1.5-semver-migration-guide.md` 的 v1.6 章节。

### P0 — 阻塞项修复

#### M1.1 连接池单例化

`DbContextOptions.provider_cache` 进程级缓存 provider（含连接池），所有同源
`DbContext` 复用同一连接池。避免每请求重建池导致的连接泄漏。

#### M1.2 Debug 脱敏

`DbContextOptions` 的 `Debug` 实现脱敏连接串中的凭据（URL 形式 `user:pass@host`
和 key=value 形式 `Password=...`），防止日志泄漏。

#### M1.3 BoolExpr::raw 收窄

`BoolExpr::raw()` 从 `pub` 收窄为 `pub(crate)`，外部代码无法构造 `RawSql` 变体，
从类型层面消除 SQL 注入风险。

#### M1.4 TLS 安全优先

PostgreSQL TLS 默认从 `Disable` 改为 `Require`；MySQL TLS 默认从 `Disabled` 改为
`Required`。`Disable`/`Disabled` 仍可通过显式 `*_with_tls` API 选用（逃生舱）。

### P1 — 改进项

#### M2 De-String 物化管道

`IFromRow::from_row` 签名从 `&[String]` 改为 `&[DbValue]`，消除全链路 String 物化。
新增 `TryFrom<DbValue>` for `i8/u32/u64`，provider 层 `cell_to_db_value` 替代
`cell_to_string`。**破坏性变更**。

#### M3 P1 稳定性

- 字符串 PK include 测试覆盖
- Layer 8（consumer 层）全量验证

#### M4 P1 性能

- C1: 批量 UPDATE 用 `CASE pk WHEN ? THEN ?` 减少 N 次往返为 1 次
- C2: 批量 INCLUDE 用 UNION 策略减少 N 次查询为 1 次
- C3: 连接池 acquire 指标 tracing
- C4: 批量 INSERT 参数布局优化

#### M5 P1 完整性

**D1: 属性级变更追踪 + 部分 UPDATE**

`detect_changes` 收集所有变更字段名到 `modified_properties: Vec<String>`。
`execute_updates` 仅 SET 脏列（批量 CASE WHEN 用并集，逐行用各实体自己的列表）。
`modified_properties` 为空时回退到全列 SET（向后兼容）。并发令牌安全：令牌递增后
出现在 `modified_properties` 中并被 SET，WHERE 始终检查原始令牌值。

**D2: 批量 INSERT 主键回填**

- PostgreSQL: `INSERT ... RETURNING *` 直接读取生成的主键
- SQLite: `SELECT last_insert_rowid()`（返回最后 rowid，计算 `last-N+1..last`）
- MySQL: `SELECT LAST_INSERT_ID()`（返回首个 ID，计算 `first..first+N-1`）

新增 `ISqlGenerator::supports_returning()` / `last_insert_id_sql()` /
`last_insert_id_returns_first()` 默认方法。新增 `IGetKeyValues::set_auto_increment_key`
trait 方法（默认 no-op，宏为 `#[auto_increment] #[primary_key]` 字段生成覆盖）。

`save_changes` 后行为变更：Added/Modified → Unchanged（带刷新快照），Deleted 移除。
`accept_all_changes` 替代 `clear_entries`，保留已保存实体（含回填主键）可查询。

**D3: Upsert API**

新增 `DbSet::upsert(&mut self, entity: T)` — 标记 Added + `is_upsert: true`。
`save_changes` 将 upsert 条目路由到 `execute_upserts`，生成：

- SQLite/PostgreSQL: `INSERT ... ON CONFLICT(pk) DO UPDATE SET col = EXCLUDED.col`
- MySQL: `INSERT ... ON DUPLICATE KEY UPDATE col = VALUES(col)`

冲突目标为主键列。INSERT 包含所有列（含自增主键）以确保用户提供的键值参与冲突检查。
不做主键回填——upsert 调用者需自行管理键。

新增 `ISqlGenerator::upsert_batch()` 默认方法，三 provider 实现。

**D4: Raw SQL → 实体映射**

新增 `DbContext::sql_query<T: IFromRow + IEntityType>(&self, sql: &str, params: &[DbValue])` —
复杂查询（多表 JOIN、CTE、窗口函数）的逃生舱。复用 M2 后的 `IFromRow`（已支持
`&[DbValue]`），无需新 trait。

### 破坏性变更摘要

| 变更 | 影响 | 迁移方式 |
|------|------|----------|
| `IFromRow::from_row` 签名 `&[String]` → `&[DbValue]` | 自定义实体需重写 `from_row` | 用 `TryFrom<DbValue>` |
| `ParseFromDb` trait 移除 | 使用该 trait 的代码需迁移 | 改用 `TryFrom<DbValue>` |
| TLS 默认值变更（PG `Require`、MySQL `Required`） | 明文连接需显式声明 | 用 `*_with_tls(Disable)` |
| `BoolExpr::raw` 收窄为 `pub(crate)` | 外部无法构造 `RawSql` | 用参数化查询 |
| `save_changes` 后保留实体（不 clear） | 依赖 clear 行为的代码需手动 `clear_entries` | 调用 `db_set.clear_entries()` |
| `DbValue` 新增 `TryFrom` for i8/u32/u64 | 无破坏（additive） | — |

---

## [1.5.0] — 2026-07-08 — tracing 集成 + SemVer 严格化 + MySQL TLS 显式 API

### Added — tracing 集成（慢查询 + 连接池指标）

新增 `tracing` 可选 feature（core + sqlite / postgres / mysql 三个 provider），通过
`tracing` crate 发射结构化事件。feature 关闭时全部 Guard 为 ZST no-op，编译期消除，
零运行时开销。

**3 个 Guard 类型**（`crates/core/src/observability.rs`）：

- `QueryGuard` — 包裹单次 `query` / `execute` 调用；启动时发 `DEBUG` 事件，完成时发
  `DEBUG`（正常）或 `WARN`（超过慢查询阈值）。target：`rust_ef::query`
- `PoolAcquireGuard` — 包裹连接池 acquire；完成时发 `INFO` 事件含 acquire 耗时。
  target：`rust_ef::pool`
- `SaveChangesGuard` — 包裹 `save_changes` 调用；完成时发 `INFO` 事件含总耗时。
  target：`rust_ef::save_changes`

**配置 API**：

```rust
use std::time::Duration;
use rust_ef::DbContextOptionsBuilder;

let mut options = DbContextOptionsBuilder::new();
options
    .use_sqlite("app.db")
    .slow_query_threshold(Duration::from_millis(500)); // 超过 500ms 的查询发 WARN
```

**trait 扩展**（cfg-gated 默认方法，非 breaking）：

- `IAsyncConnection::set_slow_query_threshold(&mut self, Duration)` — 连接级阈值注入
- `IDatabaseProvider::set_slow_query_threshold(&self, Duration)` — provider 级阈值存储

**实现文件**：

- `crates/core/src/observability.rs` — 3 个 Guard 的 cfg-gated 双实现
- `crates/core/src/db_context.rs` — `DbContextOptions.slow_query_threshold` 字段 +
  builder 方法 + `create_provider` 注入 + `save_changes` 加 `SaveChangesGuard`
- `crates/core/src/provider.rs` — 两个 trait 的 cfg-gated 默认方法
- `crates/{sqlite,postgres,mysql}/src/provider.rs` — `AtomicU64` 阈值存储 +
  `PoolAcquireGuard` 在 `get_connection` + `set_slow_query_threshold` impl
- `crates/{sqlite,postgres,mysql}/src/connection.rs` — 阈值字段 + `threshold()` helper
  + `QueryGuard` 在 `execute` / `query` + `set_slow_query_threshold` impl

**使用方式**（应用层初始化 subscriber）：

```rust
use tracing_subscriber;

tracing_subscriber::fmt()
    .with_env_filter("rust_ef::query=warn,rust_ef::pool=info,rust_ef::save_changes=info")
    .init();
// 之后所有 rust-ef 操作自动发射 tracing 事件
```

### Added — MySQL TLS 显式 API

新增 `MySqlTlsMode` 枚举，对齐 PostgreSQL 的 `PgTlsMode` 模式，提供显式 TLS 配置：

```rust
pub enum MySqlTlsMode {
    Disabled,        // 禁用 TLS（明文连接）
    Required,        // 强制 TLS（服务器不支持则失败）
    VerifyCa,        // 强制 TLS + CA 证书验证
    VerifyIdentity,  // 强制 TLS + CA 证书 + 主机名验证
}
```

**新增 API**：

- `MySqlProvider::new_with_tls(connection_string, tls: MySqlTlsMode)` — 异步连接 + TLS
- `MySqlProvider::new_lazy_with_tls(connection_string, tls: MySqlTlsMode)` — 延迟连接 + TLS
- `DbContextOptionsBuilderExt::use_mysql_with_tls(connection_string, tls)` — DI 扩展

**设计要点**：

- 独立枚举（不 wrap sqlx 类型），不携带 `TlsConnector`（sqlx 通过 `tls-native-tls`
  feature 内部管理 TLS）
- 排除 `Preferred` 变体（显式 TLS API 不应含"可选"语义）
- CA 证书通过连接串 `ssl-ca` 参数传递
- `From<MySqlTlsMode> for sqlx::mysql::MySqlSslMode` 实现 trait 桥接

**使用示例**：

```rust
use rust_ef_mysql::{DbContextOptionsBuilderExt, MySqlTlsMode};
use rust_ef::DbContextOptionsBuilder;

let mut options = DbContextOptionsBuilder::new();
options.use_mysql_with_tls(
    "mysql://user:pass@host/db?ssl-ca=/path/to/ca.pem",
    MySqlTlsMode::VerifyIdentity,
);
```

### Added — SemVer 严格化迁移指南

新文档 `docs/v1.5-semver-migration-guide.md`：

- v1.0–v1.4 历史 breaking change 清单与迁移路径
- v1.5 起的 SemVer 2.0.0 严格化策略（1 minor deprecation 期）
- `#[deprecated]` 使用规范与编译期警告示例
- v2.0 候选项清单（Arc 元数据共享、async trait 原生语法、错误码体系、metrics API）

### Changed

- workspace 版本 1.4.1 → 1.5.0（6 个 crate 同步）
- `crates/mysql/Cargo.toml`：sqlx features 增加 `tls-native-tls`

### Production readiness

- 可观测性维度：⚠️ → ✅（tracing 集成完成）
- SemVer 维度：⚠️ → ✅（严格化策略落地 + 迁移指南文档化）
- 详见 `docs/archive/PRODUCTION_READINESS_SPEC_v1.6.md` 第 4.2 节

---

## [1.4.0] — 2026-07-08 — Production hardening (P0+P1) + metadata cache + rust-dix 0.6

### Fixed — P0-1 MySQL `cell_to_string` 类型分发

MySQL Provider 的 `cell_to_string` 之前仅尝试 `String` 反序列化，对非
String 列（BOOL / INTEGER / FLOAT / DATETIME / UUID 等）静默失败并返回
`"NULL"`，导致 `IFromRow::from_row` 解析出错误值。现按 sqlx 类型顺序分发：
bool → i64 → u64 → f64 → NaiveDateTime → NaiveDate → Uuid → String →
Vec\<u8\>，每种类型用 `try_get` 尝试，首个成功者序列化为字符串。覆盖
`crates/mysql/src/connection.rs:20-68`。

### Fixed — P0-2 MetadataCache poison 恢复

`MetadataCache` 使用 `Mutex<HashMap>` 共享进程级元数据缓存。此前
`get_or_build()` 在 mutex 中毒时（前一个持有者 panic）调用
`.expect("MetadataCache poisoned")`，导致整个进程永久不可用。现改为：
捕获 `PoisonError` 后清空缓存中可能不完整的条目，重建后返回。3 个单元
测试覆盖（`test_poison_recovery` / `test_clear_after_poison` /
`test_concurrent_build_safe`），位于 `crates/core/src/metadata_cache.rs`。

### Added — P1-3 SQLite r2d2 连接池

SQLite Provider 引入 `SqliteProviderInner` 枚举区分两种连接策略：

- **`Pooled(r2d2::Pool<SqliteConnectionManager>)`** — 文件模式，默认 8
  连接。每个连接在 acquire 时执行
  `PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;`，支持并发读 + 写
  等待，避免 `SQLITE_BUSY` 立即失败。
- **`Single(Arc<Mutex<rusqlite::Connection>>)`** — `:memory:` 模式，保留
  单连接语义以确保测试隔离（SQLite `:memory:` 数据库是 per-connection
  的，必须共享同一连接）。

`SqliteProvider::new(path)` 创建池化 provider；`new_in_memory()` 保留
旧行为。WAL 模式允许读写并发，5s busy_timeout 让写者等待锁释放而非
立即报错。

### Added — P1-6 PostgreSQL TLS 可配置

PostgreSQL Provider 引入 `PgTlsMode` 枚举：

- **`Disable`** — 使用 `tokio_postgres::NoTls`（向后兼容 v1.3，仅用于
  本地开发）
- **`Require(native_tls::TlsConnector)`** — 强制 TLS，使用平台原生实现
  （Windows SChannel / Linux OpenSSL / macOS Secure Transport）

新增 API：

- `PostgresProvider::new_with_tls(connection_string, pool_size, tls: PgTlsMode)`
- `DbContextOptionsBuilderExt::use_postgres_with_tls(connection_string, pool_size, tls)`

TLS 类型在 `deadpool_postgres::Manager` 内部通过 `Box<dyn Connect>`
擦除，因此 `Pool` 与 `PostgresConnection` 保持非泛型 API — TLS 是构造
期决策，非类型参数。依赖 `postgres-native-tls 0.5` + `native-tls 0.2`。

### Added — P1-5 PG/MySQL 集成测试对齐 SQLite 9 场景

`crates/core/tests/common/mod.rs` 此前仅有 `run_crud_lifecycle`
（insert/query/update/delete）。新增 7 个共享 helper 对齐 SQLite 的
9 场景：

- `run_filter_with_in_operator` — linq! 过滤 + IS NULL / IS NOT NULL
- `run_limit_and_offset` — take/skip 分页
- `run_count_and_any` — count + any 存在性检查
- `run_aggregation_queries` — sum/avg via linq! 宏
- `run_empty_result_handling` — 空表 to_list/count/any/first_or_default
- `run_ensure_created_and_deleted` — ensure_created → insert → ensure_deleted → ensure_created 重置
- `run_has_data_seed` — has_data 种子数据在 ensure_created 时物化

PG/MySQL 测试文件各追加 7 个 `#[tokio::test]`，与 SQLite 9 场景对齐
（scenario 5 update/delete 已在 `run_crud_lifecycle` 内）。CI 三库
matrix 全覆盖，本地无 DB 时优雅跳过。

### Added — Process-level metadata cache (priority 1 architecture iteration)

Entity/relationship/settings metadata is now parsed once per `context_key`
and shared as a singleton across all `DbContext` instances created from the
same `DbContextOptions`. Previously, every `from_options()` call (i.e. every
HTTP request via `get_owned()`) re-iterated `inventory::iter` and re-ran
all `IEntityTypeConfiguration::configure()` callbacks.

- **New module** `crates/core/src/metadata_cache.rs`: `MetadataCache` (a
  `Mutex<HashMap<Option<String>, Arc<BuiltMetadata>>>` keyed by `context_key`)
  + `BuiltMetadata` (snapshots `entity_metas`, `model_metas`, `configs`).
- **`DbContextOptions`** gains a `metadata_cache: Arc<MetadataCache>` field.
  Since `DbContextOptions` is already `Arc`-shared per `add_dbcontext`
  registration, the cache is naturally singleton-per-registration.
- **`DbContext::from_options()`** now calls `metadata_cache.get_or_build()`
  instead of re-iterating inventory. First call builds; subsequent calls
  `Arc::clone` the cached `BuiltMetadata`.
- **`ModelBuilder::from_built()`** new `pub(crate)` constructor populates
  `entity_metas` + `configs` from the cache, leaving `build_cache` /
  `filter_cache` lazy. Per-instance mutations (`has_query_filter`, etc.)
  only affect that `ModelBuilder` instance — the cache is never mutated.
- **`DbContext::discover_entities()`** is now a no-op (method retained for
  backward compatibility; metadata is pre-populated by `from_options()`).
- **Removed**: `DbContext.context_key` field (orphaned by the no-op
  `discover_entities()`; the key is read from `DbContextOptions` instead).
- **`EntityConfig` / `PropertyConfigOverride`** changed from private to
  `pub(crate)` so `MetadataCache::build()` can snapshot them.

#### Performance impact

For a 10-entity application, `from_options()` after the first call skips
~10 `configure()` callback executions + ~10 `EntityTypeMeta` constructions
+ 2 `inventory::iter` traversals. Expected ~90% reduction in per-request
metadata setup cost.

#### What is NOT shared (v1 limitation)

- `EntityTypeMeta.property_index` / `navigation_index` `OnceLock` caches
  are per-DbContext (each context clones its own `EntityTypeMeta` from the
  cache). The rebuild cost (~10-20 HashMap insertions per entity) is
  negligible against DB I/O. Arc-wrapping `EntityTypeMeta` is deferred to v2.

#### Backward compatibility

- `from_options()`, `set::<T>()`, `save_changes()`, `model()` public APIs
  are unchanged.
- `discover_entities()` still compiles and runs (as a no-op).
- `multi_db_context_tests` (context_key isolation) still passes — the cache
  is keyed by `context_key`.

### Added — Transaction interface extension (priority 2)

Extends `IAsyncConnection` with savepoint and isolation level capabilities,
and introduces an **ambient transaction** mechanism on `DbContext` so that
`save_changes()` can reuse a transaction opened by the caller — aligning
with EFCore's `Database.BeginTransaction()` / `Transaction.Commit()` pattern.

- **New `IsolationLevel` enum** (`ReadUncommitted` / `ReadCommitted` /
  `RepeatableRead` / `Serializable`) in `crates/core/src/provider.rs`,
  re-exported via `prelude`.
- **`IAsyncConnection` trait**: 4 new required methods —
  `create_savepoint(name)`, `release_savepoint(name)`,
  `rollback_to_savepoint(name)`, `set_transaction_isolation(level)`.
  No default implementations because SQL dialects differ (SQLite uses
  `RELEASE name` / `PRAGMA read_uncommitted`; PG/MySQL use
  `RELEASE SAVEPOINT name` / `SET TRANSACTION ISOLATION LEVEL`).
- **Provider implementations**: SQLite, PostgreSQL, MySQL each implement
  the 4 new methods with dialect-correct SQL.
- **`DbContext` ambient transaction**:
  - New field `ambient_transaction: Option<Box<dyn IAsyncConnection>>`.
  - `begin_transaction(&mut self) -> EFResult<()>` opens a transaction and
    stores it; subsequent `save_changes()` calls reuse this connection and
    do not begin/commit/rollback on their own (uses `take()`/restore pattern
    to avoid `&mut self` borrow conflicts with `self.sets`).
  - New `commit_transaction(&mut self)` / `rollback_transaction(&mut self)`.
  - New `create_savepoint` / `release_savepoint` / `rollback_to_savepoint` /
    `set_transaction_isolation` proxy methods (require active ambient
    transaction; return `EFError::Transaction` otherwise).
- **`save_changes()` integration**: when `ambient_transaction` is `Some`,
  takes the connection, runs all DbSet saves, and restores it without
  committing (the outer scope controls commit/rollback). When `None`,
  behaves as before (self-managed transaction).

### Breaking — `DbContext::begin_transaction` signature change

```rust
// Before:
pub async fn begin_transaction(&self) -> EFResult<Box<dyn IAsyncConnection>>

// After:
pub async fn begin_transaction(&mut self) -> EFResult<()>
```

The old signature returned a raw connection with no ambient tracking —
`save_changes()` could not reuse it (especially in PG/MySQL where each
`get_connection()` returns a different pooled connection). The new signature
stores the transaction in `DbContext` so `save_changes()` can reuse it.
Verified no external callers via grep.

### Migration — priority 2

1. Replace `let conn = ctx.begin_transaction().await?;` with
   `ctx.begin_transaction().await?;` (no return value).
2. Use `ctx.commit_transaction().await?` / `ctx.rollback_transaction().await?`
   to close the ambient transaction.
3. `save_changes()` called between `begin_transaction` and `commit_transaction`
   now reuses the ambient transaction (no code change needed).
4. New savepoint/isolation APIs are available on `DbContext` directly:
   `ctx.create_savepoint("sp1").await?` etc.

### Changed — linq.rs subdirectory split

Split `crates/macros/src/linq.rs` (2643 lines) into a `linq/` subdirectory
with 6 child modules for clearer responsibility separation:

- `ast.rs` (175 lines) — AST types (`LinqInput`, `QueryInput`, `LinqClause`,
  `HavingExprAst`)
- `parse.rs` (965 lines) — `impl Parse` + all `parse_*` functions + `ValueKind`
  + `JoinKind`
- `context.rs` (186 lines) — `LinqCtx` + `FieldKind` + `FieldRef` + field
  extraction helpers
- `compile.rs` (784 lines) — `compile_bool_expr` / `compile_expr` /
  `compile_method` / `compile_order` / `compile_having_expr` + subquery
  compilation
- `expand.rs` (412 lines) — `expand_linq` entry point + `expand_clauses` +
  `expand_join` (code generation)
- `mod.rs` (11 lines) — module declarations + `pub use expand::expand_linq`

Fixed E0027 (non-exhaustive match) in `expand_clauses`: the `LinqClause::With`
arm now destructures all 6 fields (`name`, `entity`, `param`, `body`,
`recursive`, `link`) and generates recursive CTE SQL via
`with_recursive_cte_typed` when `recursive` is true.

All internal items use `pub(crate)` visibility; only `expand_linq` is
re-exported via `pub use`. `crates/macros/src/lib.rs` unchanged — `mod linq;`
transparently resolves to `linq/mod.rs`.

---

## [1.3.1] — 2026-07-07 — rust-dicore → rust-dix 0.6 rename + breaking API sync

`rust-dicore` has been renamed to `rust-dix` upstream. The 0.6.0 release on
crates.io is the renamed successor of `rust-dicore 0.5.1`, but it also
introduces **breaking API changes** beyond the rename. rust-ef has been
migrated to rust-dix 0.6 and updated to match the new resolution API.

### Changed — rust-dix 0.6 sync

- **`rust-dicore` renamed to `rust-dix`** (upstream): crate name, dependency
  declaration, and the `rust_dix::` import path (formerly `rust_dicore::`).
- **Dependency bump**: `rust-dicore = "0.5.1"` → `rust-dix = "0.6"` in
  `crates/core/Cargo.toml`.
- **Import path**: `rust_dicore::*` → `rust_dix::*` in `crates/core/src/di.rs`
  and test files.
- **Re-exports**: `pub use rust_dix::{ServiceCollection, ServiceProvider}` in
  `di.rs`.

### Breaking — rust-dix 0.6 resolution API (affects user code)

The following changes in rust-dix 0.6 affect all rust-ef consumers that call
`provider.get()`, `provider.get_owned()`, or `provider.get_keyed_owned()`
directly. `#[derive(Inject)]`-generated constructors are unaffected — the
macro emits the correct unwrap internally.

1. **`ServiceCollection::build()` now returns `Arc<ServiceProvider>` directly**
   (previously returned `ServiceProvider`, requiring user code to wrap in
   `Arc::new()`). Remove the manual `Arc::new()` wrap:
   ```rust
   // Before (rust-dicore 0.5.1):
   let provider = Arc::new(ServiceCollection::new().add_dbcontext(...).build().unwrap());

   // After (rust-dix 0.6):
   let provider: Arc<ServiceProvider> = ServiceCollection::new().add_dbcontext(...).build().unwrap();
   ```

2. **`get()` / `get_owned()` / `get_keyed_owned()` now return `Result<_, RdiError>`**
   (previously returned the value directly, panicking on failure). Add
   `.unwrap()` or `.expect("...")` (or `?` in functions returning `Result`):
   ```rust
   // Before:
   let ctx: DbContext = provider.get_owned();
   let ctx: Arc<DbContext> = scope.get();

   // After:
   let ctx: DbContext = provider.get_owned()?;
   let ctx: Arc<DbContext> = scope.get()?;
   ```

3. **`create_scope()` moved to the `ScopeFactory` trait** — must be imported
   before calling:
   ```rust
   use rust_dix::scope::ScopeFactory;
   let scope = provider.create_scope();
   ```
   Alternatively, use the inherent `.scope()` method on `ServiceProvider`,
   which does not require a trait import.

### Migration — 1.3.x → Unreleased (rust-dix 0.6)

1. **Cargo.toml**: replace `rust-dicore = "0.5.1"` with `rust-dix = "0.6"`.
2. **Imports**: replace `use rust_dicore::*;` with `use rust_dix::*;` and
   `rust_dicore::ServiceCollection` with `rust_dix::ServiceCollection`.
3. **Provider construction**: drop the `Arc::new()` wrap around
   `ServiceCollection::...build().unwrap()`. `build()` already returns
   `Arc<ServiceProvider>`.
4. **Resolution calls**: append `?` (or `.unwrap()` / `.expect("...")`) to all
   `provider.get()`, `provider.get_owned()`, `provider.get_keyed_owned()`,
   `scope.get()`, `scope.get_owned()`, `scope.get_keyed_owned()` calls.
5. **Scope creation**: add `use rust_dix::scope::ScopeFactory;` before calling
   `provider.create_scope()` (or switch to `.scope()`).
6. **Attribute macros** (if used directly): `#[rust_dicore::inject]` →
   `#[rust_dix::inject]`. rust-ef itself does not use this attribute directly;
   handler structs use `#[derive(Inject)]` from `rust-ef-macros` which is
   unaffected.
7. **Behavior**: identical — ServiceProvider is still the root scope, Scoped
   caches per-scope, `get_owned()` bypasses the cache, `from_injected()`
   collects `#[inject]`-annotated services via `inventory`.

### Documentation

- Updated all `rust-dicore` / `rust_dicore` references in `di.rs`,
  `crates/core/README.md`, top-level `README.md`, and `docs/rust-ef/**` to
  `rust-dix` / `rust_dix`.
- Updated doc examples to reflect the new `Result`-returning resolution API
  (`get_owned().unwrap()` / `get_owned()?` instead of bare `get_owned()`).
- Noted the `ScopeFactory` trait import requirement in scope-creation
  examples.

---

## [1.3.1] — 2026-06-30 — rust-dicore 0.5.1 sync

Upgrades to `rust-dicore 0.5.1`. The 0.5.1 macros enforce **explicit field
marking** (LRDI rule 8): bare `T` fields MUST be marked `#[inject(owned)]` and
`Arc<T>` fields MUST be marked `#[inject]`. Unmarked fields fall back to
`Default::default()`. The previous 0.5.0 "auto-detect bare T" behavior is
removed — this is a breaking change for any handler struct that relied on
implicit owned resolution.

### Changed — 0.5.1 sync

- **`rust-dicore` upgraded from 0.5.0 to 0.5.1**: `rust-dicore-macros` also
  upgraded to 0.5.1. The `gen_field_init` macro now treats unmarked fields as
  internal state (`Default::default()`), matching the documented LRDI rule 8.
- **Handler structs require explicit `#[inject(owned)]`**: every bare
  `ctx: DbContext` field in `#[derive(Inject)]` structs MUST now be marked
  `#[inject(owned)]`. `Arc<T>` fields MUST be marked `#[inject]`.
- **Documentation**: updated all handler examples across `di.rs`,
  `db_context.rs`, README files, `docs/rust-ef/**`, and the `lref` skill
  templates/references to reflect the explicit marking requirement. Fixed
  `rust_dicore::` fully-qualified paths to `use rust_dicore::*;` (LRDI rule 6).
- **`lref` skill**: fixed `keyed_transient` → `keyed_scoped` in
  `architecture.md`; fixed `rust_dicore::ServiceProvider` fully-qualified path
  in `di-setup.rs` template.

### Migration — 1.3.0 → 1.3.1 (0.5.1 sync)

1. **Handler structs**: add `#[inject(owned)]` to every bare `T` field
   (e.g. `ctx: DbContext`). Add `#[inject]` to every `Arc<T>` field.
2. **Unmarked fields**: confirm they implement `Default` — unmarked fields now
   use `Default::default()` instead of auto-detection.
3. **Imports**: ensure `use rust_dicore::*;` at the file top — fully-qualified
   `rust_dicore::` paths are forbidden (LRDI rule 6).

### Added — 0.5.1 (upstream)

- `try_get_owned::<T>() -> Option<T>` — non-panicking owned resolution
  (returns `None` for unregistered or Singleton services).
- `Option<T>` field support in `#[derive(Inject)]` → resolves via
  `try_get_owned`; `Option<Arc<T>>` field → resolves via `try_get`.

---

## [1.3.0] — 2026-06-29 — Owned Resolution + rust-dicore 0.5.0

Upgrades to `rust-dicore 0.5.0` with owned resolution support, eliminating the
`Arc<DbContext>` + `&mut self` tension without interior mutability. Handlers
now own `DbContext` directly via `get_owned()`, enabling idiomatic `&mut self`
access — no `Arc<Mutex>`, no locks, no `unsafe`.

### Added — v1.3

- **Owned resolution**: `IServiceResolver::get_owned::<T>() -> T` bypasses
  the DI cache and returns a fresh owned instance. `#[derive(Inject)]`
  auto-detects bare `T` fields (vs `Arc<T>`) and resolves them via
  `get_owned()`. Scoped/Transient services support owned resolution;
  Singleton returns `None` (shared instance cannot be owned).
- **End-to-end handler pattern**: `#[inject(scoped)]` + `ctx: DbContext`
  (bare field) + `handle(&mut self)` + `self.ctx.set::<T>()` /
  `self.ctx.save_changes()`. Each request gets a fresh `DbContext` —
  aligned with EFCore + ASP.NET Core DI semantics.
- **Keyed owned resolution**: `get_keyed_owned::<T>("key")` for multi-DB
  scenarios.
- 4 integration tests in `owned_injection_tests.rs` verifying the complete
  flow: `#[inject(scoped)]` → `get_owned::<Handler>()` → `handle(&mut self)`
  → `self.ctx.set::<T>().add()` → `self.ctx.save_changes()`.
- 2 new scoped lifecycle tests: `owned_resolution_returns_fresh_instance`
  and `owned_resolution_bypasses_scope_cache`.

### Changed — v1.3

- **`rust-dicore` upgraded from 0.3.2 to 0.5.0**: ServiceProvider is now the
  root scope — Scoped services resolved from root are cached in
  `root_scoped_cache` (same instance per call), matching EFCore semantics.
  Previously root resolution degraded to transient.
- **Handler templates**: All examples updated from `ctx: Arc<DbContext>` +
  `handle(&self)` to `ctx: DbContext` (owned) + `handle(&mut self)` +
  `self.ctx.` prefix. Fixed template bug where `ctx.` was used without
  `self.` prefix in handler methods.
- **`#[inject(scoped)]` requirement**: Handler trait impls MUST use
  `#[inject(scoped)]`, not bare `#[inject]` (which defaults to Singleton
  and causes captive dependency errors with the Scoped `DbContext`).
- **Documentation**: Comprehensive updates across `di.rs`, `db_context.rs`,
  `webapp-integration.md`, `quickstart.md`, `architecture.md`,
  `advanced.md`, `pitfalls.md`, `di-registration.md`, `keyed-databases.md`,
  `dbcontext-and-di.md`, `multi-tenancy-foundation.md`, README files, and
  skill templates. Fixed UTF-8 encoding corruption in multiple doc files.

### Migration — v1.2 → v1.3

1. **Handler structs**: Change `ctx: Arc<DbContext>` to `ctx: DbContext`
   (bare field). `#[derive(Inject)]` auto-detects and uses `get_owned()`.
2. **Handler methods**: Change `handle(&self, ...)` to `handle(&mut self, ...)`
   and prefix all context calls with `self.` (e.g. `self.ctx.set::<T>()`).
3. **Handler registration**: Change `#[inject]` to `#[inject(scoped)]` on
   trait impl blocks to avoid captive dependency errors.
4. **Root resolution**: `provider.get::<DbContext>()` now returns the same
  instance per call (root scope cache). Use `provider.get_owned::<DbContext>()`
  for a fresh instance each call.
5. **`Arc<DbContext>` still supported** for shared `&self`-only scenarios
   (e.g. `ensure_created()`), but cannot call `set::<T>()` or
   `save_changes()` (requires `&mut self`).

---

## [1.1.0] — 2026-06-27 — Query Fidelity + Entity Auto-Discovery

Enhances query expressiveness with lazy loading, native type binding fixes,
dialect bug fixes, IN/NOT IN subqueries, CTE / window function support,
CTE syntax sugar for the `linq!` macro, and introduces automatic entity
discovery with multi-database context key support.

### Added — v1.1

- **Lazy Loading** (opt-in): `DbContextOptionsBuilder::use_lazy_loading(bool)`
  flag propagated through `DbSet` → `QueryBuilder` → `to_list()`. Navigation
  containers (`BelongsTo` / `HasMany` / `HasOne`) gain `is_loaded()`,
  `set_lazy_context()`, and async `load()` methods. `ILazyInit` trait
  auto-generated by `#[derive(EntityType)]`; `MAX_LAZY_DEPTH = 16` recursion
  guard. 7 integration tests in `lazy_loading_tests.rs`.
- **IN / NOT IN subquery support**: `b.field.in_subquery(|p: Post| p.blog_id)`
  syntax in `linq!` macro (Forms A/B and C). New `BoolExpr::InSubquery` /
  `BoolExpr::NotInSubquery` variants and `InSubquerySpec` struct. 6 integration
  tests in `in_subquery_tests.rs`.
- **CTE (Common Table Expressions)**: Two usage modes:
  - **Runtime API (raw mode)**: `QueryBuilder::with_cte_internal(name, sql,
    params, columns)` and `QueryBuilder::from_cte(name)`. CTE parameters are
    prepended to the query parameter vector; `WITH name AS (...)` prefix
    emitted before SELECT. Explicit column lists supported
    (`WITH name (c1, c2) AS (...)`).
  - **`linq!` macro syntax sugar (typed mode)**: `linq!(with name as |e: T|
    ...; from name)` compiles the closure body into a `BoolExpr` via
    `compile_bool_expr`, generating a type-safe CTE whose body
    `SELECT * FROM <table> WHERE <expr>` uses provider-correct placeholders
    (`?` on SQLite/MySQL, `$N` on PostgreSQL). Eliminates raw SQL strings,
    manual parameter management, and PostgreSQL placeholder mismatches.
    `QueryBuilder::with_cte_typed(name, table, where_expr)` is the underlying
    builder method. 9 integration tests in `cte_syntax_tests.rs`.
- **Window functions**: `linq!(window ...)` clause with 10 function kinds
  (`ROW_NUMBER`, `RANK`, `DENSE_RANK`, `LAG`, `LEAD`, `SUM`, `COUNT`, `AVG`,
  `MIN`, `MAX`). `WindowSpec` AST with `PARTITION BY` and `ORDER BY` support.
  `WindowFuncKind` enum and `WindowSpec::to_sql()` compile window projections
  with dialect-specific identifier quoting. 12 integration tests in
  `window_function_tests.rs`.
- `QueryState::all_params()` method returning CTE params ++ WHERE/HAVING params
  in correct placeholder order.
- `WindowFuncKind`, `WindowSpec`, `CteSpec` exported in `prelude`.
- **Automatic entity discovery**: `DbContext::from_options()` now
  auto-discovers all entities registered via `#[derive(EntityType)]` and
  applies all `#[entity(T)]` Fluent configurations. Developers no longer
  need to manually call `ctx.discover_entities()`. The call is idempotent —
  manual `discover_entities()` calls after `from_options()` are safe no-ops.
- **Multi-database context key support**:
  - `#[context("key")]` attribute on entity structs tags them for a
    specific keyed `DbContext`. Entities without this attribute default to
    the default context (`None`).
  - `#[entity(T, "key")]` attribute on config impls applies Fluent
    configurations only to the matching keyed context.
  - `DbContextOptionsBuilder::context_key(key)` sets the context key on
    options. `add_dbcontext_keyed(key, ...)` sets it automatically.
  - `discover_entities()` filters entity registrations and config
    registrations by the context's key, ensuring each `DbContext` only
    manages entities belonging to its context.
- **`#[entity(T)]` macro** (renamed from `#[entity_config(T)]`): The
  attribute macro for `impl IEntityTypeConfiguration<T>` blocks is now
  named `#[entity(T)]` for a cleaner API. The old name `#[entity_config(T)]`
  has been removed without a deprecated alias.
- `DbContext::model_builder()` read-only accessor and
  `DbContext::entity_metas_contains::<T>()` type-check method.
- 6 integration tests in `multi_db_context_tests.rs` covering context key
  tagging, filtering, and Fluent config override isolation.

### Fixed — v1.1

- **PostgreSQL HAVING placeholder bug**: `HavingExpr::to_sql` hardcoded `?`
  placeholder. Fixed to use `ISqlGenerator::parameter_placeholder()` with
  shared `param_idx` for contiguous `$N` numbering across WHERE and HAVING.
- **PostgreSQL LIMIT/OFFSET dialect bug**: `to_sql_with` didn't use
  `gen.pagination()`. Fixed to delegate to the dialect-specific generator so
  PostgreSQL emits `OFFSET x LIMIT y` and MySQL handles offset-only via
  sentinel LIMIT.
- **PostgreSQL native chrono/uuid parameter binding**: `DbValue` now preserves
  `chrono::DateTime` / `chrono::NaiveDateTime` / `uuid::Uuid` types instead of
  collapsing to `String`, enabling native PostgreSQL type inference.
- **PostgreSQL multi typed CTE placeholder collision**: `to_sql_with` reset
  `cte_idx` to 1 inside the CTE `.map()` closure, causing multiple typed CTEs
  to emit duplicate `$1` placeholders on PostgreSQL. Fixed to use a
  `running_idx` that accumulates across CTEs so `$N` stays contiguous with
  `all_params()` order. Regression covered by 4 new PG dialect tests in
  `cte_syntax_tests.rs`.

### Changed — v1.1

- `QueryBuilder::to_list` and all terminal methods now require `T: ILazyInit`
  bound (auto-satisfied by `#[derive(EntityType)]`).
- `QueryState` gains `windows: Vec<WindowSpec>` and `ctes: Vec<CteSpec>` fields.
- `CteSpec` gains `table: String` and `where_expr: Option<BoolExpr>` fields to
  support typed mode, and is now `#[non_exhaustive]` to prevent direct
  construction outside the crate. Existing `with_cte_internal` API is
  unchanged (new fields default to empty). Use `with_cte_internal` /
  `with_cte_typed` to create CTE specifications.
- `to_sql_with` emits window function projections in the SELECT list and CTE
  `WITH` prefix before SELECT; `param_idx` starts at `1 + cte_param_count` for
  PostgreSQL placeholder continuity. Typed CTE bodies are compiled at this
  point via `compile_bool_expr` with provider-correct placeholders.
- All execution sites updated to use `QueryState::all_params()` for CTE
  parameter ordering.
- `DbContext::from_options()` now automatically calls `discover_entities()`,
  populating entity metadata and applying `#[entity(T)]` Fluent configurations
  without requiring manual registration. The call is idempotent — subsequent
  `discover_entities()` calls are safe no-ops.
- `discover_entities()` filters `EntityRegistration` and
  `EntityConfigRegistration` entries by the context's `context_key`, ensuring
  each `DbContext` only manages entities belonging to its context.
- `EntityRegistration` and `EntityConfigRegistration` gain a
  `context_key: Option<&'static str>` field for multi-database context
  filtering. Existing inventory submissions generated by older macro versions
  remain source-compatible because the field is populated by the macro, not by
  user code.
- `DbContextOptions` and `DbContextOptionsBuilder` gain a `context_key`
  field/setter; `DbContext` stores a `context_key: Option<String>` for use
  during `discover_entities()` filtering.

### Removed — v1.1

- **`#[entity_config(T)]` attribute macro** (breaking change): renamed to
  `#[entity(T)]` for a cleaner API. The old name has been removed **without a
  deprecated alias** to keep the framework's final shape clean. Migrate by
  renaming `#[entity_config(T)]` to `#[entity(T)]` (and
  `#[entity_config(T, "key")]` to `#[entity(T, "key")]` for keyed contexts).
  The `rust_ef::entity_config` re-export is gone; use `rust_ef::entity` (or the
  prelude) instead.

---

## [1.0.0] — 2026-06-27 — General Availability

The first production-ready release. The framework is feature-complete for
EF Core-style ORM workflows on SQLite, PostgreSQL, and MySQL, with stable
public APIs and a comprehensive documentation set.

### Highlights

- **Stable API surface**: no `#[deprecated]` residue; `EFError` / `EFResult`
  unified naming. Workspace version bumped to `1.0.0` across all crates.
- **mdBook documentation site** with full-text search, dark theme, and
  automatic GitHub Pages deployment on every push to `main`.
- **Security audit passed**: all runtime values parameterized through
  `DbValue`; identifiers sourced exclusively from compile-time entity
  metadata. See `docs/rust-ef/11-best-practices/security.md`.
- **Criterion performance benchmarks** for batch INSERT / SELECT and
  Include vs N+1 comparison.

### Added — 1.0 GA

- `docs/rust-ef/book.toml` mdBook configuration with search, fold, and
  dark theme (`navy`) defaults.
- `docs/rust-ef/SUMMARY.md` complete table of contents spanning 11
  chapters plus foreword and appendix.
- `.github/workflows/docs.yml` GitHub Pages deployment workflow using
  `peaceiris/action-mdbook` and `actions/deploy-pages@v4`.
- `docs/rust-ef/11-best-practices/security.md` six-section security
  guide: SQL injection defense, migration trust model, connection-string
  handling, sensitive-field mapping, multi-tenant filters, and a
  production hardening checklist.
- `crates/core/benches/bench_insert.rs`, `bench_query.rs`,
  `bench_include.rs` — Criterion `async_tokio` benchmarks parameterized
  over 100/500/1000 rows and 50×10 Include load.
- `CHANGELOG.md` (this file).

### Changed — 1.0 GA

- Workspace `version = "0.3.5"` → `"1.0.0"` in `[workspace.package]`;
  propagated to every inter-crate dependency
  (`rust-ef-macros`, `rust-ef-sqlite`, `rust-ef-postgres`, `rust-ef-mysql`).
- `README.md` Quick Start dependencies updated from `rust-ef = "0.3"` to
  `rust-ef = "1.0"`; added documentation badge and online docs link.
- `docs/archive/PRODUCTION_READINESS_SPEC_v1.6.md` readiness 98% → 100%, all 1.0 GA
  acceptance criteria marked complete.
- `.gitignore` now excludes `docs/rust-ef/book/` mdBook build output.

### Removed — 1.0 GA

- Deprecated type aliases `LrefError` and `LrefResult` from
  `crates/core/src/error.rs`. Use `EFError` / `EFResult` instead.

### 1.0 GA Acceptance Criteria

| Criterion | Status |
|-----------|:------:|
| chrono + uuid type support | ✅ |
| mdBook docs accessible online | ✅ |
| Performance benchmark report | ✅ |
| Security audit passed | ✅ |
| API stable, no deprecated residue | ✅ |
| ≥ 3 example projects | ✅ (`blog`, `soft_delete`, `audit`) |
| 1.0.0 release | ✅ |

---

## [0.5] — 2026-06-26 — Release Candidate 1

Navigation / advanced features fully ready plus the CLI migration tool.
Overall readiness reached ~98%, removing all P0 blockers for 1.0 GA.

### Added

- **Optimistic concurrency**: `ChangeExecutor::execute_updates` and
  `execute_deletes` now append the `#[concurrency_check]` token column to
  the WHERE clause using the original snapshot value; `rows_affected == 0`
  returns `EFError::ConcurrencyConflict`. Six end-to-end tests in
  `concurrency_tests.rs`.
- **CLI crate** (`rust-ef-cli`) with subcommands:
  - `migration add <Name> --output ./Migrations` — emit migration file
    skeleton.
  - `migration list --connection ... --provider sqlite|postgres|mysql` —
    print applied vs pending migrations.
  - `migration apply --connection ... --provider ...` — apply all
    pending migrations and record history.
  - `migration revert --connection ... --target <Name>` — roll back to
    the specified migration.
  - `migration script --from X --to Y` (or `--name SingleMigration`) —
    emit forward/reverse SQL script.
  - `scaffold dbcontext` — generate entity source from an existing
    database schema.
- **Library migration API**:
  - `MigrationEngine::apply_pending()` reads `__ef_migrations_history`
    and applies only pending migrations.
  - `revert()`, `revert_last()`, `revert_to_target()`.
  - `generate_script(from, to)` produces forward and reverse SQL.
  - `get_applied_migrations()` introspection helper.
- **FK / index diff** in `SchemaDiffer`:
  - `SchemaChange::AddForeignKey` / `DropForeignKey` integrated into
    `diff()`; generates `ALTER TABLE ... ADD CONSTRAINT` / `DROP
    CONSTRAINT`.
  - `SchemaChange::CreateIndex` / `DropIndex` integrated; SQLite/PG use
    `IF EXISTS`, MySQL uses `ON table` syntax.
  - `SnapshotColumn` carries `has_index` / `is_unique`; index diff fields
    excluded from `columns_structurally_equal` to avoid spurious
    `AlterColumn` operations. Ten tests in `index_diff_tests.rs`.
- **Subqueries / correlated filtering** via `any` / `none` / `all`
  helpers compiled to `EXISTS` / `NOT EXISTS`. Eight tests in
  `subquery_tests.rs`.
- **Global query filters**:
  - `ModelBuilder::has_query_filter` accepts `BoolExpr` from `linq!`.
  - `query_ignore_filters()` for administrator queries.
  - UPDATE/DELETE WHERE clauses also constrained by the filter.
  - Four tests in `query_filter_exec_tests.rs`.
- **Chrono / uuid / decimal optional features**:
  - `chrono` feature: `DateTime<Utc>`, `NaiveDateTime`, `NaiveDate`
    mapped to RFC3339 / `"YYYY-MM-DD HH:MM:SS"` / `"YYYY-MM-DD"`.
  - `uuid` feature: `uuid::Uuid` (with `v4`).
  - `decimal` feature: `rust_decimal::Decimal`.
  - Three dialect DDL mappings (PG `TIMESTAMPTZ`/`UUID`/`NUMERIC`;
    MySQL `DATETIME`/`CHAR(36)`/`DECIMAL(38,18)`; SQLite `TEXT`).
  - Six feature-gated tests in `extended_types_tests.rs`.
- **`exists_by_id` / `exists_by_key`** convenience methods on
  `IQueryable<T>` returning `EFResult<bool>` via `SELECT 1 ... LIMIT 1`.
  Eight tests in `exists_by_id_tests.rs`.
- **Transaction rollback + composite primary key CRUD** integration
  tests in `transaction_composite_tests.rs` (six tests).
- **GitHub Actions CI** with three-database matrix (SQLite in-process;
  PostgreSQL 16 and MySQL 8 in service containers). Lint job runs
  `cargo fmt --check` and `cargo clippy -- -D warnings` for default and
  `chrono,uuid,decimal` feature sets.
- **Soft delete and audit interceptor examples** under `examples/`.

### Changed

- `DbContext` DI registration now supports `add_dbcontext`,
  `add_dbcontext_keyed`, and `add_dbcontext_from_options`.
- README updated with modern Quick Start, multi-DB keyed registration,
  and SaveChanges interceptor snippet.
- `crates/core/src/error.rs` consolidated around the `EFError` / `EFResult`
  naming; legacy `LrefError` / `LrefResult` aliases marked `#[deprecated]`
  (removed in 1.0).

### Documentation

- All `docs/rust-ef/` chapters refreshed to reflect v0.5 behavior;
  `⚠️` markers removed or annotated with concrete follow-up tasks.

---

## [0.4] — 2026-06-22 — Beta 1

Full CRUD chain and query completeness; example projects modernized.

### Added

- **Modern `examples/blog`** rewritten around the type-map DbContext:
  `ctx.set::<Blog>()` + `ctx.save_changes()`, `linq!` queries, Include
  navigation, bulk operations, and `add_dbcontext` DI registration.
- **SQLite integration test suite expansion**: transaction rollback,
  multi-entity save, composite primary key CRUD, full type mapping
  (bool / Option / String / i32 / f64), global-filter + `linq!`
  combinations.
- **PostgreSQL / MySQL integration tests** under
  `crates/core/tests/postgres_crud_tests.rs` and
  `mysql_crud_tests.rs`, sharing a `tests/common/mod.rs` CRUD lifecycle
  helper. CI matrix executes all three databases in parallel.
- **Crate README consolidation** — every crate's README rebranded to
  `rust-ef-*` (replacing legacy `lref` references).
- **`cargo clippy -- -D warnings`** added to CI; zero warnings across
  core + three providers.

### Changed

- `find_by_id` renamed to `find` based on primary-key metadata.
- `set_property` dead code removed.
- 14 string-based query APIs renamed to `*_internal` with
  `#[doc(hidden)] pub` and `&'static str` constants, replacing the
  removed `*_named` / `filter_raw` surfaces.

---

## [0.3.5] — 2026-06-15 — DSL Unification

`linq!` macro becomes the single entry point for all query and DML
operations; all string-based APIs removed without deprecation transition.

### Added

- **`linq!` macro three forms**:
  - **Form A** — filter closure (reusable expression tree or direct
    query): `linq!(|b: Blog| b.rating > 0.5)`.
  - **Form B** — multi-clause query (`;`-separated): `include`,
    `order_by`, `group_by`, `having`, `select`, `inner_join` /
    `left_join`, `sum` / `avg` / `min` / `max` / `count`, `set` +
    `execute_update`, `take` / `skip`, etc.
  - **Form C** — value producer for `ModelBuilder` configuration:
    `filter`, `index`, `key`.
- **`LinqClause` enum** covering all query semantics; `expand_query`
  unifies expansion.
- **LINQ terminal methods**: `last`, `last_or_default`, `single`,
  `single_or_default`, `long_count`, `all`, `contains`,
  `to_dictionary`.
- **`ModelBuilder` DSL**: `has_query_filter` accepts `BoolExpr`;
  `has_index` / `has_key` accept `&'static [&'static str]` produced by
  `linq!(index ...)` / `linq!(key ...)`.

### Removed

- String-based APIs `include_named`, `then_include_named`,
  `set_column`, `filter_raw`, `sum("col")`, `avg("col")`,
  `inner_join(...)`, `group_by(&[...])`, `having("...")` removed
  immediately (no `#[deprecated]` transition). All user code must
  migrate to the `linq!` macro.

---

## [0.3] — 2026-05-20 — Type-Map DbContext

Architectural refactor: `DbContext` no longer holds typed `DbSet<T>`
fields. Sets are lazily created via `set::<T>()` against a type-map,
enabling generic `save_changes()` iteration.

### Added

- **Type-map `DbContext`** with `ctx.set::<T>()` lazy initialization.
- **`Arc<dyn IDbContext>` DI** integration with `rust-dicore`.
- **`SetOps<T>` type-erased dispatcher** — `save_changes()` iterates
  all registered entity types without per-entity code generation.
- **`IDbContext` object-safe trait** with `provider()`,
  `save_changes()`, `change_tracker()`.
- **`IDbContextExt`** for non-object-safe generic helpers such as
  `use_transaction(f)`.
- **Keyed multi-database registration** via `add_dbcontext_keyed` and
  `provider.get_keyed("name")`.
- **`FromDbContextOptions` DI bridge** with `from_options(&DbContextOptions) -> Self`.
- **SaveChanges interceptor pipeline**: `ISaveChangesInterceptor`
  with `on_saving`, `on_saved`, `on_save_failed` hooks.
- **`MigrationEngine`** library API with model-snapshot diff,
  three-dialect Up/Down SQL generation, and history tracking.
- **Three providers**: `rust-ef-sqlite`, `rust-ef-postgres`,
  `rust-ef-mysql`, each following the unified module structure
  (`sql_generator.rs`, `provider.rs`, `connection.rs`,
  `type_conversion.rs`, `type_mapping.rs`, `introspection.rs`,
  `di_extension.rs`).

---

## [0.2] — 2026-04-10 — Alpha 2

Early scaffold with manual per-entity `save_changes` and a `linq!`
prototype.

### Added

- `#[derive(EntityType)]` macro with 12 attributes (`table`,
  `primary_key`, `auto_increment`, `required`, `max_length`, `column`,
  `foreign_key`, `navigation`, `not_mapped`, `index`, `unique`,
  `concurrency_check`).
- Initial `BoolExpr` AST (Filter / Raw / And / Or / Not) and IN /
  BETWEEN / IS NULL / `contains` support.
- SQLite provider with CRUD lifecycle test coverage.

---

## [0.1] — 2026-03-01 — Initial Alpha

Project skeleton, workspace layout, and the `IDbContext` / `IDbSet<T>`
/ `IEntityType` trait hierarchy.

### Added

- Workspace with `crates/core`, `crates/macros`, `crates/sqlite`,
  `crates/postgres`, `crates/mysql`, `crates/cli`.
- `IEntityType` / `IFromRow` / `IGetKeyValues` / `IEntitySnapshot`
  trait hierarchy.
- `IDatabaseProvider` abstraction with `ISqlGenerator`,
  `IAsyncConnection`, `execute_migration_command(sql)`.
- Initial `MigrationStore` and migration history table DDL.

---

[2.0.1]: https://github.com/Rust-Framework/rust-ef/releases/tag/v2.0.1
[1.4.0]: https://github.com/Rust-Framework/rust-ef/releases/tag/v1.4.0
[1.8.1]: https://github.com/Rust-Framework/rust-ef/releases/tag/v1.8.1
[1.1.0]: https://github.com/Rust-Framework/rust-ef/releases/tag/v1.1.0
[1.0.0]: https://github.com/Rust-Framework/rust-ef/releases/tag/v1.0.0
[0.5]: https://github.com/Rust-Framework/rust-ef/releases/tag/v0.5
[0.4]: https://github.com/Rust-Framework/rust-ef/releases/tag/v0.4
[0.3.5]: https://github.com/Rust-Framework/rust-ef/releases/tag/v0.3.5
[0.3]: https://github.com/Rust-Framework/rust-ef/releases/tag/v0.3
[0.2]: https://github.com/Rust-Framework/rust-ef/releases/tag/v0.2
[0.1]: https://github.com/Rust-Framework/rust-ef/releases/tag/v0.1
