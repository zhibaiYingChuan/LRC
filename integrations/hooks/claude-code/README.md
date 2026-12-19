# Claude Code 接入（P0-2，v0.11.10 跨宿主会话交接升级）

三个 Hook：会话启动注入索引 / 压缩后注入本会话交接卡、上下文压缩前把结论写入本会话交接池、
每轮结束把最终回复交给 `/v1/context/absorb`（WAL）。

## 适用版本

Claude Code 支持 `hooks` 配置的版本（`SessionStart` / `PreCompact` / `Stop` 事件）。
若你的版本没有 `PreCompact`，只装 `SessionStart` + `Stop` 也能拿到主要收益。

## 安装

```bash
# 1) 脚本放到 Claude Code 的 hooks 目录
mkdir -p ~/.claude/hooks
cp pre-compact.sh session-start.sh stop.sh ~/.claude/hooks/
mv ~/.claude/hooks/pre-compact.sh  ~/.claude/hooks/lrc-pre-compact.sh
mv ~/.claude/hooks/session-start.sh ~/.claude/hooks/lrc-session-start.sh
mv ~/.claude/hooks/stop.sh         ~/.claude/hooks/lrc-stop.sh
chmod +x ~/.claude/hooks/lrc-*.sh

# 2) 合并 settings.json 的 hooks 字段到 ~/.claude/settings.json
#    ⚠ 是"合并"，不是覆盖 —— 覆盖会丢掉你已有的 hooks
```

## 需要改的变量

| 变量 | 何时改 |
|---|---|
| `LRC_BASE` | 只在开发联调时改（`http://127.0.0.1:3111`）。**不要改脚本里的默认值** |
| `LRC_TOKEN` | 服务端设置了 `LRC_API_TOKEN` 时必须设，否则 401 |
| `LRC_PROJECT` | 缺省取当前目录名；多项目共用记忆库时建议显式指定 |

写进 `~/.claude/settings.json` 的 `env` 字段即可全局生效：

```json
{ "env": { "LRC_BASE": "http://127.0.0.1:3099" } }
```

## 验证

```bash
# 1) 服务在线
curl -s http://127.0.0.1:3099/health

# 2) 索引注入（应打印【LRC 记忆索引 · ...】）
bash ~/.claude/hooks/lrc-session-start.sh

# 3) 迁移（手动喂一个 transcript 路径；会 distill → absorb 到本会话交接池）
echo '{"session_id":"sess-demo","transcript_path":"/path/to/transcript.jsonl"}' \
  | bash ~/.claude/hooks/lrc-pre-compact.sh

# 4) 压缩后恢复（SessionStart source=compact 应打印【LRC 交接卡 · 上下文压缩后恢复】）
echo '{"session_id":"sess-demo","source":"compact"}' \
  | bash ~/.claude/hooks/lrc-session-start.sh

# 5) Stop WAL（stdout 应为空）
echo '{"session_id":"sess-demo","last_assistant_message":"完成。\n[LRC]\n- decision: 用 pnpm"}' \
  | bash ~/.claude/hooks/lrc-stop.sh

# 6) 确认记忆数增加
curl -s http://127.0.0.1:3099/v1/memories/stats
```

在 Claude Code 里手动执行 `/compact`，`PreCompact` 钩子会输出 `[归档]` 开头的索引行
（是否注入模型上下文取决于 Claude Code 版本，可在钩子输出/日志中确认）；
压缩后新会话（`SessionStart` 的 `source=compact`）优先注入本会话 `【LRC 交接卡】`，
卡片为空时回退全局记忆索引。

## 降级路径

| 情况 | 行为 |
|---|---|
| `/v1/context/distill` 未实现（P1-1 未上线） | 自动降级为"只迁移不提炼"：把对话尾部原文写成一条 `code_context` 记忆，`tags` 含 `archived` |
| `/v1/context/absorb` 未实现（旧版 sidecar） | PreCompact 自动退回旧的 `/v1/context/migrate` 路径 |
| `/v1/context/handoff` 为空或不可用 | SessionStart(compact) 回退全局记忆索引注入 |
| LRC 服务未启动 | `session-start.sh` 静默退出（不污染上下文）；`pre-compact.sh` 打印一行失败提示；`stop.sh` 静默退出 |
| 没有 `jq` | 脚本直接报错退出。先装 jq |

## 已知限制

- 降级模式写入的是**原文尾部**，噪声较大。P1-1 上线后自动切换到提炼模式，无需改脚本。
- `PreCompact` 的 `timeout` 设为 60s。若你的库很大（>20 万条），迁移可能超时，可调大。
- `Stop` 钩子只做 WAL（`/v1/context/absorb`），stdout 必须为空；若旧版 Claude Code 不传
  `last_assistant_message`，脚本会从 `transcript_path` 尾部 200 行提取最后一条 assistant 文本。
- 脚本按 POSIX 编写，只用 `curl` / `jq` / `tail` / `head` 的通用参数，macOS 与 Linux 均可直接跑。
  Windows 上 Claude Code 用 Git Bash 执行，同样适用；POST 正文统一走 `--data-binary @-` 避免
  Windows 命令行代码页把中文转成 GBK。
- 多租户域（设了 `LRC_API_TOKEN`）下，三个钩子都不携带 `user_id`，`/v1/context/absorb`、
  `/v1/context/handoff` 与 `/v1/memories/recent` 会返回 400（`user_required`）并静默降级；
  该场景应改用规则 + MCP/CLI（`lrc absorb --user-id ...` / `lrc handoff --user-id ...`），
  或只在本地可信域启用钩子。
- 实测环境：`jq 1.7.1`、`bash 5.x`。jq 1.6 及以上均可。
