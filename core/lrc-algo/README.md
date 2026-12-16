# LRC 核心引擎源码

本目录存放 **Loong Recall (L-RC / 忆)** 的核心检索引擎源码，随主仓库公开，
便于审阅、构建与安全审计。

适用许可：**Apache License 2.0**（见仓库根目录 `LICENSE`）。

## 内容

| 路径 | 说明 |
|---|---|
| `src/engine/` | 洛书编码器、镜像梯形（TrapezoidFocus）、道体调节/状态机、检索与 RRF 融合、HNSW、合成引擎、LLM 翻译等模块 |
| `tests/luoshu_invariants.rs` | 洛书编码不变量测试 |
| `benchmarks/` | NQ / FIQA / HotpotQA / MSMARCO / LongMemEval 对比评测与阈值标定报告 |
| `docs/ARCH_REVIEW_20261029.md` | 存储与检索链路的内部架构审查（含实测数据） |

## 与主仓库的关系

主仓库通过 `src/lib.rs` 的 `#[path = "../core/lrc-algo/src/engine/mod.rs"]` 挂载本目录，
并直接编译本目录下的测试。CI 只需检出主仓库即可构建，**不依赖子模块或额外 token**。

## 许可

本目录与主仓库其余源码统一按 Apache License 2.0 授权，许可全文见仓库根目录 `LICENSE`。
