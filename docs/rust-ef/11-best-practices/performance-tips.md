# 性能优化技巧

## 查询优化

### 用 `any()` 替代 `count() > 0`

```rust
// ❌ 扫描全表或索引
let exists = ctx.set::<Blog>().query().count().await? > 0;

// ✅ 找到第一条即停止
let exists = ctx.set::<Blog>().query().any().await?;
```

### 分页前先过滤

```rust
// ✅ 先过滤，再排序分页（用 linq! 多子句形式）
let page = linq!(ctx.set::<Post>(), |p: Post| p.blog_id == target_id;
    order_by p.created_at desc;
    skip 10;
    take 20;
).to_list().await?;
```

### 按需 Include

```rust
// ❌ 加载不需要的导航
let blogs = linq!(ctx.set::<Blog>(); include b.posts).to_list().await?;

// ✅ 只在需要时 Include
let blogs = ctx.set::<Blog>().query().to_list().await?;
// 另一处代码需要 posts 时再 include
```

### 用 `query_stats()` 做查询预算与 N+1 回归断言

`DbContext::query_stats()` 返回本上下文的读/写语句计数（`select_count` / `execute_count`）。在测试或 handler 边界读取，即可断言一个接口发出的 SQL 条数，把 N+1 回归固定成可执行的门禁：

```rust
ctx.reset_query_stats();
let blogs = linq!(ctx.set::<Blog>(); include b.posts).to_list().await?;
let stats = ctx.query_stats();
assert!(stats.select_count <= 2, "unexpected N+1: {} reads", stats.select_count);
assert_eq!(stats.execute_count, 0);
```

对语句形状稳定的列表接口，可以把预算钉成精确值：主查询 1 条 + 一次 `include` 批量回填 1 条，即 2 条读：

```rust
ctx.reset_query_stats();
let blogs = linq!(ctx.set::<Blog>(); include b.posts).to_list().await?;
let stats = ctx.query_stats();
assert_eq!(stats.select_count, 2, "one list query + one include batch read");
assert_eq!(stats.execute_count, 0);
```

口径要点：raw SELECT（`sql_query` / `sql_query_rows`）计入 `select_count`；`execute_update` / `execute_delete` / `save_changes` 写入计入 `execute_count`；事务回滚后已发出语句的计数保留；控制语句与迁移 DDL 不计。计数器按上下文隔离，独立于 `tracing` feature，也不影响共享连接池的慢查询指标。完整口径见 [连接池配置、指标与慢查询](../09-transactions-migrations/connection-pool.md)。

## 批量操作优化

| 场景 | 低效做法 | 高效做法 |
|------|----------|----------|
| 批量更新 | `to_list()` + 逐条 `update()` | `linq!(...; set b.col, val; execute_update)` |
| 批量删除 | `to_list()` + `remove_range()` | `execute_delete()` |
| 全表更新 | 逐条加载修改 | `load_all()` + `detect_changes()` |

## 连接管理

| 实践 | 说明 |
|------|------|
| 使用连接池 | Provider 内部通常已池化，避免频繁创建连接 |
| 一个请求一个 DbContext | DbContext 持有连接引用，不应跨请求复用 |
| 避免长事务 | 事务内不执行 HTTP 请求、文件 IO |

## 设计要点

| 实践 | 说明 |
|------|------|
| 聚合函数优先 | `linq!(...; sum b.col)` 比 `to_list()` 再内存计算快得多 |
| 小结果集用 `to_list()` | 大结果集考虑流式处理或分页 |
| 索引配合查询 | 高频过滤列在实体上加 `#[index]`，辅助 MigrationEngine 生成 DDL |

下一节：[代码审查清单](code-review-checklist.md)
