# 第九章 事务与迁移

## 本章小节

| 小节 | 内容 |
|------|------|
| [手动事务：begin_transaction 与 use_transaction](manual-transactions.md) | `ITransaction` 句柄、完整转账示例、异常处理、隔离级别、savepoint |
| [EnsureCreated 与 EnsureDeleted](ensure-created-deleted.md) | 快速原型与测试环境数据库管理 |
| [自动升级流程（下一次迭代加字段）](auto-upgrade.md) | 快照导出 → 迁移生成 → 启动时应用与 SQLite 边界 |
| [迁移引擎与种子数据](migrations-seed.md) | `MigrationEngine`、`has_data` 与 Up/Down SQL |
| [模型分区与按服务迁移](model-partition.md) | 服务模型归属、跨模型引用校验、按域迁移与漂移检查（E-01） |
| [在线迁移阶段与风险](migration-plan.md) | expand/migrate/contract 标注、静态风险识别、`--plan` 与 `--allow-risky`（E-03） |
| [启动迁移门控](migration-gate.md) | 最小版本/漂移就绪门控、只读评估、无框架硬依赖（E-04） |
| [事务 UnitOfWork 钩子](uow-hooks.md) | 提交后/回滚后钩子、同事务 outbox/inbox 边界（E-07） |
| [连接池配置、指标与慢查询](connection-pool.md) | 统一 `PoolOptions`、低基数池指标、每 DbContext 查询计数 `QueryStats`、慢查询脱敏与容量公式（E-05） |
| [红队审查记录](red-team-review.md) | 默认零行为、失败回滚、并发、CLI/API 兼容与已知缺口 |

## 下一步

从 [手动事务：begin_transaction 与 use_transaction](manual-transactions.md) 开始。
