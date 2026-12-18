# 启动迁移门控（E-04）

服务在就绪前应确认 schema 已达到最小版本，且模型与活库没有未被允许的漂移。`MigrationGate` 是只读评估器：不应用迁移、不自动执行 diff，只把状态汇总成一份就绪报告。

## 配置与报告

```rust
use rust_ef::migration::{MigrationGate, MigrationGateConfig};

let config = MigrationGateConfig::default()
    .with_min_version("2026-12-01") // 必须已记录在 history 表
    .allow_drift(false);             // 默认禁止漂移
let gate = MigrationGate::new(config);

let report = gate.evaluate(&provider, &migrations, model_snapshot.as_ref()).await?;
if report.is_ready() {
    // 就绪：版本达标，且无未允许的漂移
} else {
    // 未就绪：report.reasons 逐条说明原因
}
```

- `min_version`：必填的最小迁移 id 或产品版本；未配置则跳过版本检查。
- `allow_drift`：是否允许模型/活库漂移；默认 `false`。传入模型快照后，门控内省活库并与快照比对；存在漂移且不允许时，报告未就绪。
- `MigrationGateReport`：`ready`、失败原因 `reasons`、已应用迁移 `applied`、漂移明细 `drift`。

## 探针语义

- **存活不受影响**：门控只控制就绪状态；未达标时存活探针保持通过，避免实例在未迁移的 schema 上被流量直接摘除。
- **只读**：漂移比对复用既有 snapshot/diff；门控不会自动 `apply_diff` 或回写模型。
- **无框架硬依赖**：rust-ef 不依赖 Web 框架。`IReadinessProbe` 是可注入评估端口，宿主侧写一个薄适配器把 `report.is_ready()` 映射到 Web 的就绪贡献者（ready 贡献者分级、超时、明细由宿主框架负责）。

## 宿主适配示例（概念）

```rust
// 宿主侧适配器：持有 gate 与 provider，实现 Web 框架的就绪贡献者端口
struct MigrationReadiness {
    gate: MigrationGate,
    provider: Arc<dyn IDatabaseProvider>,
}

#[async_trait::async_trait]
impl IReadinessContributor for MigrationReadiness {
    async fn check_ready(&self) -> EFResult<bool> {
        let report = self.gate.evaluate(&*self.provider, &[], None).await?;
        Ok(report.is_ready())
    }
}
```

> 上面的 `IReadinessContributor` 由 Web 框架侧定义；rust-ef 只提供 `IReadinessProbe` 端口与 `MigrationGate` 评估结果，不反向依赖 Web 宿主。

## CLI 评估

```bash
# 评估最小版本与漂移；未就绪以非零退出码返回
rust-ef migration gate --connection "sqlite://./app.db" --min-version "2026-12-01" \
    --snapshot center_model_snapshot.json

# 允许漂移（只读放行，不执行 diff）
rust-ef migration gate --connection "sqlite://./app.db" --allow-drift
```
