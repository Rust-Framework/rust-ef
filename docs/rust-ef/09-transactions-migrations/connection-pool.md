# 连接池配置、指标与慢查询（E-05）

每个 provider 把驱动自带的连接池收敛到一套中性的 `PoolOptions`；未显式设置的项保留驱动历史默认值，既有调用方行为不变。池指标只携带静态 provider 名作为标签，避免标签基数无界增长；慢查询日志先脱敏再落日志。

## 池配置（`PoolOptions`）

`rust_ef::observability::PoolOptions` 是所有 provider 共用的配置结构：

| 字段 | 含义 | 缺省值与旧行为 |
|------|------|----------------|
| `max_connections: Option<u32>` | 池内连接上限；`None` 保留驱动默认 | MySQL sqlx 默认、PostgreSQL 5、SQLite 8 |
| `min_connections: u32` | 保活的最小空闲连接数 | `0`：池空启动，按需增长 |
| `acquire_timeout: Option<Duration>` | 借连接等待上限；`None` 保留驱动默认 | 驱动默认获取超时 |
| `idle_timeout: Option<Duration>` | 空闲连接回收时长；`None` 保留驱动默认 | 驱动默认空闲淘汰策略 |
| `max_lifetime: Option<Duration>` | 连接最大存活期；`None` 保留驱动默认 | 驱动默认存活期策略 |
| `test_before_acquire: bool` | 借出前是否校验连接 | `true`（与 sqlx / r2d2 默认一致） |

链式构造：

```rust
use rust_ef::observability::PoolOptions;
use std::time::Duration;

let pool = PoolOptions::new()
    .max_connections(20)
    .min_connections(2)
    .acquire_timeout(Duration::from_secs(3))
    .test_before_acquire(true);
```

### 各 provider 支持的旋钮

`PoolOptions` 是中性结构；驱动不支持的旋钮会被忽略，不会报错。

| 旋钮 | MySQL（sqlx-core） | PostgreSQL（deadpool） | SQLite（r2d2） |
|------|:--:|:--:|:--:|
| `max_connections` | ✅ `max_connections` | ✅ `max_size` | ✅ `max_size` |
| `min_connections` | ✅ `min_connections` | ❌ 驱动无 `min_size` | ✅ `min_idle`（`> 0` 时） |
| `acquire_timeout` | ✅ `acquire_timeout` | ✅ `timeouts.wait` | ✅ `connection_timeout` |
| `idle_timeout` | ✅ `idle_timeout` | ❌ 驱动无空闲淘汰 | ❌ 该版本无存活期 |
| `max_lifetime` | ✅ `max_lifetime` | ❌ 驱动无存活期 | ❌ 该版本无存活期 |
| `test_before_acquire` | ✅ `test_before_acquire` | ❌ 借出校验由驱动管理 | ✅ `test_on_check_out` |

## 容量公式与选型

池大小按**并发度**而非请求量设置；过大的池会放大数据库连接压力，过小则在高峰时排队等待。

- **单实例池上限**：`max_connections` 即该应用实例允许同时打开的连接数。
- **数据库侧连接预算**：

  ```text
  DB max_connections ≥ 应用实例数 N × 单实例池上限 max_connections + 预留（管理员/备份/其他客户端）
  ```

  例如 4 个实例、单池上限 20，数据库至少预留 `4 × 20 = 80` 条业务连接，再加管理员与后台任务余量。
- **等待队列**：`active` 达到 `max_connections` 后，新的借连接请求进入等待队列；`waiting` 记录正在排队的数量，`acquire_timeout` 限制最长等待。超时计为 `acquire_timeout_total`，建连失败计为 `acquire_failure_total`。
- **`min_connections`**：预热少量空闲连接以削峰；长期持有会占用数据库连接与内存，按实例并发基线设置，不必等于上限。
- **存活/空闲回收**：数据库侧常会被动断开闲置连接；`max_lifetime` 短于服务端空闲断连时间，配合 `test_before_acquire` 可减少把失效连接交给业务。
- **获取延迟**：`last_acquire_latency_ms` 记录最近一次成功获取的等待时长；持续升高说明池容量不足或建连变慢。

## 池指标

`IDatabaseProvider::pool_metrics()` 返回一份 `PoolMetricsSnapshot`（无池 provider 返回 `None`）：

| 字段 | 含义 |
|------|------|
| `provider` | 静态 provider 名（`MySQL` / `PostgreSQL` / `SQLite`），唯一标签 |
| `max_connections` | 配置的连接上限 |
| `active` | 当前借出使用中的连接数 |
| `idle` | 池内空闲可用连接数 |
| `waiting` | 正在排队等待连接的请求数 |
| `acquire_total` | 累计获取次数（成功 + 超时 + 失败） |
| `acquire_timeout_total` | 获取等待超时次数 |
| `acquire_failure_total` | 建连失败次数 |
| `slow_query_total` | 超过慢查询阈值的查询次数 |
| `last_acquire_latency_ms` | 最近一次成功获取的等待毫秒数 |

标签只含静态 provider 名；表名、查询文本、租户、连接串都不作为指标标签，保证低基数。

### 可注入指标端口

内核提供最小可注入端口 `IPoolMetrics`：

```rust
use rust_ef::observability::{IPoolMetrics, AcquireOutcome};

struct HostMetrics;

impl IPoolMetrics for HostMetrics {
    fn record_acquire(&self, provider: &str, elapsed: std::time::Duration, outcome: AcquireOutcome) {
        // 宿主适配器把观测转发到自身指标后端
    }

    fn record_slow_query(&self, provider: &str) {
        // 慢查询计数转发
    }
}
```

未注入端口时默认使用 `NoopPoolMetrics`，记录为空操作，不产生任何外部副作用。

## 每 DbContext 查询计数（`QueryStats`）

池指标回答"这个provider借出了多少连接、有多少慢查询"；`DbContext::query_stats()` 回答"这个上下文（通常对应一个请求）发出了多少条读、多少条写"，用于请求级查询预算与 N+1 回归断言。

| 字段 | 含义 |
|------|------|
| `select_count` | `IAsyncConnection::query` 调用次数：ORM 读取（`to_list` / `find` / `first`、`count`、`any`）、`include` / 导航批量加载，以及 ORM 内部回填 SELECT |
| `execute_count` | `IAsyncConnection::execute` 调用次数：INSERT / UPDATE / DELETE 与批量 DML、`save_changes()` 写入 |

```rust
use rust_ef::prelude::*;

// 请求处理结束后读取本上下文的语句计数
let stats = ctx.query_stats();
println!("reads={}, writes={}", stats.select_count, stats.execute_count);

// 测试 / 基准里可先清零，再断言本轮语句数
ctx.reset_query_stats();
let items = ctx.set::<Blog>().query().to_list().await?;
let stats = ctx.query_stats();
assert_eq!(stats.select_count, 1);
assert_eq!(stats.execute_count, 0);
```

计数语义：

- 计数挂在单个 `DbContext` 持有的会话上，事务内语句（`use_transaction` / `begin_transaction`）与事务外语句走同一条汇聚路径，提交后累计值仍然可见；两个上下文互不共享计数器。`ctx.provider()` 暴露的句柄仍是这个会话门面，经它借出的连接同样计数；框架不提供绕过门面的公开 raw 直连入口（在测试里直接自建 provider 拿到的驱动连接不共享本上下文计数器）。
- 按语句路径归属：
  - `sql_query` / `sql_query_rows` 是 raw SELECT，走 `query`，计入 `select_count`；`DbContext` 不暴露公开的 raw 写入口，写语句只经 `save_changes`、`execute_update`、`execute_delete`，计入 `execute_count`。
  - `execute_update` / `execute_delete` 各计一条 `execute`，不计 `select`。
  - 批量 INSERT 按实际发出的语句条数计：多行合并成一条 multi-value INSERT 计一条 `execute`；自增主键回填那条内部 SELECT（SQLite `last_insert_rowid()` / MySQL `LAST_INSERT_ID()`，PostgreSQL `RETURNING`）计入 `select_count`。
- 事务内已发出的语句在回滚后仍保留在计数器上：`use_transaction` 返回 `Err` 或显式 `rollback()` 不会清零累计值；`BEGIN` / `COMMIT` / `ROLLBACK`、savepoint、隔离级别等控制语句不计。
- 迁移与种子走 provider 级通道：`ensure_created` / `bootstrap` / `migrate` / `ensure_deleted` 及其种子数据、迁移历史探测语句不计入请求级计数器。
- 计数器是 Relaxed `AtomicU64` 递增，best-effort 的操作/测试信号，不是事务一致性快照；热路径无堆分配、无日志、无字符串，编译与运行均不依赖 `tracing` feature。断言时等本轮相关 future 全部 `await` 完成后再读快照，累计值即稳定可断言。
- 计数器不接入共享 provider 的 `PoolMetricsRecorder`，不影响 `slow_query_total` / `acquire_total` 等池快照；后者由连接获取与慢查询路径自己维护，两者是不同层级的信号。

## 慢查询与日志脱敏

- 慢查询阈值由 `DbContextOptions` 配置；每个查询经 `QueryGuard` 计时，达到阈值即计数并打一条 `warn` 级日志。
- 日志里的 SQL 先脱敏：单/双引号包裹的字符串字面量替换为 `?`，避免邮箱、手机号、令牌、自由文本等绑定值泄露；超长语句截断到 200 字符并追加 `…`。
- 脱敏是语法层的保守处理：注释、转义引号、未加引号的字面量不在替换范围内；敏感信息不应以拼接方式进入 SQL。

## 启动摘要

provider 构建完成后，会输出一条 `info` 级启动摘要（`target: "rust_ef::pool"`），包含 provider、`max_connections`、`active`、`idle`、`waiting`，用于在启动期核对池上限是否符合容量预算。摘要不含连接串或凭据。
