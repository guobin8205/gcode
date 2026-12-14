use std::path::PathBuf;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use chrono::{Datelike, Duration, Local, NaiveTime, TimeZone, Utc};
use gcode_protocol::ToolDefinition;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::fs::build_object_schema;
use crate::registry::{Tool, ToolContext, ToolOutput};

static AUTO_ID_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn now_ms() -> u64 {
    Utc::now().timestamp_millis().max(0) as u64
}

fn next_automation_id() -> String {
    let seq = AUTO_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("auto-{:x}-{seq}", now_ms())
}

fn file_mtime_ms(path: &std::path::Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationRunRecord {
    pub run_id: String,
    pub started_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    /// `"running"` | `"success"` | `"failed"`
    pub status: String,
    pub session_id: String,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationTask {
    pub id: String,
    pub name: String,
    pub workspace: String,
    pub prompt: String,
    /// `"daily"` | `"weekly"` | `"interval"` | `"manual"`
    pub schedule_kind: String,
    /// `daily` / `weekly` 时的本地时间 `"HH:MM"`（24 小时制）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_of_day: Option<String>,
    /// `weekly` 时的星期列表（1=周一 .. 7=周日）
    #[serde(default)]
    pub weekdays: Vec<u8>,
    /// `interval` 时的间隔分钟数
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_minutes: Option<u64>,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at_ms: Option<u64>,
    #[serde(default)]
    pub recent_runs: Vec<AutomationRunRecord>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertAutomationReq {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub workspace: String,
    pub prompt: String,
    pub schedule_kind: String,
    #[serde(default)]
    pub time_of_day: Option<String>,
    #[serde(default)]
    pub weekdays: Vec<u8>,
    #[serde(default)]
    pub interval_minutes: Option<u64>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub profile: Option<String>,
}

fn default_true() -> bool {
    true
}

fn parse_hh_mm(raw: Option<&str>) -> (u32, u32) {
    if let Some(s) = raw {
        let mut parts = s.trim().split(':');
        if let (Some(h), Some(m)) = (parts.next(), parts.next())
            && let (Ok(hh), Ok(mm)) = (h.parse::<u32>(), m.parse::<u32>())
            && hh < 24
            && mm < 60
        {
            return (hh, mm);
        }
    }
    (9, 0)
}

/// 计算下一次触发的 Unix 毫秒时间戳（按本地时区）。
pub fn compute_next_run_ms(task: &AutomationTask, now: u64) -> Option<u64> {
    if !task.enabled {
        return None;
    }
    match task.schedule_kind.as_str() {
        "manual" => None,
        "interval" => {
            let mins = task.interval_minutes.unwrap_or(60).max(1);
            let step_ms = mins * 60_000;
            let base = task.last_run_at_ms.unwrap_or(now);
            let next = base.saturating_add(step_ms);
            Some(next.max(now))
        }
        "daily" => {
            let (hh, mm) = parse_hh_mm(task.time_of_day.as_deref());
            let target_time = NaiveTime::from_hms_opt(hh, mm, 0)?;
            let now_local = Local.timestamp_millis_opt(now as i64).single()?;
            let today = now_local.date_naive();
            for offset in 0..=2 {
                let d = today + Duration::days(offset);
                let dt = d.and_time(target_time);
                if let Some(local_dt) = Local.from_local_datetime(&dt).earliest() {
                    let ts = local_dt.timestamp_millis().max(0) as u64;
                    if ts > now {
                        return Some(ts);
                    }
                }
            }
            None
        }
        "weekly" => {
            let (hh, mm) = parse_hh_mm(task.time_of_day.as_deref());
            let target_time = NaiveTime::from_hms_opt(hh, mm, 0)?;
            let days: Vec<u8> = if task.weekdays.is_empty() {
                vec![1]
            } else {
                task.weekdays
                    .iter()
                    .copied()
                    .filter(|d| (1..=7).contains(d))
                    .collect()
            };
            if days.is_empty() {
                return None;
            }
            let now_local = Local.timestamp_millis_opt(now as i64).single()?;
            let today = now_local.date_naive();
            for offset in 0..=8 {
                let d = today + Duration::days(offset);
                let wd = d.weekday().number_from_monday() as u8;
                if !days.contains(&wd) {
                    continue;
                }
                let dt = d.and_time(target_time);
                if let Some(local_dt) = Local.from_local_datetime(&dt).earliest() {
                    let ts = local_dt.timestamp_millis().max(0) as u64;
                    if ts > now {
                        return Some(ts);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

pub struct AutomationStore {
    path: PathBuf,
    tasks: RwLock<Vec<AutomationTask>>,
    last_mtime_ms: AtomicU64,
}

impl AutomationStore {
    pub fn default_path() -> PathBuf {
        gcode_protocol::gcode_home_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("automations.json")
    }

    pub fn load_default() -> Self {
        Self::load_from_path(Self::default_path())
    }

    pub fn load_from_path(path: PathBuf) -> Self {
        let mtime = file_mtime_ms(&path);
        let mut tasks: Vec<AutomationTask> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let now = now_ms();
        for t in &mut tasks {
            if t.next_run_at_ms.is_none() && t.enabled {
                t.next_run_at_ms = compute_next_run_ms(t, now);
            }
        }
        Self {
            path,
            tasks: RwLock::new(tasks),
            last_mtime_ms: AtomicU64::new(mtime),
        }
    }

    /// 由调度器在确认旧执行器已退出后调用。仅恢复早于截止时间的运行，
    /// 返回已恢复的任务数。无启动时间的旧记录按时间戳 0 处理。
    pub fn recover_stale_running(&self, started_before_ms: u64) -> std::io::Result<usize> {
        self.reload_if_changed();
        let now = now_ms();
        let mut guard = self.tasks.write().unwrap();
        let mut tasks = guard.clone();
        let mut recovered = 0;
        for task in &mut tasks {
            let latest_started = task
                .recent_runs
                .iter()
                .filter(|run| run.status == "running")
                .map(|run| run.started_at_ms)
                .chain(task.last_run_at_ms)
                .max()
                .unwrap_or(0);
            let mut changed = false;
            for run in &mut task.recent_runs {
                if run.status == "running" && run.started_at_ms < started_before_ms {
                    run.status = "failed".into();
                    run.finished_at_ms = Some(now);
                    run.error = Some("服务重启导致任务中断".into());
                    changed = true;
                }
            }
            if task.last_status.as_deref() == Some("running") && latest_started < started_before_ms
            {
                task.last_status = Some("failed".into());
                task.last_run_at_ms = Some(now);
                task.next_run_at_ms = compute_next_run_ms(task, now);
                changed = true;
            }
            recovered += usize::from(changed);
        }
        if recovered > 0 {
            self.write_tasks(&tasks)?;
            *guard = tasks;
        }
        Ok(recovered)
    }

    /// 如果磁盘上的 `automations.json` 被其他工具（例如 AI 调用 `automation` 工具）修改，则热重载。
    pub fn reload_if_changed(&self) -> bool {
        let mut guard = self.tasks.write().unwrap();
        let disk_mtime = file_mtime_ms(&self.path);
        let prev = self.last_mtime_ms.load(Ordering::Relaxed);
        if disk_mtime == 0 || disk_mtime == prev {
            return false;
        }
        if let Ok(raw) = std::fs::read_to_string(&self.path)
            && let Ok(mut disk_tasks) = serde_json::from_str::<Vec<AutomationTask>>(&raw)
        {
            let now = now_ms();
            // 保留内存中正在运行中的状态，避免外部写入覆盖正在进行的 run
            for dt in &mut disk_tasks {
                if let Some(mem) = guard.iter().find(|m| m.id == dt.id)
                    && mem.last_status.as_deref() == Some("running")
                {
                    dt.last_status = mem.last_status.clone();
                    dt.last_session_id = mem.last_session_id.clone();
                    dt.recent_runs = mem.recent_runs.clone();
                }
                if dt.next_run_at_ms.is_none() && dt.enabled {
                    dt.next_run_at_ms = compute_next_run_ms(dt, now);
                }
            }
            *guard = disk_tasks;
            self.last_mtime_ms.store(disk_mtime, Ordering::Relaxed);
            return true;
        }
        false
    }

    fn persist(&self) {
        let guard = self.tasks.read().unwrap();
        let _ = self.write_tasks(&guard);
    }

    fn write_tasks(&self, tasks: &[AutomationTask]) -> std::io::Result<()> {
        let (mut file, temp_path) = open_store_temp_file(&self.path)?;
        let result = (|| {
            serde_json::to_writer_pretty(&mut file, tasks)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temp_path, &self.path)?;
            self.last_mtime_ms
                .store(file_mtime_ms(&self.path), Ordering::Relaxed);
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp_path);
        }
        result
    }

    pub fn list(&self) -> Vec<AutomationTask> {
        self.reload_if_changed();
        let guard = self.tasks.read().unwrap();
        guard.clone()
    }

    pub fn get(&self, id: &str) -> Option<AutomationTask> {
        self.reload_if_changed();
        let guard = self.tasks.read().unwrap();
        guard.iter().find(|t| t.id == id).cloned()
    }

    pub fn upsert(&self, req: UpsertAutomationReq) -> AutomationTask {
        self.reload_if_changed();
        let now = now_ms();
        let schedule_kind = match req.schedule_kind.as_str() {
            "daily" | "weekly" | "interval" | "manual" => req.schedule_kind,
            _ => "daily".to_string(),
        };
        let mut guard = self.tasks.write().unwrap();
        let result = if let Some(existing_id) = req.id.filter(|s| !s.trim().is_empty())
            && let Some(task) = guard.iter_mut().find(|t| t.id == existing_id)
        {
            task.name = req.name.trim().to_string();
            task.workspace = req.workspace.trim().to_string();
            task.prompt = req.prompt.trim().to_string();
            task.schedule_kind = schedule_kind;
            task.time_of_day = req.time_of_day.filter(|s| !s.trim().is_empty());
            task.weekdays = req.weekdays;
            task.interval_minutes = req.interval_minutes;
            task.enabled = req.enabled;
            task.profile = req.profile.filter(|s| !s.trim().is_empty());
            task.updated_at_ms = now;
            task.next_run_at_ms = compute_next_run_ms(task, now);
            task.clone()
        } else {
            let mut task = AutomationTask {
                id: next_automation_id(),
                name: req.name.trim().to_string(),
                workspace: req.workspace.trim().to_string(),
                prompt: req.prompt.trim().to_string(),
                schedule_kind,
                time_of_day: req.time_of_day.filter(|s| !s.trim().is_empty()),
                weekdays: req.weekdays,
                interval_minutes: req.interval_minutes,
                enabled: req.enabled,
                profile: req.profile.filter(|s| !s.trim().is_empty()),
                created_at_ms: now,
                updated_at_ms: now,
                last_run_at_ms: None,
                last_status: None,
                last_session_id: None,
                next_run_at_ms: None,
                recent_runs: Vec::new(),
            };
            task.next_run_at_ms = compute_next_run_ms(&task, now);
            guard.insert(0, task.clone());
            task
        };
        drop(guard);
        self.persist();
        result
    }

    pub fn toggle(&self, id: &str, enabled: bool) -> Option<AutomationTask> {
        self.reload_if_changed();
        let now = now_ms();
        let mut guard = self.tasks.write().unwrap();
        let updated = guard.iter_mut().find(|t| t.id == id).map(|task| {
            task.enabled = enabled;
            task.updated_at_ms = now;
            task.next_run_at_ms = compute_next_run_ms(task, now);
            task.clone()
        });
        drop(guard);
        if updated.is_some() {
            self.persist();
        }
        updated
    }

    pub fn delete(&self, id: &str) -> bool {
        self.reload_if_changed();
        let mut guard = self.tasks.write().unwrap();
        let before = guard.len();
        guard.retain(|t| t.id != id);
        let removed = guard.len() != before;
        drop(guard);
        if removed {
            self.persist();
        }
        removed
    }

    pub fn mark_run_started(
        &self,
        task_id: &str,
        run_id: &str,
        session_id: &str,
        workspace: &str,
    ) -> bool {
        self.reload_if_changed();
        let now = now_ms();
        let mut guard = self.tasks.write().unwrap();
        let ok = if let Some(task) = guard.iter_mut().find(|t| t.id == task_id) {
            if task.last_status.as_deref() == Some("running") {
                return false;
            }
            task.last_status = Some("running".to_string());
            task.last_run_at_ms = Some(now);
            task.last_session_id = Some(session_id.to_string());
            task.recent_runs.insert(
                0,
                AutomationRunRecord {
                    run_id: run_id.to_string(),
                    started_at_ms: now,
                    finished_at_ms: None,
                    status: "running".to_string(),
                    session_id: session_id.to_string(),
                    workspace: workspace.to_string(),
                    summary: None,
                    error: None,
                },
            );
            task.recent_runs.truncate(10);
            true
        } else {
            false
        };
        drop(guard);
        if ok {
            self.persist();
        }
        ok
    }

    pub fn mark_run_finished(
        &self,
        task_id: &str,
        run_id: &str,
        success: bool,
        summary: Option<String>,
        error: Option<String>,
    ) {
        let now = now_ms();
        let status = if success { "success" } else { "failed" }.to_string();
        let mut guard = self.tasks.write().unwrap();
        let Some(task) = guard.iter_mut().find(|t| t.id == task_id) else {
            return;
        };
        let Some(rec) = task
            .recent_runs
            .first_mut()
            .filter(|r| r.run_id == run_id && r.status == "running")
        else {
            return;
        };
        rec.status = status.clone();
        rec.finished_at_ms = Some(now);
        rec.summary = summary;
        rec.error = error;
        task.last_status = Some(status);
        task.last_run_at_ms = Some(now);
        task.next_run_at_ms = compute_next_run_ms(task, now);
        drop(guard);
        self.persist();
    }

    /// 返回当前已到点且未在运行中的任务 ID 列表。
    pub fn due_task_ids(&self, now: u64) -> Vec<String> {
        self.reload_if_changed();
        let guard = self.tasks.read().unwrap();
        guard
            .iter()
            .filter(|t| {
                t.enabled
                    && t.last_status.as_deref() != Some("running")
                    && t.next_run_at_ms.is_some_and(|next| next <= now)
            })
            .map(|t| t.id.clone())
            .collect()
    }
}

fn open_store_temp_file(path: &std::path::Path) -> std::io::Result<(std::fs::File, PathBuf)> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let name = format!("tmp-{}-{}", std::process::id(), next_automation_id());
    let temp = path.with_extension(name);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    Ok((file, temp))
}

#[derive(Deserialize)]
struct AutomationToolArgs {
    /// `"list"` | `"upsert"` | `"toggle"` | `"delete"`
    action: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    schedule_kind: Option<String>,
    #[serde(default)]
    time_of_day: Option<String>,
    #[serde(default)]
    weekdays: Vec<u8>,
    #[serde(default)]
    interval_minutes: Option<u64>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    profile: Option<String>,
}

fn format_task_line(t: &AutomationTask) -> String {
    let sched = match t.schedule_kind.as_str() {
        "daily" => format!("每天 {}", t.time_of_day.as_deref().unwrap_or("09:00")),
        "weekly" => format!(
            "每周{:?} {}",
            t.weekdays,
            t.time_of_day.as_deref().unwrap_or("09:00")
        ),
        "interval" => format!("每 {} 分钟", t.interval_minutes.unwrap_or(60)),
        "manual" => "仅手动".to_string(),
        other => other.to_string(),
    };
    let next = t
        .next_run_at_ms
        .and_then(|ms| Local.timestamp_millis_opt(ms as i64).single())
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "-".to_string());
    let state = if t.enabled { "启用" } else { "暂停" };
    let last = t.last_status.as_deref().unwrap_or("未运行");
    format!(
        "- [{}] `{}` ({}) | {} | 下次: {} | 状态: {} | 工作区: {}",
        state, t.name, t.id, sched, next, last, t.workspace
    )
}

fn tool_ok(content: impl Into<String>) -> ToolOutput {
    ToolOutput {
        content: content.into(),
        is_error: false,
        images: Vec::new(),
    }
}

fn tool_err(content: impl Into<String>) -> ToolOutput {
    ToolOutput {
        content: content.into(),
        is_error: true,
        images: Vec::new(),
    }
}

/// 内置定时任务管理工具：允许 AI 直接为用户创建、查看、启停和删除 `gcode` 后台定时任务。
pub struct AutomationTool;

#[async_trait]
impl Tool for AutomationTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "automation".to_string(),
            description: "管理 gcode 内置定时任务（持久化到 `~/.gcode/automations.json`，由 gcode-desktop 后台自动按时以独立会话执行并在侧边栏「定时任务」面板展示）。支持 `list`（列出所有定时任务）、`upsert`（新建或更新定时任务，支持 daily/weekly/interval/manual）、`toggle`（启用或暂停）、`delete`（删除）。用户要求“帮我加个定时任务/每天定时跑某事”时，优先直接调用本工具，无需让用户手动配置。".to_string(),
            parameters: build_object_schema(
                vec![
                    (
                        "action",
                        json!({
                            "type": "string",
                            "enum": ["list", "upsert", "toggle", "delete"],
                            "description": "操作类型：list / upsert / toggle / delete"
                        }),
                    ),
                    (
                        "id",
                        json!({
                            "type": "string",
                            "description": "任务 ID（更新已有任务、toggle 或 delete 时必填）"
                        }),
                    ),
                    (
                        "name",
                        json!({
                            "type": "string",
                            "description": "任务名称（upsert 时必填，例如“每日信息日报”）"
                        }),
                    ),
                    (
                        "workspace",
                        json!({
                            "type": "string",
                            "description": "任务执行的工作区绝对路径（省略时默认当前工作区）"
                        }),
                    ),
                    (
                        "prompt",
                        json!({
                            "type": "string",
                            "description": "到点后自动发给 gcode 执行的指令内容（upsert 时必填）"
                        }),
                    ),
                    (
                        "schedule_kind",
                        json!({
                            "type": "string",
                            "enum": ["daily", "weekly", "interval", "manual"],
                            "description": "调度类型：daily（每天）、weekly（每周指定几天）、interval（每隔 N 分钟）、manual（仅手动）"
                        }),
                    ),
                    (
                        "time_of_day",
                        json!({
                            "type": "string",
                            "description": "daily 或 weekly 时的本地 24 小时制时间，格式 HH:MM（如 \"08:30\"）"
                        }),
                    ),
                    (
                        "weekdays",
                        json!({
                            "type": "array",
                            "items": { "type": "integer", "minimum": 1, "maximum": 7 },
                            "description": "weekly 时的星期列表（1=周一 .. 7=周日）"
                        }),
                    ),
                    (
                        "interval_minutes",
                        json!({
                            "type": "integer",
                            "minimum": 1,
                            "description": "interval 时的间隔分钟数（如 60）"
                        }),
                    ),
                    (
                        "enabled",
                        json!({
                            "type": "boolean",
                            "description": "是否启用（默认 true；toggle 时必填）"
                        }),
                    ),
                    (
                        "profile",
                        json!({
                            "type": "string",
                            "description": "可选：指定模型配置 profile 名称"
                        }),
                    ),
                ],
                vec!["action"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let parsed: AutomationToolArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return tool_err(format!("参数解析失败: {e}")),
        };
        let store = AutomationStore::load_default();
        match parsed.action.as_str() {
            "list" => {
                let tasks = store.list();
                if tasks.is_empty() {
                    return tool_ok("当前没有已配置的定时任务。");
                }
                let lines: Vec<String> = tasks.iter().map(format_task_line).collect();
                tool_ok(format!(
                    "当前定时任务（共 {} 项）：\n{}",
                    tasks.len(),
                    lines.join("\n")
                ))
            }
            "upsert" => {
                let name = parsed.name.unwrap_or_default().trim().to_string();
                let prompt = parsed.prompt.unwrap_or_default().trim().to_string();
                if name.is_empty() || prompt.is_empty() {
                    return tool_err("upsert 必须提供非空的 `name` 和 `prompt`");
                }
                let workspace = parsed
                    .workspace
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| ctx.workspace_root.display().to_string());
                let task = store.upsert(UpsertAutomationReq {
                    id: parsed.id,
                    name,
                    workspace,
                    prompt,
                    schedule_kind: parsed.schedule_kind.unwrap_or_else(|| "daily".to_string()),
                    time_of_day: parsed.time_of_day,
                    weekdays: parsed.weekdays,
                    interval_minutes: parsed.interval_minutes,
                    enabled: parsed.enabled.unwrap_or(true),
                    profile: parsed.profile,
                });
                tool_ok(format!(
                    "已保存定时任务（可在侧边栏「定时任务」面板查看/立即运行）：\n{}",
                    format_task_line(&task)
                ))
            }
            "toggle" => {
                let Some(id) = parsed.id.filter(|s| !s.trim().is_empty()) else {
                    return tool_err("toggle 必须提供 `id`");
                };
                let enabled = parsed.enabled.unwrap_or(true);
                match store.toggle(&id, enabled) {
                    Some(task) => tool_ok(format!(
                        "已{}定时任务：\n{}",
                        if enabled { "启用" } else { "暂停" },
                        format_task_line(&task)
                    )),
                    None => tool_err(format!("未找到定时任务 `{id}`")),
                }
            }
            "delete" => {
                let Some(id) = parsed.id.filter(|s| !s.trim().is_empty()) else {
                    return tool_err("delete 必须提供 `id`");
                };
                if store.delete(&id) {
                    tool_ok(format!("已删除定时任务 `{id}`"))
                } else {
                    tool_err(format!("未找到定时任务 `{id}`"))
                }
            }
            other => tool_err(format!("不支持的 action: `{other}`")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_load_is_passive_and_stale_recovery_is_explicit() {
        let path = std::env::temp_dir().join(format!("gcode_recover_{}.json", std::process::id()));
        let store = AutomationStore::load_from_path(path.clone());
        let task = store.upsert(
            serde_json::from_value(json!({
                "name": "recover", "workspace": ".", "prompt": "test", "schedule_kind": "interval"
            }))
            .unwrap(),
        );
        assert!(store.mark_run_started(&task.id, "old", "session", "."));
        let original = std::fs::read(&path).unwrap();
        let reopened = AutomationStore::load_from_path(path.clone());
        let running = reopened.get(&task.id).unwrap();
        assert_eq!(running.last_status.as_deref(), Some("running"));
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let started = running.last_run_at_ms.unwrap();
        assert_eq!(reopened.recover_stale_running(started).unwrap(), 0);
        assert_eq!(reopened.recover_stale_running(started + 1).unwrap(), 1);
        assert_eq!(reopened.recover_stale_running(started + 1).unwrap(), 0);
        let recovered = AutomationStore::load_from_path(path.clone())
            .get(&task.id)
            .unwrap();
        assert_eq!(recovered.last_status.as_deref(), Some("failed"));
        assert!(recovered.recent_runs[0].finished_at_ms.is_some());
        assert!(recovered.next_run_at_ms.is_some());
        assert!(reopened.mark_run_started(&task.id, "new", "session", "."));
        reopened.mark_run_finished(&task.id, "old", true, None, None);
        assert_eq!(
            reopened.get(&task.id).unwrap().last_status.as_deref(),
            Some("running")
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn interval_schedule_computes_next_run() {
        let now = 1_700_000_000_000u64;
        let task = AutomationTask {
            id: "t1".into(),
            name: "test".into(),
            workspace: ".".into(),
            prompt: "hi".into(),
            schedule_kind: "interval".into(),
            time_of_day: None,
            weekdays: vec![],
            interval_minutes: Some(30),
            enabled: true,
            profile: None,
            created_at_ms: now,
            updated_at_ms: now,
            last_run_at_ms: Some(now),
            last_status: None,
            last_session_id: None,
            next_run_at_ms: None,
            recent_runs: vec![],
        };
        assert_eq!(compute_next_run_ms(&task, now), Some(now + 30 * 60_000));
    }

    #[test]
    fn manual_or_disabled_has_no_next_run() {
        let now = now_ms();
        let mut task = AutomationTask {
            id: "t2".into(),
            name: "manual".into(),
            workspace: ".".into(),
            prompt: "hi".into(),
            schedule_kind: "manual".into(),
            time_of_day: None,
            weekdays: vec![],
            interval_minutes: None,
            enabled: true,
            profile: None,
            created_at_ms: now,
            updated_at_ms: now,
            last_run_at_ms: None,
            last_status: None,
            last_session_id: None,
            next_run_at_ms: None,
            recent_runs: vec![],
        };
        assert_eq!(compute_next_run_ms(&task, now), None);
        task.schedule_kind = "daily".into();
        task.time_of_day = Some("08:30".into());
        assert!(compute_next_run_ms(&task, now).is_some());
        task.enabled = false;
        assert_eq!(compute_next_run_ms(&task, now), None);
    }
}
