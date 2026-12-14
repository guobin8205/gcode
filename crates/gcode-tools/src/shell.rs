use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gcode_protocol::ToolDefinition;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::fs::build_object_schema;
use crate::registry::{Tool, ToolContext, ToolOutput};

/// 单次同步命令在内存中的最大保留字符数（实际展示给模型前还会经过 Overflow-to-File 落盘摘要）。
const MAX_SYNC_OUTPUT_CHARS: usize = 262_144;
/// 单个后台进程内存日志缓冲上限（字符数），超出后保留最新尾部。
const MAX_BG_LOG_CHARS: usize = 128_000;

static BG_TASK_SEQ: AtomicU64 = AtomicU64::new(1);

struct BgTaskEntry {
    workspace_root: PathBuf,
    command: String,
    pid: Option<u32>,
    started_at: Instant,
    logs: Arc<Mutex<String>>,
    exit_code: Arc<Mutex<Option<i32>>>,
    kill_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

#[derive(Default)]
struct BackgroundRegistry {
    tasks: Mutex<BTreeMap<String, BgTaskEntry>>,
}

fn global_bg_registry() -> &'static BackgroundRegistry {
    static REG: OnceLock<BackgroundRegistry> = OnceLock::new();
    REG.get_or_init(BackgroundRegistry::default)
}

fn append_bg_log(buf: &Arc<Mutex<String>>, line: &str) {
    if let Ok(mut s) = buf.lock() {
        s.push_str(line);
        s.push('\n');
        if s.len() > MAX_BG_LOG_CHARS {
            let keep_from = s.len().saturating_sub(MAX_BG_LOG_CHARS / 2);
            let mut safe_idx = keep_from;
            while !s.is_char_boundary(safe_idx) {
                safe_idx += 1;
            }
            s.drain(..safe_idx);
        }
    }
}

fn kill_process_tree(pid: u32) {
    if cfg!(windows) {
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    } else {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Windows Job Object（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）：
/// 将所有由 Shell 工具派生的子进程及其孙子进程（如后台 dev server、`sanguosha_cli`）
/// 统一托管到同一 Job；当 gcode 正常退出或异常崩溃时，Windows 内核自动清理整棵进程树，零残留。
#[cfg(windows)]
mod win_job {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    type Handle = *mut c_void;
    type Bool = i32;
    type Dword = u32;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const PROCESS_SET_QUOTA: Dword = 0x0100;
    const PROCESS_TERMINATE: Dword = 0x0001;

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: Dword,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: Dword,
        affinity: usize,
        priority_class: Dword,
        scheduling_class: Dword,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> Handle;
        fn SetInformationJobObject(
            h_job: Handle,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: Dword,
        ) -> Bool;
        fn AssignProcessToJobObject(h_job: Handle, h_process: Handle) -> Bool;
        fn OpenProcess(
            dw_desired_access: Dword,
            b_inherit_handle: Bool,
            dw_process_id: Dword,
        ) -> Handle;
        fn CloseHandle(h_object: Handle) -> Bool;
    }

    struct JobHandle(usize);

    pub fn global_job() -> Option<Handle> {
        static JOB: OnceLock<Option<JobHandle>> = OnceLock::new();
        let h = JOB.get_or_init(|| unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info = JobObjectExtendedLimitInformation::default();
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                &info as *const _ as *const c_void,
                std::mem::size_of::<JobObjectExtendedLimitInformation>() as Dword,
            );
            if ok == 0 {
                CloseHandle(job);
                return None;
            }
            Some(JobHandle(job as usize))
        });
        h.as_ref().map(|j| j.0 as Handle)
    }

    pub fn assign_pid(pid: u32) -> bool {
        let Some(job) = global_job() else {
            return false;
        };
        unsafe {
            let proc = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if proc.is_null() {
                return false;
            }
            let ok = AssignProcessToJobObject(job, proc) != 0;
            let _ = CloseHandle(proc);
            ok
        }
    }
}

fn attach_to_managed_job(pid: Option<u32>) {
    #[cfg(windows)]
    if let Some(p) = pid {
        let _ = win_job::assign_pid(p);
    }
    #[cfg(not(windows))]
    let _ = pid;
}

/// 跨平台 Shell 命令执行工具，支持同步超时保护与 `background: true` 后台长进程模式。
pub struct ShellTool;

#[derive(Deserialize)]
struct ShellArgs {
    command: String,
    #[serde(default = "default_timeout_secs")]
    timeout_secs: u64,
    #[serde(default)]
    background: bool,
}

fn default_timeout_secs() -> u64 {
    30
}

#[async_trait]
impl Tool for ShellTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "shell".to_string(),
            description: "在工作区根目录执行终端命令（构建、测试、git 等）。设置 `background: true` 可启动开发服务器等后台长进程，并配合 `bg_task` 查看日志或停止。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("command", json!({ "type": "string", "description": "要执行的 Shell 命令" })),
                    ("timeout_secs", json!({ "type": "integer", "description": "同步执行超时秒数（默认 30，最大 300）" })),
                    ("background", json!({ "type": "boolean", "description": "是否在后台异步运行长进程（默认 false）" })),
                ],
                vec!["command"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let parsed: ShellArgs = match serde_json::from_value(args) {
            Ok(v) => v,
            Err(e) => {
                return ToolOutput {
                    content: format!("参数解析失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        if parsed.background {
            return spawn_background_command(&ctx, &parsed.command).await;
        }

        let mut cmd = build_shell_command(&parsed.command);
        cmd.current_dir(&ctx.workspace_root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                return ToolOutput {
                    content: format!("命令启动失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };
        let pid = child.id();
        attach_to_managed_job(pid);

        let timeout = Duration::from_secs(parsed.timeout_secs.clamp(1, 300));
        let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                return ToolOutput {
                    content: format!("命令执行失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
            Err(_) => {
                if let Some(p) = pid {
                    kill_process_tree(p);
                }
                return ToolOutput {
                    content: format!("命令执行超时（>{} 秒）并已终止。", timeout.as_secs()),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let mut combined = String::new();
        if !stdout.is_empty() {
            combined.push_str(&stdout);
        }
        if !stderr.is_empty() {
            if !combined.is_empty() {
                combined.push_str("\n[stderr]\n");
            }
            combined.push_str(&stderr);
        }
        if combined.is_empty() {
            combined.push_str("(无输出)");
        }

        if combined.chars().count() > MAX_SYNC_OUTPUT_CHARS {
            let truncated: String = combined.chars().take(MAX_SYNC_OUTPUT_CHARS).collect();
            combined = format!("{truncated}\n...（输出超出 256KB 上限已截断）");
        }

        let code = output.status.code().unwrap_or(-1);
        ToolOutput {
            content: format!("[exit_code: {code}]\n{combined}"),
            is_error: !output.status.success(),
            images: Vec::new(),
        }
    }
}

fn build_shell_command(command: &str) -> Command {
    if cfg!(windows) {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        #[cfg(windows)]
        {
            c.creation_flags(0x0800_0000);
        }
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    }
}

async fn spawn_background_command(ctx: &ToolContext, command: &str) -> ToolOutput {
    let workspace_root = match ctx.workspace_root.canonicalize() {
        Ok(root) => root,
        Err(e) => {
            return ToolOutput {
                content: format!("无法解析后台任务工作区：{e}"),
                is_error: true,
                images: Vec::new(),
            };
        }
    };
    let mut cmd = build_shell_command(command);
    cmd.current_dir(&workspace_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ToolOutput {
                content: format!("后台命令启动失败: {e}"),
                is_error: true,
                images: Vec::new(),
            };
        }
    };

    let pid = child.id();
    attach_to_managed_job(pid);
    let seq = BG_TASK_SEQ.fetch_add(1, Ordering::Relaxed);
    let task_id = format!("bg_{seq}");
    let logs = Arc::new(Mutex::new(String::new()));
    let exit_code = Arc::new(Mutex::new(None));
    let (kill_tx, kill_rx) = tokio::sync::oneshot::channel::<()>();

    if let Some(stdout) = child.stdout.take() {
        let logs_out = logs.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                append_bg_log(&logs_out, &line);
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let logs_err = logs.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                append_bg_log(&logs_err, &format!("[stderr] {line}"));
            }
        });
    }

    let exit_slot = exit_code.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = kill_rx => {
                if let Some(p) = pid {
                    kill_process_tree(p);
                }
                let _ = child.kill().await;
                if let Ok(mut g) = exit_slot.lock() {
                    *g = Some(-9);
                }
            }
            status = child.wait() => {
                let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
                if let Ok(mut g) = exit_slot.lock() {
                    *g = Some(code);
                }
            }
        }
    });

    if let Ok(mut map) = global_bg_registry().tasks.lock() {
        map.insert(
            task_id.clone(),
            BgTaskEntry {
                workspace_root,
                command: command.to_string(),
                pid,
                started_at: Instant::now(),
                logs: logs.clone(),
                exit_code: exit_code.clone(),
                kill_tx: Some(kill_tx),
            },
        );
    }

    // 短暂等待 500ms 捕获初期启动日志或立即报错
    tokio::time::sleep(Duration::from_millis(500)).await;
    let initial_log = logs.lock().map(|s| s.clone()).unwrap_or_default();
    let status_note = match exit_code.lock().ok().and_then(|g| *g) {
        Some(code) => format!("进程已退出 (exit_code: {code})"),
        None => format!(
            "后台运行中 (PID: {})",
            pid.map_or("?".into(), |p| p.to_string())
        ),
    };

    let preview = if initial_log.trim().is_empty() {
        "（暂无输出，稍后可用 `bg_task` 查看日志）".to_string()
    } else {
        let tail: Vec<&str> = initial_log.lines().rev().take(20).collect();
        tail.into_iter().rev().collect::<Vec<_>>().join("\n")
    };

    ToolOutput {
        content: format!("[{task_id} | {status_note}]\n命令: {command}\n初始输出:\n{preview}"),
        is_error: false,
        images: Vec::new(),
    }
}

/// 后台长进程管理工具：查看列表、读取实时输出日志、终止进程树。
pub struct BgTaskTool;

#[derive(Deserialize)]
struct BgTaskArgs {
    /// `list` | `output` | `kill`
    action: String,
    task_id: Option<String>,
    #[serde(default = "default_tail_lines")]
    tail_lines: usize,
}

fn default_tail_lines() -> usize {
    80
}

#[async_trait]
impl Tool for BgTaskTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "bg_task".to_string(),
            description: "管理由 `shell(background=true)` 启动的后台长进程：查看列表 (list)、读取最新输出日志 (output)、终止进程树 (kill)。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("action", json!({ "type": "string", "enum": ["list", "output", "kill"], "description": "操作类型" })),
                    ("task_id", json!({ "type": "string", "description": "后台任务 ID（如 bg_1），output 和 kill 时必填" })),
                    ("tail_lines", json!({ "type": "integer", "description": "action=output 时返回的末尾行数（默认 80）" })),
                ],
                vec!["action"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let parsed: BgTaskArgs = match serde_json::from_value(args) {
            Ok(v) => v,
            Err(e) => {
                return ToolOutput {
                    content: format!("bg_task 参数解析失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let workspace_root = match ctx.workspace_root.canonicalize() {
            Ok(root) => root,
            Err(e) => {
                return ToolOutput {
                    content: format!("无法解析后台任务工作区：{e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let mut map = match global_bg_registry().tasks.lock() {
            Ok(g) => g,
            Err(_) => {
                return ToolOutput {
                    content: "后台任务注册表锁定失败".to_string(),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        match parsed.action.as_str() {
            "list" => {
                let entries: Vec<_> = map
                    .iter()
                    .filter(|(_, entry)| entry.workspace_root == workspace_root)
                    .collect();
                if entries.is_empty() {
                    return ToolOutput {
                        content: "当前没有后台进程记录。".to_string(),
                        is_error: false,
                        images: Vec::new(),
                    };
                }
                let mut lines = vec![format!("后台任务列表（共 {} 个）：", entries.len())];
                for (id, entry) in entries {
                    let state = match entry.exit_code.lock().ok().and_then(|g| *g) {
                        Some(code) => format!("exited({code})"),
                        None => format!(
                            "running ({}s, PID={})",
                            entry.started_at.elapsed().as_secs(),
                            entry.pid.map_or("?".into(), |p| p.to_string())
                        ),
                    };
                    lines.push(format!("  {id} [{state}] {}", entry.command));
                }
                ToolOutput {
                    content: lines.join("\n"),
                    is_error: false,
                    images: Vec::new(),
                }
            }
            "output" => {
                let Some(tid) = parsed.task_id.as_deref() else {
                    return ToolOutput {
                        content: "action=output 必须提供 task_id".to_string(),
                        is_error: true,
                        images: Vec::new(),
                    };
                };
                let Some(entry) = map
                    .get(tid)
                    .filter(|entry| entry.workspace_root == workspace_root)
                else {
                    return ToolOutput {
                        content: format!("未找到后台任务: {tid}"),
                        is_error: true,
                        images: Vec::new(),
                    };
                };
                let state = match entry.exit_code.lock().ok().and_then(|g| *g) {
                    Some(code) => format!("exited({code})"),
                    None => format!("running ({}s)", entry.started_at.elapsed().as_secs()),
                };
                let raw = entry.logs.lock().map(|s| s.clone()).unwrap_or_default();
                let n = parsed.tail_lines.clamp(1, 400);
                let tail: Vec<&str> = raw.lines().rev().take(n).collect();
                let body = if tail.is_empty() {
                    "(暂无输出)".to_string()
                } else {
                    tail.into_iter().rev().collect::<Vec<_>>().join("\n")
                };
                ToolOutput {
                    content: format!("[{tid} | {state}]\n{body}"),
                    is_error: false,
                    images: Vec::new(),
                }
            }
            "kill" => {
                let Some(tid) = parsed.task_id.as_deref() else {
                    return ToolOutput {
                        content: "action=kill 必须提供 task_id".to_string(),
                        is_error: true,
                        images: Vec::new(),
                    };
                };
                let Some(entry) = map
                    .get_mut(tid)
                    .filter(|entry| entry.workspace_root == workspace_root)
                else {
                    return ToolOutput {
                        content: format!("未找到后台任务: {tid}"),
                        is_error: true,
                        images: Vec::new(),
                    };
                };
                if let Some(tx) = entry.kill_tx.take() {
                    let _ = tx.send(());
                }
                if let Some(pid) = entry.pid {
                    kill_process_tree(pid);
                }
                ToolOutput {
                    content: format!("已终止后台任务 {tid}（{}）", entry.command),
                    is_error: false,
                    images: Vec::new(),
                }
            }
            other => ToolOutput {
                content: format!("不支持的 bg_task action: {other}（支持 list / output / kill）"),
                is_error: true,
                images: Vec::new(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn background_shell_spawn_read_and_kill_lifecycle() {
        let dir = std::env::temp_dir();
        let ctx = ToolContext {
            workspace_root: dir,
            call_id: "bg_t1".into(),
        };
        let cmd = if cfg!(windows) {
            "Write-Output 'BG_READY'; Start-Sleep -Seconds 20"
        } else {
            "echo BG_READY; sleep 20"
        };

        let start = ShellTool
            .execute(ctx.clone(), json!({ "command": cmd, "background": true }))
            .await;
        assert!(!start.is_error);
        let tid = start
            .content
            .strip_prefix('[')
            .and_then(|s| s.split(' ').next())
            .unwrap()
            .to_string();

        let out = BgTaskTool
            .execute(ctx.clone(), json!({ "action": "output", "task_id": tid }))
            .await;
        assert!(!out.is_error);
        assert!(out.content.contains("BG_READY"));

        let other_workspace = ToolContext {
            workspace_root: std::env::current_dir().unwrap(),
            call_id: "other".into(),
        };
        let denied = BgTaskTool
            .execute(
                other_workspace,
                json!({ "action": "output", "task_id": tid }),
            )
            .await;
        assert!(denied.is_error);

        let kill = BgTaskTool
            .execute(ctx, json!({ "action": "kill", "task_id": tid }))
            .await;
        assert!(!kill.is_error);
        assert!(kill.content.contains("已终止后台任务"));
    }
}
