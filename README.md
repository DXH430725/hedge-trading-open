# hedge-trading-rs

面向跨所永续/期现套利与微结构事件交易的高性能 Rust 重构骨架（由 `hedge-trading-open` Python V3 演进，并完整融合《Astro知名套利群》与《2 SIGMA》实盘蒸馏规格）。

## 目录结构与分层职责

| 模块路径 | 核心职责 | 对应的实盘蒸馏升级点 |
| :--- | :--- | :--- |
| `crates/hedge-types` | 零堆分配定点数领域模型（`FixedI64` / `Bps`）、栈上 L2 盘口 VWAP 深度穿透计算、公司行动与子所（`xyz` vs `io`）归一化器 | 兼容 `ASTRO-QUICK-COPY` 卡片 JSON；支持拆合股 `0.5 / 2.0` 系数、SEC `424B4` 股本稀释折算、OKX `dividensize=small` 豁免标识与超 `80%` 突变冻结 |
| `crates/hedge-core` | 绑核热路径 `StrategyCore` 插件接口、栈上固定容量 `ActionBuffer`、零虚表泛型调度器 `StaticStrategyRunner<S>` 及首批参考策略核心 | 无锁纯内存回调（零网络阻塞）；内置 `CorporateActionCore`（拆合股/除息时差核心）与 `ToxicityGuardedGridCore`（保队列位置 + 毒性流扩价差/撤单网格核心） |
| `crates/hedge-oms` | `SevenGatePreTradeGuard` 七道事前原子风控守卫、`DualLegStateMachine` 自适应双腿状态机与 `1500ms` 净敞口熔断器 | 根除停盘默认 `100x` 杠杆、Bybit 停盘单腿裸开、巨震限价追单失败、OKX 禁市价平仓陷阱、Binance `-4517` 拦截、`ASTER` 暗改资费与 `BULLA` `ADL` 风险 |
| `crates/hedge-venues` | 多所统一连接器与微秒级本地签名器抽象、交易所原始错误码状态分类器 | 识别 `-4517` 仅减仓风控、Gate CrossEx `Account` 权限缺失、OKX 卖出受限及预言机保护状态；建议生产实例部署于 `AWS Tokyo (ap-northeast-1) az4` |
| `crates/hedge-validator` | 队列感知影子撮合修正器与五道防过拟合统计门禁 | 注入网络 RTT 与同档队列消耗惩罚；固化非重叠窗口（`gap_h=5`）、`30d Block Bootstrap` 与 `Drop-Top-1/3/5` 去极值稳健性门禁 |
| `bins/hedge-engine` | 生产引擎主入口（演示卡片加载、七道事前门禁拦截、静态泛型策略驱动与双腿 OMS 联动） | 热路径与遥测线程解耦，目标单机 `Tick-to-queue p50 <= 15µs` |

## 本地构建与测试命令

在安装有 Rust `1.75+` 工具链的机器上解压后直接运行：

```bash
# 运行全部单元测试（含七道风控门禁对实盘踩坑案例的复现断言）
cargo test --workspace

# 编译 LTO 极致优化生产二进制
cargo build --release -p hedge-engine

# 运行示例引擎自检流水线
cargo run --release -p hedge-engine
```
