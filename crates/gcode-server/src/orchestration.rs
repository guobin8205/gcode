use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use gcode_core::{
    AgentRuntime, AutoApproveHandler, AutoQuestionHandler, EventStore, PermissionMode,
    build_default_system_prompt,
};
use gcode_models::{
    ModelProfile, build_provider, list_available_profiles, load_provider_settings, resolve_profile,
    resolve_provider_model,
};
use gcode_protocol::{EventKind, ServerNotification, ToolDefinition};
use gcode_tools::fs::build_object_schema;
use gcode_tools::{Tool, ToolContext, ToolOutput, default_core_registry};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::{GitChangeItem, GitChangesResp, ServerState, SessionTask, automations};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn git_cmd() -> Command {
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerBackend {
    Gcode,
    Codex,
    Agy,
}

impl WorkerBackend {
    pub fn default_preferred() -> Self {
        if resolve_agy_executable().is_ok() {
            Self::Agy
        } else if resolve_codex_executable().is_ok() {
            Self::Codex
        } else {
            Self::Gcode
        }
    }

    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("codex" | "openai") => Self::Codex,
            Some("agy" | "antigravity" | "gemini") => Self::Agy,
            Some("gcode" | "local" | "internal") => Self::Gcode,
            _ => Self::default_preferred(),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Gcode => "gcode",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Running,
    WaitingInput,
    Ready,
    Merged,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub backend: WorkerBackend,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub use_worktree: bool,
    #[serde(default)]
    pub read_only: bool,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub changed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    #[serde(default)]
    pub turns: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub run_id: String,
    pub workspace: String,
    pub coordinator_session_id: String,
    pub goal: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub tasks: Vec<TaskRecord>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateTaskSpec {
    pub id: String,
    pub title: String,
    pub prompt: String,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub use_worktree: bool,
    #[serde(default)]
    pub read_only: bool,
}

pub struct OrchestratorManager {
    broadcast_tx: broadcast::Sender<String>,
    running: Mutex<HashMap<(String, String), CancellationToken>>,
    io_lock: Mutex<()>,
    server: OnceLock<Weak<ServerState>>,
}

impl OrchestratorManager {
    pub fn new(broadcast_tx: broadcast::Sender<String>) -> Self {
        Self {
            broadcast_tx,
            running: Mutex::new(HashMap::new()),
            io_lock: Mutex::new(()),
            server: OnceLock::new(),
        }
    }

    pub(crate) fn bind_server(&self, state: &Arc<ServerState>) {
        let _ = self.server.set(Arc::downgrade(state));
    }

    fn runs_dir(workspace: &Path) -> PathBuf {
        gcode_protocol::workspace_state_dir(workspace).join("runs")
    }

    fn run_file(workspace: &Path, run_id: &str) -> PathBuf {
        Self::runs_dir(workspace).join(format!("{run_id}.json"))
    }

    fn task_log_file(workspace: &Path, run_id: &str, task_id: &str) -> PathBuf {
        Self::runs_dir(workspace)
            .join(run_id)
            .join(format!("{task_id}.log"))
    }

    fn validate_id(id: &str) -> bool {
        !id.is_empty()
            && id.len() <= 48
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    }

    fn save_run_locked(&self, workspace: &Path, run: &RunRecord) -> Result<()> {
        let dir = Self::runs_dir(workspace);
        fs::create_dir_all(&dir)?;
        let path = Self::run_file(workspace, &run.run_id);
        let tmp = dir.join(format!("{}.json.tmp", run.run_id));
        let payload = serde_json::to_string_pretty(run)?;
        fs::write(&tmp, &payload)?;
        if fs::rename(&tmp, &path).is_err() {
            fs::write(&path, &payload)?;
            let _ = fs::remove_file(&tmp);
        }
        Ok(())
    }

    fn is_task_live(&self, run_id: &str, task_id: &str) -> bool {
        self.running
            .lock()
            .unwrap()
            .contains_key(&(run_id.to_string(), task_id.to_string()))
    }

    pub fn load_run(&self, workspace: &Path, run_id: &str) -> Result<RunRecord> {
        if !Self::validate_id(run_id) {
            return Err(anyhow!("无效的 run_id: {run_id}"));
        }
        let _guard = self.io_lock.lock().unwrap();
        let path = Self::run_file(workspace, run_id);
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("未找到编排任务单: {}", path.display()))?;
        let mut run: RunRecord = serde_json::from_str(&raw)?;
        let mut recovered = false;
        for task in &mut run.tasks {
            if task.status == TaskStatus::Running && !self.is_task_live(&run.run_id, &task.id) {
                task.status = TaskStatus::Failed;
                task.last_error =
                    Some("Worker 进程未在运行（服务重启或异常退出），可调用 worker_send 恢复".into());
                task.finished_at_ms = Some(automations::now_ms());
                recovered = true;
            }
        }
        if recovered {
            run.updated_at_ms = automations::now_ms();
            let _ = self.save_run_locked(workspace, &run);
        }
        Ok(run)
    }

    pub fn list_runs(&self, workspace: &Path) -> Vec<RunRecord> {
        let dir = Self::runs_dir(workspace);
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut ids = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json")
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                && Self::validate_id(stem)
            {
                ids.push(stem.to_string());
            }
        }
        let mut runs: Vec<RunRecord> = ids
            .into_iter()
            .filter_map(|id| self.load_run(workspace, &id).ok())
            .collect();
        runs.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
        runs.truncate(20);
        runs
    }

    pub fn create_run(
        &self,
        workspace: &Path,
        coordinator_session_id: &str,
        goal: String,
        specs: Vec<CreateTaskSpec>,
    ) -> Result<RunRecord> {
        if specs.is_empty() {
            return Err(anyhow!("至少需要 1 个子任务"));
        }
        let mut seen_ids = std::collections::HashSet::new();
        let mut tasks = Vec::with_capacity(specs.len());
        for s in specs {
            if !Self::validate_id(&s.id) {
                return Err(anyhow!("无效的子任务 ID: {}（仅支持字母/数字/_/-）", s.id));
            }
            if !seen_ids.insert(s.id.clone()) {
                return Err(anyhow!("重复的子任务 ID: {}", s.id));
            }
            tasks.push(TaskRecord {
                id: s.id,
                title: s.title,
                prompt: s.prompt,
                backend: WorkerBackend::parse(s.backend.as_deref()),
                deps: s.deps,
                use_worktree: s.use_worktree && !s.read_only,
                read_only: s.read_only,
                status: TaskStatus::Pending,
                branch: None,
                worktree_path: None,
                base_commit: None,
                worker_session_id: None,
                summary: None,
                escalation: None,
                last_error: None,
                changed_files: Vec::new(),
                started_at_ms: None,
                finished_at_ms: None,
                turns: 0,
            });
        }
        for t in &tasks {
            for dep in &t.deps {
                if !seen_ids.contains(dep) {
                    return Err(anyhow!("子任务 {} 引用了不存在的依赖 {}", t.id, dep));
                }
            }
        }

        let now = automations::now_ms();
        let short_uid = &uuid::Uuid::new_v4().simple().to_string()[..6];
        let run_id = format!(
            "run_{}_{}",
            chrono::Utc::now().format("%Y%m%d_%H%M%S"),
            short_uid
        );
        let run = RunRecord {
            run_id,
            workspace: workspace.display().to_string(),
            coordinator_session_id: coordinator_session_id.to_string(),
            goal,
            created_at_ms: now,
            updated_at_ms: now,
            tasks,
        };
        {
            let _guard = self.io_lock.lock().unwrap();
            self.save_run_locked(workspace, &run)?;
        }
        self.broadcast_runs_updated(workspace);
        Ok(run)
    }

    /// 向已有 Run 动态追加后续子任务（典型场景：架构师任务 T0 产出拆单后，追加 T1/T2/T_review 到同一个 Run）。
    pub fn add_tasks(
        &self,
        workspace: &Path,
        run_id: &str,
        specs: Vec<CreateTaskSpec>,
    ) -> Result<RunRecord> {
        if !Self::validate_id(run_id) {
            return Err(anyhow!("无效的 run_id: {run_id}"));
        }
        if specs.is_empty() {
            return Err(anyhow!("至少需要追加 1 个子任务"));
        }
        let mut run = {
            let _guard = self.io_lock.lock().unwrap();
            let path = Self::run_file(workspace, run_id);
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("未找到编排任务单: {}", path.display()))?;
            let mut run: RunRecord = serde_json::from_str(&raw)?;
            let mut existing_ids: std::collections::HashSet<String> =
                run.tasks.iter().map(|t| t.id.clone()).collect();
            let mut new_tasks = Vec::with_capacity(specs.len());
            for s in specs {
                if !Self::validate_id(&s.id) {
                    return Err(anyhow!("无效的子任务 ID: {}", s.id));
                }
                if !existing_ids.insert(s.id.clone()) {
                    return Err(anyhow!("子任务 ID `{}` 已存在", s.id));
                }
                new_tasks.push(TaskRecord {
                    id: s.id,
                    title: s.title,
                    prompt: s.prompt,
                    backend: WorkerBackend::parse(s.backend.as_deref()),
                    deps: s.deps,
                    use_worktree: s.use_worktree && !s.read_only,
                    read_only: s.read_only,
                    status: TaskStatus::Pending,
                    branch: None,
                    worktree_path: None,
                    base_commit: None,
                    worker_session_id: None,
                    summary: None,
                    escalation: None,
                    last_error: None,
                    changed_files: Vec::new(),
                    started_at_ms: None,
                    finished_at_ms: None,
                    turns: 0,
                });
            }
            for t in &new_tasks {
                for dep in &t.deps {
                    if !existing_ids.contains(dep) {
                        return Err(anyhow!("子任务 {} 引用了不存在的依赖 {}", t.id, dep));
                    }
                }
            }
            run.tasks.extend(new_tasks);
            run.updated_at_ms = automations::now_ms();
            self.save_run_locked(workspace, &run)?;
            run
        };
        run.updated_at_ms = automations::now_ms();
        self.broadcast_runs_updated(workspace);
        Ok(run)
    }

    fn update_task<F>(&self, workspace: &Path, run_id: &str, task_id: &str, f: F) -> Result<RunRecord>
    where
        F: FnOnce(&mut TaskRecord),
    {
        let _guard = self.io_lock.lock().unwrap();
        let path = Self::run_file(workspace, run_id);
        let raw = fs::read_to_string(&path)?;
        let mut run: RunRecord = serde_json::from_str(&raw)?;
        let task = run
            .tasks
            .iter_mut()
            .find(|t| t.id == task_id)
            .ok_or_else(|| anyhow!("未找到子任务 {task_id}"))?;
        f(task);
        run.updated_at_ms = automations::now_ms();
        self.save_run_locked(workspace, &run)?;
        drop(_guard);
        self.broadcast_runs_updated(workspace);
        Ok(run)
    }

    fn append_log(&self, workspace: &Path, run_id: &str, task_id: &str, line: &str) {
        let path = Self::task_log_file(workspace, run_id, task_id);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(file, "{line}");
        }
        let _ = self.broadcast_tx.send(
            json!({
                "type": "worker_output",
                "workspace": workspace.display().to_string(),
                "run_id": run_id,
                "task_id": task_id,
                "line": line,
            })
            .to_string(),
        );
    }

    pub fn read_task_log(&self, workspace: &Path, run_id: &str, task_id: &str) -> Result<String> {
        if !Self::validate_id(run_id) || !Self::validate_id(task_id) {
            return Err(anyhow!("无效的 run_id 或 task_id"));
        }
        let path = Self::task_log_file(workspace, run_id, task_id);
        if !path.exists() {
            return Ok(String::new());
        }
        let raw = fs::read_to_string(&path)?;
        // 返回末尾最多 60KB 避免超大日志卡顿前端
        let len = raw.len();
        if len <= 60_000 {
            return Ok(raw);
        }
        let mut start = len - 60_000;
        while start < len && !raw.is_char_boundary(start) {
            start += 1;
        }
        Ok(format!("...[日志已截断，显示末尾 60KB]...\n{}", &raw[start..]))
    }

    fn broadcast_runs_updated(&self, workspace: &Path) {
        let _ = self.broadcast_tx.send(
            json!({
                "type": "runs_updated",
                "workspace": workspace.display().to_string(),
            })
            .to_string(),
        );
    }

    fn broadcast_worker_alert(
        &self,
        workspace: &Path,
        run_id: &str,
        task_id: &str,
        status: &str,
        title: &str,
        message: &str,
    ) {
        let _ = self.broadcast_tx.send(
            json!({
                "type": "worker_alert",
                "workspace": workspace.display().to_string(),
                "run_id": run_id,
                "task_id": task_id,
                "status": status,
                "title": title,
                "message": message,
            })
            .to_string(),
        );
    }

    /// 检查前置依赖是否均已完成（Ready 或 Merged）。
    fn unmet_deps(run: &RunRecord, task: &TaskRecord) -> Vec<String> {
        task.deps
            .iter()
            .filter(|dep_id| {
                run.tasks
                    .iter()
                    .find(|t| &t.id == *dep_id)
                    .map(|t| !matches!(t.status, TaskStatus::Ready | TaskStatus::Merged))
                    .unwrap_or(true)
            })
            .cloned()
            .collect()
    }

    /// 异步启动或续跑一个子任务 Worker，立即返回，不阻塞协调者 Turn。
    pub async fn launch_worker(
        self: &Arc<Self>,
        workspace: PathBuf,
        run_id: String,
        task_id: String,
        followup_message: Option<String>,
        backend_override: Option<WorkerBackend>,
    ) -> Result<Value> {
        let run = self.load_run(&workspace, &run_id)?;
        let task = run
            .tasks
            .iter()
            .find(|t| t.id == task_id)
            .cloned()
            .ok_or_else(|| anyhow!("未找到子任务 {task_id}"))?;

        if followup_message.is_none() {
            let unmet = Self::unmet_deps(&run, &task);
            if !unmet.is_empty() {
                return Err(anyhow!(
                    "子任务 {task_id} 的前置依赖尚未完成: {}",
                    unmet.join(", ")
                ));
            }
        }

        if self.is_task_live(&run_id, &task_id) {
            return Err(anyhow!("子任务 {task_id} 正在运行中，请先等待或调用 worker_cancel"));
        }

        let effective_backend = backend_override.unwrap_or(task.backend);

        // 如需 worktree 且尚未创建，先建独立分支与目录
        let (work_dir, branch_name, base_commit) = if task.use_worktree {
            if let Some(existing_wt) = &task.worktree_path
                && Path::new(existing_wt).exists()
            {
                (
                    PathBuf::from(existing_wt),
                    task.branch.clone(),
                    task.base_commit.clone(),
                )
            } else {
                let (wt_path, branch, base) =
                    create_task_worktree(&workspace, &run_id, &task_id)?;
                (wt_path, Some(branch), Some(base))
            }
        } else {
            (workspace.clone(), task.branch.clone(), task.base_commit.clone())
        };

        let cancel = CancellationToken::new();
        self.running
            .lock()
            .unwrap()
            .insert((run_id.clone(), task_id.clone()), cancel.clone());

        let ro_note = if task.read_only {
            "\n0. 【严格只读模式】：严禁修改、新建或删除仓库中的任何文件，仅用于调研、架构拆单或代码审查。"
        } else {
            ""
        };
        let prompt_to_send = match &followup_message {
            Some(msg) => format!(
                "{msg}{ro_note}\n\n（协作约定：若遇到无法自行决断的歧义或阻碍，请以 `[NEED_INPUT]` 开头列出具体问题并停止猜测；完成后请在末尾简洁总结改动文件与验证结果。）"
            ),
            None => format!(
                "{}\n\n---\n协作约定：{ro_note}\n1. 你正在作为 `{}` Worker 执行编排任务 `{}`（{}）。\n2. 若遇到必须由协调者或用户拍板的歧义/阻碍，请直接在回复开头输出 `[NEED_INPUT]` 并说明具体问题，不要盲猜。\n3. 完成后请在末尾给出简洁摘要：改动文件、验证结果、遗留风险。",
                task.prompt,
                effective_backend.label(),
                task.id,
                task.title
            ),
        };

        let existing_session = task.worker_session_id.clone();
        let next_turn = task.turns + 1;
        let is_resume = followup_message.is_some() && existing_session.is_some();

        self.update_task(&workspace, &run_id, &task_id, |t| {
            t.backend = effective_backend;
            t.status = TaskStatus::Running;
            t.branch = branch_name.clone();
            t.worktree_path = if task.use_worktree {
                Some(work_dir.display().to_string())
            } else {
                None
            };
            t.base_commit = base_commit.clone();
            t.escalation = None;
            t.last_error = None;
            t.started_at_ms = Some(automations::now_ms());
            t.finished_at_ms = None;
            t.turns = next_turn;
        })?;

        self.append_log(
            &workspace,
            &run_id,
            &task_id,
            &format!(
                "=== [Turn {}] 启动 {} Worker ({}) ===",
                next_turn,
                effective_backend.label(),
                if is_resume { "resume" } else { "fresh" }
            ),
        );
        if let Some(msg) = &followup_message {
            self.append_log(&workspace, &run_id, &task_id, &format!(">>> 追发指令: {msg}"));
        }

        // 检查对应后端的额度提示（非阻塞读取缓存）
        let quota_hint = self.check_quota_hint(&workspace, effective_backend).await;

        // 后台执行 Worker，结束后自动落盘并事件驱动唤醒主协调者
        let mgr = Arc::clone(self);
        let bg_ws = workspace.clone();
        let bg_run_id = run_id.clone();
        let bg_task_id = task_id.clone();
        let bg_title = task.title.clone();
        let bg_work_dir = work_dir.clone();
        let bg_base_commit = base_commit.clone();
        let bg_use_wt = task.use_worktree;
        let bg_read_only = task.read_only;
        let bg_coord_sid = run.coordinator_session_id.clone();

        tokio::spawn(async move {
            let exec_res = match effective_backend {
                WorkerBackend::Codex => {
                    mgr.run_codex_worker(
                        &bg_ws,
                        &bg_work_dir,
                        &bg_run_id,
                        &bg_task_id,
                        &prompt_to_send,
                        if is_resume {
                            existing_session.as_deref()
                        } else {
                            None
                        },
                        bg_read_only,
                        cancel.clone(),
                    )
                    .await
                }
                WorkerBackend::Agy => {
                    mgr.run_agy_worker(
                        &bg_ws,
                        &bg_work_dir,
                        &bg_run_id,
                        &bg_task_id,
                        &prompt_to_send,
                        if is_resume {
                            existing_session.as_deref()
                        } else {
                            None
                        },
                        cancel.clone(),
                    )
                    .await
                }
                WorkerBackend::Gcode => {
                    mgr.run_gcode_worker(
                        &bg_ws,
                        &bg_work_dir,
                        &bg_run_id,
                        &bg_task_id,
                        &prompt_to_send,
                        cancel.clone(),
                    )
                    .await
                }
            };

            mgr.running
                .lock()
                .unwrap()
                .remove(&(bg_run_id.clone(), bg_task_id.clone()));

            let changed_files = if bg_use_wt {
                collect_changed_files(&bg_work_dir, bg_base_commit.as_deref())
            } else {
                Vec::new()
            };

            match exec_res {
                Ok(out) => {
                    if cancel.is_cancelled() {
                        let _ = mgr.update_task(&bg_ws, &bg_run_id, &bg_task_id, |t| {
                            t.status = TaskStatus::Cancelled;
                            t.finished_at_ms = Some(automations::now_ms());
                            t.changed_files = changed_files.clone();
                        });
                        mgr.append_log(&bg_ws, &bg_run_id, &bg_task_id, "=== Worker 已取消 ===");
                        return;
                    }

                    let trimmed = out.final_text.trim().to_string();
                    let needs_input = detect_escalation(&trimmed);
                    let final_status = if needs_input.is_some() {
                        TaskStatus::WaitingInput
                    } else {
                        TaskStatus::Ready
                    };
                    let summary_snippet = summarize_text(&trimmed, 600);

                    let _ = mgr.update_task(&bg_ws, &bg_run_id, &bg_task_id, |t| {
                        if let Some(sid) = out.session_id.clone() {
                            t.worker_session_id = Some(sid);
                        }
                        t.status = final_status;
                        t.summary = Some(summary_snippet.clone());
                        t.escalation = needs_input.clone();
                        t.changed_files = changed_files.clone();
                        t.finished_at_ms = Some(automations::now_ms());
                    });

                    if let Some(esc) = &needs_input {
                        mgr.append_log(
                            &bg_ws,
                            &bg_run_id,
                            &bg_task_id,
                            &format!("=== [NEED_INPUT] {esc} ==="),
                        );
                        // 只有架构师任务 (T0) 或不存在 T0 时才直接弹窗提醒用户；
                        // 普通子 Worker 的决策先交给架构师 T0 内部拍板，不打扰用户。
                        let has_architect = mgr
                            .load_run(&bg_ws, &bg_run_id)
                            .map(|r| r.tasks.iter().any(|t| t.id.eq_ignore_ascii_case("T0")))
                            .unwrap_or(false);
                        if !has_architect || bg_task_id.eq_ignore_ascii_case("T0") {
                            mgr.broadcast_worker_alert(
                                &bg_ws,
                                &bg_run_id,
                                &bg_task_id,
                                "waiting_input",
                                &format!("架构师 {} 需要你拍板", bg_task_id),
                                esc,
                            );
                        }
                    } else {
                        mgr.append_log(
                            &bg_ws,
                            &bg_run_id,
                            &bg_task_id,
                            "=== Worker 已完成 (ready) ===",
                        );
                    }

                    mgr.wake_coordinator(
                        &bg_ws,
                        &bg_coord_sid,
                        &bg_run_id,
                        &bg_task_id,
                        &bg_title,
                        effective_backend,
                        final_status,
                        &summary_snippet,
                        needs_input.as_deref(),
                        None,
                        &changed_files,
                    )
                    .await;
                }
                Err(err) => {
                    let is_cancelled = cancel.is_cancelled();
                    let err_msg = err.to_string();
                    let status = if is_cancelled {
                        TaskStatus::Cancelled
                    } else {
                        TaskStatus::Failed
                    };
                    let _ = mgr.update_task(&bg_ws, &bg_run_id, &bg_task_id, |t| {
                        t.status = status;
                        t.last_error = Some(err_msg.clone());
                        t.changed_files = changed_files.clone();
                        t.finished_at_ms = Some(automations::now_ms());
                    });
                    mgr.append_log(
                        &bg_ws,
                        &bg_run_id,
                        &bg_task_id,
                        &format!("=== Worker 异常终止: {err_msg} ==="),
                    );
                    if !is_cancelled {
                        mgr.broadcast_worker_alert(
                            &bg_ws,
                            &bg_run_id,
                            &bg_task_id,
                            "failed",
                            &format!("Worker {} 执行失败", bg_task_id),
                            &err_msg,
                        );
                        mgr.wake_coordinator(
                            &bg_ws,
                            &bg_coord_sid,
                            &bg_run_id,
                            &bg_task_id,
                            &bg_title,
                            effective_backend,
                            TaskStatus::Failed,
                            "",
                            None,
                            Some(&err_msg),
                            &changed_files,
                        )
                        .await;
                    }
                }
            }
        });

        Ok(json!({
            "ok": true,
            "run_id": run_id,
            "task_id": task_id,
            "backend": effective_backend.label(),
            "branch": branch_name,
            "worktree_path": if task.use_worktree { Some(work_dir.display().to_string()) } else { None },
            "resumed": is_resume,
            "quota_hint": quota_hint,
            "note": "Worker 已在后台异步启动。请直接结束本轮把控制权交还用户，完成后系统会自动唤醒你。"
        }))
    }

    pub fn cancel_worker(&self, workspace: &Path, run_id: &str, task_id: &str) -> Result<bool> {
        let token = self
            .running
            .lock()
            .unwrap()
            .remove(&(run_id.to_string(), task_id.to_string()));
        if let Some(tok) = token {
            tok.cancel();
            let _ = self.update_task(workspace, run_id, task_id, |t| {
                t.status = TaskStatus::Cancelled;
                t.finished_at_ms = Some(automations::now_ms());
            });
            self.append_log(workspace, run_id, task_id, "=== 已请求中止 Worker ===");
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(crate) fn get_task_diff(
        &self,
        workspace: &Path,
        run_id: &str,
        task_id: &str,
    ) -> Result<GitChangesResp> {
        let run = self.load_run(workspace, run_id)?;
        let task = run
            .tasks
            .iter()
            .find(|t| t.id == task_id)
            .ok_or_else(|| anyhow!("未找到子任务 {task_id}"))?;
        let target_dir = task
            .worktree_path
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .unwrap_or_else(|| workspace.to_path_buf());
        let branch = task.branch.clone().unwrap_or_else(|| {
            git_cmd()
                .arg("-C")
                .arg(&target_dir)
                .args(["rev-parse", "--abbrev-ref", "HEAD"])
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_else(|| "HEAD".into())
        });

        let status_out = git_cmd()
            .arg("-C")
            .arg(&target_dir)
            .args(["status", "--porcelain"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();

        let mut files: Vec<GitChangeItem> = status_out
            .lines()
            .filter(|l| l.len() >= 4)
            .map(|l| GitChangeItem {
                status: l[..2].trim().to_string(),
                path: l[3..].trim().to_string(),
            })
            .collect();

        // 若有 base_commit，补充已提交的改动文件
        if let Some(base) = &task.base_commit {
            let committed = git_cmd()
                .arg("-C")
                .arg(&target_dir)
                .args(["diff", "--name-status", base, "HEAD"])
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            for line in committed.lines() {
                let mut parts = line.splitn(2, '\t');
                if let (Some(st), Some(p)) = (parts.next(), parts.next())
                    && !files.iter().any(|f| f.path == p)
                {
                    files.push(GitChangeItem {
                        status: st.trim().to_string(),
                        path: p.trim().to_string(),
                    });
                }
            }
        }

        let diff_args: Vec<&str> = if let Some(base) = &task.base_commit {
            vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv", base]
        } else {
            vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv"]
        };
        let diff_raw = git_cmd()
            .arg("-C")
            .arg(&target_dir)
            .args(&diff_args)
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        let diff: String = diff_raw.chars().take(60_000).collect();

        Ok(GitChangesResp {
            is_git_repo: true,
            branch,
            files,
            diff,
        })
    }

    pub fn merge_task(
        &self,
        workspace: &Path,
        run_id: &str,
        task_id: &str,
    ) -> Result<Value> {
        let run = self.load_run(workspace, run_id)?;
        let task = run
            .tasks
            .iter()
            .find(|t| t.id == task_id)
            .cloned()
            .ok_or_else(|| anyhow!("未找到子任务 {task_id}"))?;

        if self.is_task_live(run_id, task_id) {
            return Err(anyhow!("子任务 {task_id} 仍在运行，无法合并"));
        }

        let Some(branch) = task.branch.clone() else {
            // 非 worktree 任务直接在主目录完成，直接标为 Merged
            self.update_task(workspace, run_id, task_id, |t| {
                t.status = TaskStatus::Merged;
            })?;
            return Ok(json!({
                "ok": true,
                "task_id": task_id,
                "message": "该任务直接在主工作区运行，已标记为已合并"
            }));
        };

        // 1. 若 worktree 里还有未提交改动，先提交到该任务分支
        if let Some(wt_str) = &task.worktree_path
            && Path::new(wt_str).exists()
        {
            let st = git_cmd()
                .arg("-C")
                .arg(wt_str)
                .args(["status", "--porcelain"])
                .output()?;
            if !String::from_utf8_lossy(&st.stdout).trim().is_empty() {
                let add_out = git_cmd()
                    .arg("-C")
                    .arg(wt_str)
                    .args(["add", "-A", "--", ".", ":(icase,exclude).gcode"])
                    .output()?;
                if !add_out.status.success() {
                    return Err(anyhow!(
                        "在 worktree 中暂存改动失败: {}",
                        String::from_utf8_lossy(&add_out.stderr).trim()
                    ));
                }
                let msg = format!("gcode({run_id}/{task_id}): {}", task.title);
                let commit_out = git_cmd()
                    .arg("-C")
                    .arg(wt_str)
                    .args(["commit", "-m", &msg])
                    .output()?;
                if !commit_out.status.success() {
                    let stderr = String::from_utf8_lossy(&commit_out.stderr);
                    if !stderr.contains("nothing to commit") {
                        return Err(anyhow!("提交 worktree 分支失败: {}", stderr.trim()));
                    }
                }
            }
        }

        // 2. 在主工作区合并该分支
        let merge_msg = format!("Merge gcode worker {task_id}: {}", task.title);
        let merge_out = git_cmd()
            .arg("-C")
            .arg(workspace)
            .args(["merge", "--no-ff", &branch, "-m", &merge_msg])
            .output()?;
        if !merge_out.status.success() {
            let stdout = String::from_utf8_lossy(&merge_out.stdout).to_string();
            let stderr = String::from_utf8_lossy(&merge_out.stderr).to_string();
            let _ = git_cmd()
                .arg("-C")
                .arg(workspace)
                .args(["merge", "--abort"])
                .output();
            return Err(anyhow!(
                "合并分支 `{branch}` 发生冲突（已自动回滚 merge，保持主工作区干净）：\n{}\n{}",
                stdout.trim(),
                stderr.trim()
            ));
        }

        // 3. 清理 worktree 与临时分支
        if let Some(wt_str) = &task.worktree_path {
            let _ = git_cmd()
                .arg("-C")
                .arg(workspace)
                .args(["worktree", "remove", "--force", wt_str])
                .output();
            let _ = fs::remove_dir_all(wt_str);
        }
        let _ = git_cmd()
            .arg("-C")
            .arg(workspace)
            .args(["branch", "-D", &branch])
            .output();

        self.update_task(workspace, run_id, task_id, |t| {
            t.status = TaskStatus::Merged;
            t.worktree_path = None;
        })?;
        self.append_log(
            workspace,
            run_id,
            task_id,
            &format!("=== 已合并分支 `{branch}` 并清理 worktree ==="),
        );

        Ok(json!({
            "ok": true,
            "task_id": task_id,
            "merged_branch": branch,
            "message": format!("已将 `{branch}` 合并到当前分支并清理临时 worktree")
        }))
    }

    pub fn cleanup_run(&self, workspace: &Path, run_id: &str) -> Result<usize> {
        let run = self.load_run(workspace, run_id)?;
        let mut cleaned = 0usize;
        for task in &run.tasks {
            if self.is_task_live(run_id, &task.id) {
                continue;
            }
            if let Some(wt) = &task.worktree_path {
                let _ = git_cmd()
                    .arg("-C")
                    .arg(workspace)
                    .args(["worktree", "remove", "--force", wt])
                    .output();
                let _ = fs::remove_dir_all(wt);
                cleaned += 1;
            }
            if let Some(branch) = &task.branch
                && task.status != TaskStatus::Merged
            {
                let _ = git_cmd()
                    .arg("-C")
                    .arg(workspace)
                    .args(["branch", "-D", branch])
                    .output();
            }
            let _ = self.update_task(workspace, run_id, &task.id, |t| {
                t.worktree_path = None;
            });
        }
        Ok(cleaned)
    }

    async fn check_quota_hint(&self, workspace: &Path, backend: WorkerBackend) -> Option<String> {
        let server = self.server.get()?.upgrade()?;
        let items = server.quota_cache.get_or_refresh(workspace, false).await;
        let target_kind = match backend {
            WorkerBackend::Codex => "codex",
            WorkerBackend::Agy => "antigravity",
            WorkerBackend::Gcode => return None,
        };
        let item = items.iter().find(|i| i.provider_kind == target_kind)?;
        if item.level == "danger" || item.level == "warn" {
            Some(format!("注意：{} 当前额度状态 {} ({})", item.profile, item.level, item.label))
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn wake_coordinator(
        &self,
        workspace: &Path,
        coordinator_session_id: &str,
        run_id: &str,
        task_id: &str,
        task_title: &str,
        backend: WorkerBackend,
        status: TaskStatus,
        summary: &str,
        escalation: Option<&str>,
        error: Option<&str>,
        changed_files: &[String],
    ) {
        let Some(server) = self.server.get().and_then(|w| w.upgrade()) else {
            return;
        };
        let actor = {
            let sessions = server.sessions.read().await;
            sessions
                .get(&(workspace.to_path_buf(), coordinator_session_id.to_string()))
                .cloned()
        };
        let Some(actor) = actor else {
            return;
        };

        // 顺带附上当前 Run 剩余任务简况，方便协调者立刻决定下一步（推进依赖 / 打回 / 汇总）
        let run_overview = self
            .load_run(workspace, run_id)
            .map(|r| {
                r.tasks
                    .iter()
                    .map(|t| format!("- {} ({}, {:?}): {}", t.id, t.backend.label(), t.status, t.title))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();

        let files_line = if changed_files.is_empty() {
            "(无独立 worktree 变更文件)".to_string()
        } else {
            changed_files.join(", ")
        };

        let mut msg = format!(
            "[ORCHESTRATION_EVENT]\nRun: `{run_id}` | Task: `{task_id}` ({task_title}) | Backend: `{}` | Status: `{status:?}`\n变更文件: {files_line}\n",
            backend.label()
        );
        let has_architect = self
            .load_run(workspace, run_id)
            .map(|r| r.tasks.iter().any(|t| t.id.eq_ignore_ascii_case("T0")))
            .unwrap_or(false);
        let is_architect = task_id.eq_ignore_ascii_case("T0");

        if let Some(esc) = escalation {
            if has_architect && !is_architect {
                msg.push_str(&format!(
                    "\n子 Worker `{task_id}` 提出技术/口径疑问 (`[NEED_INPUT]`):\n{esc}\n\n【重要路由规则】不要直接打扰用户！请先调用 `worker_send(run_id, \"T0\", ...)` 请架构师 `T0` 拍板；待 `T0` 给出决策后再转发给 `{task_id}` 继续执行。只有当架构师 `T0` 也明确返回 `[NEED_INPUT]` 时才调用 `ask_user` 询问用户。\n"
                ));
            } else {
                msg.push_str(&format!(
                    "\n架构师 `{task_id}` 请求决策 (`[NEED_INPUT]`):\n{esc}\n\n如果你能直接基于已有需求答复，请调用 `worker_send` 回复它；如果确需用户拍板，请整理成简洁选项调用 `ask_user` 一次性询问用户。\n"
                ));
            }
        } else if let Some(err) = error {
            msg.push_str(&format!("\n错误信息:\n{err}\n\n请决定是用 `worker_send` 修复重试、换后端重跑，还是向用户汇报。\n"));
        } else {
            msg.push_str(&format!("\nWorker 交付摘要:\n{summary}\n"));
        }
        if !run_overview.is_empty() {
            msg.push_str(&format!("\n当前 Run 任务状态:\n{run_overview}\n"));
        }
        msg.push_str("\n请根据当前状态决定下一步：推进已满足依赖的后续任务（`worker_spawn`）、打回修改（`worker_send`）、合并验收（`run_merge`），或若仍有其他并行任务在跑则简要同步进展并结束本轮等待。");

        let cancel = CancellationToken::new();
        let _ = actor
            .enqueue(cancel.clone(), false, |turn| {
                *turn += 1;
                SessionTask::Prompt {
                    turn_id: *turn,
                    prompt: msg,
                    images: Vec::new(),
                    cancel,
                    done_tx: None,
                }
            })
            .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_codex_worker(
        &self,
        workspace: &Path,
        work_dir: &Path,
        run_id: &str,
        task_id: &str,
        prompt: &str,
        resume_session_id: Option<&str>,
        read_only: bool,
        cancel: CancellationToken,
    ) -> Result<WorkerExecOutput> {
        let exe = resolve_codex_executable()?;
        let mut cmd = tokio::process::Command::new(&exe);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.current_dir(work_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let codex_model = resolve_codex_default_model();
        if let Some(sid) = resume_session_id {
            cmd.args([
                "exec",
                "resume",
                "--json",
                "-c",
                "model_reasoning_effort=\"medium\"",
            ]);
            if let Some(m) = &codex_model {
                cmd.args(["-m", m]);
            }
            if read_only {
                cmd.args(["-s", "read-only"]);
            } else {
                cmd.arg("--dangerously-bypass-approvals-and-sandbox");
            }
            cmd.args([sid, "-"]);
        } else {
            cmd.args([
                "exec",
                "--json",
                "-c",
                "model_reasoning_effort=\"medium\"",
            ]);
            if let Some(m) = &codex_model {
                cmd.args(["-m", m]);
            }
            if read_only {
                cmd.args(["-s", "read-only"]);
            } else {
                cmd.arg("--dangerously-bypass-approvals-and-sandbox");
            }
            cmd.args(["--skip-git-repo-check", "-"]);
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 codex CLI 失败 ({})", exe.display()))?;

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(prompt.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }

        let stdout = child.stdout.take().ok_or_else(|| anyhow!("无法读取 codex stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| anyhow!("无法读取 codex stderr"))?;

        let mut out_lines = BufReader::new(stdout).lines();
        let mut err_lines = BufReader::new(stderr).lines();

        let mut session_id = resume_session_id.map(str::to_string);
        let mut last_agent_text = String::new();
        let mut last_json_error: Option<String> = None;
        let mut stderr_tail = Vec::new();
        let mut out_eof = false;
        let mut err_eof = false;

        while !out_eof || !err_eof {
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Err(anyhow!("Worker 已被取消"));
                }
                line = out_lines.next_line(), if !out_eof => {
                    match line {
                        Ok(Some(l)) => {
                            if let Ok(v) = serde_json::from_str::<Value>(&l) {
                                if let Some(tid) = v.get("thread_id").and_then(|x| x.as_str())
                                    .or_else(|| v.get("session_id").and_then(|x| x.as_str()))
                                {
                                    if session_id.as_deref() != Some(tid) {
                                        session_id = Some(tid.to_string());
                                        let _ = self.update_task(workspace, run_id, task_id, |t| {
                                            t.worker_session_id = Some(tid.to_string());
                                        });
                                    }
                                }
                                if let Some((log_line, maybe_final)) = parse_codex_json_event(&v) {
                                    if let Some(err_text) = log_line.strip_prefix("[error] ") {
                                        last_json_error = Some(err_text.to_string());
                                    }
                                    self.append_log(workspace, run_id, task_id, &log_line);
                                    if let Some(final_t) = maybe_final {
                                        last_agent_text = final_t;
                                    }
                                }
                            } else if !l.trim().is_empty() {
                                self.append_log(workspace, run_id, task_id, &l);
                            }
                        }
                        _ => out_eof = true,
                    }
                }
                line = err_lines.next_line(), if !err_eof => {
                    match line {
                        Ok(Some(l)) => {
                            if !l.trim().is_empty() {
                                stderr_tail.push(l.clone());
                                if stderr_tail.len() > 20 {
                                    stderr_tail.remove(0);
                                }
                                self.append_log(workspace, run_id, task_id, &format!("[stderr] {l}"));
                            }
                        }
                        _ => err_eof = true,
                    }
                }
            }
        }

        let status = child.wait().await?;
        if !status.success() && last_agent_text.is_empty() {
            let detail = last_json_error
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| stderr_tail.join("\n"));
            return Err(anyhow!(
                "codex 退出码 {:?}: {}",
                status.code(),
                detail
            ));
        }

        Ok(WorkerExecOutput {
            session_id,
            final_text: if last_agent_text.is_empty() {
                "codex 已完成执行（未返回文本摘要，请查看日志或 Diff）。".to_string()
            } else {
                last_agent_text
            },
        })
    }

    async fn run_agy_worker(
        &self,
        workspace: &Path,
        work_dir: &Path,
        run_id: &str,
        task_id: &str,
        prompt: &str,
        resume_session_id: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<WorkerExecOutput> {
        let exe = resolve_agy_executable()?;
        let mut cmd = tokio::process::Command::new(&exe);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.current_dir(work_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        cmd.args([
            "--output-format",
            "stream-json",
            "--model",
            "gemini-4-neon-medium",
            "--effort",
            "medium",
            "--dangerously-skip-permissions",
        ]);
        if let Some(sid) = resume_session_id {
            cmd.args(["--resume", sid]);
        }
        cmd.args(["-p", prompt]);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 agy CLI 失败 ({})", exe.display()))?;

        let stdout = child.stdout.take().ok_or_else(|| anyhow!("无法读取 agy stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| anyhow!("无法读取 agy stderr"))?;

        let mut out_lines = BufReader::new(stdout).lines();
        let mut err_lines = BufReader::new(stderr).lines();

        let mut session_id = resume_session_id.map(str::to_string);
        let mut accumulated_text = String::new();
        let mut pending_text_buf = String::new();
        let mut final_result_text: Option<String> = None;
        let mut stderr_tail = Vec::new();
        let mut out_eof = false;
        let mut err_eof = false;

        while !out_eof || !err_eof {
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Err(anyhow!("Worker 已被取消"));
                }
                line = out_lines.next_line(), if !out_eof => {
                    match line {
                        Ok(Some(l)) => {
                            if let Ok(v) = serde_json::from_str::<Value>(&l) {
                                if let Some(cid) = v
                                    .get("conversation_id")
                                    .and_then(|x| x.as_str())
                                    .or_else(|| {
                                        v.pointer("/step_update/conversation_id")
                                            .and_then(|x| x.as_str())
                                    })
                                    .or_else(|| {
                                        v.pointer("/result/conversation_id")
                                            .and_then(|x| x.as_str())
                                    })
                                    .or_else(|| v.get("session_id").and_then(|x| x.as_str()))
                                    .filter(|s| !s.is_empty())
                                {
                                    if session_id.as_deref() != Some(cid) {
                                        session_id = Some(cid.to_string());
                                        let _ = self.update_task(workspace, run_id, task_id, |t| {
                                            t.worker_session_id = Some(cid.to_string());
                                        });
                                    }
                                }
                                let (log_line, delta, final_res) = parse_agy_json_event(&v);
                                if let Some(d) = delta {
                                    accumulated_text.push_str(&d);
                                    pending_text_buf.push_str(&d);
                                    while let Some(nl) = pending_text_buf.find('\n') {
                                        let complete = pending_text_buf[..nl].trim_end_matches('\r').to_string();
                                        pending_text_buf.drain(..=nl);
                                        if !complete.trim().is_empty() {
                                            self.append_log(workspace, run_id, task_id, &complete);
                                        }
                                    }
                                }
                                if let Some(ll) = log_line {
                                    if !pending_text_buf.trim().is_empty() {
                                        let flushed = std::mem::take(&mut pending_text_buf);
                                        self.append_log(workspace, run_id, task_id, flushed.trim_end());
                                    }
                                    self.append_log(workspace, run_id, task_id, &ll);
                                }
                                if let Some(fr) = final_res {
                                    if !pending_text_buf.trim().is_empty() {
                                        let flushed = std::mem::take(&mut pending_text_buf);
                                        self.append_log(workspace, run_id, task_id, flushed.trim_end());
                                    }
                                    final_result_text = Some(fr);
                                }
                            } else if !l.trim().is_empty() {
                                self.append_log(workspace, run_id, task_id, &l);
                            }
                        }
                        _ => out_eof = true,
                    }
                }
                line = err_lines.next_line(), if !err_eof => {
                    match line {
                        Ok(Some(l)) => {
                            if !l.trim().is_empty() {
                                stderr_tail.push(l.clone());
                                if stderr_tail.len() > 20 {
                                    stderr_tail.remove(0);
                                }
                                self.append_log(workspace, run_id, task_id, &format!("[stderr] {l}"));
                            }
                        }
                        _ => err_eof = true,
                    }
                }
            }
        }

        let status = child.wait().await?;
        let final_text = final_result_text
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(accumulated_text);
        if !status.success() && final_text.trim().is_empty() {
            return Err(anyhow!(
                "agy 退出码 {:?}: {}",
                status.code(),
                stderr_tail.join("\n")
            ));
        }

        Ok(WorkerExecOutput {
            session_id,
            final_text: if final_text.trim().is_empty() {
                "agy 已完成执行（未返回文本摘要，请查看日志或 Diff）。".to_string()
            } else {
                final_text
            },
        })
    }

    async fn run_gcode_worker(
        &self,
        workspace: &Path,
        work_dir: &Path,
        run_id: &str,
        task_id: &str,
        prompt: &str,
        cancel: CancellationToken,
    ) -> Result<WorkerExecOutput> {
        let provider_settings = load_provider_settings(workspace);
        let cfg = if let Some(p) = &provider_settings.default_profile {
            resolve_provider_model(workspace, p, provider_settings.default_model.as_deref())
                .unwrap_or_else(|_| crate::default_fallback_config())
        } else if let Some(first) = list_available_profiles(workspace).first() {
            resolve_profile(workspace, first).unwrap_or_else(|_| crate::default_fallback_config())
        } else {
            crate::default_fallback_config()
        };

        let store_path = Self::runs_dir(workspace)
            .join(run_id)
            .join(format!("{task_id}.jsonl"));
        if let Some(parent) = store_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let store = EventStore::open_or_create(&store_path)?;
        let turn_id = store.last_turn_id() + 1;
        let provider = build_provider(&cfg);
        let profile = ModelProfile::for_model(cfg.family, &cfg.model_id);
        let system_prompt = build_default_system_prompt(work_dir);

        let mut runtime = AgentRuntime::new(
            work_dir,
            provider,
            profile,
            default_core_registry(),
            store,
            Arc::new(AutoApproveHandler),
            system_prompt,
        );
        runtime.policy.set_mode(PermissionMode::Yolo);
        runtime.max_steps_per_turn = 64;
        runtime.enable_ask_user_tool(Arc::new(AutoQuestionHandler));

        let (notif_tx, mut notif_rx) = mpsc::unbounded_channel::<ServerNotification>();
        let log_ws = workspace.to_path_buf();
        let log_run = run_id.to_string();
        let log_task = task_id.to_string();
        let bcast = self.broadcast_tx.clone();
        let log_path = Self::task_log_file(&log_ws, &log_run, &log_task);

        let collector = tokio::spawn(async move {
            let mut last_msg = String::new();
            while let Some(n) = notif_rx.recv().await {
                let maybe_line = match n {
                    ServerNotification::ToolStarted {
                        tool_name, action, ..
                    } => Some(format!("[tool] {tool_name}: {action}")),
                    ServerNotification::EventAppended { event } => match event.kind {
                        EventKind::AssistantMessage { content, .. } => {
                            if !content.trim().is_empty() {
                                last_msg = content.clone();
                                Some(content)
                            } else {
                                None
                            }
                        }
                        EventKind::Error { message } => Some(format!("[error] {message}")),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(line) = maybe_line {
                    if let Some(parent) = log_path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_path) {
                        let _ = writeln!(f, "{line}");
                    }
                    let _ = bcast.send(
                        json!({
                            "type": "worker_output",
                            "workspace": log_ws.display().to_string(),
                            "run_id": log_run,
                            "task_id": log_task,
                            "line": line,
                        })
                        .to_string(),
                    );
                }
            }
            last_msg
        });

        let turn_res = runtime
            .run_turn_with_images(turn_id, prompt.to_string(), Vec::new(), cancel, &notif_tx)
            .await;
        drop(notif_tx);
        let final_text = collector.await.unwrap_or_default();
        turn_res?;

        Ok(WorkerExecOutput {
            session_id: Some(format!("{run_id}/{task_id}")),
            final_text: if final_text.trim().is_empty() {
                "gcode Worker 已完成执行。".to_string()
            } else {
                final_text
            },
        })
    }
}

struct WorkerExecOutput {
    session_id: Option<String>,
    final_text: String,
}

fn resolve_codex_default_model() -> Option<String> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()?;
    let cache_path = PathBuf::from(home).join(".codex").join("models_cache.json");
    let raw = fs::read_to_string(cache_path).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let models = v.get("models")?.as_array()?;
    // 优先取账号当前可用列表中第一个公开可见模型（如 gpt-6-luna），避免写死过期模型名导致 ChatGPT 账号报错
    models
        .iter()
        .find(|m| m.get("visibility").and_then(|x| x.as_str()) == Some("list"))
        .and_then(|m| m.get("slug").and_then(|x| x.as_str()))
        .map(str::to_string)
}

fn resolve_codex_executable() -> Result<PathBuf> {
    if which_exists("codex") {
        return Ok(PathBuf::from("codex"));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("Programs/OpenAI/Codex/bin/codex.exe");
        if p.exists() {
            return Ok(p);
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        let p = PathBuf::from(appdata).join("npm/codex.cmd");
        if p.exists() {
            return Ok(p);
        }
    }
    Err(anyhow!("未找到 codex CLI，请确认已安装并在 PATH 中"))
}

fn resolve_agy_executable() -> Result<PathBuf> {
    if which_exists("agy") {
        return Ok(PathBuf::from("agy"));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("agy/bin/agy.exe");
        if p.exists() {
            return Ok(p);
        }
    }
    Err(anyhow!("未找到 agy (Antigravity) CLI，请确认已安装并在 PATH 中"))
}

fn which_exists(bin: &str) -> bool {
    let mut cmd = Command::new(if cfg!(windows) { "where" } else { "which" });
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.arg(bin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn create_task_worktree(
    repo_root: &Path,
    run_id: &str,
    task_id: &str,
) -> Result<(PathBuf, String, String)> {
    let is_repo = git_cmd()
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
        .unwrap_or(false);
    if !is_repo {
        return Err(anyhow!("当前工作区不是 Git 仓库，无法为任务创建独立 worktree"));
    }

    let base_out = git_cmd()
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "HEAD"])
        .output()?;
    if !base_out.status.success() {
        return Err(anyhow!("无法获取当前 HEAD 提交（仓库可能尚无任何提交）"));
    }
    let base_commit = String::from_utf8_lossy(&base_out.stdout).trim().to_string();

    let short_run: String = run_id.chars().rev().take(6).collect::<String>().chars().rev().collect();
    let branch = format!("gcode/{short_run}/{task_id}");
    let wt_dir = gcode_protocol::workspace_state_dir(repo_root)
        .join("worktrees")
        .join(format!("{short_run}_{task_id}"));
    if let Some(parent) = wt_dir.parent() {
        fs::create_dir_all(parent)?;
    }
    if wt_dir.exists() {
        let _ = git_cmd()
            .arg("-C")
            .arg(repo_root)
            .args(["worktree", "remove", "--force", &wt_dir.to_string_lossy()])
            .output();
        let _ = fs::remove_dir_all(&wt_dir);
    }
    let _ = git_cmd()
        .arg("-C")
        .arg(repo_root)
        .args(["branch", "-D", &branch])
        .output();

    let out = git_cmd()
        .arg("-C")
        .arg(repo_root)
        .args([
            "worktree",
            "add",
            "-b",
            &branch,
            &wt_dir.to_string_lossy(),
            "HEAD",
        ])
        .output()?;
    if !out.status.success() {
        return Err(anyhow!(
            "创建 worktree 失败: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok((wt_dir, branch, base_commit))
}

fn collect_changed_files(work_dir: &Path, base_commit: Option<&str>) -> Vec<String> {
    let mut files = Vec::new();
    if let Ok(out) = git_cmd()
        .arg("-C")
        .arg(work_dir)
        .args(["status", "--porcelain"])
        .output()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if line.len() >= 4 {
                let p = line[3..].trim().to_string();
                if !p.is_empty() && !files.contains(&p) {
                    files.push(p);
                }
            }
        }
    }
    if let Some(base) = base_commit
        && let Ok(out) = git_cmd()
            .arg("-C")
            .arg(work_dir)
            .args(["diff", "--name-only", base, "HEAD"])
            .output()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let p = line.trim().to_string();
            if !p.is_empty() && !files.contains(&p) {
                files.push(p);
            }
        }
    }
    files
}

fn trim_escalation_body(raw: &str) -> String {
    let trimmed = raw.trim();
    // 截断到正文分隔线或下一章节标题，避免把整篇报告吞进「待决策」横幅
    let mut end = trimmed.len();
    for sep in ["\n---", "\r\n---", " --- ", "\n## ", "\r\n## ", "\n# ", "\r\n# "] {
        if let Some(pos) = trimmed.find(sep)
            && pos < end
        {
            end = pos;
        }
    }
    let slice = trimmed[..end].trim();
    summarize_text(slice, 600)
}

fn detect_escalation(text: &str) -> Option<String> {
    let trimmed = text.trim();
    for tag in ["[NEED_INPUT]", "[ESCALATE]", "【需要决策】", "【需确认】"] {
        if let Some(rest) = trimmed.strip_prefix(tag) {
            let body = trim_escalation_body(rest);
            if !body.is_empty() {
                return Some(body);
            }
        }
        if let Some(idx) = trimmed.find(tag) {
            let body = trim_escalation_body(&trimmed[idx + tag.len()..]);
            if !body.is_empty() {
                return Some(body);
            }
        }
    }
    None
}

fn summarize_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let head: String = trimmed.chars().take(max_chars).collect();
    format!("{head}...")
}

fn parse_codex_json_event(v: &Value) -> Option<(String, Option<String>)> {
    let kind = v.get("type").and_then(|x| x.as_str())?;
    match kind {
        "thread.started" => {
            let tid = v.get("thread_id").and_then(|x| x.as_str()).unwrap_or("");
            Some((format!("[codex] thread started: {tid}"), None))
        }
        "item.completed" => {
            let item = v.get("item")?;
            let itype = item.get("type").and_then(|x| x.as_str()).unwrap_or("");
            match itype {
                "agent_message" => {
                    let text = item.get("text").and_then(|x| x.as_str()).unwrap_or("");
                    if text.trim().is_empty() {
                        None
                    } else {
                        Some((text.to_string(), Some(text.to_string())))
                    }
                }
                "command_execution" => {
                    let cmd = item.get("command").and_then(|x| x.as_str()).unwrap_or("");
                    let code = item.get("exit_code").and_then(|x| x.as_i64());
                    Some((format!("[cmd] {cmd} (exit={code:?})"), None))
                }
                "file_change" => {
                    let changes = item
                        .get("changes")
                        .and_then(|x| x.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|c| c.get("path").and_then(|p| p.as_str()))
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default();
                    Some((format!("[edit] {changes}"), None))
                }
                "reasoning" => {
                    let text = item.get("text").and_then(|x| x.as_str()).unwrap_or("");
                    if text.trim().is_empty() {
                        None
                    } else {
                        Some((format!("[think] {}", summarize_text(text, 160)), None))
                    }
                }
                _ => None,
            }
        }
        "error" | "turn.failed" => {
            let msg = v
                .get("message")
                .and_then(|x| x.as_str())
                .or_else(|| v.pointer("/error/message").and_then(|x| x.as_str()))
                .unwrap_or("unknown error");
            Some((format!("[error] {msg}"), None))
        }
        _ => None,
    }
}

fn format_agy_tool_params(params: Option<&Value>) -> String {
    let Some(obj) = params.and_then(|v| v.as_object()) else {
        return String::new();
    };
    for key in [
        "CommandLine",
        "command",
        "Path",
        "AbsolutePath",
        "DirectoryPath",
        "SearchPath",
        "Query",
        "Pattern",
        "TargetFile",
    ] {
        if let Some(s) = obj.get(key).and_then(|v| v.as_str())
            && !s.trim().is_empty()
        {
            return format!(" ({})", summarize_text(s, 100));
        }
    }
    String::new()
}

fn parse_agy_json_event(v: &Value) -> (Option<String>, Option<String>, Option<String>) {
    // 1. Antigravity CLI v1.5+ 真实 stream-json 协议：{"event": "init" | "step_update" | "result", ...}
    if let Some(ev) = v.get("event").and_then(|x| x.as_str()) {
        match ev {
            "init" => {
                let model = v
                    .pointer("/init/model")
                    .and_then(|x| x.as_str())
                    .unwrap_or("agy");
                let cid = v
                    .get("conversation_id")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let short_cid: String = cid.chars().take(8).collect();
                return (
                    Some(format!("[agy] 已连接会话 {short_cid} (model={model})")),
                    None,
                    None,
                );
            }
            "step_update" => {
                if let Some(su) = v.get("step_update") {
                    let stype = su.get("step_type").and_then(|x| x.as_str()).unwrap_or("");
                    let state = su.get("state").and_then(|x| x.as_str()).unwrap_or("");
                    if stype == "tool" {
                        let tname = su
                            .get("tool_name")
                            .and_then(|x| x.as_str())
                            .or_else(|| su.pointer("/tool_info/name").and_then(|x| x.as_str()))
                            .unwrap_or("tool");
                        if state == "DONE" {
                            let dur = su
                                .get("duration_seconds")
                                .and_then(|x| x.as_f64())
                                .map(|d| format!(" ({d:.1}s)"))
                                .unwrap_or_default();
                            return (Some(format!("[tool ✓] {tname}{dur}")), None, None);
                        } else {
                            let hint = format_agy_tool_params(su.pointer("/tool_info/parameters"));
                            return (Some(format!("[tool] {tname}{hint}")), None, None);
                        }
                    }
                    if let Some(td) = su.get("text_delta").and_then(|x| x.as_str())
                        && !td.is_empty()
                    {
                        // text_delta 按 token 分片到达，交给调用方按换行缓冲输出，避免碎片换行
                        return (None, Some(td.to_string()), None);
                    }
                    if let Some(th) = su.get("thinking_delta").and_then(|x| x.as_str())
                        && !th.trim().is_empty()
                    {
                        return (
                            Some(format!("[think] {}", summarize_text(th, 180))),
                            None,
                            None,
                        );
                    }
                }
                return (None, None, None);
            }
            "result" => {
                if let Some(res_obj) = v.get("result").and_then(|x| x.as_object()) {
                    let status = res_obj
                        .get("status")
                        .and_then(|x| x.as_str())
                        .unwrap_or("");
                    if status == "ERROR" {
                        let err = res_obj
                            .get("error")
                            .and_then(|x| x.as_str())
                            .unwrap_or("agy 执行返回错误");
                        return (Some(format!("[error] {err}")), None, None);
                    }
                    if let Some(resp) = res_obj.get("response").and_then(|x| x.as_str())
                        && !resp.trim().is_empty()
                    {
                        let dur = res_obj
                            .get("duration_seconds")
                            .and_then(|x| x.as_f64())
                            .map(|d| format!(" ({d:.1}s)"))
                            .unwrap_or_default();
                        return (
                            Some(format!("[agy] 完成{dur}")),
                            None,
                            Some(resp.to_string()),
                        );
                    }
                }
                return (None, None, None);
            }
            _ => {}
        }
    }

    // 2. 兼容其他 JSON 输出形态
    let kind = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
    if kind == "result"
        && let Some(res) = v.get("result").and_then(|x| x.as_str())
    {
        return (Some(res.to_string()), None, Some(res.to_string()));
    }
    if let Some(text) = v.get("text").and_then(|x| x.as_str())
        && !text.is_empty()
    {
        return (Some(text.to_string()), Some(text.to_string()), None);
    }
    if let Some(content) = v.pointer("/message/content").and_then(|x| x.as_str())
        && !content.is_empty()
    {
        return (Some(content.to_string()), Some(content.to_string()), None);
    }
    (None, None, None)
}

// ========================= 协调者工具集 =========================

pub fn register_orchestration_tools(
    registry: &mut gcode_tools::ToolRegistry,
    manager: Arc<OrchestratorManager>,
    coordinator_session_id: String,
) {
    registry.register(Arc::new(RunCreateTool {
        manager: manager.clone(),
        coordinator_session_id,
    }));
    registry.register(Arc::new(RunAddTasksTool {
        manager: manager.clone(),
    }));
    registry.register(Arc::new(RunStatusTool {
        manager: manager.clone(),
    }));
    registry.register(Arc::new(WorkerSpawnTool {
        manager: manager.clone(),
    }));
    registry.register(Arc::new(WorkerSendTool {
        manager: manager.clone(),
    }));
    registry.register(Arc::new(WorkerCancelTool {
        manager: manager.clone(),
    }));
    registry.register(Arc::new(RunMergeTool { manager }));
}

struct RunCreateTool {
    manager: Arc<OrchestratorManager>,
    coordinator_session_id: String,
}

#[async_trait]
impl Tool for RunCreateTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "run_create".to_string(),
            description: "创建一个持久化的多 Agent 编排任务单（Run），定义子任务列表、各自后端（gcode/codex/agy）、依赖关系（deps）与是否隔离 worktree。创建后用 worker_spawn 并行派发。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("goal", json!({ "type": "string", "description": "本次编排的总体目标" })),
                    (
                        "tasks",
                        json!({
                            "type": "array",
                            "description": "子任务清单",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string", "description": "短 ID，如 T1、T2" },
                                    "title": { "type": "string", "description": "子任务标题" },
                                    "prompt": { "type": "string", "description": "给 Worker 的完整自包含任务说明" },
                                    "backend": { "type": "string", "enum": ["agy", "codex", "gcode"], "description": "执行后端（省略时自动优先选择本机可用的 agy -> codex -> gcode）" },
                                    "deps": { "type": "array", "items": { "type": "string" }, "description": "前置依赖任务 ID 列表" },
                                    "use_worktree": { "type": "boolean", "description": "写代码任务建议设为 true，在独立分支 worktree 中隔离修改" },
                                    "read_only": { "type": "boolean", "description": "架构拆单或代码审查任务设为 true（只读不改文件，不建 worktree）" }
                                },
                                "required": ["id", "title", "prompt"]
                            }
                        }),
                    ),
                ],
                vec!["goal", "tasks"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        #[derive(Deserialize)]
        struct Args {
            goal: String,
            tasks: Vec<CreateTaskSpec>,
        }
        let parsed: Args = match serde_json::from_value(args) {
            Ok(v) => v,
            Err(e) => {
                return ToolOutput {
                    content: format!("run_create 参数错误: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };
        match self.manager.create_run(
            &ctx.workspace_root,
            &self.coordinator_session_id,
            parsed.goal,
            parsed.tasks,
        ) {
            Ok(run) => ToolOutput {
                content: serde_json::to_string_pretty(&run).unwrap_or_default(),
                is_error: false,
                images: Vec::new(),
            },
            Err(e) => ToolOutput {
                content: format!("创建编排任务单失败: {e}"),
                is_error: true,
                images: Vec::new(),
            },
        }
    }
}

struct RunAddTasksTool {
    manager: Arc<OrchestratorManager>,
}

#[async_trait]
impl Tool for RunAddTasksTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "run_add_tasks".to_string(),
            description: "向已有编排任务单（Run）追加新的子任务（例如架构师任务 T0 产出拆单后，把执行任务 T1/T2 和审查任务追加到同一个 Run 中）。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("run_id", json!({ "type": "string", "description": "目标 Run ID" })),
                    (
                        "tasks",
                        json!({
                            "type": "array",
                            "description": "要追加的子任务清单",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "title": { "type": "string" },
                                    "prompt": { "type": "string" },
                                    "backend": { "type": "string", "enum": ["codex", "agy", "gcode"] },
                                    "deps": { "type": "array", "items": { "type": "string" } },
                                    "use_worktree": { "type": "boolean" },
                                    "read_only": { "type": "boolean" }
                                },
                                "required": ["id", "title", "prompt"]
                            }
                        }),
                    ),
                ],
                vec!["run_id", "tasks"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        #[derive(Deserialize)]
        struct Args {
            run_id: String,
            tasks: Vec<CreateTaskSpec>,
        }
        let parsed: Args = match serde_json::from_value(args) {
            Ok(v) => v,
            Err(e) => {
                return ToolOutput {
                    content: format!("run_add_tasks 参数错误: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };
        match self
            .manager
            .add_tasks(&ctx.workspace_root, &parsed.run_id, parsed.tasks)
        {
            Ok(run) => ToolOutput {
                content: serde_json::to_string_pretty(&run).unwrap_or_default(),
                is_error: false,
                images: Vec::new(),
            },
            Err(e) => ToolOutput {
                content: format!("追加子任务失败: {e}"),
                is_error: true,
                images: Vec::new(),
            },
        }
    }
}

struct RunStatusTool {
    manager: Arc<OrchestratorManager>,
}

#[async_trait]
impl Tool for RunStatusTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "run_status".to_string(),
            description: "查询当前工作区的编排任务单状态（抗上下文压缩与重启）。省略 run_id 时返回最近 5 次 Run 概览。".to_string(),
            parameters: build_object_schema(
                vec![("run_id", json!({ "type": "string", "description": "可选，指定 Run ID" }))],
                vec![],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let run_id = args.get("run_id").and_then(|v| v.as_str());
        if let Some(id) = run_id {
            match self.manager.load_run(&ctx.workspace_root, id) {
                Ok(r) => ToolOutput {
                    content: serde_json::to_string_pretty(&r).unwrap_or_default(),
                    is_error: false,
                    images: Vec::new(),
                },
                Err(e) => ToolOutput {
                    content: format!("查询失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                },
            }
        } else {
            let mut runs = self.manager.list_runs(&ctx.workspace_root);
            runs.truncate(5);
            ToolOutput {
                content: serde_json::to_string_pretty(&runs).unwrap_or_default(),
                is_error: false,
                images: Vec::new(),
            }
        }
    }
}

struct WorkerSpawnTool {
    manager: Arc<OrchestratorManager>,
}

#[async_trait]
impl Tool for WorkerSpawnTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "worker_spawn".to_string(),
            description: "异步启动指定 Run 中某个子任务的 Worker（codex/agy/gcode）。非阻塞：派发后立刻返回，请结束本轮交还控制权，Worker 完成后系统会自动唤醒你。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("run_id", json!({ "type": "string", "description": "Run ID" })),
                    ("task_id", json!({ "type": "string", "description": "子任务 ID，如 T1" })),
                    ("backend", json!({ "type": "string", "enum": ["gcode", "codex", "agy"], "description": "可选，覆盖该任务默认后端" })),
                ],
                vec!["run_id", "task_id"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let Some(run_id) = args.get("run_id").and_then(|v| v.as_str()) else {
            return ToolOutput {
                content: "缺少 run_id".into(),
                is_error: true,
                images: Vec::new(),
            };
        };
        let Some(task_id) = args.get("task_id").and_then(|v| v.as_str()) else {
            return ToolOutput {
                content: "缺少 task_id".into(),
                is_error: true,
                images: Vec::new(),
            };
        };
        let backend_override = args
            .get("backend")
            .and_then(|v| v.as_str())
            .map(|s| WorkerBackend::parse(Some(s)));
        match self
            .manager
            .launch_worker(
                ctx.workspace_root,
                run_id.to_string(),
                task_id.to_string(),
                None,
                backend_override,
            )
            .await
        {
            Ok(v) => ToolOutput {
                content: serde_json::to_string_pretty(&v).unwrap_or_default(),
                is_error: false,
                images: Vec::new(),
            },
            Err(e) => ToolOutput {
                content: format!("启动 Worker 失败: {e}"),
                is_error: true,
                images: Vec::new(),
            },
        }
    }
}

struct WorkerSendTool {
    manager: Arc<OrchestratorManager>,
}

#[async_trait]
impl Tool for WorkerSendTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "worker_send".to_string(),
            description: "向已有 Worker 追发回复、澄清或评审打回意见（底层自动 resume 保留上下文），异步运行并在完成后自动唤醒你。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("run_id", json!({ "type": "string", "description": "Run ID" })),
                    ("task_id", json!({ "type": "string", "description": "子任务 ID" })),
                    ("message", json!({ "type": "string", "description": "追发给 Worker 的指令、回答或返工意见" })),
                ],
                vec!["run_id", "task_id", "message"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let (Some(run_id), Some(task_id), Some(message)) = (
            args.get("run_id").and_then(|v| v.as_str()),
            args.get("task_id").and_then(|v| v.as_str()),
            args.get("message").and_then(|v| v.as_str()),
        ) else {
            return ToolOutput {
                content: "缺少 run_id / task_id / message".into(),
                is_error: true,
                images: Vec::new(),
            };
        };
        match self
            .manager
            .launch_worker(
                ctx.workspace_root,
                run_id.to_string(),
                task_id.to_string(),
                Some(message.to_string()),
                None,
            )
            .await
        {
            Ok(v) => ToolOutput {
                content: serde_json::to_string_pretty(&v).unwrap_or_default(),
                is_error: false,
                images: Vec::new(),
            },
            Err(e) => ToolOutput {
                content: format!("发送消息给 Worker 失败: {e}"),
                is_error: true,
                images: Vec::new(),
            },
        }
    }
}

struct WorkerCancelTool {
    manager: Arc<OrchestratorManager>,
}

#[async_trait]
impl Tool for WorkerCancelTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "worker_cancel".to_string(),
            description: "中止一个正在运行中的 Worker 进程。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("run_id", json!({ "type": "string", "description": "Run ID" })),
                    ("task_id", json!({ "type": "string", "description": "子任务 ID" })),
                ],
                vec!["run_id", "task_id"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let (Some(run_id), Some(task_id)) = (
            args.get("run_id").and_then(|v| v.as_str()),
            args.get("task_id").and_then(|v| v.as_str()),
        ) else {
            return ToolOutput {
                content: "缺少 run_id 或 task_id".into(),
                is_error: true,
                images: Vec::new(),
            };
        };
        match self.manager.cancel_worker(&ctx.workspace_root, run_id, task_id) {
            Ok(stopped) => ToolOutput {
                content: if stopped {
                    format!("已中止 Worker {task_id}")
                } else {
                    format!("Worker {task_id} 当前未在运行")
                },
                is_error: false,
                images: Vec::new(),
            },
            Err(e) => ToolOutput {
                content: format!("中止失败: {e}"),
                is_error: true,
                images: Vec::new(),
            },
        }
    }
}

struct RunMergeTool {
    manager: Arc<OrchestratorManager>,
}

#[async_trait]
impl Tool for RunMergeTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "run_merge".to_string(),
            description: "将已验收通过（ready）的 Worker worktree 分支合并回当前主工作区分支并自动清理临时 worktree。若遇冲突会自动回滚并报告冲突文件。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("run_id", json!({ "type": "string", "description": "Run ID" })),
                    ("task_id", json!({ "type": "string", "description": "要合并的子任务 ID" })),
                ],
                vec!["run_id", "task_id"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let (Some(run_id), Some(task_id)) = (
            args.get("run_id").and_then(|v| v.as_str()),
            args.get("task_id").and_then(|v| v.as_str()),
        ) else {
            return ToolOutput {
                content: "缺少 run_id 或 task_id".into(),
                is_error: true,
                images: Vec::new(),
            };
        };
        match self.manager.merge_task(&ctx.workspace_root, run_id, task_id) {
            Ok(v) => ToolOutput {
                content: serde_json::to_string_pretty(&v).unwrap_or_default(),
                is_error: false,
                images: Vec::new(),
            },
            Err(e) => ToolOutput {
                content: format!("合并失败: {e}"),
                is_error: true,
                images: Vec::new(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escalation_tag_detected() {
        assert_eq!(
            detect_escalation("[NEED_INPUT] 请确认表结构是否允许新增字段"),
            Some("请确认表结构是否允许新增字段".to_string())
        );
        assert_eq!(
            detect_escalation("[NEED_INPUT] 1. 目标平台？\n\n---\n## 一、完整报告\n很长很长"),
            Some("1. 目标平台？".to_string())
        );
        assert_eq!(detect_escalation("已完成所有修改并通过测试"), None);
    }

    #[test]
    fn codex_json_event_extracts_message() {
        let v = json!({
            "type": "item.completed",
            "item": { "type": "agent_message", "text": "done!" }
        });
        let parsed = parse_codex_json_event(&v).unwrap();
        assert_eq!(parsed.0, "done!");
        assert_eq!(parsed.1.as_deref(), Some("done!"));
    }

    #[test]
    fn agy_stream_json_events_parse_tool_and_result() {
        let tool_ev = json!({
            "event": "step_update",
            "step_update": {
                "conversation_id": "abc-123",
                "step_index": 2,
                "state": "RUNNING",
                "step_type": "tool",
                "tool_name": "grep_search",
                "tool_info": { "name": "grep_search", "parameters": { "Query": "ConfigCenter" } }
            }
        });
        let (log, _, _) = parse_agy_json_event(&tool_ev);
        assert!(log.unwrap().contains("grep_search (ConfigCenter)"));

        let res_ev = json!({
            "event": "result",
            "result": {
                "conversation_id": "abc-123",
                "status": "SUCCESS",
                "response": "分析完成",
                "duration_seconds": 3.2
            }
        });
        let (log, _, final_res) = parse_agy_json_event(&res_ev);
        assert!(log.unwrap().contains("完成"));
        assert_eq!(final_res.as_deref(), Some("分析完成"));
    }

    #[test]
    fn create_and_load_run_persists_atomically() {
        let dir = std::env::temp_dir().join(format!("gcode_orch_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let (tx, _) = broadcast::channel(16);
        let mgr = OrchestratorManager::new(tx);
        let run = mgr
            .create_run(
                &dir,
                "sess_1",
                "测试编排".into(),
                vec![
                    CreateTaskSpec {
                        id: "T1".into(),
                        title: "后端".into(),
                        prompt: "实现 API".into(),
                        backend: Some("codex".into()),
                        deps: vec![],
                        use_worktree: true,
                        read_only: false,
                    },
                    CreateTaskSpec {
                        id: "T2".into(),
                        title: "联调".into(),
                        prompt: "跑测试".into(),
                        backend: Some("agy".into()),
                        deps: vec!["T1".into()],
                        use_worktree: false,
                        read_only: true,
                    },
                ],
            )
            .unwrap();
        let loaded = mgr.load_run(&dir, &run.run_id).unwrap();
        assert_eq!(loaded.tasks.len(), 2);
        assert_eq!(loaded.tasks[0].backend, WorkerBackend::Codex);
        assert_eq!(loaded.tasks[1].deps, vec!["T1".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }
}
