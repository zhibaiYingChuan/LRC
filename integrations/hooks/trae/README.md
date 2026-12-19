# Trae 接入（P0-2）

三个 Hook：会话启动注入记忆索引、每次提交 prompt 前重新强调规则（"稀释"）并做长会话轮次治理、
每轮结束把结论沉淀进记忆库（WAL，`/v1/context/absorb`）。

长会话治理闭环（v0.11.9 补充，v0.11.10 起交接卡走跨宿主统一接口）：Trae IDE 的手动上下文压缩入口是对话底部的上下文使用率
（如 `◐ 4%`）→「上下文使用率」面板的「压缩」按钮（触发宿主 CompactFake；实测点击后 Trae 发出 `/compact` 指令消息，该入口仅内置 Agent 生效，`/compact` 同时也是 TRAE CLI 命令）。
另实测超窗/长任务中的自动压缩不产生 `/compact` UserPromptSubmit（session `6b1d5850` 06:35 `CompactFake`），
无法置 pending，由每轮小预算「交接卡」兜底。
LRC 不拦截、不替代它，只负责「压缩前落库 → 提醒点击压缩按钮 → 压缩后调用统一 `/v1/context/handoff`
注入 `【LRC 交接卡】` / 索引并 `recall` 恢复」；交接卡的过滤、类型标签、去重与字符预算由服务端统一实现
（`src/context_handoff.rs`，MCP `session_handoff` / CLI `lrc handoff` 共用）。

## 一、Trae 确实支持 Hook（已核实）

官方文档：[Hook 配置详解](https://docs.trae.cn/ide_hook-configuration-reference)

| 项 | 事实 |
|---|---|
| 配置文件（全局） | `%userprofile%/.trae-cn/hooks.json`（macOS/Linux：`~/.trae-cn/hooks.json`） |
| 配置文件（项目） | `<项目根>/.trae/hooks.json` |
| 支持的事件 | `SessionStart` / `UserPromptSubmit` / `PreToolUse` / `PostToolUse` / `Stop` |
| 输入 | stdin 传 JSON |
| 输出 | stdout 内容按事件类型解析为 JSON 或纯文本；退出码 0 = 正常 |
| 环境变量 | `TRAE_PROJECT_DIR`、`CLAUDE_PROJECT_DIR`（均为工作区目录） |
| 兼容性 | Trae 也能直接读 Claude Code 的 Hook 配置 |

> 早期版本的本文档写过"Trae 可能不支持 hooks，请降级用规则文件"——**那是错的**，已更正。

## 二、安装

### 方式 A：项目级（推荐，只影响当前项目）

```powershell
# 1) 脚本放到项目的 .trae/hooks/
New-Item -ItemType Directory -Force .\.trae\hooks | Out-Null
Copy-Item .\session-start.ps1      .\.trae\hooks\lrc-session-start.ps1
Copy-Item .\user-prompt-submit.ps1 .\.trae\hooks\lrc-user-prompt-submit.ps1
Copy-Item .\stop.ps1               .\.trae\hooks\lrc-stop.ps1

# 2) 把 hooks.json 复制到项目根
Copy-Item .\hooks.json .\.trae\hooks.json
```

### 方式 B：全局（对本机所有工作区生效）

```powershell
New-Item -ItemType Directory -Force "$env:USERPROFILE\.trae-cn\hooks" | Out-Null
Copy-Item .\session-start.ps1      "$env:USERPROFILE\.trae-cn\hooks\lrc-session-start.ps1"
Copy-Item .\user-prompt-submit.ps1 "$env:USERPROFILE\.trae-cn\hooks\lrc-user-prompt-submit.ps1"
Copy-Item .\stop.ps1               "$env:USERPROFILE\.trae-cn\hooks\lrc-stop.ps1"
# 再把 hooks.json 合并进 $env:USERPROFILE\.trae-cn\hooks.json
```

> 全局安装时，命令里的相对路径 `.\.trae\hooks\...` 要改成绝对路径。

## 三、配置格式（必须嵌套 `hooks` 数组）

```json
{
  "hooks": {
    "SessionStart": [
      { "hooks": [ { "type": "command", "command": "powershell ... -File .\\.trae\\hooks\\lrc-session-start.ps1", "timeout": 15 } ] }
    ],
    "UserPromptSubmit": [
      { "hooks": [ { "type": "command", "command": "powershell ... -File .\\.trae\\hooks\\lrc-user-prompt-submit.ps1", "timeout": 10 } ] }
    ],
    "Stop": [
      { "hooks": [ { "type": "command", "command": "powershell ... -File .\\.trae\\hooks\\lrc-stop.ps1", "timeout": 8 } ] }
    ]
  }
}
```

**常见错误**：把 `{"type":"command","command":"..."}` 直接放进事件数组，漏掉中间那层 `"hooks": [...]`。
漏了不会报错，只是**静默不生效**。

## 四、需要改的变量

| 变量 | 何时改 |
|---|---|
| `LRC_BASE` | 只在开发联调时改（`http://127.0.0.1:3111`）。**不要改脚本默认值** |
| `LRC_TOKEN` | 服务端设置了 `LRC_API_TOKEN` 时必须设 |
| `LRC_PROJECT` | 缺省取当前目录名；stdin JSON 带 `cwd` 时以 `cwd` 末级目录名为准（优先于本变量） |
| `LRC_ALWAYS_REMIND` | 默认 `1`（每轮注入一行提醒）。设 `0` 则只在命中关键词时注入；不影响治理提醒/交接卡（由 `LRC_GOVERNANCE_TURNS` / `LRC_HANDOFF_FALLBACK` 控制） |
| `LRC_INDEX_LIMIT` | 索引条数，默认 8 |
| `LRC_INJECT_MAX_CHARS` | 记忆索引注入总字符预算，默认 `1200`（下限 300）；条目先按内容去重 |
| `LRC_HANDOFF_MAX_CHARS` | 交接卡总字符预算，默认 `800`（下限 300）；正常轮次兜底卡取 `min(该值, 450)` |
| `LRC_HANDOFF_FALLBACK` | 默认 `1`：正常轮次（`turn≥2`）附带小预算交接卡兜底自动压缩；设 `0` 关闭 |
| `LRC_GOVERNANCE_TURNS` | 长会话治理提醒周期（用户轮次），默认 8；设 `0` 完全关闭治理（压缩消息按普通 prompt 处理，不建状态文件、不记恢复标记、不注入交接卡） |
| `LRC_ABSORB_DRY_RUN` | 设 `1` 时 Stop 钩子只做 dry-run，不写库（观察期用） |
| `LRC_HOOK_LOG` | 设置后把 Stop 钩子结果与注入统计写入该日志文件（`prompt-inject ... kind/items/chars/truncated elapsed_ms`、`session-start-inject ...`） |

## 五、prompt 的三条输入通道

| 优先级 | 通道 | 用法 |
|---|---|---|
| ① | `-PromptText` 参数 | `powershell -File ... -PromptText "..."` |
| ② | `LRC_PROMPT` 环境变量 | `$env:LRC_PROMPT = '...'` |
| ③ | stdin | Trae 默认走这条 |

**为什么 stdin 排最后**：若宿主把 stdin 当管道打开却不关闭，读 stdin 会一直阻塞。

## 六、文件编码（必须）

三个 `.ps1` **必须保存为 UTF-8 with BOM**。
（仓库模板若出现重复 BOM 也应在提交前归一为单个 `EF BB BF`；hooks_installer 写入时会再次归一。）

PowerShell 5.1 读取无 BOM 的 `.ps1` 时按系统 ANSI（中文环境是 GBK）解码，
中文会变乱码并导致语法错误（实测报错：`字符串缺少终止符`）。

## 七、验证（2026-11-06 实测）

```powershell
# 1) 服务在线
curl.exe -s http://127.0.0.1:3099/health

# 2) SessionStart：应输出记忆索引
powershell -NoProfile -ExecutionPolicy Bypass -File .\.trae\hooks\lrc-session-start.ps1

# 3) UserPromptSubmit 命中关键词：索引 + 强制提示
'{"prompt":"上次那个检索接口是怎么改的"}' | powershell -NoProfile -ExecutionPolicy Bypass -File .\.trae\hooks\lrc-user-prompt-submit.ps1

# 4) UserPromptSubmit 不命中：只输出一行提醒
'{"prompt":"帮我写个快排"}' | powershell -NoProfile -ExecutionPolicy Bypass -File .\.trae\hooks\lrc-user-prompt-submit.ps1

# 5) Stop：dry-run（不写库，验证解析与 HTTP 链路；应 exit 0 且无输出）
$env:LRC_ABSORB_DRY_RUN='1'
$payload = @{ session_id='s1'; stop_hook_active=$false; last_assistant_message="[LRC]`n- decision: 采用 RwLock" } | ConvertTo-Json -Compress
$payload | powershell -NoProfile -ExecutionPolicy Bypass -File .\.trae\hooks\lrc-stop.ps1
```

实测结果（本机 Trae + 3099 真实库）：

| 用例 | 结果 |
|---|---|
| `hooks.json` 解析 | ✅ 事件 `SessionStart, UserPromptSubmit` |
| SessionStart 输出索引 | ✅ 8 条 + 回退提示 |
| UserPromptSubmit 命中 | ✅ 索引 + `【LRC 强制】…` |
| UserPromptSubmit 不命中 | ✅ 仅一行提醒 |

## 八、降级路径

| 情况 | 行为 |
|---|---|
| Trae 版本过旧不支持 Hook | 改用 `integrations/rules/trae-rules.md`（规则文件） |
| LRC 服务未启动 | 索引块为空，只输出一行提醒，不报错 |
| prompt 不是 JSON | 按纯文本处理，关键词判定照常工作 |
| 宿主不关闭 stdin | 用 `-PromptText` 或 `LRC_PROMPT` |

## 九、已知限制

- 关键词表是规则式的，会漏判（例如"我们当时为什么选这个"不含表内词）。
  漏判只影响"是否注入索引"，不影响规则提醒。
- 每轮注入一行提醒会占用少量 token。长会话里这是刻意的取舍：规则被稀释的代价更高。
- 索引与交接卡内容用 `HttpWebRequest`（同时设 `Timeout` + `ReadWriteTimeout`）并显式 UTF-8 解码获取。
  直接用 `Invoke-RestMethod` 会因 PS 5.1 按 ISO-8859-1 解码而中文乱码（实测）；`Invoke-WebRequest -TimeoutSec`
  只约束响应头、不约束响应体读取，故不再使用。
- 多租户域（设了 `LRC_API_TOKEN`）下，Stop 钩子不携带 `user_id`，服务端会返回
  `400 scope_required` 并静默跳过。此时应改用规则 + MCP/CLI
  （`lrc absorb --user-id ...`），或只在本地可信域启用 Stop 钩子。
- 多租户域下 `UserPromptSubmit` 的记忆索引（`/v1/memories/recent`）与交接卡（`/v1/context/handoff`）
  也不携带 `user_id`，会返回 400（`user_required`）并静默降级为空，只剩规则提醒；
  该场景同样应使用规则 + MCP/CLI，或本地可信域。
- Stop 钩子只沉淀**结论**：自动摘要 `importance ≤ 4`、带 `auto-summary` 标签，
  不会与用户显式 `remember` 抢权重；关闭钩子即可回滚。

## 十、长会话治理闭环（Trae 上下文压缩按钮）

Trae IDE（内置 Agent）的手动上下文压缩入口是：点击对话底部的上下文使用率（如 `◐ 4%`），在
「上下文使用率」面板点击「压缩」按钮（触发宿主 CompactFake 压缩对话历史）；超过模型允许窗口时
Trae 也会自动压缩。实测（2026-12-19）：点击该按钮后 Trae 会发出 `/compact` 指令消息
（`UserPromptSubmit` 钩子收到的 `prompt` 为 `/compact `，无 query 字段），随后由 CompactFake 完成压缩
（约 30~40 秒）；该入口只在 Trae IDE 内置 Agent 会话生效，`/compact` 同时也是 TRAE CLI 的命令。
另实测（session `6b1d5850`，custom agent，`g:\gzhwz`）：06:28:32 发出的一轮长任务在 06:35:01.012
出现 `CompactFake`，期间 06:28:32→07:29:48 没有任何 `UserPromptSubmit`，也没有 `/compact` 钩子记录。
说明**超窗/长任务中的自动压缩不经过 `/compact` 钩子消息**（无法置 pending），而且自动压缩可以在
自定义 agent 会话发生；该路径由正常轮次小预算「自动压缩兜底」交接卡 + 规则 8 + SessionStart 索引兜底。
LRC 不拦截、不替代它，只做闭环两端：

1. **压缩前落库**：每轮结束 `Stop` 钩子把 `last_assistant_message` 交给 `/v1/context/absorb`；
   规则要求阶段节点输出 `[LRC]` 结论块 / 调用 `remember`，确保关键决策与未完成项已落库。
2. **周期提醒**：`UserPromptSubmit` 按 `session_id` 记录用户轮次；每 `LRC_GOVERNANCE_TURNS` 轮
   （默认 8；设 `0` 关闭）注入 `【LRC 会话治理】`，提示先确认结论已写入 `[LRC]`/`remember`，
   再由用户点击对话底部的上下文使用率（`◐ N%`）→ 面板「压缩」按钮；若面板不可用（非内置 Agent / 非 v3），
   提示用户调小 Trae 自定义模型「上下文窗口-输入/输出」触发自动压缩或新开短会话。
3. **压缩后恢复**：钩子识别压缩消息——实测的按钮载荷（内置 Agent 会话 `prompt` 去空白后等于
   `/compact`）或结构化的 `slash_command compact` 查询（结构化字段或 action/builtin 兜底）——后，
   记录待恢复标记并重置轮次；下一条正常 prompt 优先调用统一 `POST /v1/context/handoff`
   （传 `session_id` / `variant` / `max_chars` / `max_items`），由服务端按
   `event_id == "session:<session_id>"` 精确过滤本会话 Stop 钩子已沉淀的 `[LRC]` 结论
   （`model_declared` 标签、类型标签、去重、单条最多 160 字、最多 12 条、受 `LRC_HANDOFF_MAX_CHARS`
   字符预算截断），生成 `【LRC 交接卡 · 上下文压缩后恢复 · 本会话结论 N 条】`。
   无数据/服务不可用时回退原有全局记忆索引 + 「上下文压缩后恢复」提示。自定义 agent 不支持 IDE 手动压缩，
   其 `/compact` 与结构化 compact query 均不置 pending（所有压缩识别统一过内置 Agent 门禁）。
   正常轮次（`turns≥2`）额外附带 `【LRC 交接卡 · 自动压缩兜底】`（最多 6 条、`min(LRC_HANDOFF_MAX_CHARS, 450)`
   字，`LRC_HANDOFF_FALLBACK=0` 可关），用于覆盖自动压缩未置 pending 的情况。

实现细节与边界：

- 状态文件在系统临时目录 `lrc-hook-state/session-<sha256前16位>.json`，只存 `turns` 与
  `pending_after_compact`，不存 prompt 正文；7 天未更新的旧文件会被清理；状态读写异常静默降级，
  不影响原有 recall / 提醒链路。
- 注入预算：索引与交接卡都先做空白归一和内容去重，再按字符预算装填（头部含实际条数，截断时追加
  `已按注入预算截断` 提示，绝不超预算；下限 300 覆盖最坏 100 字预览 / 160 字正文 + 头尾固定文案）；
  `SessionStart` 整块（含尾注）受 `LRC_INJECT_MAX_CHARS` 约束。
  `LRC_HOOK_LOG` 设置后追加 `prompt-inject session=... kind=handoff|index|fallback items=... chars=... truncated=... elapsed_ms=...`
  与 `session-start-inject project=... items=... chars=... truncated=...` 统计行（不记录 prompt 正文）。
- 项目名（`$LrcProject`）优先取 `LRC_PROJECT` 环境变量；但宿主 stdin JSON 带 `cwd` 时由 `cwd` 末级目录名覆盖，
  随后依次回退 `TRAE_PROJECT_DIR` → `CLAUDE_PROJECT_DIR` → 当前目录。载荷无 `session_id` 时按项目退化为
  **项目级**桶，同项目多窗口会共享计数/标记；Trae 正常载荷带 `session_id`，不受影响。
- `LRC_GOVERNANCE_TURNS=0` 表示完全关闭长会话治理（不读写状态文件、不识别压缩恢复标记），
  压缩消息会按普通 prompt 进入原有提醒链路。
- **实测结论（2026-12-19，Trae CN 内置 Agent 会话）**：点击「上下文使用率」面板的「压缩」按钮后，
  `UserPromptSubmit` 钩子确实被触发，stdin 为 `{"prompt":"/compact ",...}`（尾随空格、无 query 字段），
  随后 SSE 出现 `CompactFake` plan item（约 30~40 秒完成），会话历史被原生压缩。因此钩子对
  「内置 Agent + `prompt` 去空白后等于 `/compact`」静默置 `pending_after_compact=1`；客户端代码里的
  `slash_command compact action` query 形态仍保留兼容，未来协议变化时无需改钩子。
- 状态统一在 stdout 输出之后落盘；HTTP 请求改用 `HttpWebRequest` 并同时设置 `Timeout` 与
  `ReadWriteTimeout`（PS 5.1 `Invoke-WebRequest -TimeoutSec` 不约束响应体读取，慢响应体会击穿钩子超时）：
  交接卡/兜底 2 秒、记忆索引 4 秒、SessionStart 索引 8 秒；前两者顺序叠加最坏 6 秒 < 钩子 10 秒总超时，
  `LRC_HOOK_LOG` 里 `prompt-inject ... elapsed_ms=N` 可观测实际耗时。
- 压缩摘要质量由 Trae 控制；`compress_context` 是给自持消息列表调用方的纯计算工具，
  **不能**压缩 Trae 对话框历史。
- 验证示例（用临时会话 id；真实运行会写 `%TEMP%\lrc-hook-state`）：
  ```powershell
  # 实测按钮载荷（内置 Agent，prompt="/compact " 尾随空格）；钩子应静默只记状态
  '{"prompt":"/compact ","session_id":"gov-demo","agent_type":"solo_agent"}' | powershell -NoProfile -ExecutionPolicy Bypass -File .\user-prompt-submit.ps1
  # 结构化 slash_command compact action query 形态也兼容
  '{"session_id":"gov-demo-2","query":[{"type":"slash_command","data":{"id":"compact","command":"compact","command_type":"action"}}]}' | powershell -NoProfile -ExecutionPolicy Bypass -File .\user-prompt-submit.ps1
  # 应无输出（只记状态）；下一条正常 prompt 有本会话结论时输出【LRC 交接卡 · 上下文压缩后恢复】，
  # 无会话数据/服务不可用时回退全局记忆索引 + 【LRC 会话治理 · 上下文压缩后恢复】
  '{"prompt":"继续","session_id":"gov-demo"}' | powershell -NoProfile -ExecutionPolicy Bypass -File .\user-prompt-submit.ps1
  # 连续 8 条正常 prompt 后，第 8 条应追加【LRC 会话治理】提醒（提示点击上下文使用率→压缩按钮）；
  # 正常轮次（turn>=2）默认还会附带小预算【LRC 交接卡 · 自动压缩兜底】
  ```
