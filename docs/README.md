# Rust Entity Framework (rust-ef) 文档

本目录为 **Rust Entity Framework (rust-ef) 开发者手册：EFCore 风格的 Rust ORM** 的 canonical 源，面向从入门到生产的 ORM 实践。

## 结构

```
docs/
└── rust-ef/             # 文档根，对应 /api/docs/rust-ef/*
    ├── FOREWORD.md       # 前言
    ├── INDEX.md          # 全书目录
    ├── INDEX.json        # 文档网站左侧菜单
    ├── book.toml         # mdBook 配置
    ├── SUMMARY.md        # mdBook 目录
    └── 01-introduction/  # 章节（共 11 章）
        ├── 02-quickstart/           # 快速上手
        ├── 03-entity-design/        # 实体设计
        ├── 04-relationships/        # 关系与导航
        ├── 05-query-patterns/       # 查询模式
        ├── 06-advanced-query/       # 高级查询
        ├── 07-change-tracking/      # 变更跟踪
        ├── 08-bulk-operations/      # 批量操作
        ├── 09-transactions-migrations/  # 事务与迁移
        ├── 10-di-interceptors/      # DI 与拦截器
        └── 11-best-practices/       # 最佳实践与避坑
```

## 阅读

- **在线站点**：<https://rust-framework.github.io/rust-ef/>（mdBook，由 `.github/workflows/docs.yml` 自动构建部署；本地预览：`mdbook serve docs/rust-ef`）
- [前言](rust-ef/FOREWORD.md) — 了解本书定位、读者画像与阅读路径
- [全书目录](rust-ef/INDEX.md)

## 阅读建议

- **快速上手**：从[第 2 章 快速上手](rust-ef/02-quickstart/)开始，掌握实体定义、DbContext 与第一个 CRUD
- **查询模式**：重点阅读[第 5 章 查询模式](rust-ef/05-query-patterns/)，涵盖 DbSet / IQueryable 与 `linq!` 宏
- **最佳实践**：参考[第 11 章 最佳实践与避坑](rust-ef/11-best-practices/)，含性能优化、安全与代码审查清单

## 迁移指南

- [v1.5 语义化版本迁移指南](v1.5-semver-migration-guide.md)
- [v1.8 迁移指南](v1.8-migration-guide.md)
- [v2.1 迁移指南（rust-dix 0.10 / 类型化 key / AnyKey / 异步）](v2.1-migration-guide.md)
- [v2.2 迁移指南（数据库级约束 + EFCore 实体配置对齐 + 可组合谓词）](v2.2-migration-guide.md)
- [v2.3 迁移指南（运行时升级 + 三方言内省 + ConnectionString + 必填推断）](v2.3-migration-guide.md)
- [v2.5 迁移指南（PG NULL / MySQL DDL / 网络 diff / 驱动诊断 / ADO.NET 连接串）](v2.5-migration-guide.md)
- [v2.6 迁移指南（移除 webx feature，错误映射回到应用边界）](v2.6-migration-guide.md)
- [v2.9 迁移指南（报表查询与集合写对象化，含已文档化的结构体 breaking，与 rust-webx 2.9.0 配对发布）](v2.9-migration-guide.md)
- [v2.11 迁移指南（运行时标识符统一加引号）](v2.11-migration-guide.md)
- [v2.12 升级说明（bootstrap 幂等 + 空模型提示）](v2.12-migration-guide.md)

- [rust-dix 0.10 能力评估与采纳矩阵](rust-dix-0.10-adoption.md)

## 维护

编辑 `docs/rust-ef/` 下的 Markdown 即可；Docbit 启动时会自动确保 `INDEX.json` 存在。

发布流程见 [发布清单](RELEASE.md)；当前版本的发布内容以仓库根 `CHANGELOG.md` 为准，
历史发布就绪报告归档在 [`archive/PRODUCTION_READINESS_SPEC_2.2.0.md`](archive/PRODUCTION_READINESS_SPEC_2.2.0.md)。