//! Trae 全局自动记忆钩子安装（v0.11.2）
//!
//! # 为什么需要本模块
//!
//! 桌面端此前只写「规则文件」：规则只能**建议** AI 去调用记忆工具，
//! 而真正让「每轮结论自动落库」发生的是宿主钩子。Trae 没有 PreCompact，
//! 正确接法是每轮结束的 `Stop` 钩子（WAL：先落库，压缩可以有损）。
//!
//! 本模块把三个 PowerShell 钩子写入 Trae 的全局钩子目录，并**幂等合并**
//! `hooks.json`：
//!   - 保留用户已有的其他钩子（probe / gate 等）；
//!   - 已存在 LRC 条目时更新为当前绝对路径（修复手工配置的相对路径）；
//!   - 写回前备份原配置（只备份一次，保留用户原始版本）；
//!   - 原子写（临时文件 + rename）并进程内串行化；
//!   - 任何失败只返回错误，由调用方告警，不阻断桌面端启动。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const SESSION_START: &str = include_str!("../../../integrations/hooks/trae/session-start.ps1");
const USER_PROMPT_SUBMIT: &str =
    include_str!("../../../integrations/hooks/trae/user-prompt-submit.ps1");
const STOP: &str = include_str!("../../../integrations/hooks/trae/stop.ps1");

/// 进程内串行锁：`start_sidecar` 与 `switch_project` 可能重叠触发。
static INSTALL_LOCK: Mutex<()> = Mutex::new(());

/// 安装结果（供日志与前端展示）。
#[derive(Debug, Clone)]
pub struct HookInstallReport {
    /// 本次是否改动了配置（false = 已是最新，幂等命中）。
    pub changed: bool,
    /// hooks.json 路径。
    pub hooks_path: PathBuf,
    /// 已写入的脚本路径。
    pub scripts: Vec<PathBuf>,
    /// 首次改动前的配置备份（已存在则不覆盖）。
    pub backup: Option<PathBuf>,
}

/// 安装/修复 Trae 全局自动记忆钩子。
///
/// `tool_id` 必须是 `"trae"` 或 `"trae-cn"`：两者全局目录不同
/// （`~/.trae` vs `~/.trae-cn`），混用会让钩子落在无人读取的目录。
pub fn install_trae_hooks(home: &Path, tool_id: &str) -> Result<HookInstallReport, String> {
    if !cfg!(windows) {
        return Err("Trae 钩子安装暂仅支持 Windows（脚本为 PowerShell）".to_string());
    }
    let dir_name = match tool_id {
        "trae" => ".trae",
        "trae-cn" => ".trae-cn",
        other => return Err(format!("不支持的 Trae 标识: {other}")),
    };

    let _guard = INSTALL_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let trae_dir = home.join(dir_name);
    let hooks_dir = trae_dir.join("hooks");
    std::fs::create_dir_all(&hooks_dir)
        .map_err(|e| format!("创建钩子目录失败: {} ({e})", hooks_dir.display()))?;

    let scripts = [
        ("lrc-session-start.ps1", SESSION_START),
        ("lrc-user-prompt-submit.ps1", USER_PROMPT_SUBMIT),
        ("lrc-stop.ps1", STOP),
    ];
    let mut script_paths = Vec::with_capacity(scripts.len());
    for (name, content) in scripts {
        let path = hooks_dir.join(name);
        write_ps1(&path, content)?;
        script_paths.push(path);
    }

    let hooks_path = trae_dir.join("hooks.json");
    let (mut cfg, existed) = read_config(&hooks_path)?;
    if !cfg.is_object() {
        return Err(format!(
            "{} 顶层不是 JSON 对象，拒绝覆盖（请手动检查）",
            hooks_path.display()
        ));
    }
    let before = cfg.clone();

    let hooks_dir_str = hooks_dir.to_string_lossy().replace('\\', "/");
    {
        let obj = cfg.as_object_mut().expect("上面已保证是对象");
        // 仅新建配置时补 Trae 的全局字段（本机 Trae 生成的 hooks.json 含此字段）；
        // 已有配置绝不注入未知顶层键，避免破坏用户原有钩子。
        if !existed {
            obj.insert("enabled_folders".to_string(), json!([hooks_dir_str]));
            obj.insert("version".to_string(), json!(1));
        }

        let hooks = obj.entry("hooks").or_insert_with(|| json!({}));
        if !hooks.is_object() {
            return Err(format!(
                "{} 的 hooks 字段不是对象，拒绝覆盖（请手动检查）",
                hooks_path.display()
            ));
        }
        let hooks_obj = hooks.as_object_mut().expect("上面已保证是对象");
        ensure_entry(
            hooks_obj,
            "SessionStart",
            "lrc-session-start.ps1",
            command_for(&script_paths[0]),
            15,
            None,
        )?;
        ensure_entry(
            hooks_obj,
            "UserPromptSubmit",
            "lrc-user-prompt-submit.ps1",
            command_for(&script_paths[1]),
            10,
            None,
        )?;
        ensure_entry(
            hooks_obj,
            "Stop",
            "lrc-stop.ps1",
            command_for(&script_paths[2]),
            8,
            Some(3),
        )?;
    }

    let changed = cfg != before;
    let backup = if existed && changed {
        let backup_path = hooks_path.with_extension("json.lrc-backup");
        // 只备份一次：保留用户**原始**（未含 LRC）的配置，避免被后续升级覆盖。
        if !backup_path.exists() {
            std::fs::copy(&hooks_path, &backup_path)
                .map_err(|e| format!("备份 hooks.json 失败: {} ({e})", backup_path.display()))?;
        }
        Some(backup_path)
    } else {
        None
    };

    if changed || !existed {
        let text = serde_json::to_string_pretty(&cfg)
            .map_err(|e| format!("序列化 hooks.json 失败: {e}"))?;
        write_atomic(&hooks_path, text.as_bytes())?;
        // 回读校验：写坏配置比不写更糟。
        let _: Value = serde_json::from_slice(
            &std::fs::read(&hooks_path).map_err(|e| format!("回读 hooks.json 失败: {e}"))?,
        )
        .map_err(|e| format!("hooks.json 写入后无法解析: {e}"))?;
    }

    Ok(HookInstallReport {
        changed: changed || !existed,
        hooks_path,
        scripts: script_paths,
        backup,
    })
}

fn read_config(path: &Path) -> Result<(Value, bool), String> {
    if !path.exists() {
        return Ok((json!({}), false));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| format!("读取 hooks.json 失败: {} ({e})", path.display()))?;
    // PowerShell 5.1 / 记事本会写 UTF-8 BOM；UTF-16 则明确报错（不静默覆盖）。
    let body = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        rest
    } else if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return Err(format!(
            "{} 是 UTF-16 编码，暂不支持；请另存为 UTF-8 后重试",
            path.display()
        ));
    } else {
        &bytes
    };
    let value: Value = serde_json::from_slice(body)
        .map_err(|e| format!("hooks.json 不是合法 JSON: {} ({e})", path.display()))?;
    Ok((value, true))
}

/// 原子写：同目录临时文件 + rename，避免 Trae 读到半个 JSON。
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("非法路径: {}", path.display()))?;
    let tmp = path.with_file_name(format!("{file_name}.lrc-tmp"));
    std::fs::write(&tmp, bytes).map_err(|e| format!("写入临时配置失败: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("替换 hooks.json 失败: {e}")
    })
}

/// 写 PowerShell 脚本：PS 5.1 需要 UTF-8 BOM，否则中文按 ANSI 解码会语法错误。
fn write_ps1(path: &Path, content: &str) -> Result<(), String> {
    let body = content.trim_start_matches('\u{feff}');
    let mut bytes = Vec::with_capacity(body.len() + 3);
    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bytes.extend_from_slice(body.as_bytes());
    std::fs::write(path, bytes).map_err(|e| format!("写入 {} 失败: {e}", path.display()))
}

fn command_for(script: &Path) -> String {
    let path = script.display();
    format!("powershell -NoProfile -ExecutionPolicy Bypass -File \"{path}\"")
}

/// 幂等写入：已有 LRC 条目则把命令更新为当前绝对路径（保留 timeout/loop_limit）。
fn ensure_entry(
    hooks_obj: &mut serde_json::Map<String, Value>,
    event: &str,
    needle: &str,
    command: String,
    timeout: u64,
    loop_limit: Option<u64>,
) -> Result<(), String> {
    let arr = hooks_obj.entry(event).or_insert_with(|| json!([]));
    if !arr.is_array() {
        return Err(format!("事件 {event} 不是数组，拒绝覆盖（请手动检查）"));
    }
    let entries = arr.as_array_mut().expect("上面已保证是数组");
    for entry in entries.iter_mut() {
        let Some(hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) else {
            continue;
        };
        for hook in hooks.iter_mut() {
            let is_lrc = hook
                .get("command")
                .and_then(Value::as_str)
                .map(|cmd| cmd.contains(needle))
                .unwrap_or(false);
            if is_lrc {
                // 修复手工配置的相对路径 / 旧安装路径。
                hook["command"] = json!(command);
                return Ok(());
            }
        }
    }
    let mut entry = json!({
        "hooks": [{
            "type": "command",
            "command": command,
            "timeout": timeout
        }]
    });
    if let Some(limit) = loop_limit {
        entry["loop_limit"] = json!(limit);
    }
    entries.push(entry);
    Ok(())
}

// 钩子安装仅支持 Windows（脚本为 PowerShell），非 Windows 平台调用会返回 Err，
// 因此测试也只在 Windows 上编译运行，避免 macOS/Linux CI 误报失败。
#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lrc-hooks-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    fn commands_of(cfg: &Value, event: &str) -> Vec<String> {
        cfg["hooks"][event]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .flat_map(|entry| {
                        entry
                            .get("hooks")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default()
                    })
                    .filter_map(|hook| {
                        hook.get("command")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 启动本机临时 mock LRC（127.0.0.1 随机端口）：
    /// `/v1/context/handoff` 校验请求契约（session_id / variant / max_chars / max_items 均存在），
    /// 合法时把 `__SESSION__` / `__VARIANT__` / `__FOOTER__` 替换为请求值；
    /// 其余（含 `/v1/memories/recent`）返回 recent_body。捕获全部原始请求供断言。
    /// 仅用于隔离测试，不触碰用户真实 LRC 或 3099/3111 端口。
    fn start_mock_lrc(
        handoff_body: &str,
        recent_body: &str,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        std::thread::JoinHandle<()>,
    ) {
        use std::io::Write as _;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("绑定 mock LRC 端口");
        let port = listener.local_addr().expect("读取 mock 端口").port();
        let handoff = handoff_body.to_string();
        let recent = recent_body.to_string();
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let requests_for_thread = std::sync::Arc::clone(&requests);
        let handle = std::thread::spawn(move || {
            for _ in 0..32 {
                let (mut stream, _) = match listener.accept() {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
                let mut buf: Vec<u8> = Vec::new();
                let mut sent_continue = false;
                loop {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head_end = pos + 4;
                        let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                        let lower_head = head.to_ascii_lowercase();
                        if !sent_continue && lower_head.contains("expect: 100-continue") {
                            let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                            let _ = stream.flush();
                            sent_continue = true;
                        }
                        let content_len = head
                            .lines()
                            .find_map(|line| {
                                let lower = line.to_ascii_lowercase();
                                lower
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if buf.len() >= head_end + content_len {
                            break;
                        }
                    }
                    let mut chunk = [0u8; 4096];
                    match std::io::Read::read(&mut stream, &mut chunk) {
                        Ok(0) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        Err(_) => break,
                    }
                }
                let raw_req = String::from_utf8_lossy(&buf).to_string();
                requests_for_thread
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(raw_req.clone());
                let req_line = raw_req.lines().next().unwrap_or("");
                let path = req_line.split_whitespace().nth(1).unwrap_or("");
                let req_body = raw_req.split("\r\n\r\n").nth(1).unwrap_or("");
                let mut handoff_resp = handoff.clone();
                let mut valid_handoff_request = true;
                if path.starts_with("/v1/context/handoff") {
                    let parsed: Value = serde_json::from_str(req_body).unwrap_or(Value::Null);
                    let sid = parsed
                        .get("session_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let variant = parsed
                        .get("variant")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let max_chars = parsed.get("max_chars").and_then(|v| v.as_u64());
                    let max_items = parsed.get("max_items").and_then(|v| v.as_u64());
                    if sid.is_empty()
                        || variant.is_empty()
                        || max_chars.is_none()
                        || max_items.is_none()
                    {
                        valid_handoff_request = false;
                    } else {
                        let footer = if variant.contains("自动压缩") {
                            "—— 若本轮对话已被自动压缩，以上为已沉淀结论；丢失细节先 recall。"
                        } else {
                            "—— 以上为本会话已沉淀结论；丢失细节先 recall，继续前先写 [LRC]/remember。"
                        };
                        handoff_resp = handoff_resp
                            .replace("__SESSION__", sid)
                            .replace("__VARIANT__", variant)
                            .replace("__FOOTER__", footer);
                    }
                }
                let body: &str = if path.starts_with("/v1/context/handoff") {
                    if valid_handoff_request {
                        handoff_resp.as_str()
                    } else {
                        r#"{"text":"","count":0,"truncated":false}"#
                    }
                } else {
                    recent.as_str()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{port}"), requests, handle)
    }

    /// mock 交接卡响应模板：服务端过滤/去重/预算逻辑由 Rust 单测覆盖，
    /// 这里只验证 Trae 钩子把请求参数传对并把返回 text 原样注入。
    const MOCK_HANDOFF_BODY: &str = r#"{
      "session_id": "__SESSION__",
      "variant": "__VARIANT__",
      "text": "【LRC 交接卡 · __VARIANT__ · 本会话结论 3 条】\n- [决策] 采用 RwLock 读并发优先\n- [约束] 不要提交 secrets\n- [结论] 健康评分修复在 3ae886a\n__FOOTER__",
      "count": 3,
      "truncated": false,
      "items": []
    }"#;

    const MOCK_EMPTY_HANDOFF_BODY: &str = r#"{
      "session_id": "__SESSION__",
      "variant": "__VARIANT__",
      "text": "",
      "count": 0,
      "truncated": false,
      "items": []
    }"#;

    const MOCK_RECENT_BODY: &str = r#"{
      "memories": [
        {"id":"r1","memory_type":"fact","content_preview":"重复的记忆摘要"},
        {"id":"r2","memory_type":"fact","content_preview":"重复的记忆摘要"},
        {"id":"r3","memory_type":"decision","content_preview":"唯一的决策摘要甲"},
        {"id":"r4","memory_type":"preference","content_preview":"偏好摘要乙"},
        {"id":"r5","memory_type":"fact","content_preview":"事实摘要丙"},
        {"id":"r6","memory_type":"code_context","content_preview":"代码位置丁"},
        {"id":"r7","memory_type":"fact","content_preview":"事实摘要戊"},
        {"id":"r8","memory_type":"preference","content_preview":"偏好摘要己"},
        {"id":"r9","memory_type":"fact","content_preview":"事实摘要庚"},
        {"id":"r10","memory_type":"fact","content_preview":"事实摘要辛"},
        {"id":"r11","memory_type":"fact","content_preview":"事实摘要壬"},
        {"id":"r12","memory_type":"fact","content_preview":"事实摘要癸"},
        {"id":"r13","memory_type":"fact","content_preview":"补充事实摘要子用于预算测试"},
        {"id":"r14","memory_type":"fact","content_preview":"补充事实摘要丑用于预算测试"},
        {"id":"r15","memory_type":"fact","content_preview":"补充事实摘要寅用于预算测试"},
        {"id":"r16","memory_type":"fact","content_preview":"补充事实摘要卯用于预算测试"},
        {"id":"r17","memory_type":"fact","content_preview":"补充事实摘要辰用于预算测试"},
        {"id":"r18","memory_type":"fact","content_preview":"补充事实摘要巳用于预算测试"}
      ],
      "total": 18
    }"#;

    #[test]
    fn embedded_user_prompt_submit_contains_long_session_governance() {
        assert!(
            USER_PROMPT_SUBMIT.contains("LRC_GOVERNANCE_TURNS"),
            "模板缺少长会话治理轮次开关"
        );
        assert!(
            USER_PROMPT_SUBMIT.contains("pending_after_compact"),
            "模板缺少上下文压缩后的恢复状态"
        );
        assert!(
            USER_PROMPT_SUBMIT.contains("上下文压缩后恢复"),
            "模板缺少压缩后恢复提示"
        );
        assert!(
            USER_PROMPT_SUBMIT.contains("「压缩」按钮") && USER_PROMPT_SUBMIT.contains("TRAE CLI"),
            "模板缺少 Trae 官方压缩入口 / CLI 边界说明"
        );
        assert!(
            USER_PROMPT_SUBMIT.contains("compress_context 不会压缩 Trae 对话框历史"),
            "模板缺少 compress_context 边界说明"
        );
        assert!(
            USER_PROMPT_SUBMIT.contains("LRC_INJECT_MAX_CHARS")
                && USER_PROMPT_SUBMIT.contains("LRC_HANDOFF_MAX_CHARS")
                && USER_PROMPT_SUBMIT.contains("LRC_HANDOFF_FALLBACK"),
            "模板缺少注入预算 / 交接卡开关"
        );
        assert!(
            USER_PROMPT_SUBMIT.contains("交接卡") && USER_PROMPT_SUBMIT.contains("自动压缩兜底"),
            "模板缺少结构化交接卡与自动压缩兜底"
        );
        assert!(
            USER_PROMPT_SUBMIT.contains("/v1/context/handoff"),
            "模板应走统一 /v1/context/handoff 交接卡接口"
        );
        assert!(
            SESSION_START.contains("LRC_INJECT_MAX_CHARS")
                && SESSION_START.contains("去重"),
            "SessionStart 模板缺少注入预算 / 去重"
        );
    }

    /// 行为级回归：上下文压缩前后状态机（周期提醒、IDE 压缩按钮发出的 `/compact ` 载荷静默 + 置 pending、
    /// 下一条强制恢复、自定义 agent 的 /compact 不置 pending、结构化 slash_command compact 兼容）。
    /// 使用隔离的 TEMP 与不监听端口 39999，不触碰用户本地 LRC 数据或保留端口。
    #[test]
    fn user_prompt_submit_governance_state_machine_works() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let home = temp_home("governance-behavior");
        let script = home.join("lrc-user-prompt-submit.ps1");
        write_ps1(&script, USER_PROMPT_SUBMIT).expect("写入钩子模板");

        let run = |payload: &str| -> String {
            let mut child = Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                    script.to_str().expect("脚本路径"),
                ])
                .env("TEMP", &home)
                .env("TMP", &home)
                .env("LRC_BASE", "http://127.0.0.1:39999")
                .env("LRC_PROJECT", "govtest")
                .env("LRC_ALWAYS_REMIND", "1")
                .env("LRC_GOVERNANCE_TURNS", "2")
                .env_remove("LRC_PROMPT")
                .env_remove("LRC_TOKEN")
                .env_remove("LRC_HOOK_LOG")
                .env_remove("TRAE_PROJECT_DIR")
                .env_remove("CLAUDE_PROJECT_DIR")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("启动 powershell");
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(payload.as_bytes())
                .expect("写 stdin");
            let out = child.wait_with_output().expect("等待钩子退出");
            assert!(
                out.status.success(),
                "钩子应始终 exit 0: status={:?} stderr={}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        let sid = "rust-governance-behavior";
        let p1 = format!(r#"{{"prompt":"normal task","session_id":"{sid}"}}"#);
        let out1 = run(&p1);
        assert!(
            out1.contains("先 recall") && !out1.contains("【LRC 会话治理】"),
            "第 1 轮不应触发治理提醒: {out1}"
        );

        let out2 = run(&p1);
        assert!(
            out2.contains("【LRC 会话治理】") && out2.contains("2 轮"),
            "第 2 轮应触发治理提醒: {out2}"
        );
        assert!(
            out2.contains("「压缩」按钮") && out2.contains("TRAE CLI"),
            "治理提醒应指向官方上下文使用率「压缩」按钮并说明 /compact 的入口边界: {out2}"
        );

        let compact = format!(
            r#"{{"session_id":"{sid}","query":[{{"type":"slash_command","data":{{"id":"compact","command":"compact","command_type":"action"}}}}]}}"#
        );
        let out_compact = run(&compact);
        assert!(
            out_compact.trim().is_empty(),
            "结构化 slash_command compact query 应静默只记状态: {out_compact:?}"
        );

        let cont = format!(r#"{{"prompt":"continue","session_id":"{sid}"}}"#);
        let out3 = run(&cont);
        assert!(
            out3.contains("上下文压缩后恢复"),
            "压缩后第一条正常 prompt 应输出恢复提示: {out3}"
        );
        let out4 = run(&cont);
        assert!(
            !out4.contains("上下文压缩后恢复") && out4.contains("先 recall"),
            "恢复提示只能消费一次，后续回到常规提醒: {out4}"
        );

        // 实测（2026-12-19）：IDE「压缩」按钮发出的 UserPromptSubmit 载荷是 prompt="/compact "（尾随空格、
        // 无 query 字段）+ agent_type=solo_agent，随后执行 CompactFake；钩子应静默置 pending。
        let sid_text = "rust-governance-text";
        let text_compact = format!(
            r#"{{"prompt":"/compact ","session_id":"{sid_text}","agent_type":"solo_agent"}}"#
        );
        let out_text = run(&text_compact);
        assert!(
            out_text.trim().is_empty(),
            "内置 Agent 的 /compact 压缩消息应静默只记状态: {out_text:?}"
        );
        let out_after_text = run(&format!(
            r#"{{"prompt":"continue","session_id":"{sid_text}","agent_type":"solo_agent"}}"#
        ));
        assert!(
            out_after_text.contains("上下文压缩后恢复"),
            "压缩按钮 /compact 消息后下一轮应输出恢复提示: {out_after_text}"
        );

        // 自定义 agent 不支持 IDE 手动压缩：/compact 不置 pending，仍按普通提醒处理。
        let sid_custom = "rust-governance-custom";
        let custom_compact = format!(
            r#"{{"prompt":"/compact ","session_id":"{sid_custom}","agent_type":"custom"}}"#
        );
        let out_custom = run(&custom_compact);
        assert!(
            !out_custom.trim().is_empty() && out_custom.contains("先 recall"),
            "自定义 agent 的 /compact 不应被当作压缩消息: {out_custom:?}"
        );
        let out_after_custom = run(&format!(
            r#"{{"prompt":"continue","session_id":"{sid_custom}","agent_type":"custom"}}"#
        ));
        assert!(
            !out_after_custom.contains("上下文压缩后恢复"),
            "自定义 agent 的 /compact 不应产生压缩后恢复提示: {out_after_custom}"
        );

        // 自定义 agent 的结构化 slash_command compact query 同样不置 pending（统一内置 Agent 门禁）。
        let sid_custom_q = "rust-governance-custom-query";
        let custom_query = format!(
            r#"{{"session_id":"{sid_custom_q}","agent_type":"custom","query":[{{"type":"slash_command","data":{{"id":"compact","command":"compact","command_type":"action"}}}}]}}"#
        );
        let out_custom_q = run(&custom_query);
        assert!(
            out_custom_q.contains("先 recall") && !out_custom_q.contains("上下文压缩后恢复"),
            "自定义 agent 的结构化 compact query 不应静默置 pending: {out_custom_q:?}"
        );
        let out_after_custom_q = run(&format!(
            r#"{{"prompt":"continue","session_id":"{sid_custom_q}","agent_type":"custom"}}"#
        ));
        assert!(
            !out_after_custom_q.contains("上下文压缩后恢复"),
            "自定义 agent 的结构化 query 不应产生压缩后恢复提示: {out_after_custom_q}"
        );

        // agent_type 缺省（未提供）时按内置 Agent 处理：/compact 文本仍应置 pending 并可恢复。
        let sid_default = "rust-governance-default-agent";
        let default_compact = format!(r#"{{"prompt":"/compact ","session_id":"{sid_default}"}}"#);
        let out_default = run(&default_compact);
        assert!(
            out_default.trim().is_empty(),
            "agent_type 缺省的 /compact 应静默置 pending: {out_default:?}"
        );
        let out_after_default = run(&format!(
            r#"{{"prompt":"continue","session_id":"{sid_default}"}}"#
        ));
        assert!(
            out_after_default.contains("上下文压缩后恢复"),
            "agent_type 缺省的 /compact 后下一轮应恢复: {out_after_default}"
        );

        // action slash_command 兜底（无顶层 query 字段、仅原始 JSON 带 action + compact）。
        let sid3 = "rust-governance-fallback";
        let fallback = format!(
            r#"{{"session_id":"{sid3}","type":"slash_command","data":{{"id":"compact","command":"compact","command_type":"action"}}}}"#
        );
        let out_fallback = run(&fallback);
        assert!(
            out_fallback.trim().is_empty(),
            "slash_command compact action 兜底应静默: {out_fallback:?}"
        );
        let cont3 = format!(r#"{{"prompt":"continue","session_id":"{sid3}"}}"#);
        let out6 = run(&cont3);
        assert!(
            out6.contains("上下文压缩后恢复"),
            "slash_command compact action 后下一轮应恢复: {out6}"
        );

        // query 数组结构（prompt 为空）也应识别并静默置 pending。
        let sid2 = "rust-governance-slash";
        let slash = format!(
            r#"{{"prompt":"","session_id":"{sid2}","query":[{{"type":"slash_command","data":{{"command":"compact"}}}}]}}"#
        );
        let out_slash = run(&slash);
        assert!(
            out_slash.trim().is_empty(),
            "query slash_command compact 应静默: {out_slash:?}"
        );
        let cont2 = format!(r#"{{"prompt":"continue","session_id":"{sid2}"}}"#);
        let out5 = run(&cont2);
        assert!(
            out5.contains("上下文压缩后恢复"),
            "slash_command compact 后下一轮应恢复: {out5}"
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    /// 行为级回归：Trae 钩子走统一 `/v1/context/handoff` 接口（传 session_id/variant/max_chars/max_items）、
    /// 压缩后恢复替代全局索引、正常轮次自动压缩兜底卡、LRC_HANDOFF_FALLBACK=0 关闭。
    /// 服务端过滤/去重/预算逻辑由 `context_handoff` 与 `/v1/context/handoff` 的 Rust 单测覆盖。
    #[test]
    fn user_prompt_submit_handoff_card_budget_and_fallback_works() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let home = temp_home("handoff-card");
        let script = home.join("lrc-user-prompt-submit.ps1");
        write_ps1(&script, USER_PROMPT_SUBMIT).expect("写入钩子模板");
        let (base, requests, _mock) = start_mock_lrc(MOCK_HANDOFF_BODY, MOCK_RECENT_BODY);

        let run = |payload: &str, max_handoff: &str, fallback: &str| -> String {
            let mut child = Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                    script.to_str().expect("脚本路径"),
                ])
                .env("TEMP", &home)
                .env("TMP", &home)
                .env("LRC_BASE", &base)
                .env("LRC_PROJECT", "govtest")
                .env("LRC_ALWAYS_REMIND", "1")
                .env("LRC_GOVERNANCE_TURNS", "2")
                .env("LRC_INJECT_MAX_CHARS", "300")
                .env("LRC_HANDOFF_MAX_CHARS", max_handoff)
                .env("LRC_HANDOFF_FALLBACK", fallback)
                .env_remove("LRC_PROMPT")
                .env_remove("LRC_TOKEN")
                .env_remove("LRC_HOOK_LOG")
                .env_remove("TRAE_PROJECT_DIR")
                .env_remove("CLAUDE_PROJECT_DIR")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("启动 powershell");
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(payload.as_bytes())
                .expect("写 stdin");
            let out = child.wait_with_output().expect("等待钩子退出");
            assert!(
                out.status.success(),
                "钩子应始终 exit 0: status={:?} stderr={}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        // 1) 压缩后恢复：交接卡替代全局索引，去重且受预算限制。
        let sid = "rust-handoff-post-compact";
        let compact = format!(
            r#"{{"prompt":"/compact ","session_id":"{sid}","agent_type":"solo_agent"}}"#
        );
        assert!(
            run(&compact, "300", "1").trim().is_empty(),
            "压缩消息应静默只记状态"
        );
        let out = run(
            &format!(r#"{{"prompt":"continue","session_id":"{sid}","agent_type":"solo_agent"}}"#),
            "300",
            "1",
        );
        assert!(
            out.contains("【LRC 交接卡 · 上下文压缩后恢复 · 本会话结论"),
            "压缩后应输出结构化交接卡: {out}"
        );
        assert!(
            out.contains("[决策] 采用 RwLock 读并发优先")
                && out.contains("[约束] 不要提交 secrets")
                && out.contains("[结论] 健康评分修复在 3ae886a"),
            "交接卡应带类型标签并保留最新结论: {out}"
        );
        assert!(
            out.contains("以上为本会话已沉淀结论"),
            "恢复卡应带恢复脚注: {out}"
        );
        assert!(
            !out.contains("【LRC 记忆索引"),
            "有交接卡时不应再注入全局索引: {out}"
        );
        {
            let reqs = requests.lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                reqs.iter().any(|r| r.starts_with("POST /v1/context/handoff ")
                    && r.contains("\"session_id\":\"rust-handoff-post-compact\"")
                    && r.contains("\"variant\":\"上下文压缩后恢复\"")
                    && r.contains("\"max_chars\":300")
                    && r.contains("\"max_items\":12")),
                "交接卡请求应符合 /v1/context/handoff 契约（session_id/variant/max_chars/max_items）: {reqs:?}"
            );
        }

        // 2) 正常轮次兜底卡：turn=1 不注入，turn=2 注入；LRC_HANDOFF_FALLBACK=0 关闭。
        let sid2 = "rust-handoff-fallback";
        let normal1 = format!(
            r#"{{"prompt":"normal task","session_id":"{sid2}","agent_type":"solo_agent"}}"#
        );
        let out1 = run(&normal1, "300", "1");
        assert!(
            !out1.contains("【LRC 交接卡"),
            "第 1 轮不应注入自动压缩兜底卡: {out1}"
        );
        let out2 = run(&normal1, "300", "1");
        assert!(
            out2.contains("【LRC 交接卡 · 自动压缩兜底 · 本会话结论"),
            "第 2 轮应注入自动压缩兜底卡: {out2}"
        );
        assert!(
            out2.contains("若本轮对话已被自动压缩"),
            "兜底卡应说明自动压缩场景: {out2}"
        );
        assert!(
            out2.contains("【LRC 会话治理】"),
            "第 2 轮应仍注入周期提醒: {out2}"
        );
        {
            let reqs = requests.lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                reqs.iter().any(|r| r.starts_with("POST /v1/context/handoff ")
                    && r.contains("\"session_id\":\"rust-handoff-fallback\"")
                    && r.contains("\"variant\":\"自动压缩兜底\"")
                    && r.contains("\"max_chars\":300")
                    && r.contains("\"max_items\":6")),
                "兜底卡请求应带 variant=自动压缩兜底、max_chars=300、max_items=6: {reqs:?}"
            );
        }

        let sid_off = "rust-handoff-fallback-off";
        let off_payload = format!(
            r#"{{"prompt":"normal task","session_id":"{sid_off}","agent_type":"solo_agent"}}"#
        );
        let _ = run(&off_payload, "300", "0");
        let out_off = run(&off_payload, "300", "0");
        assert!(
            !out_off.contains("【LRC 交接卡"),
            "LRC_HANDOFF_FALLBACK=0 应关闭兜底卡: {out_off}"
        );
        assert!(
            out_off.contains("【LRC 会话治理】"),
            "关闭兜底卡不应影响周期提醒: {out_off}"
        );

        // 3) 关键词召回：全局索引去重 + 受 LRC_INJECT_MAX_CHARS 预算限制 + 截断提示。
        let sid_index = "rust-handoff-index-budget";
        let index_payload = format!(
            r#"{{"prompt":"上次的决定是什么","session_id":"{sid_index}","agent_type":"solo_agent"}}"#
        );
        let out_index = run(&index_payload, "300", "0");
        let index_block = out_index
            .split("【LRC 强制】")
            .next()
            .unwrap_or("")
            .trim();
        assert!(
            index_block.starts_with("【LRC 记忆索引 · 项目 govtest"),
            "应输出记忆索引块: {out_index}"
        );
        assert_eq!(
            out_index.matches("重复的记忆摘要").count(),
            1,
            "记忆索引应去重: {out_index}"
        );
        assert!(
            index_block.contains("已按注入预算截断"),
            "索引超预算时应标注截断: {index_block}"
        );
        let index_len = index_block.chars().filter(|c| *c != '\r').count();
        assert!(
            index_len <= 300,
            "索引块应受 LRC_INJECT_MAX_CHARS 限制: len={index_len} block={index_block}"
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    /// 行为级回归：压缩后交接卡为空（无会话记忆/服务返回空）时回退全局索引 + 通用恢复提示。
    #[test]
    fn user_prompt_submit_handoff_empty_falls_back_to_index() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let home = temp_home("handoff-empty");
        let script = home.join("lrc-user-prompt-submit.ps1");
        write_ps1(&script, USER_PROMPT_SUBMIT).expect("写入钩子模板");
        let (base, requests, _mock) = start_mock_lrc(MOCK_EMPTY_HANDOFF_BODY, MOCK_RECENT_BODY);

        let run = |payload: &str| -> String {
            let mut child = Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                    script.to_str().expect("脚本路径"),
                ])
                .env("TEMP", &home)
                .env("TMP", &home)
                .env("LRC_BASE", &base)
                .env("LRC_PROJECT", "govtest")
                .env("LRC_ALWAYS_REMIND", "1")
                .env("LRC_GOVERNANCE_TURNS", "2")
                .env("LRC_INJECT_MAX_CHARS", "300")
                .env("LRC_HANDOFF_MAX_CHARS", "300")
                .env("LRC_HANDOFF_FALLBACK", "0")
                .env_remove("LRC_PROMPT")
                .env_remove("LRC_TOKEN")
                .env_remove("LRC_HOOK_LOG")
                .env_remove("TRAE_PROJECT_DIR")
                .env_remove("CLAUDE_PROJECT_DIR")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("启动 powershell");
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(payload.as_bytes())
                .expect("写 stdin");
            let out = child.wait_with_output().expect("等待钩子退出");
            assert!(out.status.success(), "stderr={}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        let sid = "rust-handoff-empty-fallback";
        let compact = format!(
            r#"{{"prompt":"/compact ","session_id":"{sid}","agent_type":"solo_agent"}}"#
        );
        assert!(run(&compact).trim().is_empty());
        let out = run(
            &format!(r#"{{"prompt":"continue","session_id":"{sid}","agent_type":"solo_agent"}}"#),
        );
        assert!(
            !out.contains("【LRC 交接卡"),
            "交接卡为空时不应输出空卡片: {out}"
        );
        assert!(
            out.contains("【LRC 记忆索引 · 项目 govtest")
                && out.contains("【LRC 会话治理 · 上下文压缩后恢复】"),
            "交接卡为空时应回退全局索引 + 通用恢复提示: {out}"
        );
        {
            let reqs = requests.lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                reqs.iter().any(|r| r.starts_with("POST /v1/context/handoff "))
                    && reqs.iter().any(|r| r.starts_with("GET /v1/memories/recent?")),
                "应先尝试 handoff 交接卡，再回退 recent 全局索引: {reqs:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// 行为级回归：SessionStart 注入的全局索引去重并受 LRC_INJECT_MAX_CHARS 整块预算限制。
    #[test]
    fn session_start_injection_budget_and_dedupe_works() {
        let home = temp_home("session-start-budget");
        let script = home.join("lrc-session-start.ps1");
        write_ps1(&script, SESSION_START).expect("写入 SessionStart 模板");
        let (base, _requests, _mock) = start_mock_lrc(MOCK_HANDOFF_BODY, MOCK_RECENT_BODY);
        let out = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                script.to_str().expect("脚本路径"),
            ])
            .env("LRC_BASE", &base)
            .env("LRC_PROJECT", "govtest")
            .env("LRC_INJECT_MAX_CHARS", "300")
            .env_remove("LRC_TOKEN")
            .env_remove("LRC_HOOK_LOG")
            .output()
            .expect("运行 SessionStart 钩子");
        assert!(
            out.status.success(),
            "SessionStart 钩子应 exit 0: status={:?} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            stdout.starts_with("【LRC 记忆索引 · 项目 govtest"),
            "应输出记忆索引头: {stdout}"
        );
        assert_eq!(
            stdout.matches("重复的记忆摘要").count(),
            1,
            "SessionStart 索引应去重: {stdout}"
        );
        assert!(
            stdout.contains("已按注入预算截断"),
            "SessionStart 索引超预算时应标注截断: {stdout}"
        );
        let len = stdout.trim().chars().filter(|c| *c != '\r').count();
        assert!(
            len <= 300,
            "SessionStart 整块（含尾注）应受 LRC_INJECT_MAX_CHARS 限制: len={len} out={stdout}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_is_idempotent_and_preserves_existing_hooks() {
        let home = temp_home("idempotent");
        let trae_dir = home.join(".trae-cn");
        std::fs::create_dir_all(&trae_dir).unwrap();
        std::fs::write(
            trae_dir.join("hooks.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"node gate.js","timeout":30}]}]}}"#,
        )
        .unwrap();

        let first = install_trae_hooks(&home, "trae-cn").expect("首次安装");
        assert!(first.changed, "首次安装应改动配置");
        assert!(first.backup.is_some(), "已有配置必须备份");
        let cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(&first.hooks_path).unwrap()).unwrap();
        let stop = commands_of(&cfg, "Stop");
        assert!(stop.iter().any(|c| c.contains("gate.js")), "用户已有钩子不得丢失");
        assert!(stop.iter().any(|c| c.contains("lrc-stop.ps1")));
        assert!(commands_of(&cfg, "SessionStart")
            .iter()
            .any(|c| c.contains("lrc-session-start.ps1")));
        assert!(commands_of(&cfg, "UserPromptSubmit")
            .iter()
            .any(|c| c.contains("lrc-user-prompt-submit.ps1")));
        for script in &first.scripts {
            assert!(script.exists(), "脚本应写入: {}", script.display());
            let bytes = std::fs::read(script).unwrap();
            assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF], "PS1 必须带 UTF-8 BOM");
        }

        let second = install_trae_hooks(&home, "trae-cn").expect("二次安装");
        assert!(!second.changed, "幂等：第二次不应再改动配置");
        let cfg2: Value =
            serde_json::from_str(&std::fs::read_to_string(&second.hooks_path).unwrap()).unwrap();
        assert_eq!(
            commands_of(&cfg2, "Stop").len(),
            stop.len(),
            "重复安装不得追加重复条目"
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_creates_config_and_enabled_folders_when_missing() {
        let home = temp_home("fresh");
        let report = install_trae_hooks(&home, "trae-cn").expect("安装");
        assert!(report.changed);
        let cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(&report.hooks_path).unwrap()).unwrap();
        let folders = cfg["enabled_folders"].as_array().expect("enabled_folders");
        assert!(
            folders
                .iter()
                .any(|v| v.as_str().unwrap_or("").contains("/.trae-cn/hooks")),
            "必须启用钩子目录: {folders:?}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_repairs_relative_command_and_keeps_user_fields() {
        let home = temp_home("repair");
        let trae_dir = home.join(".trae");
        std::fs::create_dir_all(&trae_dir).unwrap();
        // README 方式 B 的相对路径写法：应被修复为绝对路径，且保留 timeout。
        std::fs::write(
            trae_dir.join("hooks.json"),
            r#"{"hooks":{"Stop":[{"loop_limit":9,"hooks":[{"type":"command","command":"powershell -File .\\.trae\\hooks\\lrc-stop.ps1","timeout":30}]}]}}"#,
        )
        .unwrap();
        let report = install_trae_hooks(&home, "trae").expect("安装");
        assert!(report.changed);
        let cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(&report.hooks_path).unwrap()).unwrap();
        let entry = &cfg["hooks"]["Stop"][0];
        assert_eq!(entry["loop_limit"], 9, "用户字段不得丢失");
        let cmd = entry["hooks"][0]["command"].as_str().unwrap();
        assert!(cmd.contains("lrc-stop.ps1"));
        assert!(cmd.contains(".trae\\hooks\\lrc-stop.ps1"), "应为绝对路径: {cmd}");
        assert!(cmd.starts_with("powershell"), "{cmd}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_refuses_corrupt_or_non_object_config() {
        let home = temp_home("corrupt");
        let trae_dir = home.join(".trae-cn");
        std::fs::create_dir_all(&trae_dir).unwrap();
        let path = trae_dir.join("hooks.json");
        std::fs::write(&path, b"not-json").unwrap();
        let err = install_trae_hooks(&home, "trae-cn").expect_err("损坏 JSON 必须拒绝");
        assert!(err.contains("不是合法 JSON"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), b"not-json", "原文件不得被覆盖");

        std::fs::write(&path, b"[]").unwrap();
        let err = install_trae_hooks(&home, "trae-cn").expect_err("顶层非对象必须拒绝");
        assert!(err.contains("顶层不是 JSON 对象"), "{err}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_reads_config_with_utf8_bom() {
        let home = temp_home("bom");
        let trae_dir = home.join(".trae-cn");
        std::fs::create_dir_all(&trae_dir).unwrap();
        let path = trae_dir.join("hooks.json");
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(br#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"node gate.js","timeout":30}]}]}}"#);
        std::fs::write(&path, bytes).unwrap();

        let report = install_trae_hooks(&home, "trae-cn").expect("BOM 配置应可读取");
        assert!(report.changed);
        let cfg: Value =
            serde_json::from_slice(&std::fs::read(&report.hooks_path).unwrap()).unwrap();
        assert!(commands_of(&cfg, "Stop")
            .iter()
            .any(|c| c.contains("gate.js")));
        let _ = std::fs::remove_dir_all(&home);
    }
}
