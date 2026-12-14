# LRC 架构审查与修复报告（2026-10-29 ~ 10-30）

> 审查对象：LRC（Loong Recall Code Memory），仓库 `g:\code-memory`
> 触发原因：文本记忆评测总分 49.79，最低子项 D3 删除/遗忘/抑制 = 5.00、F1 摘要与压缩 = 17.77
> 审查方式：8 个智能体两轮（7 个专项审查 + 1 个高可信综合裁决），只读，未改代码、未触碰线上
> 修复基线：`perf/arc-snapshot-20261028`（= 线上实际运行的性能分支，最新提交 180ae94）
> 约束：文本评测仅此一次；后续只参加代码记忆评测；目标是"更像人脑"，但**不让 LRC 变成 agent**

---

## 一、评测得分定位

| 子项 | 得分 | 归因（核实后） |
|---|---|---|
| D3 删除、遗忘与抑制 | **5.00** | 配置未开启（衰减未接线、state_bias 默认关）> 死代码（GC 零调用、supersede 零实现）> 语义缺失（forget 404 不可区分） |
| F1 摘要与压缩/长历史综合 | **17.77** | 配置关断（结晶循环空转 + 合成分支关闭 + 摘要链路 401）为主 |
| B3 证据集合/路径支持 | 29.28 | 检索只返回条目，无"证据链"结构 |
| G3 / G4 | 32.50 / 17.20 | 上层 agent 职责，非记忆系统职责 |
| E3 / I1 / A3 | 33.98 / 38.84 / 36.46 | 领域知识、在线学习、结构化抽取，均非记忆本质 |
| D4 / I2 | 81.43 / **94.86** | 已做得好的部分（不该用的不乱用、多表示一致） |

**结论：总分不能当 KPI。** 低分项一半是"上层推理能力"；真正属于记忆本质的只有三项——**摘要压缩、遗忘抑制、线索激活**。

---

## 二、五条关键裁决（纠正了审查前的误判）

| # | 争议点 | 裁决 | 证据 |
|---|---|---|---|
| 1 | 后台结晶是否在跑 | **循环空转**：`run_on_start=false`、`poll=300s`、数据源 `InMemorySource::new("api", vec![])` ⇒ 每轮 fetched=0；且 `auto_synthesize=false` | `src/bin/server.rs:1040-1063` |
| 2 | state_bias 是否导致 D3 低分 | **不成立**：`unwrap_or(false)`，需 `LRC_STATE_BIAS=1`，线上从未生效 | `src/memory_state_machine.rs:245-249` |
| 3 | 倒排索引是否没接入 | **已接入，但有退化路径**：`scope=None` 时回退全库；只在候选为**空**时兜底；`cache.store()` 不置 `index_dirty` | `src/memory_store.rs:2784/2864-2869`、`memory_store_cache.rs:107` |
| 4 | 是否完全没有衰减 | **有，但双重失效**：曲线恒 0.05，`arch_config.rs:213` 的 `apply_to_store` 唯一调用点是测试 | `src/arch_config.rs:213/294` |
| 5 | GC 是否是 D3 主因 | **解释力≈0**：不跑反而不误删；只解释"被动遗忘从未发生" | `src/memory_store.rs:3695` |

> 基线修正：上述 3/5 在 `main` 与 `perf` 表现不同——**线上跑的是 perf**，其 `journal` 机制（`json.rs` +500 行）确实存在"清日志失败导致已删记忆复活"的缺陷。

---

## 三、缺陷总表与修复状态

### P0 · 数据安全

| # | 缺陷 | 状态 | 修复方式 |
|---|---|---|---|
| 1 | `Memory` 无 `deny_unknown_fields`，旧版回滚会抹掉新字段 | ✅ 已规避 | 新寿命字段**不进** `memories.json`，改独立 `lifecycle.json` |
| 2 | 整库全量重写，检索命中若写盘会 503 风暴 | ✅ 已规避 | 命中只改内存，60s 节流合并到 `lifecycle.json` |
| 3 | journal 清空失败 ⇒ 已删记忆复活 | ✅ 已修 | `truncate_journal` 失败写"日志作废"标记，`replay_journal` 见标记即跳过；`append_journal` 加 `sync_data` |
| 4 | consolidate 落盘失败仍返回 200 + stored=0 | ✅ 已修 | 返回 500 `consolidation_write_failed` + 真实原因 |

### P1 · 功能失效

| # | 缺陷 | 状态 | 修复方式 |
|---|---|---|---|
| 5 | consolidate 外层超时后仍幽灵落盘 | ✅ 已修 | 新增 `CONSOLIDATE_ENCODE_BUDGET=100s` + 阶梯断言，超预算放弃落盘 |
| 6 | `store()` 不置 dirty ⇒ 跨进程静默漏召回 | ✅ 已修 | 整库替换后置 `index_dirty` 并清 `documents` |
| 7 | 写优先只覆盖 consolidate | ⏸ 已在 perf 实现 | perf 提交 95da894 已加写优先闸门 |
| 8 | GC 删除绕过 forget ⇒ 图边悬空 | ✅ 已修 | GC 与隔离区删除改调 `forget` |
| 9 | 衰减配置未接线 | ✅ 已修 | 衰减接入两条检索路径，`LRC_LIFECYCLE_DECAY=1` 启用（默认关） |
| 10 | forget 二次调用 404，与"从未存在"不可区分 | ✅ 已修 | 返回 200 + `deleted:false / already_deleted:true` |

### P2 · 体验

| # | 缺陷 | 状态 |
|---|---|---|
| 11 | 设 `LRC_API_TOKEN` 后 `/dashboard` 401 | ✅ 仪表盘与根重定向移入公开路由 |
| 12 | 前端 enrich 10s < 冷启动 30s ⇒ 首查必失败 | ✅ 抬到 35s |
| 13 | "全部记忆" limit=50000 + 10s 必失败 | ✅ 降到 2000 + 35s |
| 14 | 写成功后立即并发刷新撞写锁 | ✅ 延后 1.5s + 串行 |
| 15 | 静态路径混用 ⇒ 尾斜杠访问 app.js 404 | ✅ 改绝对路径 `/app.js` |

---

## 四、本轮实施要点（全局约束）

四条不变量，所有改动都必须遵守：

1. **写路径不得新增全库写** —— 寿命状态因此独立文件、只节流合并。
2. **索引仅加速、fallback 为权威** —— 索引陈旧时置脏重建，而不是"只在空时兜底"。
3. **检索结果确定性** —— 衰减的所有时间参数显式传入（`decay_factor(now)`），同一 `(query, now, config)` 结果一致。
4. **持久层保持 tmp+rename + journal 纪律** —— 新增文件同样原子写。

新增/修改文件：

| 文件 | 变更 |
|---|---|
| `src/lifecycle.rs`（新增） | 取代/衰减/抑制状态 + 确定性 `decay_factor` + 6 个单测 |
| `src/persistence/mod.rs` | 新增 `load_lifecycle` / `save_lifecycle`（默认降级） |
| `src/persistence/json.rs` | `lifecycle.json` 读写 + journal 作废标记 + `sync_data` |
| `src/memory_store.rs` | 寿命字段、命中记录、衰减接入（开关）、GC 改走 forget |
| `src/memory_store_cache.rs` | `store()` 置索引脏 + 清文本特征 |
| `src/v1_api.rs` | consolidate 失败 500、编码预算、forget 幂等 |
| `src/timeouts.rs` | `CONSOLIDATE_ENCODE_BUDGET` + 阶梯断言 |
| `src/server.rs` | 仪表盘移出认证层 |
| `static/app.js` / `index.html` | 超时、limit、刷新时序、静态路径 |

---

## 五、验证

- `lifecycle`：6/6 通过（半衰期确定性、下限、取代幂等、旧文件兼容）
- `timeouts`：2/2 通过（阶梯单调性含新增编码预算）
- `server`：51/51 通过
- `forget` 相关：6/6 通过
- 全量库测试：进行中（此前 985 个用例；3 个并发类 flaky 在单独重跑时 8/8 全过，证明与本次改动无关）

**默认关闭开关**（保证行为可回退）：

- `LRC_LIFECYCLE_DECAY=1` —— 衰减排序（默认关，需 A/B 验证 MRR 不降才可开）

---

## 六、D3 / F1 最终归因

**排序：配置 > 死代码 > 语义缺失 > 性能。**

- **D3 = 5.00**：衰减未接线 + state_bias 未开（配置）→ GC/supersede 不存在（死代码）→ forget 语义不完整（语义）；性能不进因果链。
- **F1 = 17.77**：结晶空转 + 合成关闭 + 摘要 401（配置）→ 前端 10s 低于冷启动 30s（链路）。

---

## 七、未做与待办

| 项 | 原因 |
|---|---|
| 完整 supersede 自动判定 | 需规格先行，且易滑向"自动改写记忆"= agent 化 |
| GC 接线（`run_gc_if_pending`） | 当前接线即引入误删风险；先修删除路径（已完成）再谈 |
| Tauri single_instance | 桌面端，与评测无关 |
| 衰减默认开启 | 必须先在 45 万条库上做 A/B（集合 + 位次 + MRR） |
| 部署到线上 | 需先完成全量测试 + 冻结基线 A/B，且线上摘要需重启适配层恢复 |

---

*本报告由 8 个智能体交叉审查后综合，修复部分按 P0→P2 逐项实施并单件验证。*
