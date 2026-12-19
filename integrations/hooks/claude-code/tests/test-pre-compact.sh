#!/usr/bin/env bash
# Claude Code Hook 端到端自动化测试（v0.11.10 跨宿主会话交接升级）。
#
# 覆盖：PreCompact（distill → absorb，降级 remember）、SessionStart（普通索引 /
# compact 交接卡 / 空卡回退 / 不可达）、Stop（absorb WAL + transcript 兜底）。
# 依赖：bash、curl、jq、python3
# 用法：bash tests/test-pre-compact.sh
#
# 注意：Windows 上请在 **Git Bash** 里跑（WSL 的 127.0.0.1 与 Windows 不互通）。
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HOOK_DIR="$(cd "$HERE/.." && pwd)"
PORT="${TEST_PORT:-3219}"
BASE="http://127.0.0.1:${PORT}"
# 用 Windows 兼容路径：Git Bash 的 /tmp 与 Windows Python 看到的 /tmp 不是同一目录
TMP_WIN="$(cd /tmp && pwd -W 2>/dev/null || echo /tmp)"
LOG="${TMP_WIN}/lrc_mock_requests_$$.jsonl"
TRANSCRIPT="${TMP_WIN}/lrc_fake_transcript_$$.jsonl"
STOP_TRANSCRIPT="${TMP_WIN}/lrc_fake_stop_transcript_$$.jsonl"
MOCK_PID=""

PASS=0
FAIL=0

check() {
  local name="$1" cond="$2" detail="${3:-}"
  if [ "$cond" = "1" ]; then
    echo "  PASS  $name"
    PASS=$((PASS + 1))
  else
    echo "  FAIL  $name${detail:+ -> $detail}"
    FAIL=$((FAIL + 1))
  fi
}

cleanup() {
  [ -n "$MOCK_PID" ] && kill "$MOCK_PID" 2>/dev/null
  rm -f "$LOG" "$TRANSCRIPT" "$STOP_TRANSCRIPT"
}
trap cleanup EXIT

start_mock() {
  local mode="$1"
  [ -n "$MOCK_PID" ] && kill "$MOCK_PID" 2>/dev/null && sleep 0.3
  rm -f "$LOG"
  MOCK_MODE="$mode" MOCK_LOG="$LOG" MOCK_ABSORB_404="${MOCK_ABSORB_404:-0}" python3 "$HERE/mock-lrc.py" "$PORT" &
  MOCK_PID=$!
  for _ in $(seq 1 40); do
    if curl -sS -m 1 "$BASE/v1/memories/recent?limit=1" >/dev/null 2>&1; then return 0; fi
    sleep 0.2
  done
  echo "mock 启动失败（端口 $PORT 被占用？）"
  exit 1
}

# 统计某个接口被调用的次数
# 注意：Git Bash 会把以 / 开头的参数转成 Windows 路径，这里传去掉前导 / 的路径，
# 在 jq 里用 "/" + $p 还原（真实 jq 同样支持该表达式）。
count_calls() {
  local path="${1#/}"
  [ -f "$LOG" ] || { echo 0; return; }
  jq -r --arg p "$path" 'select(.path == ("/" + $p)) | .path' "$LOG" 2>/dev/null | wc -l | tr -d ' '
}

# 取某个接口最后一次请求体里的字段（支持点路径，如 items[0].type）
last_body_field() {
  local path="${1#/}" field="$2"
  [ -f "$LOG" ] || { echo ""; return; }
  jq -r --arg p "$path" --arg f "$field" \
    "select(.path == (\"/\" + \$p)) | .body.${field} // empty" "$LOG" 2>/dev/null | tail -1
}

# 取某个接口最后一次请求体里字段的文本化值（数组/对象转 JSON）
last_body_json() {
  local path="${1#/}" field="$2"
  [ -f "$LOG" ] || { echo ""; return; }
  jq -c --arg p "$path" --arg f "$field" \
    "select(.path == (\"/\" + \$p)) | .body.${field} // empty" "$LOG" 2>/dev/null | tail -1
}

printf 'user: 我们决定用 pnpm 替代 npm。\nassistant: 好的。\n' > "$TRANSCRIPT"
printf '%s\n' \
  '{"type":"user","message":{"role":"user","content":"继续"}}' \
  '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"最终结论：数据库采用 PostgreSQL。"}]}}' \
  > "$STOP_TRANSCRIPT"

echo "=== 1) PreCompact：distill → absorb（跨宿主会话交接池） ==="
start_mock distill
OUT="$(printf '{"hook_event_name":"PreCompact","session_id":"sess-c1","transcript_path":"%s"}' "$TRANSCRIPT" \
  | LRC_BASE="$BASE" LRC_PROJECT=demo bash "$HOOK_DIR/pre-compact.sh" 2>&1)"
echo "  输出: $OUT"
check "输出含 [归档]" "$(printf '%s' "$OUT" | grep -q '\[归档\]' && echo 1 || echo 0)" "$OUT"
check "归档行使用 absorb 实际写入数" "$(printf '%s' "$OUT" | grep -q '已沉淀 3 条' && echo 1 || echo 0)" "$OUT"
check "调用了 distill" "$([ "$(count_calls /v1/context/distill)" -ge 1 ] && echo 1 || echo 0)"
check "调用了 absorb" "$([ "$(count_calls /v1/context/absorb)" -ge 1 ] && echo 1 || echo 0)" \
  "absorb=$(count_calls /v1/context/absorb)"
check "主路径不调用 migrate" "$([ "$(count_calls /v1/context/migrate)" -eq 0 ] && echo 1 || echo 0)"
check "distill 请求带 project=demo" \
  "$([ "$(last_body_field /v1/context/distill project)" = "demo" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/distill project)"
check "absorb 请求带 project=demo" \
  "$([ "$(last_body_field /v1/context/absorb project)" = "demo" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb project)"
check "absorb 请求带 host=claude-code" \
  "$([ "$(last_body_field /v1/context/absorb host)" = "claude-code" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb host)"
check "absorb 请求带 session_id=sess-c1" \
  "$([ "$(last_body_field /v1/context/absorb session_id)" = "sess-c1" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb session_id)"
check "absorb 请求带 max_items=40" \
  "$([ "$(last_body_field /v1/context/absorb max_items)" = "40" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb max_items)"
check "absorb items[0] 决策类型" \
  "$([ "$(last_body_field /v1/context/absorb 'items[0].type')" = "decision" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb 'items[0].type')"
check "absorb items[1] 约束类型按 tags 还原" \
  "$([ "$(last_body_field /v1/context/absorb 'items[1].type')" = "constraint" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb 'items[1].type')"
check "absorb items[2] 结论类型按 tags 还原" \
  "$([ "$(last_body_field /v1/context/absorb 'items[2].type')" = "conclusion" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb 'items[2].type')"
check "absorb 正文剥离 [决策] 前缀" \
  "$([ "$(last_body_field /v1/context/absorb 'items[0].content')" = "用 pnpm 替代 npm" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb 'items[0].content')"
check "absorb 正文剥离 [约束] 前缀" \
  "$([ "$(last_body_field /v1/context/absorb 'items[1].content')" = "不要提交 secrets" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb 'items[1].content')"
check "absorb 正文剥离 [结论] 前缀" \
  "$([ "$(last_body_field /v1/context/absorb 'items[2].content')" = "健康评分修复在 3ae886a" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb 'items[2].content')"

echo "=== 1b) 空 items：不调用 absorb/migrate ==="
start_mock empty
OUT="$(printf '{"hook_event_name":"PreCompact","session_id":"sess-empty-items","transcript_path":"%s"}' "$TRANSCRIPT" \
  | LRC_BASE="$BASE" LRC_PROJECT=demo bash "$HOOK_DIR/pre-compact.sh" 2>&1)"
echo "  输出: $OUT"
check "空 items 输出含 [归档]" "$(printf '%s' "$OUT" | grep -q '\[归档\]' && echo 1 || echo 0)" "$OUT"
check "空 items 提示未提炼" "$(printf '%s' "$OUT" | grep -q '未提炼出可沉淀结论' && echo 1 || echo 0)" "$OUT"
check "空 items 不调用 absorb" "$([ "$(count_calls /v1/context/absorb)" -eq 0 ] && echo 1 || echo 0)"
check "空 items 不调用 migrate" "$([ "$(count_calls /v1/context/migrate)" -eq 0 ] && echo 1 || echo 0)"

echo "=== 1c) absorb 404（旧版 sidecar）：退回 migrate ==="
export MOCK_ABSORB_404=1
start_mock distill
OUT="$(printf '{"hook_event_name":"PreCompact","session_id":"sess-old-sidecar","transcript_path":"%s"}' "$TRANSCRIPT" \
  | LRC_BASE="$BASE" LRC_PROJECT=demo bash "$HOOK_DIR/pre-compact.sh" 2>&1)"
unset MOCK_ABSORB_404
echo "  输出: $OUT"
check "旧版 sidecar 输出含 [归档]" "$(printf '%s' "$OUT" | grep -q '\[归档\]' && echo 1 || echo 0)" "$OUT"
check "旧版 sidecar 退回 migrate" "$(printf '%s' "$OUT" | grep -q '已迁移 3 条' && echo 1 || echo 0)" "$OUT"
check "旧版 sidecar 先尝试 absorb" "$([ "$(count_calls /v1/context/absorb)" -ge 1 ] && echo 1 || echo 0)"
check "旧版 sidecar 调用 migrate" "$([ "$(count_calls /v1/context/migrate)" -ge 1 ] && echo 1 || echo 0)"

echo "=== 2) 降级路径：distill 返回 404 ==="
start_mock fallback
OUT="$(printf '{"hook_event_name":"PreCompact","session_id":"sess-c1","transcript_path":"%s"}' "$TRANSCRIPT" \
  | LRC_BASE="$BASE" LRC_PROJECT=demo bash "$HOOK_DIR/pre-compact.sh" 2>&1)"
echo "  输出: $OUT"
check "输出含 [归档]" "$(printf '%s' "$OUT" | grep -q '\[归档\]' && echo 1 || echo 0)" "$OUT"
check "降级时调用 remember" "$([ "$(count_calls /v1/memories/remember)" -ge 1 ] && echo 1 || echo 0)"
check "降级时不调用 absorb/migrate" \
  "$([ "$(count_calls /v1/context/absorb)" -eq 0 ] && [ "$(count_calls /v1/context/migrate)" -eq 0 ] && echo 1 || echo 0)"

echo "=== 3) 无 transcript：应跳过且不报错 ==="
OUT="$(printf '{}' | LRC_BASE="$BASE" LRC_PROJECT=demo bash "$HOOK_DIR/pre-compact.sh" 2>&1)"
RC=$?
check "退出码 0" "$([ "$RC" -eq 0 ] && echo 1 || echo 0)" "rc=$RC"
check "提示跳过" "$(printf '%s' "$OUT" | grep -q '跳过' && echo 1 || echo 0)" "$OUT"

echo "=== 4) 服务不可达：应降级不崩溃 ==="
OUT="$(printf '{"transcript_path":"%s"}' "$TRANSCRIPT" \
  | LRC_BASE=http://127.0.0.1:1 LRC_PROJECT=demo bash "$HOOK_DIR/pre-compact.sh" 2>&1)"
RC=$?
check "退出码 0" "$([ "$RC" -eq 0 ] && echo 1 || echo 0)" "rc=$RC"
check "有失败提示" "$(printf '%s' "$OUT" | grep -q '未迁移\|失败' && echo 1 || echo 0)" "$OUT"

echo "=== 5) SessionStart：普通启动注入全局索引 ==="
start_mock distill
OUT="$(printf '{"hook_event_name":"SessionStart","session_id":"sess-new","source":"startup"}' \
  | LRC_BASE="$BASE" LRC_PROJECT=demo bash "$HOOK_DIR/session-start.sh" 2>&1)"
echo "  输出: $OUT"
check "输出含记忆索引" "$(printf '%s' "$OUT" | grep -q 'LRC 记忆索引' && echo 1 || echo 0)" "$OUT"
check "输出含条目" "$(printf '%s' "$OUT" | grep -q 'RwLock' && echo 1 || echo 0)" "$OUT"
check "普通启动不调用 handoff" "$([ "$(count_calls /v1/context/handoff)" -eq 0 ] && echo 1 || echo 0)"

echo "=== 6) SessionStart(compact)：注入本会话交接卡 ==="
OUT="$(printf '{"hook_event_name":"SessionStart","session_id":"sess-c1","source":"compact"}' \
  | LRC_BASE="$BASE" LRC_PROJECT=demo bash "$HOOK_DIR/session-start.sh" 2>&1)"
echo "  输出: $OUT"
check "输出含交接卡标题" \
  "$(printf '%s' "$OUT" | grep -q 'LRC 交接卡 · 上下文压缩后恢复 · 本会话结论 1 条' && echo 1 || echo 0)" "$OUT"
check "交接卡含结论条目" "$(printf '%s' "$OUT" | grep -q '用 pnpm 替代 npm' && echo 1 || echo 0)" "$OUT"
check "不含全局索引（被交接卡替代）" \
  "$(printf '%s' "$OUT" | grep -q 'LRC 记忆索引' && echo 0 || echo 1)" "$OUT"
check "调用 handoff 并带 session_id" \
  "$([ "$(last_body_field /v1/context/handoff session_id)" = "sess-c1" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/handoff session_id)"
check "handoff 请求带 variant=上下文压缩后恢复" \
  "$([ "$(last_body_field /v1/context/handoff variant)" = "上下文压缩后恢复" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/handoff variant)"
check "handoff 请求带 max_chars=800" \
  "$([ "$(last_body_field /v1/context/handoff max_chars)" = "800" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/handoff max_chars)"

echo "=== 7) SessionStart(compact) 空卡：回退全局索引 ==="
OUT="$(printf '{"hook_event_name":"SessionStart","session_id":"sess-empty","source":"compact"}' \
  | LRC_BASE="$BASE" LRC_PROJECT=demo bash "$HOOK_DIR/session-start.sh" 2>&1)"
echo "  输出: $OUT"
check "空卡回退记忆索引" "$(printf '%s' "$OUT" | grep -q 'LRC 记忆索引' && echo 1 || echo 0)" "$OUT"

echo "=== 8) Stop：absorb WAL（stdout 为空） ==="
OUT="$(printf '{"hook_event_name":"Stop","session_id":"sess-stop","last_assistant_message":"完成。\\n[LRC]\\n- decision: 用 pnpm"}' \
  | LRC_BASE="$BASE" LRC_PROJECT=demo bash "$HOOK_DIR/stop.sh" 2>&1)"
check "Stop stdout 为空" "$([ -z "$OUT" ] && echo 1 || echo 0)" "$OUT"
check "Stop 调用 absorb" "$([ "$(count_calls /v1/context/absorb)" -ge 1 ] && echo 1 || echo 0)"
check "Stop absorb 带 session_id=sess-stop" \
  "$([ "$(last_body_field /v1/context/absorb session_id)" = "sess-stop" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb session_id)"
check "Stop absorb 带 host=claude-code" \
  "$([ "$(last_body_field /v1/context/absorb host)" = "claude-code" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb host)"
check "Stop absorb 带 text 内容" \
  "$(last_body_field /v1/context/absorb text | grep -q '用 pnpm' && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb text)"

echo "=== 9) Stop：无 last_assistant_message 时从 transcript 提取 ==="
OUT="$(printf '{"hook_event_name":"Stop","session_id":"sess-stop2","transcript_path":"%s"}' "$STOP_TRANSCRIPT" \
  | LRC_BASE="$BASE" LRC_PROJECT=demo bash "$HOOK_DIR/stop.sh" 2>&1)"
check "transcript 兜底 stdout 为空" "$([ -z "$OUT" ] && echo 1 || echo 0)" "$OUT"
check "transcript 兜底写入最终结论" \
  "$(last_body_field /v1/context/absorb text | grep -q 'PostgreSQL' && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb text)"
check "transcript 兜底带 session_id=sess-stop2" \
  "$([ "$(last_body_field /v1/context/absorb session_id)" = "sess-stop2" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb session_id)"

echo "=== 9b) Stop：last_assistant_message 为空串时回退 transcript ==="
OUT="$(printf '{"hook_event_name":"Stop","session_id":"sess-stop3","last_assistant_message":"","transcript_path":"%s"}' "$STOP_TRANSCRIPT" \
  | LRC_BASE="$BASE" LRC_PROJECT=demo bash "$HOOK_DIR/stop.sh" 2>&1)"
check "空串兜底 stdout 为空" "$([ -z "$OUT" ] && echo 1 || echo 0)" "$OUT"
check "空串兜底写入最终结论" \
  "$(last_body_field /v1/context/absorb text | grep -q 'PostgreSQL' && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb text)"
check "空串兜底带 session_id=sess-stop3" \
  "$([ "$(last_body_field /v1/context/absorb session_id)" = "sess-stop3" ] && echo 1 || echo 0)" \
  "$(last_body_field /v1/context/absorb session_id)"

echo
echo "通过 $PASS 项，失败 $FAIL 项"
[ "$FAIL" -eq 0 ] || exit 1
