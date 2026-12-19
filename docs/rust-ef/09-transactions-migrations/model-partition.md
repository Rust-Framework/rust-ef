# 模型分区与按服务迁移（E-01）

拆分到多进程/多服务后，每个实体归属于一个服务模型。跨模型的直接外键或导航会把两个服务的数据库边界耦合成一个不可拆分的整体；这类引用应在构建/校验期暴露，而不是留到运行期 join 失败。

## 职责边界（定位声明）

rust-ef 是 ORM 与迁移引擎，**一个服务模型对应一个数据库**。迁移记账表
（`__ef_migrations_history`）与迁移咨询锁（`rust_ef_migration_lock`）是框架自有的
内部不变量，不由应用配置：表名、锁命名空间、迁移所有权都由框架持有。

* **多服务共库不是受支持的部署形态。** 如果需要服务隔离，用数据库/schema 隔离，
  或按本节的服务模型分区拆库；不要通过改名历史表让多个服务的迁移写进同一个库——
  迁移所有权、锁命名空间与回滚边界仍会冲突，改名只掩盖症状。
* 若未来支持"多模型共库"，它会作为分区级迁移历史与锁的完整设计出现（跟随
  `#[context(key)]` / 模型分区），而不是一个全局表名配置项。
* 一进程内多个 keyed DbContext 指向**不同数据库**（读写副本、领域分区）是支持场景；
  它们各自拥有独立的记账表与锁。

## 归属模型

实体沿用既有的 `#[context(key)]` 作为分区键：同一个 key 下的实体属于同一服务模型；`None` 归属默认模型（`default`）。

```rust
// center 服务模型
#[derive(Entity)]
#[table("orders")]
#[context("center")]
pub struct Order { /* ... */ }

// im 服务模型
#[derive(Entity)]
#[table("members")]
#[context("im")]
pub struct Member { /* ... */ }

// 共享表（读模型/种子表）：可被其他模型引用，不视为跨边界耦合
#[derive(Entity)]
#[table("tenants")]
#[shared]
pub struct Tenant { /* ... */ }
```

`#[shared]` 把实体登记到保留上下文键 `shared`；分区校验会自动从这些实体推导跨模型白名单，调用方不再手工维护表名集合。显式 `#[context(key)]` 仍可用，`#[shared]` 优先于显式 `#[context]`。

分区校验在核心元数据上完成，不访问数据库：

- `ServiceModel`：一个命名模型及其实体类型集合。
- `ModelEntry`：实体元数据与其所属模型键，是分析函数的输入形态。
- 共享表白名单由 `#[shared]` 实体的表名自动推导（`derive_shared_tables` / `derive_shared_tables_from_registrations`）；白名单内的表可被其他模型引用，不视为跨边界耦合。原有的显式白名单入口（`require_partition_isolated` / `validate_partition_references` / `build_models`）保留以兼容既有调用。

## 跨模型引用报错

外键（`foreign_keys`）或导航（`navigations`）指向另一个模型的已归属表，且目标表不在共享白名单内时，校验收集为一条 `PartitionViolation`：

- 源模型、源实体、目标表、关系类型；
- 整改提示：删除跨模型外键/导航，只保留外部 ID 列，关联在服务边界之外解析。

`require_partition_isolated_auto` 在存在违规时返回 `EFError::ModelValidation`，消息逐违规列出；干净模型返回其分区列表。共享表白名单自动从 `#[shared]` 实体推导，无需传入表名集合。

```rust
use rust_ef::prelude::*;

let registrations = /* 链接期注册的实体集合 */;
let models = require_partition_isolated_auto(registrations)?;
```

需要显式控制白名单时，保留的旧入口 `require_partition_isolated(registrations, &shared)` / `validate_partition_references(registrations, &shared)` 仍可使用，行为与既往一致。

## 按域生成迁移 / 快照 / 基线

CLI 以 `--model` 选择所属服务模型：

```bash
# 按 center 模型生成迁移（快照路径 <Migrations>/center_model_snapshot.json）
rust-ef migration add --model center --name add_order_note

# 渲染某模型的代码优先 DDL
rust-ef migration ddl --model im --snapshot im_model_snapshot.json

# CI 只读漂移检查：模型快照 vs 活库，有漂移则非零退出
rust-ef migration drift-check --connection "sqlite://./app.db" --snapshot center_model_snapshot.json
```

未传 `--model` 时 `migration add` 要求显式 `--snapshot`；既有命令参数与默认值保持不变。

## 边界与不做

- 分区校验只看外键/导航声明的目标表；未登记的外部表（外部 ID/历史表）不在边界检查范围内。
- 不在快照结构里新增模型字段：模型归属在注册/校验阶段按上下文键分组，快照仍按既有格式序列化。
- 共享表由实体上的 `#[shared]` 标记声明；框架不内置业务/服务词表，也不隐式把未标记的表放行。
