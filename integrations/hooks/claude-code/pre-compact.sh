#!/usr/bin/env bash
# LRC PreCompact Hook（Claude Code）
#
# 触发时机：上下文即将被压缩（自动 80% 或用户手动 /compact）。
# 职责：把本轮对话里值得留存的结论迁移进 LRC，然后输出一行极简索引，
#       替代宿主原生摘要（原生摘要会丢失约束与指代锚点）。
#
# 端口纪律：默认 3099（本地正式）。开发联调请用 LRC_BASE=http://127.0.0.1:3111，
#           不要改本文件。
#
# 依赖：curl、jq
set -euo pipefail

LRC_BASE="${LRC_BASE:-http://127.0.0.1:3099}"
LRC_PROJECT="${LRC_PROJECT:-$(basename "$PWD")}"
MAX_ITEMS="${LRC_MAX_ITEMS:-40}"

# ---- 统一的 POST 封装：LRC_TOKEN 存在时自动带 Bearer ----
# 用 --data-binary @- 从 stdin 传 JSON：避免 Windows/Git Bash 下命令行参数被转成
# 本地代码页导致中文乱码，也避免超长正文触发命令行长度限制。
lrc_post() {
  local path="$1" body="$2" timeout="${3:-20}"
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

# ---- 1) 取 transcript 路径与会话 ID ----
# Claude Code 通过 stdin 传 JSON：{session_id, transcript_path, trigger, hook_event_name}
STDIN_JSON=""
if [ ! -t 0 ]; then
  STDIN_JSON="$(cat || true)"
fi

TRANSCRIPT="${CLAUDE_TRANSCRIPT_PATH:-}"
SESSION_ID="${CLAUDE_SESSION_ID:-}"
if [ -n "$STDIN_JSON" ]; then
  if [ -z "$TRANSCRIPT" ]; then
    TRANSCRIPT="$(printf '%s' "$STDIN_JSON" | jq -r '.transcript_path // empty' 2>/dev/null || true)"
  fi
  if [ -z "$SESSION_ID" ]; then
    SESSION_ID="$(printf '%s' "$STDIN_JSON" | jq -r '.session_id // empty' 2>/dev/null || true)"
  fi
fi

if [ -z "$TRANSCRIPT" ] || [ ! -f "$TRANSCRIPT" ]; then
  echo "[归档] 未拿到 transcript 路径，本次跳过迁移（LRC 未受影响）"
  exit 0
fi

# ---- 2) 优先走提炼 + 会话交接写入（v0.11.10 跨宿主统一口径） ----
# 边界：PreCompact 钩子只拿到 transcript_path（宿主原始 JSONL，不是 OpenAI 消息数组），
# 因此这里保持 distill + absorb（把结论以本会话 event_id 归入交接池）；
# 压缩后的可回灌消息由宿主自己生成。LRC 不拦截宿主压缩。
DISTILLED=""
DISTILLED="$(lrc_post /v1/context/distill \
  "$(jq -n --arg p "$TRANSCRIPT" --arg proj "$LRC_PROJECT" --argjson n "$MAX_ITEMS" \
      '{transcript_path:$p, project:$proj, max_items:$n}')" 20 2>/dev/null || true)"

ITEM_COUNT="$(printf '%s' "$DISTILLED" | jq -r '
  if (.items | type) == "array" then (.items | length) else -1 end
' 2>/dev/null || echo -1)"
if ! printf '%s' "$ITEM_COUNT" | grep -Eq '^-?[0-9]+$'; then ITEM_COUNT=-1; fi

if [ "$ITEM_COUNT" -ge 0 ]; then
  if [ "$ITEM_COUNT" -eq 0 ]; then
    echo "[归档] 前序对话未提炼出可沉淀结论（项目：${LRC_PROJECT}）"
    exit 0
  fi
  # 2a) 提炼可用：走 /v1/context/absorb（items 路径自动打 model_declared 标签、
  #     有 session_id 时写入 event_id=session:<sid>，供 SessionStart(compact) 的
  #     /v1/context/handoff 取回）。
  #     distill 的语义类型在 tags（constraint/conclusion/error），memory_type 只是
  #     粗粒度映射；这里优先按 tags 还原 type，并剥掉正文开头的 [决策]/[约束] 等前缀，
  #     避免交接卡出现 `- [决策] [决策] ...` 双标签。
  ABSORB_BODY="$(printf '%s' "$DISTILLED" | jq -c \
    --arg p "$LRC_PROJECT" \
    --arg sid "${SESSION_ID:-}" \
    --argjson n "$MAX_ITEMS" '
      def pick_type:
        (.tags // []) as $t
        | if ($t | index("constraint")) then "constraint"
          elif ($t | index("conclusion")) then "conclusion"
          elif ($t | index("error")) then "error"
          else (.memory_type // .kind // "fact") end;
      def strip_prefix:
        sub("^\\[(决策|约束|结论|偏好|代码|事实|报错)\\]\\s*"; "");
      {
        items: [.items[] | {type: pick_type, content: (.content | strip_prefix)}],
        project: $p,
        host: "claude-code",
        max_items: $n
      } + (if ($sid | length) > 0 then {session_id: $sid} else {} end)
    ' 2>/dev/null || true)"
  if [ -n "$ABSORB_BODY" ]; then
    ABSORBED="$(lrc_post /v1/context/absorb "$ABSORB_BODY" 30 2>/dev/null || true)"
    if printf '%s' "$ABSORBED" | jq -e '.ok' >/dev/null 2>&1; then
      WRITTEN="$(printf '%s' "$ABSORBED" | jq -r '.written // 0' 2>/dev/null || echo 0)"
      SKIPPED="$(printf '%s' "$ABSORBED" | jq -r '.skipped // 0' 2>/dev/null || echo 0)"
      FAILED="$(printf '%s' "$ABSORBED" | jq -r '.failed // 0' 2>/dev/null || echo 0)"
      echo "[归档] 前序对话已沉淀 ${WRITTEN} 条（跳过 ${SKIPPED} 条，失败 ${FAILED} 条）至 LRC（项目：${LRC_PROJECT}）"
      exit 0
    fi
  fi

  # 兼容旧版 sidecar（无 /v1/context/absorb）：退回旧的 migrate 路径
  MIGRATE_BODY="$(printf '%s' "$DISTILLED" | jq -c --arg p "$LRC_PROJECT" '{items: .items, project: $p}' 2>/dev/null || true)"
  if [ -n "$MIGRATE_BODY" ]; then
    MIGRATED="$(lrc_post /v1/context/migrate "$MIGRATE_BODY" 30 2>/dev/null || true)"
    if printf '%s' "$MIGRATED" | jq -e '.written' >/dev/null 2>&1; then
      WRITTEN="$(printf '%s' "$MIGRATED" | jq -r '.written // 0' 2>/dev/null || echo 0)"
      FAILED="$(printf '%s' "$MIGRATED" | jq -r '.failed // 0' 2>/dev/null || echo 0)"
      if [ "$FAILED" = "0" ]; then
        echo "[归档] 前序对话已迁移 ${WRITTEN} 条至 LRC（项目：${LRC_PROJECT}）"
      else
        echo "[归档] 前序对话已迁移 ${WRITTEN} 条，失败 ${FAILED} 条（项目：${LRC_PROJECT}）"
      fi
      exit 0
    fi
  fi
  echo "[归档] LRC 写入失败（服务未启动或端口不符），本次未迁移"
  exit 0
fi

# ---- 2b) 降级：只迁移不提炼 ----
# 把对话尾部原文作为一条 code_context 记忆写入，tags 含 archived 便于后续清理。
TAIL_TEXT="$(tail -n 200 "$TRANSCRIPT" | head -c 4000 || true)"
BODY="$(jq -n \
  --arg c "[归档·未提炼] 会话尾部原文（项目：${LRC_PROJECT}）
${TAIL_TEXT}" \
  --arg p "$LRC_PROJECT" \
  '{content:$c, memory_type:"code_context", importance:4, project:$p,
    tags:["archived","pre-compact"]}' 2>/dev/null || true)"
if [ -z "$BODY" ]; then
  echo "[归档] LRC 写入失败（服务未启动或端口不符），本次未迁移"
  exit 0
fi

if lrc_post /v1/memories/remember "$BODY" 30 >/dev/null 2>&1; then
  echo "[归档] 前序对话已迁移至 LRC（未提炼模式，项目：${LRC_PROJECT}）；检索用 recall 或 /v1/memories/recent"
else
  echo "[归档] LRC 写入失败（服务未启动或端口不符），本次未迁移"
fi
