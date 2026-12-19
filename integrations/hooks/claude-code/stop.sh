#!/usr/bin/env bash
# LRC Stop Hook（Claude Code，v0.11.10 补齐 WAL）
#
# 触发时机：每轮 Agent 回复结束（Claude Code Stop 事件）。
# 职责（WAL）：把本轮最终回复交给 /v1/context/absorb 沉淀为低权重摘要
#              （含 [LRC] 结论块时按 model_declared 识别），确保后续压缩/新会话仍可恢复。
#
# 输出约定：stdout 必须为空（Claude Code 会把 stop 钩子的输出回灌给模型）。
# 失败策略：任何异常都 exit 0，绝不阻塞或打断对话。
# 端口纪律：默认 3099；开发联调用 LRC_BASE=http://127.0.0.1:3111。
#
# 依赖：curl、jq（与 pre-compact.sh / session-start.sh 相同）
set -uo pipefail

LRC_BASE="${LRC_BASE:-http://127.0.0.1:3099}"
LRC_PROJECT="${LRC_PROJECT:-}"
LRC_TOKEN="${LRC_TOKEN:-}"

STDIN_JSON=""
if [ ! -t 0 ]; then
  STDIN_JSON="$(cat || true)"
fi
[ -z "$STDIN_JSON" ] && exit 0
command -v jq >/dev/null 2>&1 || exit 0

TEXT="$(printf '%s' "$STDIN_JSON" | jq -r '
  .last_assistant_message // .lastAssistantMessage // .text // .response // empty
' 2>/dev/null || true)"
SESSION_ID="$(printf '%s' "$STDIN_JSON" | jq -r '
  .session_id // .sessionId // .conversation_id // ."thread-id" // empty
' 2>/dev/null || true)"
TRANSCRIPT="$(printf '%s' "$STDIN_JSON" | jq -r '.transcript_path // empty' 2>/dev/null || true)"
PAYLOAD_CWD="$(printf '%s' "$STDIN_JSON" | jq -r '.cwd // empty' 2>/dev/null || true)"
if [ -z "$LRC_PROJECT" ]; then
  if [ -n "$PAYLOAD_CWD" ]; then
    LRC_PROJECT="$(basename "$PAYLOAD_CWD")"
  else
    LRC_PROJECT="$(basename "$PWD")"
  fi
fi

# 兼容旧版 Claude Code 不传 last_assistant_message：从 transcript JSONL 尾部提取
# 最后一条 assistant 文本（仍限尾部 200 行，避免长会话全量读取）。
if [ -z "${TEXT//[[:space:]]/}" ] && [ -n "$TRANSCRIPT" ] && [ -f "$TRANSCRIPT" ]; then
  TEXT="$(tail -n 200 "$TRANSCRIPT" 2>/dev/null | jq -rs '
    map(select(.type == "assistant" and .message != null)) | last | .message.content as $c
    | if ($c | type) == "array" then
        ([$c[] | select(.type == "text") | .text] | join("\n"))
      elif ($c | type) == "string" then $c
      else "" end
  ' 2>/dev/null || true)"
fi

[ -z "${TEXT//[[:space:]]/}" ] && exit 0

BODY="$(jq -n --arg text "$TEXT" --arg sid "$SESSION_ID" --arg proj "$LRC_PROJECT" '
  {text: $text, project: $proj, host: "claude-code"} +
  (if ($sid | length) > 0 then {session_id: $sid} else {} end)
' 2>/dev/null || true)"
[ -z "$BODY" ] && exit 0

if [ -n "$LRC_TOKEN" ]; then
  printf '%s' "$BODY" | curl -sS --max-time 4 -X POST "$LRC_BASE/v1/context/absorb" \
    -H 'Content-Type: application/json' -H "Authorization: Bearer $LRC_TOKEN" \
    --data-binary @- >/dev/null 2>&1 || true
else
  printf '%s' "$BODY" | curl -sS --max-time 4 -X POST "$LRC_BASE/v1/context/absorb" \
    -H 'Content-Type: application/json' --data-binary @- >/dev/null 2>&1 || true
fi

if [ -n "${LRC_HOOK_LOG:-}" ]; then
  printf '%s claude-code stop absorb session=%s\n' \
    "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$SESSION_ID" >> "$LRC_HOOK_LOG" 2>/dev/null || true
fi

exit 0
