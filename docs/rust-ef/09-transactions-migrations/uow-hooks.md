# 事务 UnitOfWork 钩子（E-07）

事务性 outbox / inbox 要求三类写入落在同一事务：

1. 业务写（经上下文跟踪的实体变更）；
2. outbox 入队（同一上下文的 outbox 实体行）；
3. inbox 标记（同一上下文的已处理记录）。

三者共用一个 `DbContext` 会话，因此共享同一事务：一次 `commit` 全部落库，一次 `rollback` 全部丢弃。钩子只负责在事务结果确定后运行副作用，不在钩子内写库。

## 提交后 / 回滚后钩子

```rust
use rust_ef::prelude::*;

ctx.on_committed(|| {
    Box::pin(async {
        // 事务已提交：在这里把 outbox 消息发布到 broker
        Ok(())
    })
});

ctx.on_rollback(|| {
    Box::pin(async {
        // 事务已回滚：清理只在失败时需要的临时状态/计数
        Ok(())
    })
});
```

- `on_committed` / `register_after_commit`：钩子在事务提交成功后按注册顺序运行。
- `on_rollback` / `register_after_rollback`：钩子在事务回滚后运行。
- 钩子返回 `EFResult<()>`；after-commit 阶段事务已提交，钩子失败不能回滚数据库，剩余钩子仍会执行，首个错误向上返回。
- `IUnitOfWork` 是这组注册点的端口；`DbContext` 实现该端口。

## 与 `use_transaction` / 保存点的关系

- 一个业务操作只提交一次；嵌套需要回滚时使用保存点（savepoint），不开启嵌套事务。
- `use_transaction` 闭包返回 `Ok` 提交、`Err` 回滚；提交成功后跑 after-commit 钩子，回滚后跑 after-rollback 钩子。
- 手工 `begin_transaction` 句柄在 `commit`/`rollback` 完成后同样触发对应钩子；句柄丢弃未提交时由数据库连接回收路径回滚，不保证 after-commit 钩子运行。

## 与 outbox-ef 适配器（W-15）的边界

- rust-ef 只提供 UoW 边界与钩子；outbox 消息结构、outbox/inbox 表、claim/complete/重试归 W-15 `rust-webx-outbox-ef` 适配器。
- 适配器通过同一上下文写入 outbox 行与 inbox 标记，并注册 after-commit 钩子执行发布；本路不修改 rust-webx。
- 钩子内不要做数据库写操作：需要原子落库的内容必须进入事务内的跟踪变更。

## 测试约定

- 钩子注册顺序、提交后/回滚后分流、单个钩子失败不阻断其余钩子，均有核心单元测试覆盖。
- 业务写 + outbox 行 + inbox 标记的同事务原子性由适配器侧集成测试保证（W-15）；框架侧保证三者经同一会话进入同一事务边界。
