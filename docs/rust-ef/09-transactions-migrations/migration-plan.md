# 在线迁移阶段与风险（E-03）

滚动/在线发布把一次 schema 变更拆成三个阶段：

| 阶段 | 含义 | 典型动作 |
|------|------|----------|
| `expand` | 纯加法，旧版本应用仍可运行 | 新增表/列/索引/外键，不动既有数据 |
| `migrate` | 过渡态，回填与对账 | 数据回填、模型改写、并行写 |
| `contract` | 清理废弃对象 | 删除旧列/表/约束，前提是所有已部署版本都不再引用 |

## 计划条目与风险分类

核心 `migration::plan` 模块把渲染后的 SQL 与阶段标注成计划条目：

- `MigrationPhase`：`expand` / `migrate` / `contract`。
- `MigrationRisk`：严重级别（`Low` / `Medium` / `High`）、类别（`RiskKind`）、说明与所在语句。
- `MigrationPlan`：整体阶段、条目列表、汇总风险；`is_blocked(allow_risky)` 判断是否被高风险阻塞。

静态规则按语句文本匹配，覆盖已知的高危模式：

| 风险类别 | 触发特征 | 级别 | 复核要点 |
|----------|----------|------|----------|
| `DropObject` | `DROP TABLE/COLUMN/FOREIGN KEY/CONSTRAINT/INDEX/CHECK` | High | 不可逆，确认所有版本已不引用，备份并保留手工恢复路径 |
| `AddColumnWithDefault` | `ALTER TABLE ADD COLUMN` 带 `DEFAULT`/`NOT NULL` | Medium | 大表可能回填/锁表；优先可空新列 + 回填迁移，后续再收紧非空 |
| `ForeignKeyWithoutIndex` | 新增外键约束 | Medium | 确认子列（或复合列）有支撑索引，避免约束检查持锁 |
| `TableLockDdl` | `ALTER TABLE` | Medium | 避开高峰，核对数据库版本在线 DDL 行为，大批量回填分批执行 |
| `DestructiveAlter` | 改写既有列类型/可空性 | Medium | 既有值可能被截断或失败，先备份、用新列 + 拷贝替代原地改写 |
| `MysqlImplicitCommit` | MySQL DDL 语句 | Low | 每条 DDL 隐式提交，失败脚本无法原子回滚；部分失败后清理已提交对象再重试 |

## 静态分析的边界

- 规则是启发式文本匹配，不解析完整 SQL 语法，也不估算表行数；命中风险是"需要人工复核"，不是"必然不安全"。
- 缺索引外键的判断在没有模型索引上下文时为提示级别，需要结合表结构核对。
- 计划不替代评审；破坏性变更必须有回滚/备份预案。

## CLI：`--plan` 与 `--allow-risky`

```bash
# 只输出分类计划与风险报告，不执行任何迁移
rust-ef migration apply --connection "sqlite://./app.db" --plan

# 高风险项经复核后显式放行
rust-ef migration apply --connection "sqlite://./app.db" --allow-risky
```

存在 High 风险且未显式 `--allow-risky` 时，命令以错误退出并列出风险项；`--plan` 只打印计划不应用迁移。不带这些参数时，既有 `apply` 路径行为不变。

## 事务语义

- 版本化迁移在迁移引擎内按既有事务边界执行；MySQL DDL 会隐式提交，脚本不是原子的，部分失败需手工清理。
- after-commit 类副作用（如 outbox 发布）必须在事务提交成功之后运行，见 [UoW 钩子](uow-hooks.md)。
