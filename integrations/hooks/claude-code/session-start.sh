#!/usr/bin/env bash
# LRC SessionStart Hook（Claude Code，v0.11.10 跨宿主会话交接升级）
#
# 触发时机：会话启动 / 恢复 / 压缩后（SessionStart 的 source 字段）。
# 职责：
#   1) 若 source == "compact" 且拿到 session_id：调用 /v1/context/handoff 取回本会话
#      已沉淀结论（【LRC 交接卡】，带类型标签、去重与字符预算），优先注入；
#      卡片为空/服务不可用时回退到下面的全局索引注入；
#   2) 其他情况：把 LRC 里最近的记忆摘要注入当前会话，让模型开局就知道"有哪些历史结论"，
#      避免它一上来就用 Read/Grep 全库翻找。
#
# 输出约定：stdout 会被宿主拼进上下文，因此只输出注入文本，不输出日志。
# 端口纪律：默认 3099；开发联调用 LRC_BASE=http://127.0.0.1:3111。
#
# 依赖：curl、jq
set -euo pipefail

LRC_BASE="${LRC_BASE:-http://127.0.0.1:3099}"
LRC_PROJECT="${LRC_PROJECT:-$(basename "$PWD")}"
LIMIT="${LRC_INDEX_LIMIT:-8}"
HANDOFF_MAX_CHARS="${LRC_HANDOFF_MAX_CHARS:-800}"

lrc_get() {
  local path="$1" timeout="${2:-8}"
  if [ -n "${LRC_TOKEN:-}" ]; then
    curl -sS --max-time "$timeout" "$LRC_BASE$path" \
      -H "Authorization: Bearer $LRC_TOKEN"
  else
    curl -sS --max-time "$timeout" "$LRC_BASE$path"
  fi
}

lrc_post() {
  local path="$1" body="$2" timeout="${3:-4}"
  if [ -n "${LRC_TOKEN:-}" ]; then
    printf '%s' "$body" | curl -sS --max-time "$timeout" -X POST "$LRC_BASE$path" \
      -H 'Content-Type: application/json' \
      -H "Authorization: Bearer $LRC_TOKEN" \
      --data-binary @-
  else
    printf '%s' "$body" | curl -sS --max-time "$timeout" -X POST "$LRC_BASE$path" \
      -H 'Content-Type: application/json' \
      --data-binary @-
  fi
}

# ---- 1) 读取宿主载荷（SessionStart 传 JSON；直接手动运行时允许为空）----
STDIN_JSON=""
if [ ! -t 0 ]; then
  STDIN_JSON="$(cat || true)"
fi
SESSION_ID="${CLAUDE_SESSION_ID:-}"
SOURCE=""
if [ -n "$STDIN_JSON" ]; then
  if [ -z "$SESSION_ID" ]; then
    SESSION_ID="$(printf '%s' "$STDIN_JSON" | jq -r '.session_id // empty' 2>/dev/null || true)"
  fi
  SOURCE="$(printf '%s' "$STDIN_JSON" | jq -r '.source // empty' 2>/dev/null || true)"
fi

# ---- 2) 压缩后恢复：优先取本会话交接卡（跨宿主统一接口）----
if [ "$SOURCE" = "compact" ] && [ -n "$SESSION_ID" ]; then
  HANDOFF_REQ="$(jq -n --arg sid "$SESSION_ID" --arg raw "$HANDOFF_MAX_CHARS" '
    {session_id: $sid, variant: "上下文压缩后恢复",
     max_chars: ($raw | tonumber? // 800)}
  ' 2>/dev/null || true)"
  if [ -n "$HANDOFF_REQ" ]; then
    HANDOFF_RESP="$(lrc_post /v1/context/handoff "$HANDOFF_REQ" 3 2>/dev/null || true)"
    HANDOFF_TEXT="$(printf '%s' "$HANDOFF_RESP" | jq -r '.text // empty' 2>/dev/null || true)"
    if [ -n "$HANDOFF_TEXT" ]; then
      printf '%s\n' "$HANDOFF_TEXT"
      exit 0
    fi
  fi
  # 卡片为空或服务不可用：继续走全局索引兜底
fi

# ---- 3) 常规会话启动 / 兜底：注入全局最近记忆索引 ----
RECENT="$(lrc_get "/v1/memories/recent?limit=${LIMIT}" 8 2>/dev/null || true)"

if ! printf '%s' "$RECENT" | jq -e '.memories' >/dev/null 2>&1; then
  # 服务未启动 / 端口不符 / 无数据：静默降级，不污染上下文
  exit 0
fi

COUNT="$(printf '%s' "$RECENT" | jq -r '.memories | length' 2>/dev/null || echo 0)"
if [ "$COUNT" = "0" ]; then
  exit 0
fi

echo "【LRC 记忆索引 · 项目 ${LRC_PROJECT} · 最近 ${COUNT} 条】"
printf '%s' "$RECENT" | jq -r '
  .memories | to_entries[] |
  "\(.key + 1). [\(.value.memory_type)] \(.value.content_preview)"
'
echo "—— 以上为索引摘要。涉及项目历史 / 用户偏好 / 既有决策时，先调用 recall 取全文，不要直接 Read/Grep。"
