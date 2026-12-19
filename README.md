# LRC · 忆（Loong Recall）

**一个装在自己电脑上的「记忆库 + 代码搜索」，让你的 AI 工具真的记住你。**

[![License: Apache 2.0](https://img.shields.io/badge/License-Apache%202.0-blue.svg)](LICENSE)

LRC 把你说过的话、做过的决定、写过的代码存成本地记忆。下次你（或你的 AI）问起时，
它能把相关的那几条翻出来，并告诉你「为什么是这几条」。

所有数据都在你自己的电脑上；除了首次下载语义模型，核心功能不需要联网。

---

## 它解决什么问题

- **换个会话就忘**：昨天定好的方案，今天要重新讲一遍。
- **找不到旧代码**：只记得「我好像写过类似的东西」，不知道在哪个项目。
- **知识太散**：笔记、聊天记录、代码注释里各有一点，拼不起来。
- **AI 不了解你**：每次都要重新解释项目背景、技术选型和历史决策。

AI 本身不会跨会话记住这些；LRC 就是给它补上这块记忆。

---

## 30 秒上手

到 [v0.11.10 Releases](https://github.com/zhibaiYingChuan/LRC/releases/tag/v0.11.10)
下载对应平台的桌面安装包：

| 平台 | 安装包 |
|---|---|
| Windows | `lrc-desktop-v0.11.10-windows-x86_64-setup.exe` |
| macOS（Apple 芯片） | `lrc-desktop-v0.11.10-macos-arm64.dmg` |
| Linux | `lrc-desktop-v0.11.10-linux-amd64.deb` 或 `lrc-desktop-v0.11.10-linux-x86_64.AppImage` |

安装后打开 LRC Desktop：

1. 首次启动会自动下载**本地语义模型**（默认轻量模型约 80–100MB；可选高精度模型约 400MB，默认走国内镜像），下载完即可使用。
2. 在「仪表盘」看记忆概览；在「设置」配置模型与 AI 工具接入。
3. 在「信任中心」备份、导出、导入你的记忆库。

> **安装包未做商业代码签名**：macOS 首次打开若被 Gatekeeper 拦截，
> 请右键点击应用 →「打开」；Windows SmartScreen 提示时选择「更多信息 → 仍要运行」。
>
> **自动更新**：桌面端启动后会自动检查新版本（清单来自
> `https://sfang.cc/xd/downloads/lrc-updater.json`），确认后即可下载安装并一键重启；
> 也可随时在「设置 → 高级管理」手动检查。最新安装包同样可从
> `https://sfang.cc/xd/downloads/` 获取，不依赖 GitHub 连通性。
>
> **规则注入覆盖所有工具**：启动时为 Codex（`~/.codex/AGENTS.md`）、
> DSH（`~/.agents/AGENTS.md`）、WorkBuddy（`~/.codebuddy/rules/lrc-memory.md`）
> 写入 LRC 规则；有 MCP 的工具还会自动配置 `lrc-memory` 服务器。
> 没有钩子的工具通过 MCP `absorb` 或 `lrc absorb` 在任务结束时沉淀结论。

---

## 三种用法

### 1）桌面端（推荐给普通用户）

图形界面包含：记忆列表与检索、联想探索、演化时间线、结构观察（非内容健康）、
记忆库维护（重新编码 / 归档过期 / 导出备份）、设置与信任中心。

### 2）命令行 `lrc`（推荐给开发者和 AI 工具）

`lrc` 是一个**纯客户端**：它不加载模型，只通过 HTTP 调用常驻的 sidecar。
把下面两个文件下载到**同一个目录**即可使用：

- CLI：`lrc-cli-v0.11.10-windows-x86_64.exe` / `lrc-cli-v0.11.10-macos-arm64` / `lrc-cli-v0.11.10-linux-x86_64`
- Sidecar（稳定别名）：`lrc-sidecar-windows-x64.exe` / `lrc-sidecar-darwin-arm64` / `lrc-sidecar-linux-x64`

CLI 会在同目录自动识别这些稳定别名；若你下载的是带版本号的 sidecar
（`lrc-v0.11.10-*`），把它重命名为 `lrc-sidecar`（Windows 为 `lrc-sidecar.exe`）即可。

```bash
lrc doctor                      # 检查 daemon、版本、模型与数据目录
lrc remember "项目统一使用 pnpm，不用 npm"
lrc recall "包管理器偏好"
lrc list --limit 20
lrc search "MemoryStore"
```

常用命令：

| 命令 | 作用 |
|---|---|
| `lrc recall <查询>` | 检索记忆（默认三路融合） |
| `lrc remember <内容>` / `-` | 写入一条记忆（`-` 从 stdin 读取） |
| `lrc list` / `lrc stats` | 列出记忆 / 查看统计；`--duplicates` 输出近重复报告 |
| `lrc search <关键词>` | 搜索已索引的代码片段 |
| `lrc forget <id> --yes` | 删除一条记忆（不可撤销） |
| `lrc correct <id> <新内容>` | 修正一条记忆（保留历史版本） |
| `lrc associations <id>` | 查看一条记忆的关联 |
| `lrc distill [文本\|--transcript 文件]` | 从对话提炼候选记忆（不写库） |
| `lrc compress <messages.json\|->` | 长会话上下文压缩（返回可回灌模型的消息，不写库） |
| `lrc absorb [文本\|-]` | 任务结束自动沉淀：过滤噪声、去重、写库 |
| `lrc handoff --session-id <S>` | 会话交接卡：取本会话已沉淀结论（类型/去重/字符预算，跨宿主通用） |
| `lrc migrate < - \| --file 文件>` | 把提炼结果批量写入（幂等） |
| `lrc backup [--mode full\|core]` | 为当前实例创建记忆快照（默认 full） |
| `lrc reclassify` | 全库重编码（`--progress` 看进度 / `--cancel` 取消 / `--resume` 续跑） |
| `lrc archive [--auto-summary]` | 归档已过期记忆；`--auto-summary` 按标签批量归档 |
| `lrc unarchive <id> [--ttl-days N]` | 从归档恢复（从现在重新计时） |
| `lrc purge-archived <id> --yes` | 从归档彻底删除（不可恢复） |
| `lrc doctor [--capture [N]]` | 自检 daemon / 模型 / 数据目录；`--capture` 附带最近沉淀结果 |
| `lrc daemon start\|stop\|status` | 管理常驻 sidecar |
| `lrc mcp` | 把 stdio MCP 请求桥接到本地 sidecar |

约定：

- 所有命令支持 `--json`（稳定 schema）与 `--base <URL>`；未显式指定时，CLI 会从 3099 起自动探测已运行实例的相邻端口。
- 退出码：`0` 成功、`1` 一般错误、`2` 参数错误、`3` daemon 不可用、`4` 超时、`5` 无结果。
- `forget` / `purge-archived` 等破坏性命令必须显式加 `--yes`，且不会隐式拉起新实例。

### 3）接入 AI 工具（MCP）

LRC 的 sidecar 暴露标准 MCP 端点：

```
http://127.0.0.1:3099/mcp
```

**配置方式一：HTTP 直连**（适用于支持 remote / URL 型 MCP 的客户端）

```json
{
  "mcpServers": {
    "loong-recall": {
      "url": "http://127.0.0.1:3099/mcp"
    }
  }
}
```

**配置方式二：stdio 桥接**（Claude Desktop、Cursor 等只认 stdio 的客户端用这个）

```json
{
  "mcpServers": {
    "loong-recall": {
      "command": "npx",
      "args": ["-y", "mcp-remote", "http://127.0.0.1:3099/mcp"]
    }
  }
}
```

> 两种方式的前提是 sidecar 已在运行（`lrc daemon start`，或桌面端已启动）。
> `mcp-remote` 是社区维护的桥接器，首次运行会自动下载，需要 Node.js 18+。

配置完成后，可使用以下工具（完整清单与数量以运行中的 `tools/list` 为准）：

| 工具 | 用途 |
|---|---|
| `remember` / `batch_remember` | 写入单条 / 批量记忆 |
| `absorb` | 任务结束自动沉淀（宿主钩子直接调用，自动过滤与去重） |
| `session_handoff` | 会话交接卡（跨宿主通用：本会话已沉淀结论，带类型/去重/字符预算） |
| `compress_context` | 长会话上下文压缩（返回可回灌消息与事实，不写库） |
| `recall` / `recall_enhanced` | 检索记忆（标准 / 增强） |
| `list_memories` | 分页列出与过滤 |
| `update_memory` / `correct_memory` | 更新 / 修正 |
| `forget` | 删除 |
| `associations` / `association_graph` | 查看关联 / 多跳联想图 |
| `search_code` / `codebase_stats` | 代码片段检索 / 索引统计 |
| `memory_stats` / `system_health` | 记忆统计 / 系统健康 |
| `archive` | 归档过期记忆 |

多租户部署（设置了 `LRC_API_TOKEN`）时，读写记忆的工具按 `src/server.rs` 的 `enforce_mcp_scope` 约束，通常需要同时提供 `user_id`；提供 `session_id` 时也必须提供 `user_id`。
纯计算工具（`compress_context`）、代码索引工具（`search_code` / `codebase_stats`）与系统统计工具（`memory_stats` / `system_health`）无需这些参数；
`session_handoff` 读取会话记忆，多租户域需同时提供 `user_id`；`archive` 是全库运维操作，多租户域禁用。本地可信域（未设置 token）无需这些参数。

---

## 核心功能

### 记忆

- **多种类型**：事实、偏好、决策、代码上下文、对话、经历、结晶知识（合成记忆），共 7 类。
- **共同经历**：用 `event_id` 把同一次经历产生的多条记忆串起来，即使内容不相似也能互相关联。
- **实体**：记录人、地、时、物，作为关联与提问的锚点。
- **过期与归档**：可为记忆设置存活天数；过期后默认不再出现在检索与列表中，
  可一键归档到冷存储；归档可恢复（从现在重新计时），也可彻底删除。

### 记忆联想

LRC 的「联想」不是内容相似度，而是**记录下来的关系**——两条记忆为什么相关，
是有依据可查的，不是猜的。

| 关系类型 | 含义 |
|---|---|
| `same_event` | 同一次经历产生（知情者断言，证据最强） |
| `same_event_auto` | 系统按会话自动推断的同经历关系（与断言分开标注） |
| `shared_entity` | 共享人 / 地 / 时 / 物等实体 |
| `derived_from` | 派生来源（合成记忆 → 原始记忆） |
| `same_artifact` | 指向同一代码文件 / 提交等产物 |

- **内容不相似也能关联**：一次出行里「游西湖」与「吃楼外楼」语义毫不相关，
  但同属一个 `event_id`，因此能互相联想。
- **多跳扩散**：从一条记忆或一个查询出发做有界多跳探索，返回路径与「为什么相关」。
- **入口**：桌面端「联想探索」、`lrc associations <id>`、MCP
  `associations` / `association_graph`、REST `/v1/associations/explore`。

### 上下文沉淀

把「这一轮任务得出的结论」自动存进记忆库，不必手动整理：

- **三种接法**：MCP `absorb` 工具、`lrc absorb`、宿主钩子（Trae / Codex / Cursor / Claude Code，
  见 [integrations/](integrations/)）。
- **自动降噪**：过滤 Markdown 表格 / 标题 / 纯链接与闲聊，只留决策、约束、结论、报错根因。
- **幂等去重**：同内容重复沉淀走合并，不会膨胀；无有效内容时直接跳过（NoOp 不写库）。
- **可回看**：`lrc doctor --capture` 查看最近几次沉淀的结果，确认钩子是否真的在工作。

与 `distill` / `migrate` 的分工：`distill` 只提炼、不写库；`absorb` 提炼 + 过滤 + 写库一步到位；
`migrate` 用于把已有提炼结果批量幂等导入。

**上下文压缩**：`compress_context`（MCP）/ `POST /v1/context/compress` / `lrc compress`
把长会话压成「system 原文 + 摘要 checkpoint + 最近消息」的可回灌消息，并返回可交给 `absorb` 的 `facts`；
纯计算不写库，LRC 不拦截、不替换宿主自己的压缩，只在调用方需要时显式调用。
**跨宿主会话交接（v0.11.10）**：`session_handoff`（MCP）/ `POST /v1/context/handoff` / `lrc handoff --session-id <S>`
从本会话已沉淀的 `[LRC]` 结论生成带类型标签、去重与字符预算的 `【LRC 交接卡】`（服务端按
`event_id == "session:<sid>"` 精确过滤 `model_declared` 结论）；所有宿主规则模板与 MCP instructions 均分发
「长会话治理与会话交接」通用规则，Trae 的 `/compact` 按钮与 `4006` 处置仅作为 Trae 专属补充。
**边界**：只有调用方自己持有消息列表、并会用返回的 `messages` 替换原历史时才有效；它不会改写
Trae 等宿主自己保存的会话，**不能**解除 Trae 的 `4006`（content is too large）。
Trae IDE（内置 Agent）的手动压缩入口是：点击对话底部的上下文使用率（如 `◐ 4%`）→「上下文使用率」面板的
「压缩」按钮触发宿主 CompactFake（实测点击后 Trae 发出 `/compact` 指令消息并完成原生压缩，约 30~40 秒；
该入口仅内置 Agent 生效，`/compact` 同时也是 TRAE CLI 的命令）。
Trae 的 LRC Hook 会按轮次提醒点击压缩按钮，并由 Stop `absorb`（压缩前落库）+ 压缩后调用统一
`/v1/context/handoff` 注入结构化「交接卡」+ `recall` 组成长会话治理闭环；
超窗/长任务中的自动压缩不发 `/compact` 钩子消息，由每轮小预算交接卡兜底
（详见 [integrations/hooks/trae/README.md](integrations/hooks/trae/README.md)）。
Claude Code 适配器同样接入统一交接卡：`PreCompact` 把结论写入本会话交接池、`SessionStart(source=compact)`
注入交接卡、`Stop` 做 `absorb` WAL（详见 [integrations/hooks/claude-code/README.md](integrations/hooks/claude-code/README.md)）。
Trae 报 4006 时应调小该自定义模型的「上下文窗口-输入/输出」以让 Trae 自带压缩提前触发，或新开会话后用 `recall` 取回结论。
请求体上限：`/v1` 默认 2 MiB，仅资产上传（14 MiB）、`/v1/context/compress` 与 `/mcp`（32 MiB，对齐 CLI stdin 上限）放宽。

### 检索

- **不依赖 LLM**：fast 路在本地完成 BM25 + 洛书几何，不调用大模型；没有 token 成本、
  不联网、结果可解释。`--llm-api` 是可选的查询翻译，默认关闭；ML 编码是另一条路径。
  这也是与 mem0 / Zep 等“内部用 LLM 做抽取/摘要/检索”的记忆工具的核心差异。
- **三路融合**：关键词快路 + 深度语义路 + 语义向量路，按结果融合排序。
- **代码搜索**：对项目代码建立片段索引，按关键词检索文件、函数与行号。
- **可解释**：检索结果带通路来源与分数分解，便于判断「为什么是这几条」。

### 健康与维护

仪表盘的「结构观察」是**结构指标**（道同构度、八卦均衡、洛书偏离、
合成占比与调节器耦合度的加权结果）。它反映的是记忆结构，**不代表记忆内容损坏**，
也不代表检索/答题质量。低于 50 分时再看维护建议，不要把它当成“内容健康分”。
公式与语义模式排除逻辑见 [docs/HEALTH_SCORE.md](docs/HEALTH_SCORE.md)。

> 语义编码器启用时，综合分只按八卦均衡 / 合成占比 / 调节器耦合度归一化，
> 道同构度与洛书偏离不参与计算；这是结构口径，不是内容质量口径。

- **洛书偏差**：9 维坐标偏离幻和约束的程度，越低越好。
- **重新编码**：用当前编码器重算全部记忆的坐标与八卦。
  **只有在你更换过嵌入模型或编码器版本后才会改变结果**；编码器没变时重算不会提升评分。
  任务可取消、可续跑，进度会落盘，重启后 `--resume` 从断点继续。
- **近重复报告**：`lrc list --duplicates`（REST `GET /v1/memories/duplicates`）
  按 MinHash-LSH 找出内容高度重叠的记忆组，先看报告再决定合并或归档。
  默认**排除 synthesis（合成记忆）**且覆盖全库；加 `--project dsh` 只看单个项目
  （大小写敏感、精确匹配，也可用 `LRC_PROJECT` 环境变量），
  加 `--include-synthesis` 才把合成记忆纳入扫描。
  响应里的 `total` / `scanned` 都是**过滤后**的条数，并回显 `project` /
  `include_synthesis` 便于确认实际范围。
- **批量归档**：`lrc archive --auto-summary`（REST `POST /v1/memories/archive-by-tag`）
  按标签 / 天数 / 条数批量归档，支持 `--dry-run` 先预览；归档可恢复。
- **旧合成空壳清理**：`lrc archive --legacy-synthesis`
  （REST `POST /v1/memories/archive-legacy-synthesis`）把 2026-11-17 前生成、
  只有标题没有成员预览的洛书合成移入归档（可恢复），支持 `--dry-run` 与 `--limit`。
  本地可信域下按**全库**范围执行；多租户域禁止。
- **归档过期记忆**：把过期记忆移出检索范围（可恢复），不会删除原始内容。
- **导出备份**：把记忆、代码片段与归档一起导出为 JSON，建议在批量维护前先备份。

### 隐私与隔离

- **本地优先**：记忆、索引、审计日志都在本地；不上传任何数据。
- **scope 隔离**：记忆支持 Global / User / Session 三级可见性；
  多租户部署由 `LRC_API_TOKEN` 启用，租户由凭据派生，客户端自报的 `user_id` 会被加上租户前缀。
- **管理员操作**：备份、恢复、归档、全库统计、审计追踪等运维能力在多租户域仅限本地可信域。
- **如实披露**：当前是单 token 部署，同一 token 内的用户隔离依赖客户端诚实自报；
  真正的 per-token 身份属后续架构工作。

### 备份、导出与迁移

- **备份**：本地快照（保留最近 4 份），包含基文件、追加日志、归档、审计与反馈。
- **导出**：JSON 文件（记忆 + 代码片段 + 归档），可跨机器保存。
- **导入**：追加到现有库，保留隐私级别、归属、事件、实体与原始时间。
- **迁移**：扫描历史数据目录，按 id 去重合并到当前实例。

---

## 数据存在哪里

默认位置：`~/.loong-recall/`（Windows 为 `C:\Users\<你>\.loong-recall\`）。

| 文件 | 内容 |
|---|---|
| `memories.json` + `memories.journal.jsonl` | 记忆基文件与追加日志 |
| `archive.json` | 归档记忆 |
| `chunks.json` | 持久层与备份/导出兼容的代码片段文件，**并非每次索引都会生成**；当前主检索索引在内存中重建 |
| `audit.jsonl` | 审计日志（哈希链） |
| `feedback.jsonl` | 反馈记录 |
| `backups/` | 本地备份快照（最多 4 份） |

自定义数据目录：桌面端开发模式或 `code-memory-server --data-dir <路径>`。

桌面端与 LLM 的 `config.json` **不在记忆数据目录**：Windows 位于
`%APPDATA%\LoongRecall\config.json`，Linux 位于 `~/.config/LoongRecall/config.json`，
macOS 位于 `~/Library/Application Support/LoongRecall/config.json`。
嵌入模型选择单独保存在 `~/.lrc/config.toml`；模型文件位于 `~/.loong-recall/models/`。
上表列出的是可能出现的数据文件，并非所有文件都会在每台机器上生成。
目录结构以 [`src/data_dir.rs`](src/data_dir.rs) 的模块注释为准。

---

## 常见问题

**模型下载很慢或失败？**
桌面端默认走国内镜像（`hf-mirror.com`）；也可以手动下载模型后放进
`~/.loong-recall/models/`。详见 [离线模型指南](docs/OFFLINE_MODEL_GUIDE.md)。

**安装包打不开 / 提示未知开发者？**
安装包未做商业签名。macOS 右键 →「打开」；Windows SmartScreen →「更多信息 → 仍要运行」。

**结构观察分数不高，需要处理吗？**
它是结构指标，不是数据损坏，也不是检索质量。低于 50 分时再看维护建议：先备份，
再归档过期记忆；只有换过模型时才需要重新编码。真正影响使用体验的是检索命中率、
写入失败、重复记忆与延迟，这些指标应单独看。

**重新编码后评分没变？**
这是正常的：编码器未变时，重算会得到相同的坐标与偏差。
重新编码只解决「模型/编码器变更后的旧向量」问题。

**MCP 连不上？**
确认 sidecar 正在运行（`lrc doctor` 或桌面端已启动），地址为
`http://127.0.0.1:3099/mcp`；开发模式端口可能是 3111。

**Docker 部署为什么启动失败或数据接口 401？**
容器以 `0.0.0.0` 监听，服务按设计**强制要求** `LRC_API_TOKEN`；未设置时
`docker-compose` 会直接报错。设置后所有 `/v1` 请求都必须携带
`Authorization: Bearer <token>`；内置仪表盘不会自动附带该头，因此容器部署下
请通过带鉴权的 API 客户端访问，或在前置反向代理中统一注入鉴权。

**端口被占用？**
桌面端默认 3099，开发模式可能使用 3111；CLI 与桌面端会从 3099 起自动探测相邻端口上的已运行实例（具体扫描范围以各自实现为准）。服务端默认严格绑定 3099，只有显式设置 `LRC_PORT_AUTO=1` 才自动顺延端口。

---

## 当前边界（如实说明）

- 语义模型首次需要联网下载；下载失败会自动回退到统计算法，基础检索仍可用。
- macOS/Windows 安装包未签名，首次打开需要手动放行。
- 多租户隔离目前是「单 token + 客户端自报 user」，不是 per-token 身份。
- 归档恢复不会重建历史关联边；关联会在后续构建时重新推导。
- 全库语义向量缓存不会在归档时立即裁剪（不影响检索正确性，只占磁盘）。

---

## 评测与可复现性

对外数字必须带**协议、模式、版本、N、构建**；不同协议的数字不能相加或互相替代。

| 文档 | 内容 |
|---|---|
| [BENCHMARKS.md](BENCHMARKS.md) | 公开数字总表、232 fast 口径、已知短板 |
| [REPRODUCE.md](REPRODUCE.md) | 环境、非 ML 构建、数据哈希、运行与容差 |
| [CLAIMS.md](CLAIMS.md) | 每条对外宣称 → 证据 → 缺口 |
| [eval/longmemeval/](eval/longmemeval/README.md) | 脚本、分片清单、配置、原始日志、期望指标 |
| [eval/write_quality/](eval/write_quality/README.md) | `absorb` 写质量：判定精确率/召回、误吸收、幂等（20 条标注集，基线待跑） |

主指标：**LongMemEval-S fast 232（v0.11.6）**，Session Recall@10 **95.69%** / Turn Recall@10 **86.21%**。
这是 fast（标准 BM25 IDF + 洛书几何）口径，不是三路融合；232 / 470 / 30 三套数字不可混用。
同协议 BM25 基线为 94.83% / 90.52%：Session 略高 0.86pp（在 ±1.3pp 分片波动内），Turn 仍低 4.31pp；两者都不调用 LLM。
复现必须使用**非 ML 构建**（`cargo build --release --features server`），入口：

```bash
python eval/longmemeval/scripts/run_fast_232.py --exe target/release/code-memory-server
```

## 文档

- [用户指南](docs/USER_GUIDE.md)
- [离线模型指南](docs/OFFLINE_MODEL_GUIDE.md)
- [使用场景](docs/USE_CASES.md)
- [基准数据（v0.10.3）](docs/BENCHMARK_v0.10.3.md)
- [更新日志](CHANGELOG.md)

### 文档口径约定

README 与用户指南优先写用法和结论；易漂移的路径、枚举、工具数量与构建版本不单独维护副本，
以代码或运行时接口为准：

| 事实 | 单一来源 |
|---|---|
| 数据目录与锁文件布局 | [`src/data_dir.rs`](src/data_dir.rs)；服务端实际加锁位置见 [`src/bin/server.rs`](src/bin/server.rs) |
| 记忆类型 | `MemoryType::valid_values()`（[`src/memory_types.rs`](src/memory_types.rs)） |
| MCP 工具清单 | 运行时 `tools/list`（[`src/server.rs`](src/server.rs)） |
| 可选语义模型及体积 | [`src/model_ids.rs`](src/model_ids.rs) |
| Rust/CI 固定版本 | [`.github/workflows/ci.yml`](.github/workflows/ci.yml) 的 `RUST_VERSION` |

---

## 许可证

本项目整体采用 **Apache License 2.0** 开源许可，包括核心检索引擎（[`core/lrc-algo/`](core/lrc-algo/README.md)）在内的全部源码均按 [LICENSE](LICENSE) 授权，可自由使用、修改与分发（须保留版权与许可声明）。

- 版权与 NOTICE 信息见 [NOTICE](NOTICE)；
- “Loong Recall / 龙忆 / LRC”名称、Logo 等品牌标识不随代码许可授权，详见 [TRADEMARK.md](TRADEMARK.md)。
