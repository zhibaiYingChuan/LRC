# Trae 规则 · LRC 记忆检索强制

> 复制到项目的 `.trae/rules/` 目录（或追加到已有的规则文件末尾）。
> 工具名按 Trae 的 MCP 命名规则：`mcp_lrc-memory_recall` / `mcp_lrc-memory_remember`
> （前缀以你实际注册的 MCP server 名为准）。

## 一、禁止

**禁止**在以下场景直接使用内置全文搜索（Read / Grep / 文件遍历）：

- 询问「之前怎么做的」「上次的决定」「项目历史」「以前改过什么」
- 询问用户偏好、团队约定、架构选型
- 询问某个模块为什么这样设计

**禁止**在未调用 `mcp_lrc-memory_recall` 的情况下，用「我记得 / 应该是」回答上述问题。

## 二、必须

**必须**先执行 `mcp_lrc-memory_recall`。若跳过该工具，本次任务视为失败。

**必须**在完成代码修改后执行 `mcp_lrc-memory_remember`，记录以下四类之一：

| 类型 | 例子 |
|---|---|
| 新增模块 / 文件 | 「新增 `src/context_distill.rs`，入口 `distill_transcript()`」 |
| 新增 API 端点 | 「新增 `POST /v1/context/migrate`，幂等合并」 |
| 架构变更 | 「存储锁 Mutex → RwLock，读并发」 |
| 关键决策 | 「选 PostgreSQL，因为需要事务」 |

**必须**在用户表达技术偏好（「用 pnpm」）、做出选型决策（「数据库选 PostgreSQL」）、
或产生跨会话约定时，**立即** `mcp_lrc-memory_remember`，不要等到会话结束。

**必须**在上下文接近窗口上限时，先 `mcp_lrc-memory_recall` 取回关键决策再继续。
不要依赖宿主的自动摘要 —— 它会丢失约束与指代锚点。

## 三、回退

检索结果为空时，**才允许**回退到内置搜索。

回退时**必须**在回复中说明：「LRC 未命中，已回退内置搜索」。

## 四、判定示例

| 用户提问 | 正确动作 | 错误动作 |
|---|---|---|
| 「上次那个检索接口怎么改的」 | 先 `mcp_lrc-memory_recall("检索接口 改动")` | 直接 Grep `search` |
| 「我们为什么用 RwLock」 | 先 `mcp_lrc-memory_recall("锁 并发 决策")` | 直接读 `memory_store.rs` |
| 「帮我加个导出功能」 | 直接实现，完成后 `mcp_lrc-memory_remember` | 先 recall（无历史可查，浪费一轮） |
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

## 六、上下文压缩（可选，先读边界）

`mcp_lrc-memory_compress_context` 是**纯计算工具**：只有调用方自己持有消息列表，并会拿返回的
`messages` 替换原历史时才有效（REST `POST /v1/context/compress`、`lrc compress <messages.json|-> --json` 同理）。
输入 OpenAI 风格消息数组，返回「system 原文 + 摘要 checkpoint + 最近消息」的可回灌消息列表，
其中 `facts` 可再交给 `mcp_lrc-memory_absorb`。

**在 Trae 里不能靠它解除上下文超限**：Trae 不会用工具返回值替换自己保存的会话历史，LRC 也不拦截、
不替换宿主的压缩动作；Trae 报 `4006`（content is too large）时，正确处置是：

1. 先用 `mcp_lrc-memory_remember` / `[LRC]` 把当前结论落库；
2. 提醒用户新开短上下文会话，用 `mcp_lrc-memory_recall` 取回结论再继续；
3. 不要声称已经压缩了 Trae 的上下文，也不要反复重试原会话。

压缩只生成有损 checkpoint，关键结论仍**必须**靠 `mcp_lrc-memory_remember` / `[LRC]` 沉淀与 `mcp_lrc-memory_recall` 取回。

## 七、长会话治理与会话交接（通用，强制）

1. **压缩前落库**：阶段交付 / 长任务节点以及提醒用户压缩或上下文接近上限之前，先把当前目标、
   已定决策、约束、未完成项与下一步写入 `mcp_lrc-memory_remember`（或在最终回复末尾输出 `[LRC]` 结论块，
   由 Stop 钩子 `absorb` 自动沉淀）。
2. **压缩后 / 新会话恢复**：优先使用钩子注入的 `【LRC 交接卡】`；无交接卡或为空时，能拿到当前会话 ID 就调用
   `mcp_lrc-memory_session_handoff(session_id="<当前会话>", variant="上下文压缩后恢复")`（或
   `POST /v1/context/handoff` / `lrc handoff --session-id <S>`）取回本会话已沉淀结论；拿不到 session_id
   或仍为空则直接回退 `mcp_lrc-memory_recall`，不要编造 session_id。涉及历史、偏好、既有决策时先取回全文再继续，不得凭宿主摘要猜。
3. **上下文超限 / content is too large 类错误**：先用 `mcp_lrc-memory_remember` / `[LRC]` 落库当前结论，再新开
   短上下文会话并用 `mcp_lrc-memory_recall` / `mcp_lrc-memory_session_handoff` 恢复；不要在原会话反复重试。
4. **不夸大**：LRC 不拦截、不替代宿主的压缩动作，也不会改写宿主保存的会话历史；`mcp_lrc-memory_compress_context`
   只生成有损 checkpoint，关键结论仍必须靠 `mcp_lrc-memory_remember` / `[LRC]` 沉淀与 `mcp_lrc-memory_recall` / `mcp_lrc-memory_session_handoff` 取回。

## 八、Trae 专属补充：上下文压缩闭环（强制）

Trae IDE（内置 Agent）的手动上下文压缩入口是：点击对话底部的上下文使用率（如 `◐ 4%`），在
「上下文使用率」面板点击「压缩」按钮；上下文超过模型允许窗口时 Trae 也会自动压缩（CompactFake）。
实测（2026-12-19）：点击「压缩」按钮后 Trae 会发出 `/compact` 指令消息（UserPromptSubmit 钩子看到
`prompt` 为 `/compact `、无 query 字段），随后执行 CompactFake 完成压缩（约 30~40 秒）。该入口只在
内置 Agent 会话生效（自定义 agent 不生效）；`/compact` 同时也是 TRAE CLI 的命令。
另实测：超窗/长任务中的自动压缩（session 6b1d5850 06:35:01 的 CompactFake）不产生 `/compact`
UserPromptSubmit，钩子无法置 pending；由每轮小预算「交接卡」+ 规则 8 兜底。
LRC 不拦截、不替代宿主的压缩动作，`mcp_lrc-memory_compress_context` 也不会改写 Trae 保存的会话历史。
长会话必须按以下闭环执行：

1. **压缩前落库**：阶段交付/长任务节点以及提醒用户压缩之前，先把当前目标、已定决策、约束、
   未完成项与下一步写入 `mcp_lrc-memory_remember`（或在最终回复末尾输出 `[LRC]` 结论块，由 Stop 钩子 `absorb`）。
2. **触发原生压缩**：当 Hook 注入 `【LRC 会话治理】` 提醒、任务切换或上下文接近上限时，提醒用户
   点击对话底部的上下文使用率（如 `◐ 4%`）→ 在「上下文使用率」面板点击「压缩」按钮（LRC 钩子会
   识别这条 `/compact` 消息并置待恢复标记）；若面板不可用（非内置 Agent / 非 v3 流程），提醒用户把
   Trae 自定义模型的「上下文窗口-输入/输出」调小以触发自动压缩，或新开短上下文会话。
   不要声称 AI 已压缩宿主上下文，不要用 `mcp_lrc-memory_compress_context` 去压 Trae 历史。
3. **压缩后恢复**：压缩后钩子下一轮优先注入 `【LRC 交接卡】`（从本会话已沉淀的 `[LRC]` 结论生成，
   受字符预算约束并去重）；若没有交接卡、或对话是被 Trae 自动压缩的，摘要仍可能丢失具体数字、否决理由
   与旧代码位置：涉及历史、偏好、既有决策时，先 `mcp_lrc-memory_recall` 取回再继续，不要凭摘要猜，
   也不要直接 Read/Grep 全库翻找；继续长任务前先把阶段结论写入 `[LRC]`/`remember`。
4. **遇到 Trae `4006`（content is too large）**：先 `mcp_lrc-memory_remember` / `[LRC]` 落库当前结论，再提醒用户
   新开短上下文会话并用 `mcp_lrc-memory_recall` 恢复；若反复 4006，提醒用户把 Trae 自定义模型的
   「上下文窗口-输入/输出」调小，让 Trae 自带 CompactFake 提前触发；不要在原会话反复重试。
5. **不夸大**：不得宣称 LRC 已压缩 Trae 对话框历史，不得承诺「永不压缩」或「永不 4006」。
