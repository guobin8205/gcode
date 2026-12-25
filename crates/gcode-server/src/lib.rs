pub use gcode_core::init_diagnostics;
pub use gcode_tools::automation as automations;
pub mod browser;
pub mod feishu;
pub mod orchestration;
pub mod quota;
pub mod updater;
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
mod access;
mod media;
mod routes;
pub use access::new_token;
use media::attachment_dir;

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
    pub pending_kind: Option<String>,
    pub pending_summary: Option<String>,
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
    pub project_trusted: bool,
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
    pub events_included: bool,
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
    pub coordinator_backend: Option<String>,
}

enum SessionTask {
    Prompt {
        turn_id: u64,
        prompt: String,
        images: Vec<ImageAttachment>,
        cancel: CancellationToken,
        done_tx: Option<oneshot::Sender<std::result::Result<Option<String>, String>>>,
    },
    ExternalCoordinatorPrompt {
        turn_id: u64,
        backend: orchestration::WorkerBackend,
        prompt: String,
        cancel: CancellationToken,
    },
    Compact {
        turn_id: u64,
        cancel: CancellationToken,
    },
    Handoff {
        goal_hint: Option<String>,
        cancel: CancellationToken,
    },
    Undo {
        cancel: CancellationToken,
    },
    Fork {
        target_turn_id: u64,
        cancel: CancellationToken,
    },
    SwitchModel {
        profile: String,
        model_id: Option<String>,
    },
    LoadMcp,
    RefreshProjectTrust,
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
    shutdown: CancellationToken,
    follows_global_mode: bool,
}

impl SessionActor {
    fn touch(&self) {
        self.last_active_ms
            .store(automations::now_ms(), Ordering::Relaxed);
    }

    async fn enqueue(
        &self,
        cancel: CancellationToken,
        interrupt: bool,
        task: impl FnOnce(&mut u64) -> SessionTask,
    ) -> Result<(), StatusCode> {
        let mut live = self.live.write().await;
        let mut queue = self.cancel_queue.lock().unwrap();
        if queue.len() >= 32 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        if self.shutdown.is_cancelled() {
            return Err(StatusCode::CONFLICT);
        }
        if interrupt && let Some(current) = queue.front() {
            current.cancel();
        }
        let mut turn = self.turn_counter.lock().unwrap();
        self.task_tx
            .send(task(&mut turn))
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        queue.push_back(cancel);
        live.is_running = true;
        live.queued_count = queue.len().saturating_sub(1);
        Ok(())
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
    actor_creation: tokio::sync::Mutex<()>,
    global_mode: std::sync::RwLock<PermissionMode>,
    global_effort: Arc<std::sync::RwLock<ReasoningEffort>>,
    global_profile: std::sync::RwLock<Option<String>>,
    broadcast_tx: broadcast::Sender<String>,
    automations: Arc<AutomationStore>,
    automation_lease: Option<std::fs::File>,
    quota_cache: Arc<quota::QuotaCache>,
    feishu: Arc<feishu::FeishuBridge>,
    orchestrator: Arc<orchestration::OrchestratorManager>,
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
    if mode_override.is_some() && runtime.max_steps_per_turn == 0 {
        // 无人值守定时任务保留防失控兜底上限（128 步），同时尊重用户在 config.toml 显式配置的 max_steps_per_turn
        runtime.max_steps_per_turn = 128;
    }
    runtime.reasoning_effort = state.global_effort.clone();
    orchestration::register_orchestration_tools(
        &mut runtime.tools,
        state.orchestrator.clone(),
        session_id.clone(),
    );
    browser::register_browser_tool(&mut runtime.tools, state.broadcast_tx.clone());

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
        shutdown: CancellationToken::new(),
        follows_global_mode: mode_override.is_none(),
    });

    // 后台静默加载该会话工作区的 MCP Server
    let _ = task_tx.send(SessionTask::LoadMcp);

    // 1. 通知转发器：更新该会话的 live 状态并向 WebSocket 广播带 session_id 的通知
    let fwd_actor = actor.clone();
    let fwd_state = state.clone();
    let fwd_broadcast = state.broadcast_tx.clone();
    tokio::spawn(async move {
        while let Some(notif) = tokio::select! {
            biased;
            _ = fwd_actor.shutdown.cancelled() => None,
            notif = notif_rx.recv() => notif,
        } {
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
                    ServerNotification::TaskFinished => {
                        live.streaming_text.clear();
                        live.streaming_reasoning.clear();
                        live.active_tool = None;
                        live.pending_approval = None;
                        live.pending_question = None;
                        let mut queue = fwd_actor.cancel_queue.lock().unwrap();
                        queue.pop_front();
                        live.is_running = !queue.is_empty();
                        live.queued_count = queue.len().saturating_sub(1);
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
        let mut project_trusted = gcode_core::is_project_trusted(&worker_actor.workspace);
        while let Some(task) = tokio::select! {
            biased;
            _ = worker_actor.shutdown.cancelled() => None,
            task = task_rx.recv() => task,
        } {
            worker_actor.touch();
            let trusted_now = gcode_core::is_project_trusted(&worker_actor.workspace);
            if trusted_now != project_trusted || matches!(task, SessionTask::RefreshProjectTrust) {
                project_trusted = trusted_now;
                runtime.refresh_project_trust().await;
                let current_profile = worker_actor.live.read().await.current_profile.clone();
                let settings = gcode_models::load_provider_settings(&runtime.workspace_root);
                let resolved = current_profile
                    .or(settings.default_profile)
                    .and_then(|name| {
                        resolve_profile(&runtime.workspace_root, &name)
                            .ok()
                            .map(|cfg| (name, cfg))
                    });
                let (profile, config) = resolved
                    .map(|(name, config)| (Some(name), config))
                    .unwrap_or_else(|| (None, default_fallback_config()));
                runtime.switch_model(&config, &worker_notif_tx);
                let tools = collect_tools_dto(&runtime);
                let mcp_status = runtime.mcp_manager.format_status();
                let mut live = worker_actor.live.write().await;
                live.current_profile = profile;
                live.tools = tools;
                live.mcp_status = mcp_status;
            }
            match task {
                SessionTask::Prompt {
                    turn_id,
                    prompt,
                    images,
                    cancel,
                    done_tx,
                } => {
                    let previous_mode = runtime.policy.mode();
                    let mode = if done_tx.is_some() {
                        automation_permission(
                            &runtime.workspace_root,
                            gcode_core::is_project_trusted,
                        )
                        .map(Some)
                    } else {
                        Ok(None)
                    };
                    let res = match mode {
                        Ok(mode) => {
                            if let Some(mode) = mode {
                                runtime.policy.set_mode(mode);
                            }
                            let result = runtime
                                .run_turn_with_images(
                                    turn_id,
                                    prompt,
                                    images,
                                    cancel,
                                    &worker_notif_tx,
                                )
                                .await;
                            if mode.is_some() {
                                runtime.policy.set_mode(previous_mode);
                            }
                            result
                        }
                        Err(error) => Err(anyhow::Error::msg(error)),
                    };
                    let _ = worker_notif_tx.send(ServerNotification::TaskFinished);
                    if let Err(err) = &res {
                        let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                            message: format!("执行异常: {err}"),
                        });
                    }
                    if let Some(tx) = done_tx {
                        let outcome = res.map_err(|e| e.to_string()).and_then(|_| {
                            let events = runtime.store.events();
                            let current = events
                                .iter()
                                .rposition(|ev| {
                                    matches!(ev.kind, EventKind::TurnStarted { .. })
                                        && ev.turn_id == turn_id
                                })
                                .map(|start| &events[start..])
                                .unwrap_or_default();
                            if let Some(error) =
                                current.iter().rev().find_map(|ev| match &ev.kind {
                                    EventKind::Error { message } => Some(message.clone()),
                                    EventKind::TurnFinished { aborted: true } => {
                                        Some("任务已取消".into())
                                    }
                                    _ => None,
                                })
                            {
                                return Err(error);
                            }
                            extract_last_assistant_summary(current)
                                .map(Some)
                                .ok_or_else(|| "任务未生成最终回复".into())
                        });
                        let _ = tx.send(outcome);
                    }
                }
                SessionTask::ExternalCoordinatorPrompt {
                    turn_id,
                    backend,
                    prompt,
                    cancel,
                } => {
                    let sid = worker_actor.session_id.read().await.clone();
                    if let Ok(ev) = runtime.store.append(
                        turn_id,
                        None,
                        EventKind::TurnStarted {
                            user_input: prompt.clone(),
                            git_tree_hash: None,
                            images: Vec::new(),
                        },
                    ) {
                        let _ =
                            worker_notif_tx.send(ServerNotification::EventAppended { event: ev });
                    }
                    let res = worker_state
                        .orchestrator
                        .run_coordinator_cli_turn(
                            &runtime.workspace_root,
                            &sid,
                            turn_id,
                            backend,
                            &prompt,
                            &worker_notif_tx,
                            cancel.clone(),
                        )
                        .await;
                    match res {
                        Ok(reply) => {
                            let content = if reply.trim().is_empty() {
                                format!("（{} 主控已完成本轮调度）", backend.label())
                            } else {
                                reply
                            };
                            if let Ok(ev) = runtime.store.append(
                                turn_id,
                                Some(1),
                                EventKind::AssistantMessage {
                                    content,
                                    reasoning_content: None,
                                    anthropic_blocks: Vec::new(),
                                    tool_calls: Vec::new(),
                                    usage: TokenUsage::default(),
                                    model_id: Some(format!("{} (主控)", backend.label())),
                                },
                            ) {
                                let _ = worker_notif_tx
                                    .send(ServerNotification::EventAppended { event: ev });
                            }
                            if let Ok(ev) = runtime.store.append(
                                turn_id,
                                None,
                                EventKind::TurnFinished { aborted: false },
                            ) {
                                let _ = worker_notif_tx
                                    .send(ServerNotification::EventAppended { event: ev });
                            }
                        }
                        Err(e) => {
                            if let Ok(ev) = runtime.store.append(
                                turn_id,
                                None,
                                EventKind::Error {
                                    message: e.to_string(),
                                },
                            ) {
                                let _ = worker_notif_tx
                                    .send(ServerNotification::EventAppended { event: ev });
                            }
                            if let Ok(ev) = runtime.store.append(
                                turn_id,
                                None,
                                EventKind::TurnFinished {
                                    aborted: cancel.is_cancelled(),
                                },
                            ) {
                                let _ = worker_notif_tx
                                    .send(ServerNotification::EventAppended { event: ev });
                            }
                        }
                    }
                    let _ = worker_notif_tx.send(ServerNotification::TaskFinished);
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
                            {
                                let mut map = worker_state.sessions.write().await;
                                if let Some(a) =
                                    map.remove(&(worker_actor.workspace.clone(), old_sid.clone()))
                                {
                                    map.insert(
                                        (worker_actor.workspace.clone(), new_sid.clone()),
                                        a,
                                    );
                                }
                            }
                            {
                                let mut av = worker_state.active_view.write().await;
                                if av.workspace == worker_actor.workspace
                                    && av.session_id == old_sid
                                {
                                    av.session_id = new_sid.clone();
                                }
                            }
                            let events = runtime.store.active_events();
                            let _ =
                                worker_notif_tx.send(ServerNotification::SessionRebuilt { events });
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
                SessionTask::Undo { cancel } => {
                    if cancel.is_cancelled() {
                        emit_turn_finished(&worker_notif_tx);
                        continue;
                    }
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
                    emit_turn_finished(&worker_notif_tx);
                }
                SessionTask::Fork {
                    target_turn_id,
                    cancel,
                } => {
                    if cancel.is_cancelled() {
                        emit_turn_finished(&worker_notif_tx);
                        continue;
                    }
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
                SessionTask::RefreshProjectTrust => {}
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
    let _creation = state.actor_creation.lock().await;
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
        if let Some(actor) = map.get(&k)
            && Arc::strong_count(actor) == 3
            && actor.live.try_read().is_ok_and(|live| !live.is_running)
            && let Some(actor) = map.remove(&k)
        {
            actor.shutdown.cancel();
        }
    }
}

async fn get_active_actor(state: &Arc<ServerState>) -> Result<Arc<SessionActor>> {
    let av = state.active_view.read().await.clone();
    get_or_create_actor(state, &av.workspace, &av.session_id, None, None).await
}

fn automation_permission(
    workspace: &Path,
    is_trusted: impl FnOnce(&Path) -> bool,
) -> Result<PermissionMode, String> {
    if is_trusted(workspace) {
        Ok(PermissionMode::Yolo)
    } else {
        Err(format!(
            "自动化任务需要先信任工作区：{}",
            workspace.display()
        ))
    }
}

async fn trigger_automation_run(
    state: Arc<ServerState>,
    task_id: String,
) -> std::result::Result<String, String> {
    if state.automation_lease.is_none() {
        return Err("另一个 gcode 实例正在管理自动化任务".into());
    }
    let Some(task) = state.automations.get(&task_id) else {
        return Err("未找到指定定时任务".to_string());
    };
    let ws = clean_canonical_path(Path::new(&task.workspace));
    if !ws.is_dir() {
        return Err(format!("任务工作区目录不存在: {}", ws.display()));
    }
    let mode = automation_permission(&ws, gcode_core::is_project_trusted)?;
    if !is_no_project_path(&ws) {
        register_known_workspace(&ws);
    }

    let now = Utc::now();
    let unique_suffix = uuid::Uuid::new_v4().simple();
    let session_id = format!("auto_{}_{}", now.format("%Y%m%d_%H%M%S"), unique_suffix);
    let run_id = format!("run_{unique_suffix}");

    if !state.automations.mark_run_started(
        &task.id,
        &run_id,
        &session_id,
        &ws.display().to_string(),
    ) {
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
        let actor_res =
            get_or_create_actor(&bg_state, &ws, &bg_sid, bg_task.profile.clone(), Some(mode)).await;
        match actor_res {
            Ok(actor) => {
                let cancel = CancellationToken::new();
                let (done_tx, done_rx) = oneshot::channel();
                let _ = actor
                    .enqueue(cancel.clone(), false, |turn| {
                        *turn += 1;
                        SessionTask::Prompt {
                            turn_id: *turn,
                            prompt: bg_task.prompt.clone(),
                            images: Vec::new(),
                            cancel: cancel.clone(),
                            done_tx: Some(done_tx),
                        }
                    })
                    .await;
                let run_timeout = tokio::time::sleep(std::time::Duration::from_secs(15 * 60));
                tokio::pin!(run_timeout);
                tokio::pin!(done_rx);
                let run_result = tokio::select! {
                    result = &mut done_rx => result,
                    _ = &mut run_timeout => {
                        cancel.cancel();
                        Ok(Err("定时任务超时，已请求取消".into()))
                    }
                };
                match run_result {
                    Ok(Ok(summary)) => {
                        let notify_body = summary
                            .clone()
                            .unwrap_or_else(|| "定时任务已执行完成。".to_string());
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
                        bg_state
                            .feishu
                            .notify_automation_finished(&bg_task.name, true, &notify_body)
                            .await;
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
                        bg_state
                            .feishu
                            .notify_automation_finished(&bg_task.name, false, &err)
                            .await;
                    }
                    Err(_) => {
                        bg_state.automations.mark_run_finished(
                            &bg_task.id,
                            &bg_run_id,
                            false,
                            None,
                            Some("任务执行通道异常中断".to_string()),
                        );
                        bg_state
                            .feishu
                            .notify_automation_finished(
                                &bg_task.name,
                                false,
                                "任务执行通道异常中断",
                            )
                            .await;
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

fn claim_automation_scheduler() -> Result<Option<std::fs::File>> {
    let path = AutomationStore::default_path().with_extension("scheduler.lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// 启动内嵌或独立的 `gcode-server`（HTTP REST + WebSocket），返回实际监听地址与后台句柄。
pub async fn start_server(
    workspace: PathBuf,
    profile_opt: Option<String>,
    bind_addr: SocketAddr,
    access_token: String,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    anyhow::ensure!(
        bind_addr.ip().is_loopback(),
        "gcode-server requires a loopback address"
    );
    anyhow::ensure!(
        access_token.len() >= 32 && access_token.bytes().all(|b| b.is_ascii_hexdigit()),
        "access token must contain at least 32 hexadecimal characters"
    );
    let workspace = clean_canonical_path(&workspace);
    register_known_workspace(&workspace);

    let gcode_cfg = load_global_gcode_config();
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
    let automation_lease = claim_automation_scheduler()?;
    if automation_lease.is_some() {
        automations.recover_stale_running(automations::now_ms().saturating_add(1))?;
    }

    let state = Arc::new(ServerState {
        active_view: RwLock::new(ActiveView {
            workspace: workspace.clone(),
            session_id: String::new(),
        }),
        sessions: RwLock::new(HashMap::new()),
        actor_creation: tokio::sync::Mutex::new(()),
        global_mode: std::sync::RwLock::new(initial_mode),
        global_effort: Arc::new(std::sync::RwLock::new(initial_effort)),
        global_profile: std::sync::RwLock::new(profile_opt.clone()),
        broadcast_tx: broadcast_tx.clone(),
        automations,
        automation_lease,
        quota_cache: Arc::new(quota::QuotaCache::new()),
        feishu: feishu::FeishuBridge::new(),
        orchestrator: Arc::new(orchestration::OrchestratorManager::new(
            broadcast_tx.clone(),
        )),
    });
    state.orchestrator.bind_server(&state);
    browser::bind_browser_broadcast(broadcast_tx.clone());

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

    state.feishu.start_if_enabled(state.clone()).await;

    // 后台定时任务调度循环：每 15 秒扫描一次到点任务
    let sched_state = state.clone();
    let scheduler = async move {
        if sched_state.automation_lease.is_none() {
            return std::future::pending::<()>().await;
        }
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            interval.tick().await;
            let now = automations::now_ms();
            let due_ids = sched_state.automations.due_task_ids(now);
            for id in due_ids {
                let _ = trigger_automation_run(sched_state.clone(), id).await;
            }
        }
    };

    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;
    state
        .orchestrator
        .set_server_endpoint(format!("http://{local_addr}"), access_token.clone());
    let app = routes::router(state, access_token);
    let handle = tokio::spawn(async move {
        tokio::select! {
            _ = axum::serve(listener, app) => {}
            _ = scheduler => {}
        }
    });

    Ok((local_addr, handle))
}

#[derive(Deserialize, Default)]
struct SnapshotQuery {
    known_workspace: Option<String>,
    known_session: Option<String>,
}

async fn get_state(
    State(state): State<Arc<ServerState>>,
    Query(query): Query<SnapshotQuery>,
) -> impl IntoResponse {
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
                let (pending_kind, pending_summary) = if let Some(ref appr) = live.pending_approval
                {
                    (
                        Some("approval".to_string()),
                        Some(format!("权限确认 · {}", appr.tool_name)),
                    )
                } else if let Some(ref q) = live.pending_question {
                    let preview: String = q.question.chars().take(60).collect();
                    (Some("question".to_string()), Some(preview))
                } else {
                    (None, None)
                };
                running_sessions.push(RunningSessionDto {
                    workspace: ws.display().to_string(),
                    session_id: sid.clone(),
                    has_pending_input: pending_kind.is_some(),
                    pending_kind,
                    pending_summary,
                });
            }
        }
    }

    let workspace = av.workspace.clone();
    let metadata = tokio::task::spawn_blocking(move || {
        let ws_path = workspace.as_path();
        let cfg = load_gcode_config(ws_path);
        let skills = collect_skill_items(ws_path, &cfg.disabled_skills);
        let (projects, recent) = collect_projects_and_recent(ws_path);
        let sessions = projects
            .iter()
            .find(|p| p.path == ws_path.to_string_lossy())
            .map(|p| p.sessions.clone())
            .unwrap_or_default();
        let (profiles, items) = collect_profile_items(ws_path);
        let reminder = gcode_core::compute_reflect_reminder(ws_path);
        (
            cfg, skills, sessions, projects, recent, profiles, items, reminder,
        )
    })
    .await;
    let Ok((
        cfg,
        skills,
        sessions,
        projects,
        recent_threads,
        available_profiles,
        profile_items,
        reminder,
    )) = metadata
    else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let ws_path = av.workspace.as_path();
    let live = actor.live.read().await;
    let workspace = ws_path.display().to_string();
    let events_included = query.known_workspace.as_deref() != Some(workspace.as_str())
        || query.known_session.as_deref() != Some(av.session_id.as_str());
    let mut tools = live.tools.clone();
    for t in &mut tools {
        t.enabled = !cfg.disabled_tools.iter().any(|d| d == &t.name);
    }
    let is_no_project = is_no_project_path(ws_path);
    let workspace_name = if is_no_project {
        "无项目".to_string()
    } else {
        ws_path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| ws_path.display().to_string())
    };

    let coord_backend = state
        .orchestrator
        .get_coordinator_binding(&av.workspace, &av.session_id)
        .map(|b| b.backend.label().to_string());
    let snap = AppStateSnapshot {
        workspace,
        workspace_name,
        is_no_project,
        current_session_id: av.session_id,
        project_trusted: gcode_core::is_project_trusted(ws_path),
        model_id: live.model_id.clone(),
        current_profile: live.current_profile.clone(),
        available_profiles,
        profile_items,
        permission_mode: actor.policy.mode().label().to_string(),
        reasoning_effort: state.global_effort.read().unwrap().label().to_string(),
        context_window: live.context_window,
        is_running: live.is_running,
        queued_count: live.queued_count,
        streaming_text: live.streaming_text.clone(),
        streaming_reasoning: live.streaming_reasoning.clone(),
        active_tool: live.active_tool.clone(),
        running_sessions,
        last_usage: live.last_usage.clone(),
        events: if events_included {
            live.events.clone()
        } else {
            Vec::new()
        },
        events_included,
        sessions,
        projects,
        recent_threads,
        tools,
        skills,
        mcp_status: live.mcp_status.clone(),
        pending_approval: live.pending_approval.clone(),
        pending_question: live.pending_question.clone(),
        inbox_count: reminder.inbox_count,
        reflect_due_count: if reminder.due {
            reminder.new_feedback_count
        } else {
            0
        },
        coordinator_backend: coord_backend,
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

async fn get_feishu_status(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    Json(state.feishu.status_dto().await)
}

async fn post_feishu_config(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<feishu::UpdateFeishuReq>,
) -> impl IntoResponse {
    match state.feishu.update_config(req, state.clone()).await {
        Ok(dto) => (StatusCode::OK, Json(serde_json::json!(dto))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": format!("{err:#}") })),
        )
            .into_response(),
    }
}

async fn post_feishu_test(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    match state.feishu.test_connection().await {
        Ok(message) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "message": message })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": format!("{err:#}") })),
        )
            .into_response(),
    }
}

async fn get_automations(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    #[derive(Serialize)]
    struct TaskWithTrust {
        #[serde(flatten)]
        task: automations::AutomationTask,
        workspace_trusted: bool,
    }
    let tasks: Vec<_> = state
        .automations
        .list()
        .into_iter()
        .map(|task| {
            let workspace_trusted = gcode_core::is_project_trusted(Path::new(&task.workspace));
            TaskWithTrust {
                task,
                workspace_trusted,
            }
        })
        .collect();
    Json(serde_json::json!({ "tasks": tasks }))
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
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "task": task })),
    )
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
            (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "task": task })),
            )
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
    Json(mut req): Json<PromptReq>,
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

    if req.images.len() > 8 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "单轮最多附加 8 张图片" })),
        );
    }
    for image in &mut req.images {
        use gcode_protocol::{image_mime_from_path, paths::resolve_path_under_root};
        let path = Path::new(&image.path);
        let resolved = resolve_path_under_root(&actor.workspace, path).or_else(|err| {
            if path.is_absolute() {
                resolve_path_under_root(&attachment_dir(), path)
            } else {
                Err(err)
            }
        });
        let Ok(path) = resolved else {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "附件路径不在授权范围内" })),
            );
        };
        let Some(mime) = image_mime_from_path(&path) else {
            return (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                Json(serde_json::json!({ "error": "不支持的附件格式" })),
            );
        };
        image.mime_type = mime.to_owned();
        image.path = path.to_string_lossy().into_owned();
    }
    if trimmed == "/handoff" || trimmed.starts_with("/handoff ") {
        let hint = trimmed
            .strip_prefix("/handoff")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let cancel = CancellationToken::new();
        if let Err(status) = actor
            .enqueue(cancel.clone(), req.interrupt, |_| SessionTask::Handoff {
                goal_hint: hint,
                cancel,
            })
            .await
        {
            return (
                status,
                Json(serde_json::json!({ "error": "无法将任务加入会话队列" })),
            );
        }
        return (StatusCode::OK, Json(serde_json::json!({ "handoff": true })));
    }

    if trimmed == "/orchestrate:exit" || trimmed == "/orchestrate exit" {
        let sid = actor.session_id.read().await.clone();
        state
            .orchestrator
            .clear_coordinator_binding(&actor.workspace, &sid);
        broadcast_global_status(
            &state.broadcast_tx,
            "已退出外置主控模式，恢复当前会话模型".into(),
        );
        return (StatusCode::OK, Json(serde_json::json!({ "ok": true })));
    }

    // 解析 `/orchestrate` / `/orchestrate:agy` / `/orchestrate:codex` 并根据编排配置路由到强模型主控（绕过 GLM）
    let sid = actor.session_id.read().await.clone();
    let mut external_backend: Option<orchestration::WorkerBackend> = None;
    let mut effective_prompt = trimmed.clone();

    if let Some(rest) = trimmed
        .strip_prefix("/orchestrate:codex")
        .map(str::trim)
        .filter(|_| trimmed == "/orchestrate:codex" || trimmed.starts_with("/orchestrate:codex "))
    {
        external_backend = Some(orchestration::WorkerBackend::Codex);
        effective_prompt = if rest.is_empty() {
            "请查看当前项目并准备编排任务。".to_string()
        } else {
            rest.to_string()
        };
    } else if let Some(rest) = trimmed
        .strip_prefix("/orchestrate:agy")
        .map(str::trim)
        .filter(|_| trimmed == "/orchestrate:agy" || trimmed.starts_with("/orchestrate:agy "))
    {
        external_backend = Some(orchestration::WorkerBackend::Agy);
        effective_prompt = if rest.is_empty() {
            "请查看当前项目并准备编排任务。".to_string()
        } else {
            rest.to_string()
        };
    } else if trimmed == "/orchestrate" || trimmed.starts_with("/orchestrate ") {
        let rest = trimmed.strip_prefix("/orchestrate").unwrap_or("").trim();
        let cfg = state.orchestrator.get_config();
        match cfg.coordinator_backend.as_str() {
            "agy" => {
                external_backend = Some(orchestration::WorkerBackend::Agy);
                if !rest.is_empty() {
                    effective_prompt = rest.to_string();
                }
            }
            "codex" => {
                external_backend = Some(orchestration::WorkerBackend::Codex);
                if !rest.is_empty() {
                    effective_prompt = rest.to_string();
                }
            }
            _ => {}
        }
    } else if let Some(binding) = state
        .orchestrator
        .get_coordinator_binding(&actor.workspace, &sid)
    {
        external_backend = Some(binding.backend);
    }

    if let Some(backend) = external_backend {
        if state
            .orchestrator
            .get_coordinator_binding(&actor.workspace, &sid)
            .map(|b| b.backend != backend)
            .unwrap_or(true)
        {
            let _ = state.orchestrator.set_coordinator_binding(
                &actor.workspace,
                &sid,
                &orchestration::CoordinatorBinding {
                    backend,
                    cli_session_id: None,
                },
            );
        }
        let mut turn_id = 0;
        let cancel = CancellationToken::new();
        if let Err(status) = actor
            .enqueue(cancel.clone(), req.interrupt, |turn| {
                *turn += 1;
                turn_id = *turn;
                SessionTask::ExternalCoordinatorPrompt {
                    turn_id,
                    backend,
                    prompt: effective_prompt,
                    cancel,
                }
            })
            .await
        {
            return (
                status,
                Json(serde_json::json!({ "error": "无法将主控任务加入会话队列" })),
            );
        }
        return (
            StatusCode::OK,
            Json(serde_json::json!({ "turn_id": turn_id, "coordinator": backend.label() })),
        );
    }

    let mut turn_id = 0;
    let cancel = CancellationToken::new();
    if let Err(status) = actor
        .enqueue(cancel.clone(), req.interrupt, |turn| {
            *turn += 1;
            turn_id = *turn;
            SessionTask::Prompt {
                turn_id,
                prompt: trimmed,
                images: req.images,
                cancel,
                done_tx: None,
            }
        })
        .await
    {
        return (
            status,
            Json(serde_json::json!({ "error": "无法将任务加入会话队列" })),
        );
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({ "turn_id": turn_id })),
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
        for actor in state.sessions.read().await.values() {
            if actor.follows_global_mode {
                actor.policy.set_mode(m);
            }
        }
        (
            StatusCode::OK,
            Json(serde_json::json!({ "mode": m.label() })),
        )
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
        (
            StatusCode::OK,
            Json(serde_json::json!({ "effort": e.label() })),
        )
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
            Json(
                serde_json::json!({ "error": "提供商名称、至少一个模型 ID 和 Base URL 均不能为空" }),
            ),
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

    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "name": name })),
    )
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

#[derive(Deserialize)]
struct WorkspaceTrustReq {
    workspace: String,
    trusted: bool,
    automation_id: Option<String>,
}

async fn post_workspace_trust(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<WorkspaceTrustReq>,
) -> impl IntoResponse {
    let workspace = clean_canonical_path(Path::new(&req.workspace));
    let allowed = if let Some(id) = req.automation_id {
        req.trusted
            && state
                .automations
                .get(&id)
                .is_some_and(|task| clean_canonical_path(Path::new(&task.workspace)) == workspace)
    } else {
        workspace == state.active_view.read().await.workspace
    };
    if !allowed || !workspace.is_dir() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "工作区已切换或任务配置已变更" })),
        );
    }
    match gcode_core::set_project_trusted(&workspace, req.trusted) {
        Ok(()) => {
            for ((root, _), actor) in state.sessions.read().await.iter() {
                if *root == workspace {
                    if !req.trusted
                        && let Some(active) = actor.cancel_queue.lock().unwrap().front()
                    {
                        active.cancel();
                    }
                    let _ = actor.task_tx.send(SessionTask::RefreshProjectTrust);
                }
            }
            broadcast_automations_updated(&state.broadcast_tx);
            (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": err.to_string() })),
        ),
    }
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
    #[serde(deserialize_with = "deserialize_session_id")]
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
    if !gcode_protocol::workspace_sessions_dir(&clean)
        .join(format!("{}.jsonl", req.session_id))
        .is_file()
    {
        return Json(serde_json::json!({ "ok": false, "error": "会话不存在" }));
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
    #[serde(deserialize_with = "deserialize_session_id")]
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
    entry.title = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    };
    save_session_meta(&ws, &meta);
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct PinSessionReq {
    workspace: String,
    #[serde(deserialize_with = "deserialize_session_id")]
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
    let src_path =
        gcode_protocol::workspace_sessions_dir(&clean).join(format!("{}.jsonl", req.session_id));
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
    let _creation = state.actor_creation.lock().await;
    {
        let mut sessions = state.sessions.write().await;
        let key = (clean.clone(), req.session_id.clone());
        if let Some(actor) = sessions.get(&key) {
            let live = actor.live.write().await;
            if live.is_running {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": "请先停止会话中的任务" })),
                );
            }
            actor.shutdown.cancel();
        }
        sessions.remove(&key);
    }
    let file_path =
        gcode_protocol::workspace_sessions_dir(&clean).join(format!("{}.jsonl", req.session_id));
    if let Err(err) = std::fs::remove_file(&file_path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": err.to_string() })),
        );
    }
    remove_session_meta(&clean, &req.session_id);
    drop(_creation);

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
    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}

async fn post_export_session(Json(req): Json<OpenSessionReq>) -> impl IntoResponse {
    let ws = clean_canonical_path(Path::new(&req.workspace));
    let file_path =
        gcode_protocol::workspace_sessions_dir(&ws).join(format!("{}.jsonl", req.session_id));
    if !file_path.is_file() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "会话不存在" })),
        );
    }
    match EventStore::open_readonly(&file_path) {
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
        Ok(dto) => (
            StatusCode::OK,
            Json(serde_json::to_value(dto).unwrap_or_default()),
        ),
        Err(msg) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": msg })),
        ),
    }
}

#[derive(Deserialize)]
struct SwitchSessionReq {
    #[serde(deserialize_with = "deserialize_session_id")]
    session_id: String,
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn deserialize_session_id<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let id = String::deserialize(deserializer)?;
    if !valid_session_id(&id) {
        return Err(serde::de::Error::custom("无效的会话 ID"));
    }
    Ok(id)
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
    enqueue_control(&state, |_, cancel| SessionTask::Undo { cancel }).await
}

#[derive(Deserialize)]
struct ForkReq {
    target_turn_id: u64,
}

async fn post_fork(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<ForkReq>,
) -> impl IntoResponse {
    enqueue_control(&state, |_, cancel| SessionTask::Fork {
        target_turn_id: req.target_turn_id,
        cancel,
    })
    .await
}

async fn post_compact(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    enqueue_control(&state, |turn_id, cancel| SessionTask::Compact {
        turn_id,
        cancel,
    })
    .await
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
    enqueue_control(&state, |_, cancel| SessionTask::Handoff {
        goal_hint,
        cancel,
    })
    .await
}

async fn enqueue_control(
    state: &Arc<ServerState>,
    task: impl FnOnce(u64, CancellationToken) -> SessionTask,
) -> Response {
    let Ok(actor) = get_active_actor(state).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let cancel = CancellationToken::new();
    match actor
        .enqueue(cancel.clone(), false, |turn| task(*turn, cancel))
        .await
    {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(status) => status.into_response(),
    }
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

#[derive(Deserialize)]
struct WorkerSteerReq {
    message: String,
}

#[derive(Deserialize)]
struct CreateRunApiReq {
    goal: String,
    tasks: Vec<orchestration::CreateTaskSpec>,
}

#[derive(Deserialize)]
struct AddRunTasksApiReq {
    tasks: Vec<orchestration::CreateTaskSpec>,
}

async fn get_orchestration_config(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    Json(state.orchestrator.get_config())
}

async fn post_orchestration_config(
    State(state): State<Arc<ServerState>>,
    Json(cfg): Json<orchestration::OrchestrationConfig>,
) -> impl IntoResponse {
    match state.orchestrator.save_config(cfg) {
        Ok(saved) => (
            StatusCode::OK,
            Json(serde_json::to_value(saved).unwrap_or_default()),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn post_exit_coordinator(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let av = state.active_view.read().await.clone();
    state
        .orchestrator
        .clear_coordinator_binding(&av.workspace, &av.session_id);
    Json(serde_json::json!({ "ok": true }))
}

async fn post_create_run(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<CreateRunApiReq>,
) -> impl IntoResponse {
    let av = state.active_view.read().await.clone();
    match state
        .orchestrator
        .create_run(&av.workspace, &av.session_id, req.goal, req.tasks)
    {
        Ok(run) => (
            StatusCode::OK,
            Json(serde_json::to_value(run).unwrap_or_default()),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn post_add_run_tasks(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path(run_id): axum::extract::Path<String>,
    Json(req): Json<AddRunTasksApiReq>,
) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    match state.orchestrator.add_tasks(&ws, &run_id, req.tasks) {
        Ok(run) => (
            StatusCode::OK,
            Json(serde_json::to_value(run).unwrap_or_default()),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn post_spawn_run_task(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path((run_id, task_id)): axum::extract::Path<(String, String)>,
) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    match state
        .orchestrator
        .launch_worker(ws, run_id, task_id, None, None)
        .await
    {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn get_runs(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    let runs = state.orchestrator.list_runs(&ws);
    Json(serde_json::json!({ "runs": runs }))
}

async fn get_run_task_log(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path((run_id, task_id)): axum::extract::Path<(String, String)>,
) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    match state.orchestrator.read_task_log(&ws, &run_id, &task_id) {
        Ok(log) => (StatusCode::OK, Json(serde_json::json!({ "log": log }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn get_run_task_diff(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path((run_id, task_id)): axum::extract::Path<(String, String)>,
) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    let orch = state.orchestrator.clone();
    match tokio::task::spawn_blocking(move || orch.get_task_diff(&ws, &run_id, &task_id)).await {
        Ok(Ok(resp)) => (
            StatusCode::OK,
            Json(serde_json::to_value(resp).unwrap_or_default()),
        ),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn post_run_task_steer(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path((run_id, task_id)): axum::extract::Path<(String, String)>,
    Json(req): Json<WorkerSteerReq>,
) -> impl IntoResponse {
    let msg = req.message.trim().to_string();
    if msg.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "消息不能为空" })),
        );
    }
    let ws = state.active_view.read().await.workspace.clone();
    // 若该 Worker 正在运行，用户主动插话改向时自动先中止当前轮再无缝续跑
    if state
        .orchestrator
        .cancel_worker(&ws, &run_id, &task_id)
        .unwrap_or(false)
    {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    match state
        .orchestrator
        .launch_worker(ws, run_id, task_id, Some(msg), None)
        .await
    {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn post_run_task_cancel(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path((run_id, task_id)): axum::extract::Path<(String, String)>,
) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    match state.orchestrator.cancel_worker(&ws, &run_id, &task_id) {
        Ok(stopped) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "stopped": stopped })),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn post_run_task_merge(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path((run_id, task_id)): axum::extract::Path<(String, String)>,
) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    let orch = state.orchestrator.clone();
    match tokio::task::spawn_blocking(move || orch.merge_task(&ws, &run_id, &task_id)).await {
        Ok(Ok(v)) => (StatusCode::OK, Json(v)),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn post_run_cleanup(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path(run_id): axum::extract::Path<String>,
) -> impl IntoResponse {
    let ws = state.active_view.read().await.workspace.clone();
    let orch = state.orchestrator.clone();
    match tokio::task::spawn_blocking(move || orch.cleanup_run(&ws, &run_id)).await {
        Ok(Ok(cleaned)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "cleaned": cleaned })),
        ),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
struct BrowserInputReq {
    action: String,
    #[serde(default)]
    x: Option<f64>,
    #[serde(default)]
    y: Option<f64>,
    #[serde(default)]
    key: Option<String>,
}

async fn get_browser_frame() -> impl IntoResponse {
    match browser::latest_browser_frame() {
        Some(f) => (
            StatusCode::OK,
            Json(serde_json::to_value(f).unwrap_or_default()),
        ),
        None => (StatusCode::OK, Json(serde_json::json!({ "data": null }))),
    }
}

async fn post_browser_input(Json(req): Json<BrowserInputReq>) -> impl IntoResponse {
    let Some(driver) = browser::current_driver() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "WebView2 驱动未就绪" })),
        );
    };
    let res = match req.action.as_str() {
        "click" => {
            let (Some(x), Some(y)) = (req.x, req.y) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "缺少 x/y 坐标" })),
                );
            };
            driver.click(x, y, "left", 1).await
        }
        "key" => {
            let Some(k) = req.key.as_deref() else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "缺少 key" })),
                );
            };
            driver.key(k, 60).await
        }
        "reload" => driver.eval("location.reload()").await,
        "close" => driver
            .close()
            .await
            .map(|()| serde_json::json!({ "ok": true })),
        other => Err(anyhow::anyhow!("不支持的操作: {other}")),
    };
    match res {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

async fn get_update_check() -> impl IntoResponse {
    Json(updater::check_for_updates().await)
}

#[derive(Deserialize, Default)]
struct ApplyUpdateReq {
    #[serde(default)]
    download_url: Option<String>,
}

async fn post_update_apply(Json(req): Json<ApplyUpdateReq>) -> impl IntoResponse {
    match updater::download_and_apply_update(req.download_url).await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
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
            .args(["diff", "--no-color", "--no-ext-diff", "--no-textconv"])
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

    let send_events = async move {
        while let Ok(msg) = rx.recv().await {
            if sender.send(WsMessage::Text(msg.into())).await.is_err() {
                break;
            }
        }
        let _ = sender.send(WsMessage::Close(None)).await;
    };
    tokio::select! {
        _ = send_events => {}
        _ = async { while let Some(Ok(_)) = receiver.next().await {} } => {}
    }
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
    let provider_settings = gcode_models::load_provider_settings(workspace);
    let effective_profile = profile_opt.or(provider_settings.default_profile);

    let (config, resolved_profile_name) = if let Some(p) = &effective_profile {
        match resolve_provider_model(workspace, p, provider_settings.default_model.as_deref()) {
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
        anyhow::ensure!(valid_session_id(explicit_id), "无效的会话 ID");
        let path = sessions_dir.join(format!("{explicit_id}.jsonl"));
        let existed = path.exists();
        (
            EventStore::open_or_create(&path)?,
            explicit_id.to_string(),
            existed,
        )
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
            | "run_create"
            | "run_add_tasks"
            | "run_status"
            | "worker_spawn"
            | "worker_send"
            | "worker_cancel"
            | "run_merge"
            | "browser"
    )
}

fn collect_skill_items(workspace_root: &Path, disabled_skills: &[String]) -> Vec<SkillItemDto> {
    let ws_agent = workspace_root.join(".agent").join("skills");
    let ws_agents = workspace_root.join(".agents").join("skills");
    let ws_gcode = workspace_root.join(".gcode").join("skills");
    let ws_claude = workspace_root.join(".claude").join("skills");
    gcode_tools::discover_skills(workspace_root)
        .into_iter()
        .map(|s| {
            let source = if s.path.starts_with(&ws_agent) {
                "项目 .agent"
            } else if s.path.starts_with(&ws_agents) {
                "项目 .agents"
            } else if s.path.starts_with(&ws_gcode) {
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
    let merged_cfg = gcode_models::load_provider_settings(workspace);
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
                            ApiProtocol::Gemini => "gemini".to_string(),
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
                out.push(format!(
                    "> Tool `{tool_name}` ({status}): `{}`",
                    snippet.replace('\n', " ")
                ));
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
    if clean_cur != scratch_dir
        && !workspaces
            .iter()
            .any(|p| clean_canonical_path(p) == clean_cur)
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
    let _ = tx.send(ServerNotification::TaskFinished);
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

#[cfg(test)]
mod automation_permission_tests {
    use super::*;
    use gcode_core::PermissionDecision;

    #[test]
    fn trusted_automation_can_run_shell_and_write_reports() {
        let project = Path::new("daily-digest");
        assert!(automation_permission(project, |_| false).is_err());
        let mode = automation_permission(project, |checked| checked == project).unwrap();
        let policy = PermissionPolicy::load_for_workspace(project);
        policy.set_mode(mode);
        assert_eq!(policy.evaluate("shell"), PermissionDecision::Allow);
        assert_eq!(policy.evaluate("write_file"), PermissionDecision::Allow);
    }
}
