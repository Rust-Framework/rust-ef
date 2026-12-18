# 模型分区与按服务迁移（E-01）

拆分到多进程/多服务后，每个实体归属于一个服务模型。跨模型的直接外键或导航会把两个服务的数据库边界耦合成一个不可拆分的整体；这类引用应在构建/校验期暴露，而不是留到运行期 join 失败。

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
