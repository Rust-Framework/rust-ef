# EnsureCreated 与 EnsureDeleted

## EnsureCreated

根据已注册的实体类型自动创建表：

```rust
let mut ctx = DbContext::from_options(&options)?;
ctx.set::<Blog>();
ctx.set::<Post>();

// 自动创建 blogs 表和 posts 表
ctx.ensure_created().await?;
```

同时会执行 `has_data` 注册的种子数据插入。

> **两层 API 的语义**：`DbContext::ensure_created()` = 引擎层幂等建表 DDL + `has_data` 种子；
> `MigrationEngine::ensure_created(provider, entity_types)` 只执行建表 DDL，不碰种子数据。
> 两层都不创建独立索引与外键。

`ensure_created` 生成 `CREATE TABLE IF NOT EXISTS`（含列默认值、注释、计算列、CHECK 约束、MySQL 表选项），但**不生成独立的索引与外键**（与 SQLite 内联外键一样只出现在迁移脚本中）；`to_view` / `#[table(..., view)]` 映射的视图不参与建表。需要完整的 `UNIQUE` / 复合索引 / 外键约束时，使用幂等的 `ctx.bootstrap()`（history-free，重复调用安全，见[迁移引擎与种子数据](migrations-seed.md)）或 `MigrationEngine::generate` + `apply`。

## EnsureDeleted

删除所有已注册实体对应的表：

```rust
ctx.ensure_deleted().await?;
```

## 适用场景

| 场景 | 建议 |
|------|------|
| 单元测试 | 每个测试用 `ensure_created` + `ensure_deleted`，保持隔离 |
| 快速原型 | 无需手写 DDL，启动即自动建表 |
| 生产环境 | **不推荐**直接用于生产，应使用 MigrationEngine 管理 schema 变更 |

## 设计要点

| 实践 | 说明 |
|------|------|
| 调用前必须先 `set::<T>()` | 不必：实体通过 `#[derive(EntityType)]` 自动发现；只有当前二进制未引用实体 crate 时才需要显式 `set::<T>()` |
| 内存测试优先 | SQLite `:memory:` + `ensure_created` 是最快的集成测试方案 |

下一节：[迁移引擎与种子数据](migrations-seed.md)
