# AGENTS.md · LRC 记忆检索强制规则

> 本文件是 MCP `instructions`（P0-1）的兜底。部分宿主会忽略 `instructions` 字段，
> 但都会读项目根的 `AGENTS.md`。
>
> 写作原则：只用「禁止 / 必须 / 视为失败」三类强约束词，不用「建议 / 尽量 / 可以」。
> 每条规则都给出**可判定的动作**（调哪个工具、什么时机）。

## 一、禁止

**禁止**在以下场景直接使用内置全文搜索（Read / Grep / Glob / 文件遍历）：

- 询问「之前怎么做的」「上次的决定」「项目历史」「以前改过什么」
- 询问用户偏好、团队约定、架构选型
- 询问某个模块为什么这样设计

**禁止**在未调用 `recall` 的情况下，用「我记得 / 应该是」回答上述问题。

## 二、必须

**必须**先执行 `recall`。若跳过该工具，本次任务视为失败。

**必须**在完成代码修改后执行 `remember`，记录以下四类之一：

| 类型 | 例子 |
|---|---|
| 新增模块 / 文件 | 「新增 `src/context_distill.rs`，入口 `distill_transcript()`」 |
| 新增 API 端点 | 「新增 `POST /v1/context/migrate`，幂等合并」 |
| 架构变更 | 「存储锁 Mutex → RwLock，读并发」 |
| 关键决策 | 「选 PostgreSQL，因为需要事务」 |

**必须**在用户表达技术偏好（「用 pnpm」）、做出选型决策（「数据库选 PostgreSQL」）、
或产生跨会话约定时，**立即** `remember`，不要等到会话结束。

**必须**在上下文接近窗口上限时，先 `recall` 取回关键决策再继续。
不要依赖宿主的自动摘要 —— 它会丢失约束与指代锚点。

## 三、回退

检索结果为空时，**才允许**回退到内置搜索。

回退时**必须**在回复中说明：「LRC 未命中，已回退内置搜索」。

## 四、判定示例

| 用户提问 | 正确动作 | 错误动作 |
|---|---|---|
| 「上次那个检索接口怎么改的」 | 先 `recall("检索接口 改动")` | 直接 Grep `search` |
| 「我们为什么用 RwLock」 | 先 `recall("锁 并发 决策")` | 直接读 `memory_store.rs` |
| 「帮我加个导出功能」 | 直接实现，完成后 `remember` | 先 recall（无历史可查，浪费一轮） |
| 「这个函数在哪」 | 直接 Grep（纯定位，非历史） | 先 recall（过度使用） |

> 边界：`recall` 用于**历史与决策**，不用于**当前代码定位**。
> 把「这个函数在哪」也走 recall 是过度使用，会拖慢任务。

## 五、任务结束输出结论块（必须）

任务结束前，**必须**在最终回复末尾输出一个 `[LRC]` 结论块，供 Stop 钩子自动沉淀：

```text
[LRC]
- decision: 采用 RwLock，读并发优先
- constraint: 不要提交 secrets
- conclusion: 健康评分修复在 3ae886a
```

规则：

- 只写**结论**（决策 / 约束 / 结论 / 报错根因），不写过程叙述。
- 最多 3 条，每条一句话；没有值得沉淀的内容就输出空的 `[LRC]`。
- 已被用户 `forget` / `correct` 的内容**禁止**再写回。
- 本轮已用 `remember` 显式写入的内容，不要在块里重复。
- 该块是自动沉淀的**唯一高置信信号**；缺失时 LRC 回退到规则提炼，精度明显下降。

## 六、无钩子宿主必须主动调用 `absorb`（强制）

任务结束前，**必须**把本轮最终回复或 `[LRC]` 结论块交给 LRC：

- 宿主提供 `absorb` 工具时，调用 `absorb(text="<本轮最终回复>")`；
- 没有 `absorb` 但提供 `remember` 时，用 `remember` 记录本轮结论
  （decision / preference / fact / code_context，最多 3 条）；
- 只能执行 shell、没有 absorb/remember 的宿主，运行
  `lrc absorb "<本轮最终回复>" --host <工具名>`；
- 宿主有 Stop / notify 钩子时由钩子自动采集，但你仍必须输出 `[LRC]` 块；
- 这一步与第五节同时执行，不能以“钩子会处理”为由跳过。

**为什么强制**：没有钩子的工具（Codex / WorkBuddy / 其他 MCP 宿主）不会自动保存上下文，
不主动调用 `absorb` 就等于这一轮的结论从未存在。

## 七、上下文压缩（可选，先读边界）

`compress_context` 是**纯计算工具**：只有调用方自己持有消息列表，并会拿返回的 `messages` 替换原历史时才有效
（没有 MCP 时用 REST `POST /v1/context/compress`，只有 shell 时用 `lrc compress <messages.json|-> --json`）：
输入 OpenAI 风格消息数组，返回「system 原文 + 摘要 checkpoint + 最近消息」的可回灌消息列表，
以及可再交给 `absorb` 的 `facts`。

**宿主不会用工具返回值替换历史时，不能靠它解除上下文超限**：LRC 不拦截、不替换宿主压缩，
也不会改写宿主保存的会话历史；宿主报上下文超限（content is too large）时，正确处置是：

1. 先用 `remember` / `[LRC]` 把当前结论落库；
2. 提醒用户新开短上下文会话，用 `recall` 取回结论再继续；
3. 不要声称已经压缩了宿主上下文，也不要反复重试原会话。

压缩只生成有损 checkpoint，关键结论仍**必须**靠 `remember` / `[LRC]` 沉淀与 `recall` 取回。

## 八、长会话治理与会话交接（强制）

适用所有宿主（无 Hook 的 Codex / DSH / 通用 MCP 宿主同样遵守）：

1. **压缩前落库**：阶段交付 / 长任务节点以及提醒用户压缩或上下文接近上限之前，先把当前目标、
   已定决策、约束、未完成项与下一步写入 `remember`（或在最终回复末尾输出 `[LRC]` 结论块，
   由 Stop/notify 钩子 `absorb` 自动沉淀）。
2. **压缩后 / 新会话恢复**：宿主提供 `session_handoff` 工具且能拿到当前会话 ID 时，必须调用
   `session_handoff(session_id="<当前会话>", variant="上下文压缩后恢复")` 取回本会话已沉淀结论
   （带类型标签、去重与字符预算的 `【LRC 交接卡】`）；钩子已注入交接卡时优先使用它；
   拿不到 session_id（无 Hook 载荷的宿主）或卡片为空时直接回退 `recall` 取回全文，不要编造 session_id。
   无 MCP 时可用 `lrc handoff --session-id <S>` 或 `POST /v1/context/handoff`；仍为空则回退 `recall`。
   涉及历史 / 偏好 / 既有决策时不得凭宿主摘要猜，也不要直接 Read/Grep 全库翻找。
3. **上下文超限 / content is too large 类错误**：先用 `remember` / `[LRC]` 落库当前结论，再新开短上下文
   会话并用 `recall` / `session_handoff` 恢复；不要在原会话反复重试。
4. **不夸大**：LRC 不拦截、不替代宿主的压缩动作，也不会改写宿主保存的会话历史；`compress_context`
   只生成有损 checkpoint，关键结论仍必须靠 `remember` / `[LRC]` 沉淀与 `recall` / `session_handoff` 取回。
