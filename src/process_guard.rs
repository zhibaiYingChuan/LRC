//! 许可证: Apache 2.0
//!
//! 进程守护模块 — 保障 LRC 服务端单一实例、端口自适应、优雅关闭
//! ==============================================================
//!
//! 核心能力:
//!   1. SingletonLock  — 文件锁单例，防止同一数据目录下多实例同时运行
//!   2. find_available_port — 端口自适应，默认端口被占用时自动尝试下一个
//!   3. graceful_shutdown — 信号处理，捕获 SIGINT/SIGTERM 并清理锁文件
//!   4. derive_defaults — 零配置默认值推导
//!
//! 设计原则:
//!   - 零外部依赖，仅使用标准库 + tokio
//!   - 跨平台兼容（Windows/Linux/macOS）
//!   - 锁文件写入 PID，可自检旧进程是否已死（自愈机制）

use std::fmt;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

// ==================== 错误类型 ====================

/// 进程守护模块的错误类型
///
/// 遵循 LRC 错误处理规范：每种错误包含描述、原因和修复建议。
#[derive(Debug)]
pub enum GuardError {
    /// 多窗口记录功能未开启，且已有 LRC 实例在运行
    MultiWindowDisabled { pid: u32, data_dir: PathBuf },
    /// 已达多窗口上限（max_windows > 1 时触发）
    AlreadyRunning {
        pid: u32,
        data_dir: PathBuf,
        limit: u32,
    },
    /// 无法获取文件锁（权限或磁盘问题）
    LockAcquireFailed { path: PathBuf, reason: String },
    /// 所有候选端口均被占用
    NoAvailablePort { base: u16, max_attempts: u16 },
    /// 数据目录不存在且无法创建
    DataDirNotAvailable { path: PathBuf, reason: String },
}

impl fmt::Display for GuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MultiWindowDisabled { pid, data_dir } => {
                write!(
                    f,
                    "当前项目已有 LRC 在运行（PID: {}），多窗口记录功能未开启。\n\
                     \n\
                     说明: 你可以在桌面端配置中开启「多窗口 LRC 记录」，\n\
                     开启后同一项目最多支持 3 个 LRC 实例同时运行，\n\
                     方便你在多个编辑器窗口中分别记录记忆。\n\
                     \n\
                     数据目录: {}",
                    pid,
                    data_dir.display()
                )
            }
            Self::AlreadyRunning {
                pid,
                data_dir,
                limit,
            } => {
                write!(
                    f,
                    "已达到多窗口上限（{} 个），无法再启动新实例。\n\
                     \n\
                     说明: 当前项目已有 {} 个 LRC 实例在运行，已达到上限。\n\
                     如需启动新实例，请先关闭一个旧窗口（最早 PID: {}）。\n\
                     \n\
                     数据目录: {}",
                    limit,
                    limit,
                    pid,
                    data_dir.display()
                )
            }
            Self::LockAcquireFailed { path, reason } => {
                write!(
                    f,
                    "无法获取进程锁: {} — {}。请检查磁盘空间和目录写入权限。",
                    path.display(),
                    reason
                )
            }
            Self::NoAvailablePort { base, max_attempts } => {
                write!(
                    f,
                    "端口 {}~{} 全部被占用，共计尝试 {} 次。请关闭占用端口的程序后重试。",
                    base,
                    base + max_attempts - 1,
                    max_attempts
                )
            }
            Self::DataDirNotAvailable { path, reason } => {
                write!(
                    f,
                    "数据目录不可用: {} — {}。请检查路径是否正确。",
                    path.display(),
                    reason
                )
            }
        }
    }
}

impl std::error::Error for GuardError {}

impl GuardError {
    /// 返回该错误对应的 sidecar 进程退出码
    ///
    /// 退出码协议（v0.8.17 引入，解决 P0-2 退出码不区分问题）：
    ///   0 = 正常退出
    ///   1 = 其他未分类错误（兜底，向后兼容旧版）
    ///   2 = 单例锁冲突（MultiWindowDisabled / AlreadyRunning）
    ///   3 = 端口绑定失败（NoAvailablePort）
    ///   4 = 数据目录错误（DataDirNotAvailable）
    ///   5 = 锁获取失败（LockAcquireFailed）
    ///
    /// 桌面端 sidecar_manager.rs 通过 child.wait() 获取退出码，
    /// 据此映射到不同的 SidecarStartError 变体，驱动差异化 UX。
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::MultiWindowDisabled { .. } | Self::AlreadyRunning { .. } => 2,
            Self::NoAvailablePort { .. } => 3,
            Self::DataDirNotAvailable { .. } => 4,
            Self::LockAcquireFailed { .. } => 5,
        }
    }
}

// ==================== 单例锁 ====================

/// 进程单例锁 — 通过文件锁确保同一数据目录下运行的 LRC 进程不超过上限
///
/// 工作原理:
///   1. 启动时在数据目录创建/更新 `.lrc.lock`，写入逗号分隔的 PID 列表
///   2. 新进程启动时检查锁文件：
///      - 读取所有 PID → 过滤掉已死亡的进程
///      - 存活进程数 < max_windows → 添加当前 PID，继续启动
///      - 存活进程数 >= max_windows → 拒绝启动（返回 AlreadyRunning 错误）
///   3. 进程退出时（Drop 实现）从锁文件中移除当前 PID，无剩余时删除文件
///
/// 锁文件格式：
///   - 单窗口: "12345"
///   - 多窗口: "12345,12346,12347"
///
/// 为什么用文件锁而不是 OS 互斥体？
///   - 跨平台一致行为（Windows 的 Named Mutex vs Linux 的 flock 行为不同）
///   - PID 自检机制可以处理进程异常退出（OS 互斥体在进程 crash 时会自动释放，
///     但新进程不知道旧进程是否还活着）
///   - 锁文件本身也是信息载体（dashboard 可读取 PID 显示运行状态）
#[derive(Debug)]
pub struct SingletonLock {
    lock_path: PathBuf,
    guard_path: PathBuf,
    acquired: bool,
}

impl SingletonLock {
    /// 尝试获取单例锁（向后兼容：max_windows 默认 1）
    ///
    /// # 参数
    /// - `data_dir`: 数据目录路径，锁文件将创建为 `{data_dir}/.lrc.lock`
    /// - `max_windows`: 最大允许的窗口数（默认 1，单实例模式）
    ///
    /// # 返回
    /// - `Ok(Self)`: 成功获取锁
    /// - `Err(GuardError::AlreadyRunning)`: 已达最大窗口数
    /// - `Err(GuardError::DataDirNotAvailable)`: 数据目录不可用
    /// - `Err(GuardError::LockAcquireFailed)`: 无法写入锁文件
    pub fn acquire(data_dir: &Path, max_windows: u32) -> Result<Self, GuardError> {
        // 确保数据目录存在
        if !data_dir.exists() {
            std::fs::create_dir_all(data_dir).map_err(|e| GuardError::DataDirNotAvailable {
                path: data_dir.to_path_buf(),
                reason: format!("无法创建数据目录: {}", e),
            })?;
        }

        let lock_path = data_dir.join(".lrc.lock");
        let guard_path = data_dir.join(".lrc.lock.guard");
        let current_pid = std::process::id();
        let guard_file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&guard_path)
        {
            Ok(mut file) => {
                use std::io::Write;
                if let Err(e) = write!(file, "{}", current_pid) {
                    let _ = std::fs::remove_file(&guard_path);
                    return Err(GuardError::LockAcquireFailed {
                        path: guard_path,
                        reason: format!("写入锁守卫 PID 失败: {}", e),
                    });
                }
                file
            }
            Err(_) => {
                let stale_pid = std::fs::read_to_string(&guard_path)
                    .ok()
                    .and_then(|v| v.trim().parse::<u32>().ok());
                // 空文件/不可解析（create_new 后、write 前被强杀，或断电未落盘）
                // 不能让 `unwrap_or(false)` 永久判定"有进程持有"——那会使每次启动
                // 都返回 LockAcquireFailed，只能手动删文件。
                // 解析失败时按 mtime 判定：超过 60s 视为陈旧，可清理重试。
                let stale = match stale_pid {
                    Some(pid) => !is_pid_alive(pid),
                    None => std::fs::metadata(&guard_path)
                        .and_then(|meta| meta.modified())
                        .map(|modified| {
                            modified
                                .elapsed()
                                .map(|age| age.as_secs() >= 60)
                                .unwrap_or(false)
                        })
                        // 元数据读取失败（文件刚被移除等）⇒ 允许重试一次
                        .unwrap_or(true),
                };
                if stale {
                    let _ = std::fs::remove_file(&guard_path);
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&guard_path)
                        .map_err(|_| GuardError::LockAcquireFailed {
                            path: guard_path.clone(),
                            reason: "无法重新获取过期锁守卫，请稍后重试".to_string(),
                        })?;
                    use std::io::Write;
                    write!(file, "{}", current_pid).map_err(|e| GuardError::LockAcquireFailed {
                        path: guard_path.clone(),
                        reason: format!("写入锁守卫 PID 失败: {}", e),
                    })?;
                    file
                } else {
                    return Err(GuardError::LockAcquireFailed {
                        path: guard_path,
                        reason: "已有进程正在更新单例锁，请稍后重试".to_string(),
                    });
                }
            }
        };
        // 读取现有 PIDs 列表，清理已死的进程
        let mut alive_pids: Vec<u32> = Vec::new();

        if lock_path.exists() {
            if let Ok(content) = std::fs::read_to_string(&lock_path) {
                // 解析逗号分隔的 PID 列表
                for part in content.split(',') {
                    let trimmed = part.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(pid) = trimmed.parse::<u32>() {
                        if is_pid_alive(pid) {
                            alive_pids.push(pid);
                        } else {
                            eprintln!("[进程守护] 检测到残留 PID {} 已不存在，自动清理", pid);
                        }
                    } else {
                        eprintln!("[进程守护] 锁文件内容异常: '{}'，自动跳过", trimmed);
                    }
                }
            } else {
                eprintln!("[进程守护] 无法读取锁文件，将重新创建");
            }
        }

        // 如果锁文件中已有当前 PID → 本进程已持有锁，视为重复启动
        if alive_pids.contains(&current_pid) {
            let _ = std::fs::remove_file(&guard_path);
            return Err(GuardError::AlreadyRunning {
                pid: current_pid,
                data_dir: data_dir.to_path_buf(),
                limit: max_windows,
            });
        }

        // 检查是否已达最大窗口数
        if alive_pids.len() as u32 >= max_windows {
            let _ = std::fs::remove_file(&guard_path);
            // max_windows == 1 → 多窗口功能未开启，返回 MultiWindowDisabled
            // max_windows > 1  → 已达上限，返回 AlreadyRunning
            return if max_windows <= 1 {
                Err(GuardError::MultiWindowDisabled {
                    pid: *alive_pids.first().unwrap_or(&0),
                    data_dir: data_dir.to_path_buf(),
                })
            } else {
                Err(GuardError::AlreadyRunning {
                    pid: *alive_pids.first().unwrap_or(&0),
                    data_dir: data_dir.to_path_buf(),
                    limit: max_windows,
                })
            };
        }

        // 添加当前 PID
        alive_pids.push(current_pid);

        // 写入新的锁文件
        let new_content: String = alive_pids
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(",");

        if let Err(e) = std::fs::write(&lock_path, &new_content) {
            let _ = std::fs::remove_file(&guard_path);
            return Err(GuardError::LockAcquireFailed {
                path: lock_path.clone(),
                reason: format!("写入锁文件中的 PID 列表失败: {}", e),
            });
        }
        if alive_pids.len() > 1 {
            eprintln!(
                "[进程守护] 多窗口模式：当前 {} 个窗口 (PID: {})，上限 {}",
                alive_pids.len(),
                current_pid,
                max_windows
            );
        }

        drop(guard_file);
        let _ = std::fs::remove_file(&guard_path);
        Ok(Self {
            lock_path,
            guard_path,
            acquired: true,
        })
    }
}

impl Drop for SingletonLock {
    fn drop(&mut self) {
        if self.acquired {
            let current_pid_str = std::process::id().to_string();

            // 释放时重新获取事务守卫，避免并发启动/退出互相覆盖 PID 列表。
            if let Ok(_guard_file) = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&self.guard_path)
            {
                let content = std::fs::read_to_string(&self.lock_path).unwrap_or_default();
                let remaining: Vec<&str> = content
                    .split(',')
                    .map(|s| s.trim())
                    .filter(|s| *s != current_pid_str && !s.is_empty())
                    .collect();

                if remaining.is_empty() {
                    // 已持有事务守卫，删除锁文件不会与新进程创建产生竞态。
                    if let Err(e) = std::fs::remove_file(&self.lock_path) {
                        eprintln!(
                            "[进程守护] 清理锁文件失败 ({}): {}",
                            self.lock_path.display(),
                            e
                        );
                    } else {
                        eprintln!(
                            "[进程守护] 已释放锁文件（最后一个窗口退出）: {}",
                            self.lock_path.display()
                        );
                    }
                    let _ = std::fs::remove_file(&self.guard_path);
                } else {
                    // 还有其他进程 → 更新锁文件
                    let new_content = remaining.join(",");
                    if let Err(e) = std::fs::write(&self.lock_path, &new_content) {
                        eprintln!(
                            "[进程守护] 更新锁文件失败 ({}): {}",
                            self.lock_path.display(),
                            e
                        );
                    } else {
                        eprintln!(
                            "[进程守护] 已释放窗口 (PID: {})，剩余 {} 个窗口",
                            current_pid_str,
                            remaining.len()
                        );
                    }
                    let _ = std::fs::remove_file(&self.guard_path);
                }
            } else {
                eprintln!(
                    "[进程守护] 无法获取退出清理守卫，保留锁文件: {}",
                    self.lock_path.display()
                );
            }
        }
    }
}

/// 检查指定 PID 的进程是否还在运行
///
/// Windows: 通过 OpenProcess 检查进程是否存在
/// Linux/macOS: 检查 /proc/{pid} 目录是否存在（或发送信号 0）
///
/// v0.8.41 修复：Windows 上增加了进程名验证，防止 PID 被其他进程重用时
/// 误判为"sidecar 仍在运行"（这是 E008:noport 频繁出现的根因）。
pub(crate) fn is_pid_alive(pid: u32) -> bool {
    #[cfg(target_os = "windows")]
    {
        // 使用最小权限查询进程状态，不触发 UAC
        extern "system" {
            fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> isize;
            fn CloseHandle(handle: isize) -> i32;
            fn GetExitCodeProcess(process: isize, exit_code: *mut u32) -> i32;
        }

        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;

        // SAFETY: OpenProcess 是 Windows API，PROCESS_QUERY_LIMITED_INFORMATION 是最低权限访问，
        // 仅用于检查进程是否存在，不会造成安全风险。pid 来自外部输入但已通过 u32 类型约束
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle == 0 || handle == -1 {
            return false; // 无法打开进程 → 进程不存在
        }

        let mut exit_code: u32 = 0;
        // SAFETY: GetExitCodeProcess 接收有效句柄和栈上 exit_code 指针，handle 已通过非零检查
        let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
        // SAFETY: CloseHandle 用于释放 OpenProcess 返回的句柄，handle 已通过有效性检查
        unsafe { CloseHandle(handle) };

        if ok == 0 {
            return false; // GetExitCodeProcess 失败 → 假设进程已死
        }

        if exit_code != STILL_ACTIVE {
            return false; // 进程已退出
        }

        // v0.8.41 修复：PID 可能已被其他进程重用（Windows PID 回收机制），
        // 此时 GetExitCodeProcess 对任何进程都返回 STILL_ACTIVE。
        // 必须验证进程名是否匹配 sidecar 二进制，否则会误判为"sidecar 仍在运行"。
        if !is_process_matches_sidecar(pid) {
            eprintln!(
                "[进程守护] 检测到 PID {} 已被其他进程重用，自动清理残留锁记录",
                pid
            );
            return false;
        }

        true
    }

    #[cfg(not(target_os = "windows"))]
    {
        // Unix 平台：检查 /proc/{pid} 目录是否存在
        // 注意：macOS 虽然没有 /proc，但有相同的进程语义，
        // 可以通过 kill(pid, 0) 检查进程是否存在
        let path = std::path::PathBuf::from(format!("/proc/{}", pid));
        if !path.exists() {
            return false;
        }
        // v0.8.41 修复：Unix 平台也检查进程名，防止 PID 重用
        let comm_path = path.join("comm");
        if let Ok(content) = std::fs::read_to_string(&comm_path) {
            let name = content.trim();
            // 允许的进程名：lrc-sidecar、code-memory-server 等
            // 注意：Cargo 编译时会将包名中的连字符替换为下划线，所以
            // "code-memory" 可能以 "code_memory" 出现在二进制名或 comm 中
            // Linux 的 /proc/{pid}/comm 截断到 15 字符（TASK_COMM_LEN），
            // 所以 "code_memory_server-xxx" 会被截断为 "code_memory_ser"
            if name.contains("lrc-sidecar")
                || name.contains("lrc_sidecar")
                || name.contains("code-memory")
                || name.contains("code_memory")
            {
                return true;
            }
            // 如果 /proc/{pid}/comm 内容不匹配，说明 PID 已被其他进程重用
            eprintln!(
                "[进程守护] PID {} 的进程名 '{}' 不匹配 sidecar，视为残留",
                pid, name
            );
            return false;
        }
        // 无法读取 comm 文件时走保守路径：仅检查 /proc/{pid} 存在
        path.exists()
    }
}

/// v0.8.41 新增：验证指定 PID 的进程名是否匹配 sidecar 二进制
///
/// 使用 tasklist 查询进程名，通过 CSV 输出解析 image_name 列。
/// 这是语言无关的检测方式，不受 Windows 系统语言版本影响。
/// 与当前可执行文件名对比，避免误杀其他进程。
#[cfg(target_os = "windows")]
fn is_process_matches_sidecar(pid: u32) -> bool {
    // 获取当前 sidecar 可执行文件的文件名（不含路径）
    let current_exe = std::env::current_exe().ok();
    let current_name = current_exe
        .as_ref()
        .and_then(|p| p.file_stem())
        .and_then(|n| n.to_str())
        .map(|n| n.to_lowercase());

    // 使用 tasklist 获取指定 PID 的进程名
    // 输出格式（CSV, /NH 去掉表头）:
    //   "lrc-sidecar.exe","15228","Console","1","10,000 K"
    let output = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {}", pid), "/FO", "CSV", "/NH"])
        .output();

    match output {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let lower = stdout.to_lowercase();

            // 策略 1: 与当前可执行文件名对比（最精确）
            if let Some(ref name) = current_name {
                if lower.contains(name) {
                    return true;
                }
            }

            // 策略 2: 兜底检查常见 sidecar 名称
            // 注意：不同版本、不同平台下 sidecar 名称可能不同
            // Cargo 编译时会将包名中的连字符替换为下划线，所以
            // "code-memory" 可能以 "code_memory" 出现在二进制名中
            if lower.contains("lrc-sidecar")
                || lower.contains("lrc_sidecar")
                || lower.contains("code-memory")
                || lower.contains("code_memory")
            {
                return true;
            }

            false
        }
        Err(e) => {
            // v0.8.43 修复：tasklist 执行失败时返回 false，而非保守返回 true。
            // 根因：保守返回 true 导致锁文件中的残留 PID 永远无法被清理，
            // 新 sidecar 反复检测到"已有实例在运行"并以 exit code 2 退出，
            // 形成死亡螺旋（E008:noport 反复出现）。
            // 安全分析：即使 tasklist 临时故障，port check 也会阻止双实例。
            eprintln!(
                "[进程守护] 执行 tasklist 检查 PID={} 失败: {}，视为非 sidecar",
                pid, e
            );
            false
        }
    }
}

// ==================== 端口自适应 ====================

/// 从 base_port 开始尝试绑定，找到第一个可用端口
///
/// 工作机制：
///   1. 尝试 base_port (默认 3099)
///   2. 被占用则尝试 base_port + 1，继续递增直到找到可用端口或达到 max_attempts 次
///
/// ⚠ 2026-10-30：**默认调用方（`src/bin/server.rs`）已改为 max_attempts=1**，
/// 即严格绑定、被占即报错；只有显式设置 `LRC_PORT_AUTO=1` 才恢复顺延。
/// 原因：顺延会让桌面端把实际端口写进 MCP 配置，形成"配置漂移到 3100"的故障。
/// 本函数保留 max_attempts 参数，供测试（如 3111 起的端口段）显式使用。
///
/// # 返回
/// - `Ok(port)`: 成功找到可用端口，返回实际绑定的 TcpListener
/// - `Err(GuardError::NoAvailablePort)`: 所有候选端口均被占用
pub async fn find_available_port(
    host: &str,
    base_port: u16,
    max_attempts: u16,
) -> Result<(tokio::net::TcpListener, u16), GuardError> {
    for offset in 0..max_attempts {
        let port = match base_port.checked_add(offset) {
            Some(port) => port,
            None => break,
        };
        let addr = format!("{}:{}", host, port);
        match tokio::net::TcpListener::bind(&addr).await {
            Ok(listener) => {
                if offset > 0 {
                    eprintln!(
                        "[进程守护] 端口 {} 已被占用，自适应切换到端口 {}",
                        base_port, port
                    );
                }
                return Ok((listener, port));
            }
            Err(e) => {
                // 仅当确实还有下一个候选端口时才提示"尝试下一个"，
                // 否则 max_attempts=1（严格绑定）下的这句会误导用户。
                if offset + 1 < max_attempts {
                    eprintln!(
                        "[进程守护] 端口 {} 不可用 ({}), 尝试下一个...",
                        port,
                        e.kind()
                    );
                } else {
                    eprintln!("[进程守护] 端口 {} 不可用 ({})", port, e.kind());
                }
            }
        }
    }

    Err(GuardError::NoAvailablePort {
        base: base_port,
        max_attempts,
    })
}

// ==================== 信号处理 ====================

/// 注册信号处理器，捕获优雅关闭信号
///
/// 在 tokio 运行时中注册 Ctrl+C (SIGINT) 和 SIGTERM 的处理器。
/// 返回一个 Future，当收到关闭信号时 resolve。
///
/// # 使用方式
/// ```ignore
/// let _lock = SingletonLock::acquire(&data_dir)?;
/// let shutdown_signal = register_shutdown_signal();
/// // ... 启动服务 ...
/// tokio::select! {
///     _ = server.serve(...) => {},
///     _ = shutdown_signal => {
///         println!("收到关闭信号，正在优雅退出...");
///     }
/// }
/// // _lock 的 Drop 自动清理锁文件
/// ```
pub async fn wait_for_shutdown_signal() {
    // 注册 Ctrl+C 信号处理器
    #[cfg(target_os = "windows")]
    {
        match tokio::signal::ctrl_c().await {
            Ok(()) => {
                eprintln!("\n[进程守护] 收到 Ctrl+C 信号，正在关闭...");
            }
            Err(e) => {
                eprintln!("[进程守护] 信号监听失败（可能为无控制台/后台环境）: {}", e);
                // v0.9.0 修复：无控制台环境（如 --daemon / Start-Process 后台启动）下
                // tokio::signal::ctrl_c() 会立即失败。若直接返回，上层 tokio::select!
                // 的关闭分支会被触发，导致 server 意外退出。
                // 改为挂起等待，让 server 继续在 serve_on_listener 分支上运行。
                std::future::pending::<()>().await;
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        use tokio::signal::unix::{signal, SignalKind};
        // v0.9.7 修复（GLOBAL_CODE_REVIEW_REPORT 第五节第 5 项「收敛生产路径 expect」）：
        //   根因：原实现用 `.expect("无法注册 SIGINT/SIGTERM 处理器")`——在信号处理器
        //         配额耗尽或运行时受限环境（容器、受限 seccomp）下会直接 panic，
        //         使服务无法启动，且该路径属生产代码（非测试）。
        //   修复：注册失败时打印告警并**挂起等待**（与上方 Windows 分支
        //         "ctrl_c 失败则 pending" 的处理保持一致），让 server 继续正常运行，
        //         仅在真正收到信号时才退出，避免"注册不了信号就崩溃"。
        let sigint = match signal(SignalKind::interrupt()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[进程守护] 无法注册 SIGINT 处理器（{e}），降级为不可中断运行（依赖 SIGKILL 结束）");
                std::future::pending::<()>().await;
                return;
            }
        };
        let sigterm = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[进程守护] 无法注册 SIGTERM 处理器（{e}），降级为不可中断运行（依赖 SIGKILL 结束）");
                std::future::pending::<()>().await;
                return;
            }
        };
        let mut sigint = sigint;
        let mut sigterm = sigterm;

        tokio::select! {
            _ = sigint.recv() => {
                eprintln!("\n[进程守护] 收到 SIGINT 信号，正在优雅退出...");
            }
            _ = sigterm.recv() => {
                eprintln!("\n[进程守护] 收到 SIGTERM 信号，正在优雅退出...");
            }
        }
    }
}

// ==================== 零配置默认值 ====================

/// 推导零配置默认值 — 让用户打开仓库就能直接用，不需要手动传参数
///
/// 本函数的优先级：
///   1. 显式 CLI 参数；LLM API 还支持 `LRC_LLM_API` 环境变量
///   2. 智能默认值（当前工作目录、默认端口等）
///
/// 端口是否自动顺延由 `src/bin/server.rs` 根据 `LRC_PORT_AUTO` 单独决定。
/// `~/.lrc/config.toml` 仅由 `engine::model_resolver` 用于选择嵌入模型，
/// **不参与**这里的端口、数据目录或 LLM 配置推导。
pub struct DefaultConfig {
    pub src_dir: String,
    pub data_dir: String,
    pub host: String,
    pub port: u16,
    pub llm_api: Option<String>,
    pub mode: String,
}

impl DefaultConfig {
    /// 从命令行参数和环境变量推导最终配置
    ///
    /// CLI 参数优先于环境变量，环境变量优先于默认值。
    /// 如果未提供 src_dir，自动使用当前工作目录。
    /// 如果未提供 db_path，根据 global 标志决定数据目录位置。
    pub fn derive(
        cli_src_dir: &str,
        cli_host: &str,
        cli_port: u16,
        cli_db_path: Option<&str>,
        cli_llm_api: Option<&str>,
        cli_mode: &str,
        global_mode: bool,
    ) -> Self {
        // 源码目录: CLI > 当前工作目录
        let src_dir = if cli_src_dir.is_empty() {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .to_string_lossy()
                .to_string()
        } else {
            cli_src_dir.to_string()
        };

        // 记忆数据目录: CLI db_path > --global > 默认 .loong-recall/data/
        let data_dir = if let Some(custom) = cli_db_path {
            custom.to_string()
        } else if global_mode {
            let home = dirs_next::home_dir().unwrap_or_else(|| PathBuf::from("."));
            home.join(".loong-recall")
                .join("data")
                .to_string_lossy()
                .to_string()
        } else {
            PathBuf::from(&src_dir)
                .join(".loong-recall")
                .join("data")
                .to_string_lossy()
                .to_string()
        };

        // LLM API: CLI > 环境变量 LRC_LLM_API
        let llm_api = if let Some(raw) = cli_llm_api {
            Some(raw.to_string())
        } else {
            std::env::var("LRC_LLM_API").ok()
        };

        Self {
            src_dir,
            data_dir,
            host: cli_host.to_string(),
            port: cli_port,
            llm_api,
            mode: cli_mode.to_string(),
        }
    }
}

// ==================== 单元测试 ====================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock_ext::MutexExt;

    /// 测试: data_dir 不存在时自动创建并获取锁
    #[test]
    fn test_acquire_lock_creates_missing_dir() {
        let tmp = tempfile::TempDir::new().expect("创建临时目录失败");
        let data_dir = tmp.path().join("new_subdir").join("data");

        let lock = SingletonLock::acquire(&data_dir, 1);
        assert!(lock.is_ok(), "应该能自动创建数据目录并获取锁");

        // 验证目录已创建
        assert!(data_dir.exists(), "数据目录应该已被创建");
        // 验证锁文件存在
        assert!(data_dir.join(".lrc.lock").exists(), "锁文件应该已被创建");

        // Drop 锁 → 自动清理
        drop(lock);
        assert!(
            !data_dir.join(".lrc.lock").exists(),
            "锁被 drop 后应该自动清理"
        );
    }

    /// 测试: 已有锁文件且旧进程存活时拒绝启动
    #[test]
    fn test_reject_when_lock_exists_and_pid_alive() {
        let tmp = tempfile::TempDir::new().expect("创建临时目录失败");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        // 写入当前进程 PID 作为模拟的"旧锁"（同进程重复启动场景）
        let current_pid = std::process::id();
        std::fs::write(data_dir.join(".lrc.lock"), current_pid.to_string()).unwrap();

        let result = SingletonLock::acquire(&data_dir, 1);
        match result {
            Err(GuardError::AlreadyRunning { pid, limit, .. }) => {
                assert_eq!(pid, current_pid, "应该返回当前进程的 PID");
                assert_eq!(limit, 1, "上限应为 1");
            }
            other => panic!(
                "期望 AlreadyRunning 错误（同进程重复启动），实际得到: {:?}",
                other
            ),
        }
    }

    /// 测试: 旧锁对应的 PID 已销毁 → 自动清理并获取锁
    #[test]
    fn test_auto_cleanup_dead_pid_lock() {
        let tmp = tempfile::TempDir::new().expect("创建临时目录失败");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        // 写入一个几乎不可能存在的 PID
        let fake_pid = 99999u32;
        // 确保这个 PID 不存在（在大多数系统上 99999 不可能被分配）
        std::fs::write(data_dir.join(".lrc.lock"), fake_pid.to_string()).unwrap();

        let lock = SingletonLock::acquire(&data_dir, 1);
        assert!(lock.is_ok(), "旧 PID 不存在时应该自动清理并成功获取锁");

        // 验证新锁包含当前 PID
        let lock_content =
            std::fs::read_to_string(data_dir.join(".lrc.lock")).expect("应能读取新锁文件");
        assert_eq!(
            lock_content.trim(),
            std::process::id().to_string(),
            "锁文件应包含当前 PID"
        );

        drop(lock);
    }

    /// 测试: 多窗口模式 — 允许 N 个窗口同时启动
    #[test]
    fn test_multi_window_allow_multiple() {
        let tmp = tempfile::TempDir::new().expect("创建临时目录失败");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        // 写入一个不可能存在的假 PID（模拟旧窗口已死）
        std::fs::write(data_dir.join(".lrc.lock"), "99999").unwrap();

        // max_windows=3，应该可以获取锁
        let lock = SingletonLock::acquire(&data_dir, 3);
        assert!(lock.is_ok(), "max_windows=3 时应该能获取锁");

        // 验证锁文件包含当前 PID
        let content = std::fs::read_to_string(data_dir.join(".lrc.lock")).expect("应能读取锁文件");
        assert_eq!(
            content.trim(),
            std::process::id().to_string(),
            "锁文件应包含当前 PID（旧假 PID 已被清理）"
        );

        drop(lock);
    }

    /// 测试: 多窗口模式 — 达到上限时拒绝
    #[test]
    fn test_multi_window_reject_at_limit() {
        let tmp = tempfile::TempDir::new().expect("创建临时目录失败");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        // 写入当前进程 PID（模拟已有 1 个窗口在运行）
        let current_pid = std::process::id();
        std::fs::write(data_dir.join(".lrc.lock"), current_pid.to_string()).unwrap();

        // max_windows=1，当前 PID 已在锁中 → 应拒绝（AlreadyRunning）
        let result = SingletonLock::acquire(&data_dir, 1);
        assert!(result.is_err(), "max_windows=1 且已有当前 PID 时应拒绝");

        // 清理，换用假 PID 测试
        std::fs::remove_file(data_dir.join(".lrc.lock")).unwrap();

        // 写入一个不存在的 PID（模拟旧窗口残留）
        std::fs::write(data_dir.join(".lrc.lock"), "88888").unwrap();

        // max_windows=2，假 PID 已死 → 可以获取
        let result2 = SingletonLock::acquire(&data_dir, 2);
        assert!(result2.is_ok(), "max_windows=2 且旧 PID 已死时应可获取");

        drop(result2);
    }

    /// 测试: 多窗口 Drop — 移除当前 PID，保留其他
    #[test]
    fn test_multi_window_drop_partial() {
        let tmp = tempfile::TempDir::new().expect("创建临时目录失败");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let current_pid = std::process::id();

        // 手动构造：锁文件包含当前 PID 和一个假 PID
        std::fs::write(data_dir.join(".lrc.lock"), format!("{},99999", current_pid)).unwrap();

        // 创建锁对象（手动设置，不通过 acquire）
        let lock = SingletonLock {
            lock_path: data_dir.join(".lrc.lock"),
            guard_path: data_dir.join(".lrc.lock.guard"),
            acquired: true,
        };

        // Drop 锁
        drop(lock);

        // 验证锁文件仍存在（假 PID 还在）
        assert!(
            data_dir.join(".lrc.lock").exists(),
            "假 PID 存在时锁文件不应被删除"
        );

        // 清理
        let _ = std::fs::remove_file(data_dir.join(".lrc.lock"));
    }

    /// 测试：并发获取同一数据目录时，事务守卫只允许一个调用成功。
    #[test]
    fn test_concurrent_acquire_serializes_guard() {
        use std::sync::{Arc, Barrier, Mutex};
        use std::thread;

        let tmp = tempfile::TempDir::new().expect("创建临时目录失败");
        let data_dir = Arc::new(tmp.path().join("data"));
        std::fs::create_dir_all(data_dir.as_ref()).unwrap();
        let barrier = Arc::new(Barrier::new(4));
        let results = Arc::new(Mutex::new(Vec::new()));
        let mut handles = Vec::new();

        for _ in 0..4 {
            let data_dir = Arc::clone(&data_dir);
            let barrier = Arc::clone(&barrier);
            let results = Arc::clone(&results);
            handles.push(thread::spawn(move || {
                barrier.wait();
                let result = SingletonLock::acquire(data_dir.as_ref(), 1);
                results.lock_recover().push(result.is_ok());
                result
            }));
        }

        let locks: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter_map(Result::ok)
            .collect();
        assert_eq!(locks.len(), 1, "并发获取必须只有一个成功者");
        assert_eq!(
            results
                .lock()
                .unwrap()
                .iter()
                .filter(|success| **success)
                .count(),
            1
        );
    }

    /// 测试：遗留的死亡守卫可被清理，不会永久阻塞启动。
    #[test]
    fn test_stale_guard_is_recovered() {
        let tmp = tempfile::TempDir::new().expect("创建临时目录失败");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(data_dir.join(".lrc.lock.guard"), "99999").unwrap();

        let lock = SingletonLock::acquire(&data_dir, 1).expect("死亡守卫应可恢复");
        assert!(data_dir.join(".lrc.lock").exists());
        drop(lock);
        assert!(!data_dir.join(".lrc.lock.guard").exists());
    }

    /// 测试: is_pid_alive 对当前进程返回 true
    #[test]
    fn test_current_pid_is_alive() {
        assert!(is_pid_alive(std::process::id()), "当前进程应该被检测为存活");
    }

    /// 测试: is_pid_alive 对不可能的 PID 返回 false
    #[test]
    fn test_impossible_pid_is_dead() {
        // 大多数系统上 PID 0 是 Idle 进程，但无法通过 OpenProcess 打开
        // PID 99999 极不可能存在
        assert!(!is_pid_alive(99999), "PID 99999 应该不存在");
    }

    /// 测试: DefaultConfig 的零配置推导
    #[test]
    fn test_derive_defaults_empty_cli() {
        let config = DefaultConfig::derive("", "127.0.0.1", 3099, None, None, "auto", false);

        // src_dir 应该默认为当前工作目录
        assert!(!config.src_dir.is_empty(), "src_dir 不应为空");
        assert_eq!(config.port, 3099, "默认端口应为 3099");
        assert!(config.llm_api.is_none(), "未传 LLM 时应为 None");

        // data_dir 应该在 src_dir/.loong-recall/data/ 下
        assert!(
            config.data_dir.contains(".loong-recall"),
            "data_dir 应包含 .loong-recall, 实际: {}",
            config.data_dir
        );
    }

    /// 测试: 环境变量 LRC_LLM_API 被正确读取
    #[test]
    fn test_llm_api_from_env() {
        // v0.9.11（G6 / CR-20）：本用例改 `LRC_LLM_API`（进程级），须持全 crate 唯一 env 锁。
        let _env_guard = crate::test_env::lock();
        // 注意: 这个测试在设置环境变量后需要清理，避免污染其他测试
        let test_key = "openai:sk-test123:gpt-4o-mini:https://api.openai.com/v1";
        std::env::set_var("LRC_LLM_API", test_key);

        let config = DefaultConfig::derive("", "127.0.0.1", 3099, None, None, "fast", false);
        assert_eq!(
            config.llm_api.as_deref(),
            Some(test_key),
            "应从环境变量读取 LLM API 配置"
        );

        // 清理环境变量
        std::env::remove_var("LRC_LLM_API");
    }

    /// 测试: CLI 参数优先于环境变量
    #[test]
    fn test_cli_overrides_env() {
        // v0.9.11（G6 / CR-20）：本用例改 `LRC_LLM_API`（进程级），须持全 crate 唯一 env 锁。
        let _env_guard = crate::test_env::lock();
        std::env::set_var(
            "LRC_LLM_API",
            "openai:sk-env:env-model:https://env.api.com/v1",
        );

        let cli_value = "openai:sk-cli:cli-model:https://cli.api.com/v1";
        let config =
            DefaultConfig::derive("", "127.0.0.1", 3099, None, Some(cli_value), "fast", false);

        assert_eq!(
            config.llm_api.as_deref(),
            Some(cli_value),
            "CLI 参数应优先于环境变量"
        );

        std::env::remove_var("LRC_LLM_API");
    }

    /// 测试: global 模式下 data_dir 使用全局路径
    #[test]
    fn test_global_mode_data_dir() {
        let config = DefaultConfig::derive("", "127.0.0.1", 3099, None, None, "auto", true);

        // 全局模式下 data_dir 应包含 .loong-recall
        assert!(
            config.data_dir.contains(".loong-recall"),
            "全局模式 data_dir 应包含 .loong-recall"
        );
    }

    /// 测试: 显式 db_path 优先于 --global
    #[test]
    fn test_explicit_db_path_overrides_global() {
        let custom = "D:/custom-memory-data";
        let config = DefaultConfig::derive(
            "",
            "127.0.0.1",
            3099,
            Some(custom),
            None,
            "auto",
            true, // global 模式
        );

        assert_eq!(config.data_dir, custom, "显式 db_path 应优先于 global 标志");
    }

    /// 测试: GuardError Display 格式化
    #[test]
    fn test_guard_error_display() {
        let err = GuardError::MultiWindowDisabled {
            pid: 12345,
            data_dir: PathBuf::from("/tmp/lrc-data"),
        };
        let msg = err.to_string();
        assert!(msg.contains("12345"), "错误信息应包含 PID");
        assert!(msg.contains("/tmp/lrc-data"), "错误信息应包含路径");
        assert!(msg.contains("多窗口记录功能未开启"), "应提示未开启");

        let err2 = GuardError::AlreadyRunning {
            pid: 12345,
            data_dir: PathBuf::from("/tmp/lrc-data"),
            limit: 3,
        };
        let msg2 = err2.to_string();
        assert!(msg2.contains("12345"), "错误信息应包含 PID");
        assert!(msg2.contains("3"), "错误信息应包含上限");

        let err3 = GuardError::NoAvailablePort {
            base: 3099,
            max_attempts: 10,
        };
        let msg3 = err3.to_string();
        assert!(msg3.contains("3099"), "错误信息应包含起始端口");
        assert!(
            msg3.contains("3108"),
            "错误信息应包含终点端口 (3099+10-1=3108)"
        );
        assert!(msg3.contains("10"), "错误信息应包含尝试次数");
    }

    /// 测试: SingletonLock Drop 时的幂等性（多次 drop 不 panic）
    #[test]
    fn test_lock_drop_idempotent() {
        let tmp = tempfile::TempDir::new().expect("创建临时目录失败");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let lock_path = data_dir.join(".lrc.lock");

        // 先通过 acquire 创建锁
        let lock = SingletonLock::acquire(&data_dir, 1).expect("应能获取锁");
        drop(lock);

        // 验证锁文件确实被删除了
        assert!(!lock_path.exists(), "最后一个窗口退出后锁文件应被删除");
    }
}
