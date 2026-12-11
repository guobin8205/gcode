pub use gcode_tools::automation as automations;
pub mod quota;
pub mod web_preview;

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use axum::body::Body;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Local, Utc};
use futures::{SinkExt, StreamExt};
use gcode_core::{
    AgentRuntime, ApprovalOutcome, ChannelApprovalHandler, ChannelQuestionHandler, EventStore,
    PermissionMode, PermissionPolicy, build_default_system_prompt,
};
use gcode_models::{
    ApiProtocol, ModelProfile, ProviderConfig, ReasoningEffort, TomlProfile, build_provider,
    delete_global_profile, infer_model_family, list_available_profiles, load_gcode_config,
    load_global_gcode_config, resolve_profile, resolve_provider_model, upsert_global_profile,
};
use gcode_protocol::{
    EventKind, ImageAttachment, MAX_IMAGE_BYTES, ServerNotification, SessionEvent, TokenUsage,
    decode_base64, media_mime_from_path,
};
use gcode_tools::default_core_registry;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{RwLock, broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tower_http::cors::{Any, CorsLayer};

use crate::automations::{AutomationStore, UpsertAutomationReq};

#[derive(Debug, Clone, Serialize)]
pub struct SessionItemDto {
    pub session_id: String,
    pub turns: usize,
    pub preview: String,
    pub title: Option<String>,
    pub pinned: bool,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectThreadsDto {
    pub path: String,
    pub name: String,
    pub sessions: Vec<SessionItemDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecentThreadDto {
    pub workspace: String,
    pub workspace_name: String,
    pub session_id: String,
    pub turns: usize,
    pub preview: String,
    pub title: Option<String>,
    pub pinned: bool,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SessionMetaEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default)]
    pinned: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolItemDto {
    pub name: String,
    pub description: String,
    pub is_builtin: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkillItemDto {
    pub name: String,
    pub description: String,
    pub source: String,
    pub path: String,
    pub triggers: Vec<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingApprovalDto {
    pub call_id: String,
    pub tool_name: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingQuestionDto {
    pub call_id: String,
    pub question: String,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveToolDto {
    pub tool_name: String,
    pub action: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunningSessionDto {
    pub workspace: String,
    pub session_id: String,
    pub has_pending_input: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileItemDto {
    pub name: String,
    pub model_id: String,
    pub models: Vec<String>,
    pub base_url: String,
    pub protocol: String,
    pub has_api_key: bool,
    pub source: String,
    pub editable: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppStateSnapshot {
    pub workspace: String,
    pub workspace_name: String,
    /// 当前是否处于「不在项目中工作（无项目通用对话）」模式。
    pub is_no_project: bool,
    pub current_session_id: String,
    pub model_id: String,
    pub current_profile: Option<String>,
    pub available_profiles: Vec<String>,
    pub profile_items: Vec<ProfileItemDto>,
    pub permission_mode: String,
    pub reasoning_effort: String,
    pub context_window: usize,
    pub is_running: bool,
    pub queued_count: usize,
    pub streaming_text: String,
    pub streaming_reasoning: String,
    pub active_tool: Option<ActiveToolDto>,
    pub running_sessions: Vec<RunningSessionDto>,
    pub last_usage: TokenUsage,
    pub events: Vec<SessionEvent>,
    pub sessions: Vec<SessionItemDto>,
    pub projects: Vec<ProjectThreadsDto>,
    pub recent_threads: Vec<RecentThreadDto>,
    pub tools: Vec<ToolItemDto>,
    pub skills: Vec<SkillItemDto>,
    pub mcp_status: String,
    pub pending_approval: Option<PendingApprovalDto>,
    pub pending_question: Option<PendingQuestionDto>,
    pub inbox_count: usize,
    pub reflect_due_count: usize,
}

enum SessionTask {
    Prompt {
        turn_id: u64,
        prompt: String,
        images: Vec<ImageAttachment>,
        cancel: CancellationToken,
        done_tx: Option<oneshot::Sender<std::result::Result<Option<String>, String>>>,
    },
    Compact {
        turn_id: u64,
        cancel: CancellationToken,
    },
    Handoff {
        goal_hint: Option<String>,
        cancel: CancellationToken,
    },
    Undo,
    Fork {
        target_turn_id: u64,
    },
    SwitchModel {
        profile: String,
        model_id: Option<String>,
    },
    LoadMcp,
}

#[derive(Clone)]
struct SessionLiveState {
    events: Vec<SessionEvent>,
    last_usage: TokenUsage,
    is_running: bool,
    queued_count: usize,
    streaming_text: String,
    streaming_reasoning: String,
    active_tool: Option<ActiveToolDto>,
    pending_approval: Option<PendingApprovalDto>,
    pending_question: Option<PendingQuestionDto>,
    model_id: String,
    current_profile: Option<String>,
    context_window: usize,
    tools: Vec<ToolItemDto>,
    mcp_status: String,
}

struct SessionActor {
    workspace: PathBuf,
    session_id: RwLock<String>,
    task_tx: mpsc::UnboundedSender<SessionTask>,
    approval_broker: Arc<ChannelApprovalHandler>,
    question_broker: Arc<ChannelQuestionHandler>,
    policy: Arc<PermissionPolicy>,
    cancel_queue: Mutex<VecDeque<CancellationToken>>,
    turn_counter: Mutex<u64>,
    live: Arc<RwLock<SessionLiveState>>,
    last_active_ms: AtomicU64,
}

impl SessionActor {
    fn touch(&self) {
        self.last_active_ms
            .store(automations::now_ms(), Ordering::Relaxed);
    }
}

#[derive(Debug, Clone)]
struct ActiveView {
    workspace: PathBuf,
    session_id: String,
}

struct ServerState {
    active_view: RwLock<ActiveView>,
    sessions: RwLock<HashMap<(PathBuf, String), Arc<SessionActor>>>,
    global_mode: std::sync::RwLock<PermissionMode>,
    global_effort: Arc<std::sync::RwLock<ReasoningEffort>>,
    global_profile: std::sync::RwLock<Option<String>>,
    broadcast_tx: broadcast::Sender<String>,
    automations: Arc<AutomationStore>,
    quota_cache: Arc<quota::QuotaCache>,
}

fn broadcast_session_notif(
    broadcast_tx: &broadcast::Sender<String>,
    workspace: &Path,
    session_id: &str,
    notif: &ServerNotification,
) {
    if let Ok(mut val) = serde_json::to_value(notif) {
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "session_id".to_string(),
                serde_json::Value::String(session_id.to_string()),
            );
            obj.insert(
                "workspace".to_string(),
                serde_json::Value::String(workspace.display().to_string()),
            );
        }
        let _ = broadcast_tx.send(val.to_string());
    }
}

fn broadcast_global_status(broadcast_tx: &broadcast::Sender<String>, message: String) {
    let notif = ServerNotification::StatusMessage { message };
    if let Ok(json) = serde_json::to_string(&notif) {
        let _ = broadcast_tx.send(json);
    }
}

fn broadcast_automations_updated(broadcast_tx: &broadcast::Sender<String>) {
    let _ = broadcast_tx.send(serde_json::json!({ "type": "automations_updated" }).to_string());
}

/// 持久化更新全局 `~/.gcode/config.toml` 中的上次使用偏好（模型/权限/思考深度）。
fn persist_global_preferences(
    profile: Option<String>,
    model: Option<String>,
    mode: Option<String>,
    effort: Option<String>,
) {
    let mut cfg = load_global_gcode_config();
    if let Some(p) = profile {
        cfg.default_profile = Some(p);
    }
    if let Some(m) = model {
        cfg.default_model = Some(m);
    }
    if let Some(md) = mode {
        cfg.default_mode = Some(md);
    }
    if let Some(ef) = effort {
        cfg.default_reasoning_effort = Some(ef);
    }
    let _ = gcode_models::save_global_gcode_config(&cfg);
}

fn collect_tools_dto(runtime: &AgentRuntime) -> Vec<ToolItemDto> {
    let cfg = load_gcode_config(&runtime.workspace_root);
    runtime
        .tools
        .definitions()
        .into_iter()
        .map(|d| ToolItemDto {
            enabled: !cfg.disabled_tools.iter().any(|dis| dis == &d.name),
            is_builtin: is_builtin_core_tool(&d.name),
            name: d.name,
            description: d.description,
        })
        .collect()
}

fn extract_last_assistant_summary(events: &[SessionEvent]) -> Option<String> {
    for ev in events.iter().rev() {
        if let EventKind::AssistantMessage { content, .. } = &ev.kind {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                let first_line: String = trimmed
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(" ");
                let snippet: String = first_line.chars().take(180).collect();
                return Some(snippet);
            }
        }
    }
    None
}

async fn spawn_session_actor(
    state: Arc<ServerState>,
    workspace: PathBuf,
    target_session_id: Option<String>,
    profile_opt: Option<String>,
    mode_override: Option<PermissionMode>,
    continue_latest: bool,
) -> Result<(Arc<SessionActor>, String)> {
    let clean_ws = clean_canonical_path(&workspace);
    let (notif_tx, mut notif_rx) = mpsc::unbounded_channel::<ServerNotification>();
    let approval_broker = ChannelApprovalHandler::new(notif_tx.clone());
    let question_broker = ChannelQuestionHandler::new(notif_tx.clone());

    let effective_profile = profile_opt.or_else(|| state.global_profile.read().unwrap().clone());
    let (mut runtime, session_id, resolved_profile) = build_runtime_for_workspace(
        &clean_ws,
        target_session_id.as_deref(),
        effective_profile,
        approval_broker.clone(),
        question_broker.clone(),
        continue_latest,
        false,
    )
    .await?;

    let mode = mode_override.unwrap_or_else(|| *state.global_mode.read().unwrap());
    runtime.policy.set_mode(mode);
    runtime.reasoning_effort = state.global_effort.clone();

    let events = runtime.store.active_events();
    let last_usage = extract_last_usage(&events);
    let initial_turn = runtime.store.last_turn_id();
    let tools = collect_tools_dto(&runtime);
    let live = Arc::new(RwLock::new(SessionLiveState {
        events,
        last_usage,
        is_running: false,
        queued_count: 0,
        streaming_text: String::new(),
        streaming_reasoning: String::new(),
        active_tool: None,
        pending_approval: None,
        pending_question: None,
        model_id: runtime.profile.model_id.clone(),
        current_profile: resolved_profile.clone(),
        context_window: runtime.context_window,
        tools,
        mcp_status: runtime.mcp_manager.format_status(),
    }));

    let (task_tx, mut task_rx) = mpsc::unbounded_channel::<SessionTask>();
    let actor = Arc::new(SessionActor {
        workspace: clean_ws.clone(),
        session_id: RwLock::new(session_id.clone()),
        task_tx: task_tx.clone(),
        approval_broker: approval_broker.clone(),
        question_broker: question_broker.clone(),
        policy: runtime.policy.clone(),
        cancel_queue: Mutex::new(VecDeque::new()),
        turn_counter: Mutex::new(initial_turn),
        live: live.clone(),
        last_active_ms: AtomicU64::new(automations::now_ms()),
    });

    // 后台静默加载该会话工作区的 MCP Server
    let _ = task_tx.send(SessionTask::LoadMcp);

    // 1. 通知转发器：更新该会话的 live 状态并向 WebSocket 广播带 session_id 的通知
    let fwd_actor = actor.clone();
    let fwd_state = state.clone();
    let fwd_broadcast = state.broadcast_tx.clone();
    tokio::spawn(async move {
        while let Some(notif) = notif_rx.recv().await {
            fwd_actor.touch();
            let mut automation_touched = false;
            {
                let mut live = fwd_actor.live.write().await;
                match &notif {
                    ServerNotification::StreamDelta {
                        text_delta,
                        reasoning_delta,
                        ..
                    } => {
                        if let Some(r) = reasoning_delta {
                            live.streaming_reasoning.push_str(r);
                        }
                        if let Some(t) = text_delta {
                            live.streaming_text.push_str(t);
                        }
                    }
                    ServerNotification::ToolStarted {
                        tool_name, action, ..
                    } => {
                        live.active_tool = Some(ActiveToolDto {
                            tool_name: tool_name.clone(),
                            action: action.clone(),
                        });
                    }
                    ServerNotification::ApprovalRequired {
                        call_id,
                        tool_name,
                        summary,
                    } => {
                        live.pending_approval = Some(PendingApprovalDto {
                            call_id: call_id.clone(),
                            tool_name: tool_name.clone(),
                            summary: summary.clone(),
                        });
                    }
                    ServerNotification::QuestionRequired {
                        call_id,
                        question,
                        options,
                    } => {
                        live.pending_question = Some(PendingQuestionDto {
                            call_id: call_id.clone(),
                            question: question.clone(),
                            options: options.clone(),
                        });
                    }
                    ServerNotification::ModelSwitched { model_id } => {
                        live.model_id = model_id.clone();
                    }
                    ServerNotification::SessionRebuilt { events } => {
                        live.events = events.clone();
                        live.last_usage = extract_last_usage(events);
                        live.streaming_text.clear();
                        live.streaming_reasoning.clear();
                        live.active_tool = None;
                    }
                    ServerNotification::EventAppended { event } => {
                        live.events.push(event.clone());
                        match &event.kind {
                            EventKind::AssistantMessage { usage, .. } => {
                                live.streaming_text.clear();
                                live.streaming_reasoning.clear();
                                if usage.prompt_tokens > 0 || usage.completion_tokens > 0 {
                                    live.last_usage = usage.clone();
                                }
                            }
                            EventKind::ToolResult { tool_name, .. } => {
                                live.active_tool = None;
                                if tool_name == "automation" {
                                    automation_touched = true;
                                }
                            }
                            EventKind::TurnFinished { .. } => {
                                live.streaming_text.clear();
                                live.streaming_reasoning.clear();
                                live.active_tool = None;
                                live.pending_approval = None;
                                live.pending_question = None;
                                let mut q = fwd_actor.cancel_queue.lock().unwrap();
                                q.pop_front();
                                live.is_running = !q.is_empty();
                                live.queued_count = q.len().saturating_sub(1);
                            }
                            _ => {}
                        }
                    }
                    ServerNotification::StatusMessage { .. } => {}
                }
            }
            let sid = fwd_actor.session_id.read().await.clone();
            broadcast_session_notif(&fwd_broadcast, &fwd_actor.workspace, &sid, &notif);
            if automation_touched {
                fwd_state.automations.reload_if_changed();
                broadcast_automations_updated(&fwd_broadcast);
            }
        }
    });

    // 2. 该会话独占的 Worker 协程：互不阻塞其他会话的切换与并发执行
    let worker_actor = actor.clone();
    let worker_state = state.clone();
    let worker_notif_tx = notif_tx.clone();
    tokio::spawn(async move {
        let mut runtime = runtime;
        while let Some(task) = task_rx.recv().await {
            worker_actor.touch();
            match task {
                SessionTask::Prompt {
                    turn_id,
                    prompt,
                    images,
                    cancel,
                    done_tx,
                } => {
                    let res = runtime
                        .run_turn_with_images(turn_id, prompt, images, cancel, &worker_notif_tx)
                        .await;
                    let outcome = match res {
                        Ok(_) => Ok(extract_last_assistant_summary(&runtime.store.active_events())),
                        Err(e) => {
                            let msg = format!("执行异常: {e}");
                            let _ = worker_notif_tx
                                .send(ServerNotification::StatusMessage { message: msg.clone() });
                            emit_turn_finished(&worker_notif_tx);
                            Err(msg)
                        }
                    };
                    if let Some(tx) = done_tx {
                        let _ = tx.send(outcome);
                    }
                }
                SessionTask::Compact { turn_id, cancel } => {
                    match runtime.compact(turn_id, 2, cancel, &worker_notif_tx).await {
                        Ok(report) => {
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: if report.compacted {
                                    format!(
                                        "已完成上下文压缩：约 {} → {} tokens（{}）",
                                        report.before_tokens, report.after_tokens, report.reason
                                    )
                                } else {
                                    report.reason
                                },
                            });
                        }
                        Err(e) => {
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("压缩失败: {e}"),
                            });
                        }
                    }
                    emit_turn_finished(&worker_notif_tx);
                }
                SessionTask::Handoff { goal_hint, cancel } => {
                    match runtime
                        .handoff_to_new_session(goal_hint.as_deref(), cancel, &worker_notif_tx)
                        .await
                    {
                        Ok(report) => {
                            let old_sid = worker_actor.session_id.read().await.clone();
                            let new_sid = report.new_session_id.clone();
                            *worker_actor.session_id.write().await = new_sid.clone();
                            *worker_actor.turn_counter.lock().unwrap() = 0;
                            {
                                let mut map = worker_state.sessions.write().await;
                                if let Some(a) = map.remove(&(worker_actor.workspace.clone(), old_sid.clone())) {
                                    map.insert((worker_actor.workspace.clone(), new_sid.clone()), a);
                                }
                            }
                            {
                                let mut av = worker_state.active_view.write().await;
                                if av.workspace == worker_actor.workspace && av.session_id == old_sid {
                                    av.session_id = new_sid.clone();
                                }
                            }
                            let events = runtime.store.active_events();
                            let _ = worker_notif_tx
                                .send(ServerNotification::SessionRebuilt { events });
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!(
                                    "已完成交接并切换至干净新会话 `{}`",
                                    report.new_session_id
                                ),
                            });
                        }
                        Err(e) => {
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("交接失败: {e}"),
                            });
                        }
                    }
                    emit_turn_finished(&worker_notif_tx);
                }
                SessionTask::Undo => {
                    match runtime.undo_last_turn(&worker_notif_tx) {
                        Ok(rep) => {
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: rep.message,
                            });
                        }
                        Err(e) => {
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("撤销失败: {e}"),
                            });
                        }
                    }
                    *worker_actor.turn_counter.lock().unwrap() = runtime.store.last_turn_id();
                    emit_turn_finished(&worker_notif_tx);
                }
                SessionTask::Fork { target_turn_id } => {
                    match runtime.rollback_to_turn(target_turn_id, &worker_notif_tx) {
                        Ok(rep) => {
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: rep.message,
                            });
                        }
                        Err(e) => {
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("回滚失败: {e}"),
                            });
                        }
                    }
                    *worker_actor.turn_counter.lock().unwrap() = runtime.store.last_turn_id();
                    emit_turn_finished(&worker_notif_tx);
                }
                SessionTask::SwitchModel { profile, model_id } => {
                    match resolve_provider_model(
                        &runtime.workspace_root,
                        &profile,
                        model_id.as_deref(),
                    ) {
                        Ok(cfg) => {
                            let new_id = cfg.model_id.clone();
                            runtime.switch_model(&cfg, &worker_notif_tx);
                            *worker_state.global_profile.write().unwrap() = Some(profile.clone());
                            persist_global_preferences(
                                Some(profile.clone()),
                                Some(new_id.clone()),
                                None,
                                None,
                            );
                            {
                                let mut live = worker_actor.live.write().await;
                                live.model_id = new_id.clone();
                                live.current_profile = Some(profile.clone());
                            }
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("已切换模型 → {profile} / {new_id}"),
                            });
                        }
                        Err(e) => {
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("切换模型失败: {e}"),
                            });
                        }
                    }
                }
                SessionTask::LoadMcp => {
                    runtime.load_mcp_servers().await;
                    let tools = collect_tools_dto(&runtime);
                    let mcp_status = runtime.mcp_manager.format_status();
                    let mut live = worker_actor.live.write().await;
                    live.tools = tools;
                    live.mcp_status = mcp_status;
                }
            }
        }
    });

    Ok((actor, session_id))
}

async fn get_or_create_actor(
    state: &Arc<ServerState>,
    workspace: &Path,
    session_id: &str,
    profile_opt: Option<String>,
    mode_override: Option<PermissionMode>,
) -> Result<Arc<SessionActor>> {
    let clean = clean_canonical_path(workspace);
    let key = (clean.clone(), session_id.to_string());
    if let Some(existing) = state.sessions.read().await.get(&key).cloned() {
        existing.touch();
        return Ok(existing);
    }

    let (actor, actual_sid) = spawn_session_actor(
        state.clone(),
        clean.clone(),
        Some(session_id.to_string()),
        profile_opt,
        mode_override,
        false,
    )
    .await?;

    let mut map = state.sessions.write().await;
    let entry = map
        .entry((clean, actual_sid))
        .or_insert_with(|| actor.clone())
        .clone();
    drop(map);

    evict_idle_actors(state).await;
    Ok(entry)
}

async fn evict_idle_actors(state: &Arc<ServerState>) {
    const MAX_CACHED_ACTORS: usize = 12;
    let av = state.active_view.read().await.clone();
    let candidates: Vec<((PathBuf, String), u64)> = {
        let map = state.sessions.read().await;
        if map.len() <= MAX_CACHED_ACTORS {
            return;
        }
        let mut idle = Vec::new();
        for (k, actor) in map.iter() {
            if k.0 == av.workspace && k.1 == av.session_id {
                continue;
            }
            if let Ok(live) = actor.live.try_read()
                && !live.is_running
                && live.pending_approval.is_none()
                && live.pending_question.is_none()
            {
                idle.push((k.clone(), actor.last_active_ms.load(Ordering::Relaxed)));
            }
        }
        idle
    };
    if candidates.is_empty() {
        return;
    }
    let mut sorted = candidates;
    sorted.sort_by_key(|(_, ts)| *ts);
    let mut map = state.sessions.write().await;
    for (k, _) in sorted {
        if map.len() <= MAX_CACHED_ACTORS {
            break;
        }
        map.remove(&k);
    }
}

async fn get_active_actor(state: &Arc<ServerState>) -> Result<Arc<SessionActor>> {
    let av = state.active_view.read().await.clone();
    get_or_create_actor(state, &av.workspace, &av.session_id, None, None).await
}

async fn trigger_automation_run(
    state: Arc<ServerState>,
    task_id: String,
) -> std::result::Result<String, String> {
    let Some(task) = state.automations.get(&task_id) else {
        return Err("未找到指定定时任务".to_string());
    };
    let ws = clean_canonical_path(Path::new(&task.workspace));
    if !ws.is_dir() {
        return Err(format!("任务工作区目录不存在: {}", ws.display()));
    }
    if !is_no_project_path(&ws) {
        register_known_workspace(&ws);
    }

    let now = Utc::now();
    let session_id = format!(
        "auto_{}_{:03}",
        now.format("%Y%m%d_%H%M%S"),
        now.timestamp_subsec_millis()
    );
    let run_id = format!(
        "run_{}_{:03}",
        now.format("%Y%m%d_%H%M%S"),
        now.timestamp_subsec_millis()
    );

    if !state
        .automations
        .mark_run_started(&task.id, &run_id, &session_id, &ws.display().to_string())
    {
        return Err("该任务正在运行中，请稍候".to_string());
    }

    // 写入会话标题，侧边栏清晰标注为定时任务
    let mut meta = load_session_meta(&ws);
    meta.insert(
        session_id.clone(),
        SessionMetaEntry {
            title: Some(format!(
                "[定时] {} · {}",
                task.name,
                now.with_timezone(&Local).format("%Y-%m-%d %H:%M")
            )),
            pinned: false,
        },
    );
    save_session_meta(&ws, &meta);
    broadcast_automations_updated(&state.broadcast_tx);

    let bg_state = state.clone();
    let bg_task = task.clone();
    let bg_sid = session_id.clone();
    let bg_run_id = run_id.clone();
    tokio::spawn(async move {
        let actor_res = get_or_create_actor(
            &bg_state,
            &ws,
            &bg_sid,
            bg_task.profile.clone(),
            Some(PermissionMode::Yolo),
        )
        .await;
        match actor_res {
            Ok(actor) => {
                let turn_id = {
                    let mut tc = actor.turn_counter.lock().unwrap();
                    *tc += 1;
                    *tc
                };
                let cancel = CancellationToken::new();
                {
                    let mut q = actor.cancel_queue.lock().unwrap();
                    q.push_back(cancel.clone());
                }
                {
                    let mut live = actor.live.write().await;
                    live.is_running = true;
                }
                let (done_tx, done_rx) = oneshot::channel();
                let _ = actor.task_tx.send(SessionTask::Prompt {
                    turn_id,
                    prompt: bg_task.prompt.clone(),
                    images: Vec::new(),
                    cancel,
                    done_tx: Some(done_tx),
                });
                match done_rx.await {
                    Ok(Ok(summary)) => {
                        bg_state.automations.mark_run_finished(
                            &bg_task.id,
                            &bg_run_id,
                            true,
                            summary,
                            None,
                        );
                        broadcast_global_status(
                            &bg_state.broadcast_tx,
                            format!("定时任务「{}」执行完成", bg_task.name),
                        );
                    }
                    Ok(Err(err)) => {
                        bg_state.automations.mark_run_finished(
                            &bg_task.id,
                            &bg_run_id,
                            false,
                            None,
                            Some(err.clone()),
                        );
                        broadcast_global_status(
                            &bg_state.broadcast_tx,
                            format!("定时任务「{}」执行失败: {err}", bg_task.name),
                        );
                    }
                    Err(_) => {
                        bg_state.automations.mark_run_finished(
                            &bg_task.id,
                            &bg_run_id,
                            false,
                            None,
                            Some("任务执行通道异常中断".to_string()),
                        );
                    }
                }
            }
            Err(e) => {
                bg_state.automations.mark_run_finished(
                    &bg_task.id,
                    &bg_run_id,
                    false,
                    None,
                    Some(format!("初始化会话失败: {e}")),
                );
            }
        }
        broadcast_automations_updated(&bg_state.broadcast_tx);
    });

    Ok(session_id)
}

/// 启动内嵌或独立的 `gcode-server`（HTTP REST + WebSocket），返回实际监听地址与后台句柄。
pub async fn start_server(
    workspace: PathBuf,
    profile_opt: Option<String>,
    bind_addr: SocketAddr,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let workspace = clean_canonical_path(&workspace);
    register_known_workspace(&workspace);

    let gcode_cfg = load_gcode_config(&workspace);
    let initial_mode = gcode_cfg
        .default_mode
        .as_deref()
        .and_then(PermissionMode::parse)
        .unwrap_or_default();
    let initial_effort = gcode_cfg
        .default_reasoning_effort
        .as_deref()
        .and_then(ReasoningEffort::parse)
        .unwrap_or(ReasoningEffort::Medium);

    let (broadcast_tx, _) = broadcast::channel::<String>(512);
    let automations = Arc::new(AutomationStore::load_default());

    let state = Arc::new(ServerState {
        active_view: RwLock::new(ActiveView {
            workspace: workspace.clone(),
            session_id: String::new(),
        }),
        sessions: RwLock::new(HashMap::new()),
        global_mode: std::sync::RwLock::new(initial_mode),
        global_effort: Arc::new(std::sync::RwLock::new(initial_effort)),
        global_profile: std::sync::RwLock::new(profile_opt.clone()),
        broadcast_tx: broadcast_tx.clone(),
        automations,
        quota_cache: Arc::new(quota::QuotaCache::new()),
    });

    let (initial_actor, initial_sid) = spawn_session_actor(
        state.clone(),
        workspace.clone(),
        None,
        profile_opt,
        None,
        true,
    )
    .await?;
    {
        state.active_view.write().await.session_id = initial_sid.clone();
        state
            .sessions
            .write()
            .await
            .insert((workspace.clone(), initial_sid), initial_actor);
    }

    // 后台定时任务调度循环：每 15 秒扫描一次到点任务
    let sched_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            interval.tick().await;
            let now = automations::now_ms();
            let due_ids = sched_state.automations.due_task_ids(now);
            for id in due_ids {
                let _ = trigger_automation_run(sched_state.clone(), id).await;
            }
        }
    });

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let app = Router::new()
        .route("/api/health", get(|| async { Json(serde_json::json!({ "ok": true })) }))
        .route("/api/state", get(get_state))
        .route("/api/quota", get(get_quota))
        .route("/api/prompt", post(post_prompt))
        .route("/api/abort", post(post_abort))
        .route("/api/approval", post(post_approval))
        .route("/api/question", post(post_question))
        .route("/api/settings/model", post(post_model))
        .route("/api/settings/mode", post(post_mode))
        .route("/api/settings/reasoning", post(post_reasoning))
        .route("/api/settings/profiles", post(post_upsert_profile))
        .route("/api/settings/profiles/delete", post(post_delete_profile))
        .route("/api/extensions/toggle", post(post_toggle_extension))
        .route("/api/workspace", post(post_workspace))
        .route("/api/workspace/no_project", post(post_no_project))
        .route("/api/projects/create", post(post_create_project))
        .route("/api/projects/remove", post(post_remove_project))
        .route("/api/sessions/new", post(post_new_session))
        .route("/api/sessions/switch", post(post_switch_session))
        .route("/api/sessions/open", post(post_open_session))
        .route("/api/sessions/rename", post(post_rename_session))
        .route("/api/sessions/pin", post(post_pin_session))
        .route("/api/sessions/duplicate", post(post_duplicate_session))
        .route("/api/sessions/delete", post(post_delete_session))
        .route("/api/sessions/export", post(post_export_session))
        .route("/api/automations", get(get_automations).post(post_upsert_automation))
        .route("/api/automations/toggle", post(post_toggle_automation))
        .route("/api/automations/delete", post(post_delete_automation))
        .route("/api/automations/run", post(post_run_automation))
        .route("/api/reveal", post(post_reveal_path))
        .route("/api/open_url", post(post_open_url))
        .route("/api/web_preview", get(get_web_preview))
        .route("/api/media", get(get_media))
        .route("/api/file", get(get_file_preview))
        .route(
            "/api/attachments",
            post(post_attachment).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/api/turns/undo", post(post_undo))
        .route("/api/turns/fork", post(post_fork))
        .route("/api/compact", post(post_compact))
        .route("/api/handoff", post(post_handoff))
        .route("/api/memory/inbox", get(get_memory_inbox))
        .route("/api/memory/inbox/action", post(post_memory_inbox_action))
        .route("/api/git/changes", get(get_git_changes))
        .route("/ws", get(ws_handler))
        .layer(cors)
        .with_state(state);

    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    Ok((local_addr, handle))
}

async fn get_state(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let av = state.active_view.read().await.clone();
    let actor = match get_or_create_actor(&state, &av.workspace, &av.session_id, None, None).await {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let mut running_sessions = Vec::new();
    {
        let map = state.sessions.read().await;
        for ((ws, sid), a) in map.iter() {
            if let Ok(live) = a.live.try_read()
                && (live.is_running
                    || live.pending_approval.is_some()
                    || live.pending_question.is_some())
            {
                running_sessions.push(RunningSessionDto {
                    workspace: ws.display().to_string(),
                    session_id: sid.clone(),
                    has_pending_input: live.pending_approval.is_some()
                        || live.pending_question.is_some(),
                });
            }
        }
    }

    let live = actor.live.read().await.clone();
    let ws_path = av.workspace.as_path();
    let cfg = load_gcode_config(ws_path);
    let mut tools = live.tools;
    for t in &mut tools {
        t.enabled = !cfg.disabled_tools.iter().any(|d| d == &t.name);
    }
    let skills = collect_skill_items(ws_path, &cfg.disabled_skills);
    let sessions = collect_workspace_sessions(ws_path);
    let (projects, recent_threads) = collect_projects_and_recent(ws_path);
    let (available_profiles, profile_items) = collect_profile_items(ws_path);
    let is_no_project = is_no_project_path(ws_path);
    let workspace_name = if is_no_project {
        "无项目".to_string()
    } else {
        ws_path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| ws_path.display().to_string())
    };
    let reminder = gcode_core::compute_reflect_reminder(ws_path);

    let snap = AppStateSnapshot {
        workspace: ws_path.display().to_string(),
        workspace_name,
        is_no_project,
        current_session_id: av.session_id,
        model_id: live.model_id,
        current_profile: live.current_profile,
        available_profiles,
        profile_items,
        permission_mode: actor.policy.mode().label().to_string(),
        reasoning_effort: state.global_effort.read().unwrap().label().to_string(),
        context_window: live.context_window,
        is_running: live.is_running,
        queued_count: live.queued_count,
        streaming_text: live.streaming_text,
        streaming_reasoning: live.streaming_reasoning,
        active_tool: live.active_tool,
        running_sessions,
        last_usage: live.last_usage,
        events: live.events,
        sessions,
        projects,
        recent_threads,
        tools,
        skills,
        mcp_status: live.mcp_status,
        pending_approval: live.pending_approval,
        pending_question: live.pending_question,
        inbox_count: reminder.inbox_count,
        reflect_due_count: if reminder.due {
            reminder.new_feedback_count
        } else {
            0
        },
    };
    Json(snap).into_response()
}

#[derive(Deserialize, Default)]
struct QuotaQuery {
    #[serde(default)]
    force: bool,
}

async fn get_quota(
    State(state): State<Arc<ServerState>>,
    Query(q): Query<QuotaQuery>,
) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    let items = state.quota_cache.get_or_refresh(&ws, q.force).await;
    Json(serde_json::json!({ "items": items }))
}

async fn get_automations(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    Json(serde_json::json!({ "tasks": state.automations.list() }))
}

async fn post_upsert_automation(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<UpsertAutomationReq>,
) -> impl IntoResponse {
    if req.name.trim().is_empty() || req.prompt.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "任务名称和指令内容不能为空" })),
        );
    }
    let mut req = req;
    if req.workspace.trim().is_empty() {
        req.workspace = state
            .active_view
            .read()
            .await
            .workspace
            .display()
            .to_string();
    }
    let task = state.automations.upsert(req);
    broadcast_automations_updated(&state.broadcast_tx);
    (StatusCode::OK, Json(serde_json::json!({ "ok": true, "task": task })))
}

#[derive(Deserialize)]
struct ToggleAutomationReq {
    id: String,
    enabled: bool,
}

async fn post_toggle_automation(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<ToggleAutomationReq>,
) -> impl IntoResponse {
    match state.automations.toggle(&req.id, req.enabled) {
        Some(task) => {
            broadcast_automations_updated(&state.broadcast_tx);
            (StatusCode::OK, Json(serde_json::json!({ "ok": true, "task": task })))
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "未找到任务" })),
        ),
    }
}

#[derive(Deserialize)]
struct IdReq {
    id: String,
}

async fn post_delete_automation(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<IdReq>,
) -> impl IntoResponse {
    let removed = state.automations.delete(&req.id);
    if removed {
        broadcast_automations_updated(&state.broadcast_tx);
    }
    Json(serde_json::json!({ "ok": true, "removed": removed }))
}

async fn post_run_automation(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<IdReq>,
) -> impl IntoResponse {
    match trigger_automation_run(state, req.id).await {
        Ok(session_id) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "session_id": session_id })),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        ),
    }
}

#[derive(Deserialize)]
struct ToggleExtensionReq {
    /// `"skill"` 或 `"tool"`
    kind: String,
    name: String,
    enabled: bool,
}

async fn post_toggle_extension(
    State(_state): State<Arc<ServerState>>,
    Json(req): Json<ToggleExtensionReq>,
) -> impl IntoResponse {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "empty name" })),
        );
    }
    let mut cfg = load_global_gcode_config();
    let list = match req.kind.as_str() {
        "skill" => &mut cfg.disabled_skills,
        "tool" => &mut cfg.disabled_tools,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "invalid extension kind" })),
            );
        }
    };
    if req.enabled {
        list.retain(|x| x != &name);
    } else if !list.iter().any(|x| x == &name) {
        list.push(name.clone());
    }
    if let Err(e) = gcode_models::save_global_gcode_config(&cfg) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        );
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "enabled": req.enabled })),
    )
}

#[derive(Deserialize)]
struct PromptReq {
    prompt: String,
    #[serde(default)]
    interrupt: bool,
    #[serde(default)]
    images: Vec<ImageAttachment>,
}

async fn post_prompt(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<PromptReq>,
) -> impl IntoResponse {
    let mut trimmed = req.prompt.trim().to_string();
    if trimmed.is_empty() && req.images.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "empty prompt" })),
        );
    }
    if trimmed.is_empty() && !req.images.is_empty() {
        trimmed = "请查看附带的图片。".to_string();
    }

    let actor = match get_active_actor(&state).await {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            );
        }
    };

    if req.interrupt {
        let q = actor.cancel_queue.lock().unwrap();
        if let Some(c) = q.front() {
            c.cancel();
        }
    }

    if trimmed == "/handoff" || trimmed.starts_with("/handoff ") {
        let hint = trimmed
            .strip_prefix("/handoff")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let cancel = CancellationToken::new();
        let (is_running, queued_count) = {
            let mut q = actor.cancel_queue.lock().unwrap();
            q.push_back(cancel.clone());
            (true, q.len().saturating_sub(1))
        };
        {
            let mut live = actor.live.write().await;
            live.is_running = is_running;
            live.queued_count = queued_count;
        }
        let _ = actor.task_tx.send(SessionTask::Handoff {
            goal_hint: hint,
            cancel,
        });
        return (StatusCode::OK, Json(serde_json::json!({ "handoff": true })));
    }

    let turn_id = {
        let mut tc = actor.turn_counter.lock().unwrap();
        *tc += 1;
        *tc
    };
    let cancel = CancellationToken::new();
    let (is_running, queued_count) = {
        let mut q = actor.cancel_queue.lock().unwrap();
        q.push_back(cancel.clone());
        (true, q.len().saturating_sub(1))
    };
    {
        let mut live = actor.live.write().await;
        live.is_running = is_running;
        live.queued_count = queued_count;
    }

    let _ = actor.task_tx.send(SessionTask::Prompt {
        turn_id,
        prompt: trimmed,
        images: req.images,
        cancel,
        done_tx: None,
    });
    (StatusCode::OK, Json(serde_json::json!({ "turn_id": turn_id })))
}

#[derive(Deserialize)]
struct MediaQuery {
    path: String,
    #[serde(default)]
    workspace: Option<String>,
}

/// 只读文本/文档文件预览接口（供桌面端右侧预览栏查看代码与 Markdown，单次上限 512 KB）。
async fn get_file_preview(
    State(state): State<Arc<ServerState>>,
    Query(q): Query<MediaQuery>,
) -> impl IntoResponse {
    let raw = q.path.trim();
    if raw.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "empty file path" })),
        );
    }
    // 去掉 #L10-L20 等行号锚点与 file:/// 前缀
    let no_hash = raw.split('#').next().unwrap_or(raw).trim();
    let cleaned = if let Some(rest) = no_hash.strip_prefix("file:///") {
        if rest.len() >= 2 && rest.as_bytes()[1] == b':' {
            rest.to_string()
        } else {
            format!("/{rest}")
        }
    } else if let Some(rest) = no_hash.strip_prefix("file://") {
        rest.to_string()
    } else {
        no_hash.to_string()
    };

    let candidate = PathBuf::from(&cleaned);
    let resolved = if candidate.is_absolute() {
        candidate
    } else {
        let ws = match q.workspace.filter(|s| !s.trim().is_empty()) {
            Some(w) => PathBuf::from(w),
            None => state.active_view.read().await.workspace.clone(),
        };
        ws.join(candidate)
    };

    let meta = match tokio::fs::metadata(&resolved).await {
        Ok(m) if m.is_file() => m,
        Ok(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "路径不是普通文件" })),
            );
        }
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": format!("文件不存在: {}", resolved.display()) })),
            );
        }
    };

    const MAX_PREVIEW_BYTES: usize = 512 * 1024;
    let total_bytes = meta.len() as usize;
    let bytes = match tokio::fs::read(&resolved).await {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("读取文件失败: {e}") })),
            );
        }
    };
    let slice = if bytes.len() > MAX_PREVIEW_BYTES {
        &bytes[..MAX_PREVIEW_BYTES]
    } else {
        &bytes[..]
    };
    // 简单检测二进制文件（前 8KB 内含 NUL 字节）
    let probe_len = slice.len().min(8192);
    if slice[..probe_len].contains(&0) {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(serde_json::json!({ "error": "该文件为二进制文件，无法以文本预览" })),
        );
    }

    let content = String::from_utf8_lossy(slice).to_string();
    let line_count = content.lines().count();
    let name = resolved
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let ext = resolved
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "path": resolved.to_string_lossy().to_string(),
            "name": name,
            "ext": ext,
            "content": content,
            "truncated": total_bytes > MAX_PREVIEW_BYTES,
            "line_count": line_count,
        })),
    )
}

/// 只读本地媒体文件服务（图片 + 视频），支持 HTTP `Range`（206）以供 `<video>` 自由拖动进度条。
async fn get_media(
    State(state): State<Arc<ServerState>>,
    Query(q): Query<MediaQuery>,
    headers: HeaderMap,
) -> Response {
    let raw = q.path.trim();
    if raw.is_empty() {
        return (StatusCode::BAD_REQUEST, "empty media path").into_response();
    }
    // 兼容 file:///C:/... 或 file:///path 格式
    let cleaned = if let Some(rest) = raw.strip_prefix("file:///") {
        // Windows 盘符路径 file:///C:/... 去掉前导斜杠；Unix 保留 /
        if rest.len() >= 2 && rest.as_bytes()[1] == b':' {
            rest.to_string()
        } else {
            format!("/{rest}")
        }
    } else if let Some(rest) = raw.strip_prefix("file://") {
        rest.to_string()
    } else {
        raw.to_string()
    };

    let candidate = PathBuf::from(&cleaned);
    let resolved = if candidate.is_absolute() {
        candidate
    } else {
        let ws = match q.workspace.filter(|s| !s.trim().is_empty()) {
            Some(w) => PathBuf::from(w),
            None => state.active_view.read().await.workspace.clone(),
        };
        ws.join(candidate)
    };

    let Some(mime) = media_mime_from_path(&resolved) else {
        return (
            StatusCode::FORBIDDEN,
            "unsupported media extension (only image/video files are served)",
        )
            .into_response();
    };

    let meta = match tokio::fs::metadata(&resolved).await {
        Ok(m) if m.is_file() => m,
        _ => return (StatusCode::NOT_FOUND, "media file not found").into_response(),
    };
    let total_len = meta.len();

    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
        && let Some((start, end)) = parse_http_byte_range(range_val, total_len)
    {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let chunk_len = (end - start + 1).min(4 * 1024 * 1024);
        let actual_end = start + chunk_len - 1;
        let Ok(mut file) = tokio::fs::File::open(&resolved).await else {
            return (StatusCode::INTERNAL_SERVER_ERROR, "failed to open media").into_response();
        };
        if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            return (StatusCode::RANGE_NOT_SATISFIABLE, "seek failed").into_response();
        }
        let mut buf = vec![0u8; chunk_len as usize];
        if file.read_exact(&mut buf).await.is_err() {
            return (StatusCode::INTERNAL_SERVER_ERROR, "read failed").into_response();
        }
        return Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, mime)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, chunk_len.to_string())
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{actual_end}/{total_len}"),
            )
            .header(header::CACHE_CONTROL, "private, max-age=3600")
            .body(Body::from(buf))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    match tokio::fs::read(&resolved).await {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, bytes.len().to_string())
            .header(header::CACHE_CONTROL, "private, max-age=3600")
            .body(Body::from(bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "failed to read media").into_response(),
    }
}

fn parse_http_byte_range(header_val: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header_val.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (s_part, e_part) = first.split_once('-')?;
    if s_part.is_empty() {
        let suffix: u64 = e_part.parse().ok()?;
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = s_part.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if e_part.is_empty() {
        total - 1
    } else {
        e_part.parse::<u64>().ok()?.min(total - 1)
    };
    if start > end {
        return None;
    }
    Some((start, end))
}

#[derive(Deserialize)]
struct UploadAttachmentReq {
    data_base64: String,
    mime_type: String,
}

/// 接收前端粘贴或拖入的截图，落盘至 `~/.gcode/attachments/` 并返回本地路径引用。
async fn post_attachment(Json(req): Json<UploadAttachmentReq>) -> impl IntoResponse {
    let ext = match req.mime_type.trim().to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        other => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("不支持的图片 MIME: {other}") })),
            );
        }
    };
    let raw_b64 = req
        .data_base64
        .split_once(",")
        .map(|(_, rhs)| rhs)
        .unwrap_or(&req.data_base64);
    let Some(bytes) = decode_base64(raw_b64) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "无效的 base64 图片数据" })),
        );
    };
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({ "error": format!("图片大小超限（上限 {} MB）", MAX_IMAGE_BYTES / 1024 / 1024) })),
        );
    }

    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = home.join(".gcode").join("attachments");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("创建附件目录失败: {e}") })),
        );
    }
    static ATT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = ATT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ts = Utc::now().timestamp_millis();
    let filename = format!("att_{ts}_{seq}.{ext}");
    let dest = dir.join(filename);
    if let Err(e) = tokio::fs::write(&dest, &bytes).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("写入附件失败: {e}") })),
        );
    }
    let normalized_mime = match ext {
        "jpg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "image/png",
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "path": dest.to_string_lossy().to_string(),
            "mime_type": normalized_mime,
        })),
    )
}

async fn post_abort(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    if let Ok(actor) = get_active_actor(&state).await {
        let q = actor.cancel_queue.lock().unwrap();
        if let Some(c) = q.front() {
            c.cancel();
        }
    }
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct ApprovalReq {
    call_id: String,
    decision: String,
}

async fn post_approval(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<ApprovalReq>,
) -> impl IntoResponse {
    let outcome = match req.decision.as_str() {
        "allow_once" => ApprovalOutcome::AllowOnce,
        "allow_session" => ApprovalOutcome::AllowSession,
        _ => ApprovalOutcome::Deny,
    };
    let actors: Vec<Arc<SessionActor>> = state.sessions.read().await.values().cloned().collect();
    for actor in actors {
        let matches = actor
            .live
            .read()
            .await
            .pending_approval
            .as_ref()
            .is_some_and(|p| p.call_id == req.call_id);
        if matches {
            actor.approval_broker.resolve(&req.call_id, outcome);
            actor.live.write().await.pending_approval = None;
            return Json(serde_json::json!({ "ok": true }));
        }
    }
    if let Ok(actor) = get_active_actor(&state).await {
        actor.approval_broker.resolve(&req.call_id, outcome);
        actor.live.write().await.pending_approval = None;
    }
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct QuestionReq {
    call_id: String,
    choice: Option<String>,
}

async fn post_question(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<QuestionReq>,
) -> impl IntoResponse {
    let actors: Vec<Arc<SessionActor>> = state.sessions.read().await.values().cloned().collect();
    for actor in actors {
        let matches = actor
            .live
            .read()
            .await
            .pending_question
            .as_ref()
            .is_some_and(|p| p.call_id == req.call_id);
        if matches {
            actor.question_broker.resolve(&req.call_id, req.choice);
            actor.live.write().await.pending_question = None;
            return Json(serde_json::json!({ "ok": true }));
        }
    }
    if let Ok(actor) = get_active_actor(&state).await {
        actor.question_broker.resolve(&req.call_id, req.choice);
        actor.live.write().await.pending_question = None;
    }
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct ModelReq {
    profile: String,
    #[serde(default)]
    model_id: Option<String>,
}

async fn post_model(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<ModelReq>,
) -> impl IntoResponse {
    let model_id = req.model_id.filter(|s| !s.trim().is_empty());
    *state.global_profile.write().unwrap() = Some(req.profile.clone());
    if let Ok(actor) = get_active_actor(&state).await {
        let _ = actor.task_tx.send(SessionTask::SwitchModel {
            profile: req.profile,
            model_id,
        });
    }
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct ModeReq {
    mode: String,
}

async fn post_mode(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<ModeReq>,
) -> impl IntoResponse {
    if let Some(m) = PermissionMode::parse(&req.mode) {
        *state.global_mode.write().unwrap() = m;
        persist_global_preferences(None, None, Some(m.label().to_string()), None);
        if let Ok(actor) = get_active_actor(&state).await {
            actor.policy.set_mode(m);
            if m == PermissionMode::Yolo
                && let Some(pending) = actor.live.write().await.pending_approval.take()
            {
                actor
                    .approval_broker
                    .resolve(&pending.call_id, ApprovalOutcome::AllowOnce);
            }
        }
        (StatusCode::OK, Json(serde_json::json!({ "mode": m.label() })))
    } else {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "invalid permission mode" })),
        )
    }
}

#[derive(Deserialize)]
struct ReasoningReq {
    effort: String,
}

async fn post_reasoning(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<ReasoningReq>,
) -> impl IntoResponse {
    if let Some(e) = ReasoningEffort::parse(&req.effort) {
        *state.global_effort.write().unwrap() = e;
        persist_global_preferences(None, None, None, Some(e.label().to_string()));
        (StatusCode::OK, Json(serde_json::json!({ "effort": e.label() })))
    } else {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "invalid reasoning effort" })),
        )
    }
}

#[derive(Deserialize)]
struct UpsertProfileReq {
    name: String,
    #[serde(default)]
    old_name: Option<String>,
    #[serde(default)]
    model_id: String,
    #[serde(default)]
    models: Vec<String>,
    base_url: String,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    api_key_env: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    set_default: bool,
    #[serde(default)]
    switch_now: bool,
}

async fn post_upsert_profile(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<UpsertProfileReq>,
) -> impl IntoResponse {
    let name = req.name.trim().to_string();
    let base_url = req.base_url.trim().to_string();

    // 整理去重后的模型列表（支持单填 model_id 或多填 models）
    let mut cleaned_models: Vec<String> = Vec::new();
    for m in req.models {
        let t = m.trim().to_string();
        if !t.is_empty() && !cleaned_models.iter().any(|x| x == &t) {
            cleaned_models.push(t);
        }
    }
    let primary_model = if !req.model_id.trim().is_empty() {
        let m = req.model_id.trim().to_string();
        if !cleaned_models.iter().any(|x| x == &m) {
            cleaned_models.insert(0, m.clone());
        }
        m
    } else if let Some(first) = cleaned_models.first() {
        first.clone()
    } else {
        String::new()
    };

    if name.is_empty() || primary_model.is_empty() || base_url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "提供商名称、至少一个模型 ID 和 Base URL 均不能为空" })),
        );
    }

    let profile = TomlProfile {
        base_url,
        api_key: req.api_key.filter(|s| !s.trim().is_empty()),
        api_key_env: req.api_key_env.filter(|s| !s.trim().is_empty()),
        model: primary_model.clone(),
        models: cleaned_models,
        protocol: req.protocol.filter(|s| !s.trim().is_empty()),
    };

    if let Err(e) = upsert_global_profile(&name, req.old_name.as_deref(), profile, req.set_default)
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("保存配置失败: {e}") })),
        );
    }

    if req.switch_now {
        *state.global_profile.write().unwrap() = Some(name.clone());
        if let Ok(actor) = get_active_actor(&state).await {
            let _ = actor.task_tx.send(SessionTask::SwitchModel {
                profile: name.clone(),
                model_id: Some(primary_model),
            });
        }
    }

    (StatusCode::OK, Json(serde_json::json!({ "ok": true, "name": name })))
}

#[derive(Deserialize)]
struct DeleteProfileReq {
    name: String,
}

async fn post_delete_profile(
    State(_state): State<Arc<ServerState>>,
    Json(req): Json<DeleteProfileReq>,
) -> impl IntoResponse {
    match delete_global_profile(req.name.trim()) {
        Ok(removed) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "removed": removed })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("删除失败: {e}") })),
        ),
    }
}

async fn switch_active_view_to_session(
    state: &Arc<ServerState>,
    workspace: PathBuf,
    session_id: String,
) -> Result<()> {
    let clean = clean_canonical_path(&workspace);
    let actor = get_or_create_actor(state, &clean, &session_id, None, None).await?;
    {
        let mut av = state.active_view.write().await;
        av.workspace = clean.clone();
        av.session_id = session_id.clone();
    }
    let events = actor.live.read().await.events.clone();
    broadcast_session_notif(
        &state.broadcast_tx,
        &clean,
        &session_id,
        &ServerNotification::SessionRebuilt { events },
    );
    Ok(())
}

#[derive(Deserialize)]
struct WorkspaceReq {
    path: String,
}

async fn post_workspace(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<WorkspaceReq>,
) -> impl IntoResponse {
    let clean = clean_canonical_path(Path::new(&req.path));
    if !clean.is_dir() {
        broadcast_global_status(
            &state.broadcast_tx,
            format!("目录不存在: {}", clean.display()),
        );
        return Json(serde_json::json!({ "ok": false, "error": "目录不存在" }));
    }
    register_known_workspace(&clean);
    let target_sid = EventStore::find_latest_session_path(&clean)
        .ok()
        .flatten()
        .map(|(id, _)| id)
        .unwrap_or_else(|| {
            format!(
                "{}_{:03}",
                Utc::now().format("%Y%m%d_%H%M%S"),
                Utc::now().timestamp_subsec_millis()
            )
        });
    match switch_active_view_to_session(&state, clean.clone(), target_sid).await {
        Ok(_) => {
            broadcast_global_status(
                &state.broadcast_tx,
                format!("已切换工作区 → {}", clean.display()),
            );
            Json(serde_json::json!({ "ok": true }))
        }
        Err(e) => {
            broadcast_global_status(&state.broadcast_tx, format!("切换工作区失败: {e}"));
            Json(serde_json::json!({ "ok": false, "error": e.to_string() }))
        }
    }
}

async fn post_no_project(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let scratch = no_project_workspace_dir();
    let new_sid = format!(
        "{}_{:03}",
        Utc::now().format("%Y%m%d_%H%M%S"),
        Utc::now().timestamp_subsec_millis()
    );
    let _ = switch_active_view_to_session(&state, scratch, new_sid).await;
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct CreateProjectReq {
    parent_dir: String,
    name: String,
}

async fn post_create_project(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<CreateProjectReq>,
) -> impl IntoResponse {
    let clean_name = req.name.trim().trim_matches(['/', '\\']);
    if req.parent_dir.trim().is_empty() || clean_name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "父目录和项目名称不能为空" })),
        );
    }
    let new_dir = PathBuf::from(req.parent_dir.trim()).join(clean_name);
    if let Err(e) = std::fs::create_dir_all(&new_dir) {
        broadcast_global_status(&state.broadcast_tx, format!("创建项目目录失败: {e}"));
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("创建项目目录失败: {e}") })),
        );
    }
    let clean = clean_canonical_path(&new_dir);
    register_known_workspace(&clean);
    let new_sid = format!(
        "{}_{:03}",
        Utc::now().format("%Y%m%d_%H%M%S"),
        Utc::now().timestamp_subsec_millis()
    );
    if let Err(e) = switch_active_view_to_session(&state, clean.clone(), new_sid).await {
        broadcast_global_status(&state.broadcast_tx, format!("打开新建项目失败: {e}"));
    } else {
        broadcast_global_status(
            &state.broadcast_tx,
            format!("已新建并打开项目 → {}", clean.display()),
        );
    }
    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}

async fn post_remove_project(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<WorkspaceReq>,
) -> impl IntoResponse {
    let clean = clean_canonical_path(Path::new(&req.path));
    let cur_ws = state.active_view.read().await.workspace.clone();
    if clean != cur_ws {
        remove_known_workspace(&clean);
    }
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize, Default)]
struct NewSessionReq {
    workspace: Option<String>,
    #[serde(default)]
    no_project: bool,
}

async fn post_new_session(
    State(state): State<Arc<ServerState>>,
    body: Option<Json<NewSessionReq>>,
) -> impl IntoResponse {
    let (workspace_opt, no_project) = match body {
        Some(Json(r)) => (
            r.workspace
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from),
            r.no_project,
        ),
        None => (None, false),
    };
    let target_ws = if no_project {
        no_project_workspace_dir()
    } else if let Some(ws) = workspace_opt {
        let clean = clean_canonical_path(&ws);
        if clean.is_dir() {
            if !is_no_project_path(&clean) {
                register_known_workspace(&clean);
            }
            clean
        } else {
            state.active_view.read().await.workspace.clone()
        }
    } else {
        state.active_view.read().await.workspace.clone()
    };

    let new_id = format!(
        "{}_{:03}",
        Utc::now().format("%Y%m%d_%H%M%S"),
        Utc::now().timestamp_subsec_millis()
    );
    let _ = switch_active_view_to_session(&state, target_ws, new_id.clone()).await;
    Json(serde_json::json!({ "ok": true, "session_id": new_id }))
}

#[derive(Deserialize)]
struct OpenSessionReq {
    workspace: String,
    session_id: String,
}

async fn post_open_session(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<OpenSessionReq>,
) -> impl IntoResponse {
    let clean = clean_canonical_path(Path::new(&req.workspace));
    if !clean.is_dir() {
        broadcast_global_status(
            &state.broadcast_tx,
            format!("目录不存在: {}", clean.display()),
        );
        return Json(serde_json::json!({ "ok": false, "error": "目录不存在" }));
    }
    if !is_no_project_path(&clean) {
        register_known_workspace(&clean);
    }
    if let Err(e) = switch_active_view_to_session(&state, clean, req.session_id).await {
        broadcast_global_status(&state.broadcast_tx, format!("打开会话失败: {e}"));
        return Json(serde_json::json!({ "ok": false, "error": e.to_string() }));
    }
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct RenameSessionReq {
    workspace: String,
    session_id: String,
    title: String,
}

async fn post_rename_session(
    State(_state): State<Arc<ServerState>>,
    Json(req): Json<RenameSessionReq>,
) -> impl IntoResponse {
    let ws = clean_canonical_path(Path::new(&req.workspace));
    let mut meta = load_session_meta(&ws);
    let entry = meta.entry(req.session_id).or_default();
    let trimmed = req.title.trim().to_string();
    entry.title = if trimmed.is_empty() { None } else { Some(trimmed) };
    save_session_meta(&ws, &meta);
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct PinSessionReq {
    workspace: String,
    session_id: String,
    pinned: bool,
}

async fn post_pin_session(
    State(_state): State<Arc<ServerState>>,
    Json(req): Json<PinSessionReq>,
) -> impl IntoResponse {
    let ws = clean_canonical_path(Path::new(&req.workspace));
    let mut meta = load_session_meta(&ws);
    let entry = meta.entry(req.session_id).or_default();
    entry.pinned = req.pinned;
    save_session_meta(&ws, &meta);
    Json(serde_json::json!({ "ok": true }))
}

async fn post_duplicate_session(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<OpenSessionReq>,
) -> impl IntoResponse {
    let clean = clean_canonical_path(Path::new(&req.workspace));
    let src_path = gcode_protocol::workspace_sessions_dir(&clean)
        .join(format!("{}.jsonl", req.session_id));
    if !src_path.exists() {
        broadcast_global_status(
            &state.broadcast_tx,
            format!("未找到要复制的会话: {}", req.session_id),
        );
        return Json(serde_json::json!({ "ok": false }));
    }
    let new_id = format!(
        "{}_{:03}",
        Utc::now().format("%Y%m%d_%H%M%S"),
        Utc::now().timestamp_subsec_millis()
    );
    let dst_path = gcode_protocol::workspace_sessions_dir(&clean).join(format!("{new_id}.jsonl"));
    if let Err(e) = std::fs::copy(&src_path, &dst_path) {
        broadcast_global_status(&state.broadcast_tx, format!("复制会话失败: {e}"));
        return Json(serde_json::json!({ "ok": false }));
    }
    let mut meta = load_session_meta(&clean);
    let base_title = meta
        .get(&req.session_id)
        .and_then(|m| m.title.clone())
        .or_else(|| {
            collect_workspace_sessions(&clean)
                .into_iter()
                .find(|s| s.session_id == req.session_id)
                .map(|s| s.preview)
        })
        .unwrap_or_else(|| req.session_id.clone());
    meta.insert(
        new_id.clone(),
        SessionMetaEntry {
            title: Some(format!("{base_title} (副本)")),
            pinned: false,
        },
    );
    save_session_meta(&clean, &meta);

    let cur_ws = state.active_view.read().await.workspace.clone();
    if clean == cur_ws {
        let _ = switch_active_view_to_session(&state, clean, new_id).await;
    }
    broadcast_global_status(&state.broadcast_tx, "已分叉为新会话副本".to_string());
    Json(serde_json::json!({ "ok": true }))
}

async fn post_delete_session(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<OpenSessionReq>,
) -> impl IntoResponse {
    let clean = clean_canonical_path(Path::new(&req.workspace));
    // 如果该会话正在运行，先取消并移出缓存
    if let Some(actor) = state
        .sessions
        .write()
        .await
        .remove(&(clean.clone(), req.session_id.clone()))
    {
        let q = actor.cancel_queue.lock().unwrap();
        for c in q.iter() {
            c.cancel();
        }
    }
    let file_path = gcode_protocol::workspace_sessions_dir(&clean)
        .join(format!("{}.jsonl", req.session_id));
    let _ = std::fs::remove_file(&file_path);
    remove_session_meta(&clean, &req.session_id);

    let av = state.active_view.read().await.clone();
    if clean == av.workspace && req.session_id == av.session_id {
        let remaining = collect_workspace_sessions(&clean);
        let next_sid = remaining
            .first()
            .map(|s| s.session_id.clone())
            .unwrap_or_else(|| {
                format!(
                    "{}_{:03}",
                    Utc::now().format("%Y%m%d_%H%M%S"),
                    Utc::now().timestamp_subsec_millis()
                )
            });
        let _ = switch_active_view_to_session(&state, clean, next_sid).await;
    }
    Json(serde_json::json!({ "ok": true }))
}

async fn post_export_session(Json(req): Json<OpenSessionReq>) -> impl IntoResponse {
    let ws = clean_canonical_path(Path::new(&req.workspace));
    let file_path = gcode_protocol::workspace_sessions_dir(&ws)
        .join(format!("{}.jsonl", req.session_id));
    match EventStore::open_or_create(&file_path) {
        Ok(store) => {
            let md = render_events_to_markdown(&store.active_events());
            (StatusCode::OK, Json(serde_json::json!({ "markdown": md })))
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("导出失败: {e}") })),
        ),
    }
}

#[derive(Deserialize)]
struct RevealReq {
    path: String,
    #[serde(default)]
    select_file: bool,
}

async fn post_reveal_path(Json(req): Json<RevealReq>) -> impl IntoResponse {
    let target = PathBuf::from(&req.path);
    #[cfg(windows)]
    {
        let mut cmd = std::process::Command::new("explorer");
        if req.select_file {
            cmd.arg(format!("/select,{}", target.display()));
        } else {
            cmd.arg(&target);
        }
        let _ = cmd.spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("open");
        if req.select_file {
            cmd.arg("-R");
        }
        cmd.arg(&target);
        let _ = cmd.spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = if req.select_file {
            target.parent().unwrap_or(&target)
        } else {
            &target
        };
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct OpenUrlReq {
    url: String,
}

async fn post_open_url(Json(req): Json<OpenUrlReq>) -> impl IntoResponse {
    let url = req.url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "仅支持打开 http/https 链接" })),
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(0x0800_0000)
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct WebPreviewQuery {
    url: String,
}

async fn get_web_preview(Query(q): Query<WebPreviewQuery>) -> impl IntoResponse {
    match web_preview::fetch_web_preview(&q.url).await {
        Ok(dto) => (StatusCode::OK, Json(serde_json::to_value(dto).unwrap_or_default())),
        Err(msg) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": msg })),
        ),
    }
}

#[derive(Deserialize)]
struct SwitchSessionReq {
    session_id: String,
}

async fn post_switch_session(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<SwitchSessionReq>,
) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    if let Err(e) = switch_active_view_to_session(&state, ws, req.session_id).await {
        broadcast_global_status(&state.broadcast_tx, format!("切换会话失败: {e}"));
    }
    Json(serde_json::json!({ "ok": true }))
}

async fn post_undo(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    if let Ok(actor) = get_active_actor(&state).await {
        let cancel = CancellationToken::new();
        actor.cancel_queue.lock().unwrap().push_back(cancel);
        actor.live.write().await.is_running = true;
        let _ = actor.task_tx.send(SessionTask::Undo);
    }
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct ForkReq {
    target_turn_id: u64,
}

async fn post_fork(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<ForkReq>,
) -> impl IntoResponse {
    if let Ok(actor) = get_active_actor(&state).await {
        let cancel = CancellationToken::new();
        actor.cancel_queue.lock().unwrap().push_back(cancel);
        actor.live.write().await.is_running = true;
        let _ = actor.task_tx.send(SessionTask::Fork {
            target_turn_id: req.target_turn_id,
        });
    }
    Json(serde_json::json!({ "ok": true }))
}

async fn post_compact(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    if let Ok(actor) = get_active_actor(&state).await {
        let turn_id = *actor.turn_counter.lock().unwrap();
        let cancel = CancellationToken::new();
        actor.cancel_queue.lock().unwrap().push_back(cancel.clone());
        actor.live.write().await.is_running = true;
        let _ = actor.task_tx.send(SessionTask::Compact { turn_id, cancel });
    }
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize, Default)]
struct HandoffReq {
    #[serde(default)]
    goal: Option<String>,
}

async fn post_handoff(
    State(state): State<Arc<ServerState>>,
    body: Option<Json<HandoffReq>>,
) -> impl IntoResponse {
    let goal_hint = body
        .and_then(|Json(r)| r.goal)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Ok(actor) = get_active_actor(&state).await {
        let cancel = CancellationToken::new();
        actor.cancel_queue.lock().unwrap().push_back(cancel.clone());
        actor.live.write().await.is_running = true;
        let _ = actor
            .task_tx
            .send(SessionTask::Handoff { goal_hint, cancel });
    }
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Serialize)]
struct MemoryInboxItemDto {
    id: String,
    scope: String,
    text: String,
    hits: usize,
}

async fn get_memory_inbox(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    let items: Vec<MemoryInboxItemDto> = gcode_core::load_memory_inbox(&ws)
        .into_iter()
        .map(|it| MemoryInboxItemDto {
            id: it.id,
            scope: it.scope,
            text: it.text,
            hits: it.hits,
        })
        .collect();
    Json(serde_json::json!({ "items": items }))
}

#[derive(Deserialize)]
struct MemoryInboxActionReq {
    /// `"accept"` 或 `"drop"`
    action: String,
    /// 条目 ID（如 `"in-1a2b"`）或 `"all"`
    target: String,
}

async fn post_memory_inbox_action(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<MemoryInboxActionReq>,
) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    let model_id = if let Ok(actor) = get_active_actor(&state).await {
        actor.live.read().await.model_id.clone()
    } else {
        String::new()
    };
    let family = infer_model_family(&model_id, "");
    let res = match req.action.as_str() {
        "accept" => gcode_core::accept_memory_inbox(&ws, &req.target, family),
        "drop" => gcode_core::drop_memory_inbox(&ws, &req.target),
        other => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("未知操作: {other}") })),
            );
        }
    };
    match res {
        Ok(affected) => {
            let remaining: Vec<MemoryInboxItemDto> = gcode_core::load_memory_inbox(&ws)
                .into_iter()
                .map(|it| MemoryInboxItemDto {
                    id: it.id,
                    scope: it.scope,
                    text: it.text,
                    hits: it.hits,
                })
                .collect();
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "affected": affected,
                    "items": remaining,
                })),
            )
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

#[derive(Serialize)]
struct GitChangeItem {
    status: String,
    path: String,
}

#[derive(Serialize)]
struct GitChangesResp {
    is_git_repo: bool,
    branch: String,
    files: Vec<GitChangeItem>,
    diff: String,
}

fn hidden_git_cmd() -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

async fn get_git_changes(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    let resp = tokio::task::spawn_blocking(move || {
        let is_repo = hidden_git_cmd()
            .arg("-C")
            .arg(&ws)
            .args(["rev-parse", "--is-inside-work-tree"])
            .output()
            .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
            .unwrap_or(false);
        if !is_repo {
            return GitChangesResp {
                is_git_repo: false,
                branch: String::new(),
                files: Vec::new(),
                diff: String::new(),
            };
        }
        let branch = hidden_git_cmd()
            .arg("-C")
            .arg(&ws)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_else(|| "HEAD".to_string());

        let status_out = hidden_git_cmd()
            .arg("-C")
            .arg(&ws)
            .args(["status", "--porcelain"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();

        let files: Vec<GitChangeItem> = status_out
            .lines()
            .filter(|l| l.len() >= 4)
            .map(|l| GitChangeItem {
                status: l[..2].trim().to_string(),
                path: l[3..].trim().to_string(),
            })
            .collect();

        let diff_raw = hidden_git_cmd()
            .arg("-C")
            .arg(&ws)
            .args(["diff", "--no-color"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        let diff: String = diff_raw.chars().take(40_000).collect();

        GitChangesResp {
            is_git_repo: true,
            branch,
            files,
            diff,
        }
    })
    .await
    .unwrap_or(GitChangesResp {
        is_git_repo: false,
        branch: String::new(),
        files: Vec::new(),
        diff: String::new(),
    });

    Json(resp)
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<ServerState>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, state))
}

async fn handle_ws(socket: WebSocket, state: Arc<ServerState>) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = state.broadcast_tx.subscribe();

    let send_task = tokio::spawn(async move {
        while let Ok(msg) = rx.recv().await {
            if sender.send(WsMessage::Text(msg.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(_)) = receiver.next().await {}
    send_task.abort();
}

async fn build_runtime_for_workspace(
    workspace: &Path,
    target_session_id: Option<&str>,
    profile_opt: Option<String>,
    approval: Arc<ChannelApprovalHandler>,
    question: Arc<ChannelQuestionHandler>,
    continue_latest: bool,
    load_mcp_now: bool,
) -> Result<(AgentRuntime, String, Option<String>)> {
    let gcode_cfg = load_gcode_config(workspace);
    let effective_profile = profile_opt.or_else(|| gcode_cfg.default_profile.clone());

    let (config, resolved_profile_name) = if let Some(p) = &effective_profile {
        match resolve_provider_model(workspace, p, gcode_cfg.default_model.as_deref()) {
            Ok(cfg) => (cfg, Some(p.clone())),
            Err(_) => (default_fallback_config(), None),
        }
    } else {
        // 自动尝试读取第一个可用配置（如 zhipu/deepseek/kimi），确保开箱即用
        let candidates = list_available_profiles(workspace);
        if let Some(first) = candidates.first()
            && let Ok(cfg) = resolve_profile(workspace, first)
        {
            (cfg, Some(first.clone()))
        } else {
            (default_fallback_config(), None)
        }
    };

    let sessions_dir = gcode_protocol::workspace_sessions_dir(workspace);
    let (mut store, session_id, resumed) = if let Some(explicit_id) = target_session_id {
        let path = sessions_dir.join(format!("{explicit_id}.jsonl"));
        let existed = path.exists();
        (EventStore::open_or_create(&path)?, explicit_id.to_string(), existed)
    } else if continue_latest
        && let Ok(Some((id, path))) = EventStore::find_latest_session_path(workspace)
    {
        (EventStore::open_or_create(&path)?, id, true)
    } else {
        let id = format!(
            "{}_{:03}",
            Utc::now().format("%Y%m%d_%H%M%S"),
            Utc::now().timestamp_subsec_millis()
        );
        let path = sessions_dir.join(format!("{id}.jsonl"));
        (EventStore::open_or_create(&path)?, id, false)
    };

    if !resumed {
        store.append(
            0,
            None,
            EventKind::SessionStarted {
                session_id: session_id.clone(),
                workspace: workspace.display().to_string(),
                model_id: config.model_id.clone(),
            },
        )?;
    }

    let provider = build_provider(&config);
    let profile = ModelProfile::for_model(config.family, &config.model_id);
    let system_prompt = build_default_system_prompt(workspace);

    let mut runtime = AgentRuntime::new(
        workspace,
        provider,
        profile,
        default_core_registry(),
        store,
        approval,
        system_prompt,
    );
    if let Some(mode_str) = &gcode_cfg.default_mode
        && let Some(mode) = PermissionMode::parse(mode_str)
    {
        runtime.policy.set_mode(mode);
    }
    if let Some(effort_str) = &gcode_cfg.default_reasoning_effort
        && let Some(effort) = ReasoningEffort::parse(effort_str)
    {
        *runtime.reasoning_effort.write().unwrap() = effort;
    }
    if let Some(ctx_win) = gcode_cfg.context_window {
        runtime.context_window = ctx_win.max(16_000);
        runtime.auto_compact_threshold = (runtime.context_window * 80) / 100;
    }
    runtime.enable_subagent_tool();
    runtime.enable_ask_user_tool(question);
    if load_mcp_now {
        runtime.load_mcp_servers().await;
    }

    Ok((runtime, session_id, resolved_profile_name))
}

fn default_fallback_config() -> ProviderConfig {
    let base_url = std::env::var("GCODE_BASE_URL")
        .unwrap_or_else(|_| "https://api.deepseek.com/v1".to_string());
    let api_key = std::env::var("GCODE_API_KEY")
        .or_else(|_| std::env::var("DEEPSEEK_API_KEY"))
        .unwrap_or_default();
    let model_id = "deepseek-reasoner".to_string();
    let family = infer_model_family(&model_id, &base_url);
    ProviderConfig {
        base_url,
        api_key,
        model_id,
        family,
        protocol: ApiProtocol::OpenAiCompatible,
    }
}

fn is_builtin_core_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "view_image"
            | "view_video"
            | "edit_file"
            | "write_file"
            | "list_dir"
            | "grep"
            | "glob"
            | "shell"
            | "bg_task"
            | "todo"
            | "automation"
            | "web_fetch"
            | "web_search"
            | "session_search"
            | "spawn_agent"
            | "ask_user"
    )
}

fn collect_skill_items(workspace_root: &Path, disabled_skills: &[String]) -> Vec<SkillItemDto> {
    let ws_gcode = workspace_root.join(".gcode").join("skills");
    let ws_claude = workspace_root.join(".claude").join("skills");
    gcode_tools::discover_skills(workspace_root)
        .into_iter()
        .map(|s| {
            let source = if s.path.starts_with(&ws_gcode) {
                "项目 .gcode"
            } else if s.path.starts_with(&ws_claude) {
                "项目 .claude"
            } else if s.path.to_string_lossy().contains(".claude") {
                "全局 .claude"
            } else {
                "全局 .gcode"
            };
            let enabled = !disabled_skills.iter().any(|d| d == &s.name);
            SkillItemDto {
                name: s.name,
                description: s.description,
                source: source.to_string(),
                path: s.path.display().to_string(),
                triggers: s.triggers,
                enabled,
            }
        })
        .collect()
}

fn collect_profile_items(workspace: &Path) -> (Vec<String>, Vec<ProfileItemDto>) {
    let global_cfg = load_global_gcode_config();
    let merged_cfg = load_gcode_config(workspace);
    let available = list_available_profiles(workspace);
    let items = available
        .iter()
        .map(|name| {
            let editable = global_cfg.profiles.contains_key(name);
            let source = if editable {
                "config.toml"
            } else if matches!(name.as_str(), "deepseek" | "kimi" | "zhipu" | "glm") {
                "builtin"
            } else {
                "claude_settings"
            };
            let extra_models: Vec<String> = if let Some(tp) = merged_cfg.profiles.get(name) {
                tp.all_models()
            } else {
                match name.as_str() {
                    "deepseek" => vec!["deepseek-reasoner".into(), "deepseek-chat".into()],
                    "zhipu" | "glm" => vec!["glm-5.4".into(), "glm-5".into()],
                    "kimi" => vec!["kimi-k2".into()],
                    _ => Vec::new(),
                }
            };
            match resolve_profile(workspace, name) {
                Ok(c) => {
                    let mut models = extra_models;
                    if !c.model_id.is_empty() && !models.iter().any(|m| m == &c.model_id) {
                        models.insert(0, c.model_id.clone());
                    }
                    ProfileItemDto {
                        name: name.clone(),
                        model_id: c.model_id,
                        models,
                        base_url: c.base_url,
                        protocol: match c.protocol {
                            ApiProtocol::Anthropic => "anthropic".to_string(),
                            ApiProtocol::OpenAiResponses => "responses".to_string(),
                            ApiProtocol::OpenAiCompatible => "openai".to_string(),
                        },
                        has_api_key: !c.api_key.trim().is_empty(),
                        source: source.to_string(),
                        editable: true,
                    }
                }
                Err(_) => ProfileItemDto {
                    name: name.clone(),
                    model_id: extra_models.first().cloned().unwrap_or_default(),
                    models: extra_models,
                    base_url: String::new(),
                    protocol: "openai".to_string(),
                    has_api_key: false,
                    source: source.to_string(),
                    editable: true,
                },
            }
        })
        .collect();
    (available, items)
}

/// 返回「不在项目中工作（无项目通用对话）」专用的全局隔离目录 `~/.gcode/scratch`。
fn no_project_workspace_dir() -> PathBuf {
    let base = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(".gcode").join("scratch");
    let _ = std::fs::create_dir_all(&dir);
    clean_canonical_path(&dir)
}

fn is_no_project_path(path: &Path) -> bool {
    clean_canonical_path(path) == no_project_workspace_dir()
}

fn workspaces_registry_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".gcode").join("workspaces.json"))
}

fn load_known_workspaces() -> Vec<PathBuf> {
    let Some(path) = workspaces_registry_path() else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&raw)
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .collect()
}

fn save_known_workspaces(list: &[PathBuf]) {
    let Some(path) = workspaces_registry_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let strs: Vec<String> = list.iter().map(|p| p.display().to_string()).collect();
    if let Ok(json) = serde_json::to_string_pretty(&strs) {
        let _ = std::fs::write(path, json);
    }
}

fn save_last_workspace(workspace: &Path) {
    if let Some(dir) = gcode_protocol::gcode_home_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(
            dir.join("last_workspace.txt"),
            workspace.display().to_string(),
        );
    }
}

fn register_known_workspace(workspace: &Path) {
    let clean = clean_canonical_path(workspace);
    save_last_workspace(&clean);
    let mut list = load_known_workspaces();
    // 已存在时保持原有位置不动，避免点击会话时左侧项目列表反复跳动重排
    if list.iter().any(|p| clean_canonical_path(p) == clean) {
        return;
    }
    list.push(clean);
    if list.len() > 20 {
        list.drain(0..list.len() - 20);
    }
    save_known_workspaces(&list);
}

fn remove_known_workspace(workspace: &Path) {
    let clean = clean_canonical_path(workspace);
    let mut list = load_known_workspaces();
    list.retain(|p| clean_canonical_path(p) != clean);
    save_known_workspaces(&list);
}

fn file_mtime_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn session_meta_path(workspace: &Path) -> PathBuf {
    gcode_protocol::workspace_state_dir(workspace).join("session_meta.json")
}

fn load_session_meta(workspace: &Path) -> HashMap<String, SessionMetaEntry> {
    let path = session_meta_path(workspace);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn save_session_meta(workspace: &Path, meta: &HashMap<String, SessionMetaEntry>) {
    let path = session_meta_path(workspace);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(meta) {
        let _ = std::fs::write(path, json);
    }
}

fn remove_session_meta(workspace: &Path, session_id: &str) {
    let mut meta = load_session_meta(workspace);
    if meta.remove(session_id).is_some() {
        save_session_meta(workspace, &meta);
    }
}

fn render_events_to_markdown(events: &[SessionEvent]) -> String {
    let mut out = Vec::new();
    for ev in events {
        match &ev.kind {
            EventKind::TurnStarted { user_input, .. } => {
                out.push(format!("## User\n\n{user_input}"));
            }
            EventKind::AssistantMessage { content, .. } if !content.trim().is_empty() => {
                out.push(format!("## Assistant\n\n{content}"));
            }
            EventKind::ToolResult {
                tool_name,
                output,
                is_error,
                ..
            } => {
                let status = if *is_error { "FAILED" } else { "OK" };
                let snippet: String = output.chars().take(400).collect();
                out.push(format!("> Tool `{tool_name}` ({status}): `{}`", snippet.replace('\n', " ")));
            }
            _ => {}
        }
    }
    out.join("\n\n")
}

fn collect_workspace_sessions(workspace: &Path) -> Vec<SessionItemDto> {
    let meta = load_session_meta(workspace);
    let mut list: Vec<SessionItemDto> = EventStore::list_sessions(workspace)
        .unwrap_or_default()
        .into_iter()
        .map(|s| {
            let m = meta.get(&s.session_id);
            SessionItemDto {
                updated_at_ms: file_mtime_ms(&s.path),
                title: m.and_then(|e| e.title.clone()),
                pinned: m.is_some_and(|e| e.pinned),
                session_id: s.session_id,
                turns: s.turns,
                preview: s.preview,
            }
        })
        .collect();
    list.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
    });
    list
}

fn collect_projects_and_recent(
    current_workspace: &Path,
) -> (Vec<ProjectThreadsDto>, Vec<RecentThreadDto>) {
    let clean_cur = clean_canonical_path(current_workspace);
    let scratch_dir = no_project_workspace_dir();
    let mut workspaces = load_known_workspaces();
    workspaces.retain(|p| clean_canonical_path(p) != scratch_dir);
    if clean_cur != scratch_dir && !workspaces.iter().any(|p| clean_canonical_path(p) == clean_cur)
    {
        workspaces.insert(0, clean_cur.clone());
    }

    let mut projects = Vec::new();
    let mut recent = Vec::new();

    // 1. 收集无项目（通用对话）会话：若存在会话或当前就在无项目模式，则置于顶部独立分组
    let scratch_sessions = collect_workspace_sessions(&scratch_dir);
    let scratch_str = scratch_dir.display().to_string();
    for s in &scratch_sessions {
        recent.push(RecentThreadDto {
            workspace: scratch_str.clone(),
            workspace_name: "无项目".to_string(),
            session_id: s.session_id.clone(),
            turns: s.turns,
            preview: s.preview.clone(),
            title: s.title.clone(),
            pinned: s.pinned,
            updated_at_ms: s.updated_at_ms,
        });
    }
    if !scratch_sessions.is_empty() || clean_cur == scratch_dir {
        projects.push(ProjectThreadsDto {
            path: scratch_str,
            name: "无项目".to_string(),
            sessions: scratch_sessions,
        });
    }

    // 2. 收集各代码项目会话
    for ws in workspaces {
        if !ws.is_dir() {
            continue;
        }
        let name = ws
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| ws.display().to_string());
        let ws_str = ws.display().to_string();
        let sessions = collect_workspace_sessions(&ws);

        for s in &sessions {
            recent.push(RecentThreadDto {
                workspace: ws_str.clone(),
                workspace_name: name.clone(),
                session_id: s.session_id.clone(),
                turns: s.turns,
                preview: s.preview.clone(),
                title: s.title.clone(),
                pinned: s.pinned,
                updated_at_ms: s.updated_at_ms,
            });
        }

        projects.push(ProjectThreadsDto {
            path: ws_str,
            name,
            sessions,
        });
    }

    recent.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
    });
    recent.truncate(30);
    (projects, recent)
}

fn extract_last_usage(events: &[SessionEvent]) -> TokenUsage {
    for ev in events.iter().rev() {
        if let EventKind::AssistantMessage { usage, .. } = &ev.kind
            && (usage.prompt_tokens > 0 || usage.completion_tokens > 0)
        {
            return usage.clone();
        }
    }
    TokenUsage::default()
}

fn emit_turn_finished(tx: &mpsc::UnboundedSender<ServerNotification>) {
    let _ = tx.send(ServerNotification::EventAppended {
        event: SessionEvent {
            seq: 0,
            timestamp: Utc::now(),
            turn_id: 0,
            step_id: None,
            ignorable: true,
            kind: EventKind::TurnFinished { aborted: false },
        },
    });
}

fn clean_canonical_path(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let s = resolved.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    resolved
}
