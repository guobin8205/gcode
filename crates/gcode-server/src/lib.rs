use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use axum::body::Body;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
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
use tokio::sync::{RwLock, broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tower_http::cors::{Any, CorsLayer};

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

enum ServerTask {
    Prompt {
        turn_id: u64,
        prompt: String,
        images: Vec<ImageAttachment>,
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
    Undo,
    Fork {
        target_turn_id: u64,
    },
    SwitchModel {
        profile: String,
        model_id: Option<String>,
    },
    SwitchSession {
        session_id: String,
    },
    OpenSession {
        workspace: PathBuf,
        session_id: String,
    },
    NewSession {
        workspace: Option<PathBuf>,
        no_project: bool,
    },
    SwitchWorkspace {
        path: PathBuf,
    },
    SwitchToNoProject,
    CreateProject {
        parent_dir: PathBuf,
        name: String,
    },
    RemoveProject {
        path: PathBuf,
    },
    DeleteSession {
        workspace: PathBuf,
        session_id: String,
    },
    DuplicateSession {
        workspace: PathBuf,
        session_id: String,
    },
    /// 启动后在后台异步连接 MCP Server，避免阻塞桌面端首屏窗口弹出。
    LoadMcp,
}

struct ServerState {
    task_tx: mpsc::UnboundedSender<ServerTask>,
    approval_broker: Arc<ChannelApprovalHandler>,
    question_broker: Arc<ChannelQuestionHandler>,
    policy: std::sync::RwLock<Arc<PermissionPolicy>>,
    reasoning_effort: Arc<std::sync::RwLock<ReasoningEffort>>,
    broadcast_tx: broadcast::Sender<String>,
    snapshot: Arc<RwLock<AppStateSnapshot>>,
    cancel_queue: Mutex<VecDeque<CancellationToken>>,
    turn_counter: Mutex<u64>,
}

/// 切换/重建工作区 `AgentRuntime` 时，强制同步 `ServerState` 的共享 `policy` 与 `reasoning_effort` 句柄，
/// 防止切换项目后在 UI 改权限模式（如 `yolo`）只改到了旧对象导致失效。
fn sync_runtime_handles(
    worker_state: &ServerState,
    new_rt: &mut AgentRuntime,
    mode: PermissionMode,
) {
    new_rt.policy.set_mode(mode);
    *worker_state.policy.write().unwrap() = new_rt.policy.clone();
    new_rt.reasoning_effort = worker_state.reasoning_effort.clone();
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

/// 启动内嵌或独立的 `gcode-server`（HTTP REST + WebSocket），返回实际监听地址与后台句柄。
pub async fn start_server(
    workspace: PathBuf,
    profile_opt: Option<String>,
    bind_addr: SocketAddr,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let workspace = clean_canonical_path(&workspace);
    register_known_workspace(&workspace);
    let (notif_tx, mut notif_rx) = mpsc::unbounded_channel::<ServerNotification>();
    let approval_broker = ChannelApprovalHandler::new(notif_tx.clone());
    let question_broker = ChannelQuestionHandler::new(notif_tx.clone());

    let (runtime, current_session_id, current_profile) = build_runtime_for_workspace(
        &workspace,
        profile_opt,
        approval_broker.clone(),
        question_broker.clone(),
        true,
        false,
    )
    .await?;

    let policy = runtime.policy.clone();
    let reasoning_effort = runtime.reasoning_effort.clone();
    let initial_turn = runtime.store.last_turn_id();
    let initial_snapshot = build_snapshot(
        &runtime,
        current_session_id.clone(),
        current_profile.clone(),
    );

    let snapshot = Arc::new(RwLock::new(initial_snapshot));
    let (broadcast_tx, _) = broadcast::channel::<String>(512);
    let (task_tx, mut task_rx) = mpsc::unbounded_channel::<ServerTask>();

    let state = Arc::new(ServerState {
        task_tx: task_tx.clone(),
        approval_broker: approval_broker.clone(),
        question_broker: question_broker.clone(),
        policy: std::sync::RwLock::new(policy),
        reasoning_effort,
        broadcast_tx: broadcast_tx.clone(),
        snapshot: snapshot.clone(),
        cancel_queue: Mutex::new(VecDeque::new()),
        turn_counter: Mutex::new(initial_turn),
    });
    // 窗口秒开后在后台静默连接 MCP Server 并刷新工具列表
    let _ = task_tx.send(ServerTask::LoadMcp);

    // 转发器：接收 AgentRuntime 推送的 ServerNotification，实时更新快照并广播给所有 WebSocket 客户端
    let fwd_snapshot = snapshot.clone();
    let fwd_broadcast = broadcast_tx.clone();
    let fwd_state = state.clone();
    tokio::spawn(async move {
        while let Some(notif) = notif_rx.recv().await {
            {
                let mut snap = fwd_snapshot.write().await;
                match &notif {
                    ServerNotification::ApprovalRequired {
                        call_id,
                        tool_name,
                        summary,
                    } => {
                        snap.pending_approval = Some(PendingApprovalDto {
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
                        snap.pending_question = Some(PendingQuestionDto {
                            call_id: call_id.clone(),
                            question: question.clone(),
                            options: options.clone(),
                        });
                    }
                    ServerNotification::ModelSwitched { model_id } => {
                        snap.model_id = model_id.clone();
                    }
                    ServerNotification::SessionRebuilt { events } => {
                        snap.events = events.clone();
                        snap.last_usage = extract_last_usage(events);
                    }
                    ServerNotification::EventAppended { event } => {
                        snap.events.push(event.clone());
                        match &event.kind {
                            EventKind::AssistantMessage { usage, .. } => {
                                if usage.prompt_tokens > 0 || usage.completion_tokens > 0 {
                                    snap.last_usage = usage.clone();
                                }
                            }
                            EventKind::TurnFinished { .. } => {
                                let mut q = fwd_state.cancel_queue.lock().unwrap();
                                q.pop_front();
                                snap.is_running = !q.is_empty();
                                snap.queued_count = q.len().saturating_sub(1);
                                snap.pending_approval = None;
                                snap.pending_question = None;
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            if let Ok(json) = serde_json::to_string(&notif) {
                let _ = fwd_broadcast.send(json);
            }
        }
    });

    // 独占持有 AgentRuntime 的后台 Worker 线程
    let worker_snapshot = snapshot.clone();
    let worker_state = state.clone();
    let worker_notif_tx = notif_tx.clone();
    let worker_approval = approval_broker.clone();
    let worker_question = question_broker.clone();
    tokio::spawn(async move {
        let mut runtime = runtime;
        let mut cur_session_id = current_session_id;
        let mut cur_profile = current_profile;

        while let Some(task) = task_rx.recv().await {
            match task {
                ServerTask::Prompt {
                    turn_id,
                    prompt,
                    images,
                    cancel,
                } => {
                    if let Err(e) = runtime
                        .run_turn_with_images(turn_id, prompt, images, cancel, &worker_notif_tx)
                        .await
                    {
                        let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                            message: format!("执行异常: {e}"),
                        });
                        emit_turn_finished(&worker_notif_tx);
                    }
                    refresh_sessions_in_snapshot(&runtime, &worker_snapshot, &cur_session_id).await;
                }
                ServerTask::Compact { turn_id, cancel } => {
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
                ServerTask::Handoff { goal_hint, cancel } => {
                    match runtime
                        .handoff_to_new_session(goal_hint.as_deref(), cancel, &worker_notif_tx)
                        .await
                    {
                        Ok(report) => {
                            cur_session_id = report.new_session_id.clone();
                            *worker_state.turn_counter.lock().unwrap() = 0;
                            {
                                let mut snap = worker_snapshot.write().await;
                                snap.current_session_id = cur_session_id.clone();
                                snap.events = runtime.store.active_events();
                            }
                            refresh_sessions_in_snapshot(
                                &runtime,
                                &worker_snapshot,
                                &cur_session_id,
                            )
                            .await;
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
                ServerTask::Undo => {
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
                    *worker_state.turn_counter.lock().unwrap() = runtime.store.last_turn_id();
                    refresh_sessions_in_snapshot(&runtime, &worker_snapshot, &cur_session_id).await;
                    emit_turn_finished(&worker_notif_tx);
                }
                ServerTask::Fork { target_turn_id } => {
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
                    *worker_state.turn_counter.lock().unwrap() = runtime.store.last_turn_id();
                    refresh_sessions_in_snapshot(&runtime, &worker_snapshot, &cur_session_id).await;
                    emit_turn_finished(&worker_notif_tx);
                }
                ServerTask::SwitchModel { profile, model_id } => {
                    match resolve_provider_model(
                        &runtime.workspace_root,
                        &profile,
                        model_id.as_deref(),
                    ) {
                        Ok(cfg) => {
                            let new_id = cfg.model_id.clone();
                            runtime.switch_model(&cfg, &worker_notif_tx);
                            cur_profile = Some(profile.clone());
                            persist_global_preferences(
                                Some(profile.clone()),
                                Some(new_id.clone()),
                                None,
                                None,
                            );
                            {
                                let mut snap = worker_snapshot.write().await;
                                snap.model_id = new_id.clone();
                                snap.current_profile = cur_profile.clone();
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
                ServerTask::SwitchSession { session_id } => {
                    match runtime.switch_session(&session_id, &worker_notif_tx) {
                        Ok(_) => {
                            cur_session_id = session_id.clone();
                            *worker_state.turn_counter.lock().unwrap() =
                                runtime.store.last_turn_id();
                            refresh_sessions_in_snapshot(&runtime, &worker_snapshot, &cur_session_id)
                                .await;
                        }
                        Err(e) => {
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("切换会话失败: {e}"),
                            });
                        }
                    }
                }
                ServerTask::OpenSession {
                    workspace: target_ws,
                    session_id,
                } => {
                    let clean = clean_canonical_path(&target_ws);
                    if clean != runtime.workspace_root {
                        if !clean.is_dir() {
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("目录不存在: {}", clean.display()),
                            });
                            continue;
                        }
                        register_known_workspace(&clean);
                        let current_mode = runtime.policy.mode();
                        match build_runtime_for_workspace(
                            &clean,
                            cur_profile.clone(),
                            worker_approval.clone(),
                            worker_question.clone(),
                            true,
                            false,
                        )
                        .await
                        {
                            Ok((mut new_rt, new_sid, new_prof)) => {
                                sync_runtime_handles(&worker_state, &mut new_rt, current_mode);
                                runtime = new_rt;
                                cur_session_id = new_sid;
                                cur_profile = new_prof;
                                let _ = worker_state.task_tx.send(ServerTask::LoadMcp);
                            }
                            Err(e) => {
                                let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                    message: format!("切换工作区失败: {e}"),
                                });
                                continue;
                            }
                        }
                    }
                    if session_id != cur_session_id
                        && let Err(e) = runtime.switch_session(&session_id, &worker_notif_tx)
                    {
                        let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                            message: format!("打开会话失败: {e}"),
                        });
                    } else {
                        cur_session_id = session_id;
                    }
                    *worker_state.turn_counter.lock().unwrap() = runtime.store.last_turn_id();
                    let rebuilt_snap = build_snapshot(
                        &runtime,
                        cur_session_id.clone(),
                        cur_profile.clone(),
                    );
                    let events = rebuilt_snap.events.clone();
                    *worker_snapshot.write().await = rebuilt_snap;
                    let _ = worker_notif_tx.send(ServerNotification::SessionRebuilt { events });
                }
                ServerTask::NewSession {
                    workspace: target_ws,
                    no_project,
                } => {
                    let desired_ws = if no_project {
                        Some(no_project_workspace_dir())
                    } else {
                        target_ws
                    };
                    if let Some(ws) = desired_ws {
                        let clean = clean_canonical_path(&ws);
                        if clean.is_dir() && clean != runtime.workspace_root {
                            if !is_no_project_path(&clean) {
                                register_known_workspace(&clean);
                            }
                            let current_mode = runtime.policy.mode();
                            if let Ok((mut new_rt, _sid, new_prof)) = build_runtime_for_workspace(
                                &clean,
                                cur_profile.clone(),
                                worker_approval.clone(),
                                worker_question.clone(),
                                false,
                                false,
                            )
                            .await
                            {
                                sync_runtime_handles(&worker_state, &mut new_rt, current_mode);
                                runtime = new_rt;
                                cur_profile = new_prof;
                                let _ = worker_state.task_tx.send(ServerTask::LoadMcp);
                            }
                        }
                    }
                    let new_id = Utc::now().format("%Y%m%d_%H%M%S").to_string();
                    let path = runtime
                        .workspace_root
                        .join(".gcode")
                        .join("sessions")
                        .join(format!("{new_id}.jsonl"));
                    if let Ok(mut new_store) = EventStore::open_or_create(&path) {
                        let _ = new_store.append(
                            0,
                            None,
                            EventKind::SessionStarted {
                                session_id: new_id.clone(),
                                workspace: runtime.workspace_root.display().to_string(),
                                model_id: runtime.profile.model_id.clone(),
                            },
                        );
                        runtime.store = new_store;
                        cur_session_id = new_id;
                        *worker_state.turn_counter.lock().unwrap() = 0;
                        let rebuilt_snap = build_snapshot(
                            &runtime,
                            cur_session_id.clone(),
                            cur_profile.clone(),
                        );
                        let active = rebuilt_snap.events.clone();
                        *worker_snapshot.write().await = rebuilt_snap;
                        let _ = worker_notif_tx
                            .send(ServerNotification::SessionRebuilt { events: active });
                    }
                }
                ServerTask::SwitchToNoProject => {
                    let scratch = no_project_workspace_dir();
                    let current_mode = runtime.policy.mode();
                    if let Ok((mut new_rt, new_sid, new_prof)) = build_runtime_for_workspace(
                        &scratch,
                        cur_profile.clone(),
                        worker_approval.clone(),
                        worker_question.clone(),
                        false,
                        false,
                    )
                    .await
                    {
                        sync_runtime_handles(&worker_state, &mut new_rt, current_mode);
                        runtime = new_rt;
                        let _ = worker_state.task_tx.send(ServerTask::LoadMcp);
                        cur_session_id = new_sid;
                        cur_profile = new_prof;
                        *worker_state.turn_counter.lock().unwrap() = runtime.store.last_turn_id();
                        let rebuilt_snap = build_snapshot(
                            &runtime,
                            cur_session_id.clone(),
                            cur_profile.clone(),
                        );
                        let events = rebuilt_snap.events.clone();
                        *worker_snapshot.write().await = rebuilt_snap;
                        let _ = worker_notif_tx
                            .send(ServerNotification::SessionRebuilt { events });
                    }
                }
                ServerTask::CreateProject { parent_dir, name } => {
                    let clean_name = name.trim().trim_matches(['/', '\\']);
                    if clean_name.is_empty() {
                        continue;
                    }
                    let new_dir = parent_dir.join(clean_name);
                    if let Err(e) = std::fs::create_dir_all(&new_dir) {
                        let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                            message: format!("创建项目目录失败: {e}"),
                        });
                        continue;
                    }
                    let clean = clean_canonical_path(&new_dir);
                    register_known_workspace(&clean);
                    let current_mode = runtime.policy.mode();
                    match build_runtime_for_workspace(
                        &clean,
                        cur_profile.clone(),
                        worker_approval.clone(),
                        worker_question.clone(),
                        false,
                        false,
                    )
                    .await
                    {
                        Ok((mut new_rt, new_sid, new_prof)) => {
                            sync_runtime_handles(&worker_state, &mut new_rt, current_mode);
                            runtime = new_rt;
                            let _ = worker_state.task_tx.send(ServerTask::LoadMcp);
                            cur_session_id = new_sid;
                            cur_profile = new_prof;
                            *worker_state.turn_counter.lock().unwrap() = 0;
                            let rebuilt_snap = build_snapshot(
                                &runtime,
                                cur_session_id.clone(),
                                cur_profile.clone(),
                            );
                            let events = rebuilt_snap.events.clone();
                            *worker_snapshot.write().await = rebuilt_snap;
                            let _ = worker_notif_tx
                                .send(ServerNotification::SessionRebuilt { events });
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("已新建并打开项目 → {}", clean.display()),
                            });
                        }
                        Err(e) => {
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("打开新建项目失败: {e}"),
                            });
                        }
                    }
                }
                ServerTask::RemoveProject { path } => {
                    let clean = clean_canonical_path(&path);
                    if clean != runtime.workspace_root {
                        remove_known_workspace(&clean);
                        refresh_sessions_in_snapshot(&runtime, &worker_snapshot, &cur_session_id)
                            .await;
                    }
                }
                ServerTask::DeleteSession {
                    workspace: target_ws,
                    session_id,
                } => {
                    let clean = clean_canonical_path(&target_ws);
                    let file_path = clean
                        .join(".gcode")
                        .join("sessions")
                        .join(format!("{session_id}.jsonl"));
                    let _ = std::fs::remove_file(&file_path);
                    remove_session_meta(&clean, &session_id);

                    // 若删除的是当前正在查看的会话，自动切到最新会话或新建一个空会话
                    if clean == runtime.workspace_root && session_id == cur_session_id {
                        let remaining = collect_workspace_sessions(&runtime.workspace_root);
                        if let Some(next) = remaining.first() {
                            if runtime.switch_session(&next.session_id, &worker_notif_tx).is_ok() {
                                cur_session_id = next.session_id.clone();
                            }
                        } else {
                            let new_id = Utc::now().format("%Y%m%d_%H%M%S").to_string();
                            let new_path = runtime
                                .workspace_root
                                .join(".gcode")
                                .join("sessions")
                                .join(format!("{new_id}.jsonl"));
                            if let Ok(mut new_store) = EventStore::open_or_create(&new_path) {
                                let _ = new_store.append(
                                    0,
                                    None,
                                    EventKind::SessionStarted {
                                        session_id: new_id.clone(),
                                        workspace: runtime.workspace_root.display().to_string(),
                                        model_id: runtime.profile.model_id.clone(),
                                    },
                                );
                                runtime.store = new_store;
                                cur_session_id = new_id;
                            }
                        }
                        *worker_state.turn_counter.lock().unwrap() = runtime.store.last_turn_id();
                        let rebuilt_snap = build_snapshot(
                            &runtime,
                            cur_session_id.clone(),
                            cur_profile.clone(),
                        );
                        let events = rebuilt_snap.events.clone();
                        *worker_snapshot.write().await = rebuilt_snap;
                        let _ = worker_notif_tx
                            .send(ServerNotification::SessionRebuilt { events });
                    } else {
                        refresh_sessions_in_snapshot(&runtime, &worker_snapshot, &cur_session_id)
                            .await;
                    }
                }
                ServerTask::DuplicateSession {
                    workspace: target_ws,
                    session_id,
                } => {
                    let clean = clean_canonical_path(&target_ws);
                    let src_path = clean
                        .join(".gcode")
                        .join("sessions")
                        .join(format!("{session_id}.jsonl"));
                    if !src_path.exists() {
                        let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                            message: format!("未找到要复制的会话: {session_id}"),
                        });
                        continue;
                    }
                    let new_id = format!(
                        "{}_{:03}",
                        Utc::now().format("%Y%m%d_%H%M%S"),
                        Utc::now().timestamp_subsec_millis()
                    );
                    let dst_path = clean
                        .join(".gcode")
                        .join("sessions")
                        .join(format!("{new_id}.jsonl"));
                    if let Err(e) = std::fs::copy(&src_path, &dst_path) {
                        let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                            message: format!("复制会话失败: {e}"),
                        });
                        continue;
                    }
                    // 继承原标题并加上 "(副本)" 后缀
                    let mut meta = load_session_meta(&clean);
                    let base_title = meta
                        .get(&session_id)
                        .and_then(|m| m.title.clone())
                        .or_else(|| {
                            collect_workspace_sessions(&clean)
                                .into_iter()
                                .find(|s| s.session_id == session_id)
                                .map(|s| s.preview)
                        })
                        .unwrap_or_else(|| session_id.clone());
                    meta.insert(
                        new_id.clone(),
                        SessionMetaEntry {
                            title: Some(format!("{base_title} (副本)")),
                            pinned: false,
                        },
                    );
                    save_session_meta(&clean, &meta);

                    // 若目标在当前工作区则直接切到新副本
                    if clean == runtime.workspace_root {
                        if runtime.switch_session(&new_id, &worker_notif_tx).is_ok() {
                            cur_session_id = new_id;
                            *worker_state.turn_counter.lock().unwrap() =
                                runtime.store.last_turn_id();
                            let rebuilt_snap = build_snapshot(
                                &runtime,
                                cur_session_id.clone(),
                                cur_profile.clone(),
                            );
                            let events = rebuilt_snap.events.clone();
                            *worker_snapshot.write().await = rebuilt_snap;
                            let _ = worker_notif_tx
                                .send(ServerNotification::SessionRebuilt { events });
                        }
                    } else {
                        refresh_sessions_in_snapshot(&runtime, &worker_snapshot, &cur_session_id)
                            .await;
                    }
                    let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                        message: "已分叉为新会话副本".to_string(),
                    });
                }
                ServerTask::SwitchWorkspace { path } => {
                    let clean = clean_canonical_path(&path);
                    if !clean.is_dir() {
                        let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                            message: format!("目录不存在: {}", clean.display()),
                        });
                        continue;
                    }
                    register_known_workspace(&clean);
                    let current_mode = runtime.policy.mode();
                    match build_runtime_for_workspace(
                        &clean,
                        cur_profile.clone(),
                        worker_approval.clone(),
                        worker_question.clone(),
                        true,
                        false,
                    )
                    .await
                    {
                        Ok((mut new_rt, new_sid, new_prof)) => {
                            sync_runtime_handles(&worker_state, &mut new_rt, current_mode);
                            runtime = new_rt;
                            let _ = worker_state.task_tx.send(ServerTask::LoadMcp);
                            cur_session_id = new_sid;
                            cur_profile = new_prof;
                            *worker_state.turn_counter.lock().unwrap() =
                                runtime.store.last_turn_id();
                            let rebuilt_snap = build_snapshot(
                                &runtime,
                                cur_session_id.clone(),
                                cur_profile.clone(),
                            );
                            let events = rebuilt_snap.events.clone();
                            *worker_snapshot.write().await = rebuilt_snap;
                            let _ = worker_notif_tx
                                .send(ServerNotification::SessionRebuilt { events });
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("已切换工作区 → {}", clean.display()),
                            });
                        }
                        Err(e) => {
                            let _ = worker_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("切换工作区失败: {e}"),
                            });
                        }
                    }
                }
                ServerTask::LoadMcp => {
                    runtime.load_mcp_servers().await;
                    let cfg = load_gcode_config(&runtime.workspace_root);
                    let tools = runtime
                        .tools
                        .definitions()
                        .into_iter()
                        .map(|d| ToolItemDto {
                            enabled: !cfg.disabled_tools.iter().any(|dis| dis == &d.name),
                            is_builtin: is_builtin_core_tool(&d.name),
                            name: d.name,
                            description: d.description,
                        })
                        .collect();
                    let mcp_status = runtime.mcp_manager.format_status();
                    let mut snap = worker_snapshot.write().await;
                    snap.tools = tools;
                    snap.mcp_status = mcp_status;
                }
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
        .route("/api/reveal", post(post_reveal_path))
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
    let mut snap = state.snapshot.read().await.clone();
    snap.permission_mode = state.policy.read().unwrap().mode().label().to_string();
    snap.reasoning_effort = state.reasoning_effort.read().unwrap().label().to_string();
    let ws_path = Path::new(&snap.workspace);
    let cfg = load_gcode_config(ws_path);
    for t in &mut snap.tools {
        t.enabled = !cfg.disabled_tools.iter().any(|d| d == &t.name);
    }
    snap.skills = collect_skill_items(ws_path, &cfg.disabled_skills);
    let reminder = gcode_core::compute_reflect_reminder(ws_path);
    snap.inbox_count = reminder.inbox_count;
    snap.reflect_due_count = if reminder.due {
        reminder.new_feedback_count
    } else {
        0
    };
    Json(snap)
}

#[derive(Deserialize)]
struct ToggleExtensionReq {
    /// `"skill"` 或 `"tool"`
    kind: String,
    name: String,
    enabled: bool,
}

async fn post_toggle_extension(
    State(state): State<Arc<ServerState>>,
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

    let mut snap = state.snapshot.write().await;
    if req.kind == "skill" {
        for s in &mut snap.skills {
            if s.name == name {
                s.enabled = req.enabled;
            }
        }
    } else {
        for t in &mut snap.tools {
            if t.name == name {
                t.enabled = req.enabled;
            }
        }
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
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "empty prompt" })));
    }
    if trimmed.is_empty() && !req.images.is_empty() {
        trimmed = "请查看附带的图片。".to_string();
    }

    if req.interrupt {
        let q = state.cancel_queue.lock().unwrap();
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
            let mut q = state.cancel_queue.lock().unwrap();
            q.push_back(cancel.clone());
            (true, q.len().saturating_sub(1))
        };
        {
            let mut snap = state.snapshot.write().await;
            snap.is_running = is_running;
            snap.queued_count = queued_count;
        }
        let _ = state.task_tx.send(ServerTask::Handoff {
            goal_hint: hint,
            cancel,
        });
        return (StatusCode::OK, Json(serde_json::json!({ "handoff": true })));
    }

    let turn_id = {
        let mut tc = state.turn_counter.lock().unwrap();
        *tc += 1;
        *tc
    };
    let cancel = CancellationToken::new();
    let (is_running, queued_count) = {
        let mut q = state.cancel_queue.lock().unwrap();
        q.push_back(cancel.clone());
        (true, q.len().saturating_sub(1))
    };
    {
        let mut snap = state.snapshot.write().await;
        snap.is_running = is_running;
        snap.queued_count = queued_count;
    }

    let _ = state.task_tx.send(ServerTask::Prompt {
        turn_id,
        prompt: trimmed,
        images: req.images,
        cancel,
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
            None => PathBuf::from(state.snapshot.read().await.workspace.clone()),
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
            None => PathBuf::from(state.snapshot.read().await.workspace.clone()),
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
    let q = state.cancel_queue.lock().unwrap();
    if let Some(c) = q.front() {
        c.cancel();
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
    state.approval_broker.resolve(&req.call_id, outcome);
    state.snapshot.write().await.pending_approval = None;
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
    state.question_broker.resolve(&req.call_id, req.choice);
    state.snapshot.write().await.pending_question = None;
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
    let _ = state.task_tx.send(ServerTask::SwitchModel {
        profile: req.profile,
        model_id: req.model_id.filter(|s| !s.trim().is_empty()),
    });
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
        state.policy.read().unwrap().set_mode(m);
        persist_global_preferences(None, None, Some(m.label().to_string()), None);
        let mut snap = state.snapshot.write().await;
        snap.permission_mode = m.label().to_string();
        // 若切换到 yolo 模式时当前正卡着待审批弹窗，立刻自动放行并关闭弹窗
        if m == PermissionMode::Yolo
            && let Some(pending) = snap.pending_approval.take()
        {
            state
                .approval_broker
                .resolve(&pending.call_id, ApprovalOutcome::AllowOnce);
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
        *state.reasoning_effort.write().unwrap() = e;
        persist_global_preferences(None, None, None, Some(e.label().to_string()));
        state.snapshot.write().await.reasoning_effort = e.label().to_string();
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

    // 刷新快照中的提供商与模型列表
    {
        let mut snap = state.snapshot.write().await;
        let ws = PathBuf::from(&snap.workspace);
        let (avail, items) = collect_profile_items(&ws);
        snap.available_profiles = avail;
        snap.profile_items = items;
    }

    if req.switch_now {
        let _ = state.task_tx.send(ServerTask::SwitchModel {
            profile: name.clone(),
            model_id: Some(primary_model),
        });
    }

    (StatusCode::OK, Json(serde_json::json!({ "ok": true, "name": name })))
}

#[derive(Deserialize)]
struct DeleteProfileReq {
    name: String,
}

async fn post_delete_profile(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<DeleteProfileReq>,
) -> impl IntoResponse {
    match delete_global_profile(req.name.trim()) {
        Ok(removed) => {
            if removed {
                let mut snap = state.snapshot.write().await;
                let ws = PathBuf::from(&snap.workspace);
                let (avail, items) = collect_profile_items(&ws);
                snap.available_profiles = avail;
                snap.profile_items = items;
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "removed": removed })),
            )
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("删除失败: {e}") })),
        ),
    }
}

#[derive(Deserialize)]
struct WorkspaceReq {
    path: String,
}

async fn post_workspace(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<WorkspaceReq>,
) -> impl IntoResponse {
    let _ = state.task_tx.send(ServerTask::SwitchWorkspace {
        path: PathBuf::from(req.path),
    });
    Json(serde_json::json!({ "ok": true }))
}

async fn post_no_project(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let _ = state.task_tx.send(ServerTask::SwitchToNoProject);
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
    if req.parent_dir.trim().is_empty() || req.name.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "父目录和项目名称不能为空" })),
        );
    }
    let _ = state.task_tx.send(ServerTask::CreateProject {
        parent_dir: PathBuf::from(req.parent_dir.trim()),
        name: req.name.trim().to_string(),
    });
    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}

async fn post_remove_project(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<WorkspaceReq>,
) -> impl IntoResponse {
    let _ = state.task_tx.send(ServerTask::RemoveProject {
        path: PathBuf::from(req.path),
    });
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
    let (workspace, no_project) = match body {
        Some(Json(r)) => (
            r.workspace
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from),
            r.no_project,
        ),
        None => (None, false),
    };
    let _ = state
        .task_tx
        .send(ServerTask::NewSession { workspace, no_project });
    Json(serde_json::json!({ "ok": true }))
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
    let _ = state.task_tx.send(ServerTask::OpenSession {
        workspace: PathBuf::from(req.workspace),
        session_id: req.session_id,
    });
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct RenameSessionReq {
    workspace: String,
    session_id: String,
    title: String,
}

async fn post_rename_session(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<RenameSessionReq>,
) -> impl IntoResponse {
    let ws = clean_canonical_path(Path::new(&req.workspace));
    let mut meta = load_session_meta(&ws);
    let entry = meta.entry(req.session_id).or_default();
    let trimmed = req.title.trim().to_string();
    entry.title = if trimmed.is_empty() { None } else { Some(trimmed) };
    save_session_meta(&ws, &meta);
    refresh_projects_only(&state).await;
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct PinSessionReq {
    workspace: String,
    session_id: String,
    pinned: bool,
}

async fn post_pin_session(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<PinSessionReq>,
) -> impl IntoResponse {
    let ws = clean_canonical_path(Path::new(&req.workspace));
    let mut meta = load_session_meta(&ws);
    let entry = meta.entry(req.session_id).or_default();
    entry.pinned = req.pinned;
    save_session_meta(&ws, &meta);
    refresh_projects_only(&state).await;
    Json(serde_json::json!({ "ok": true }))
}

async fn post_duplicate_session(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<OpenSessionReq>,
) -> impl IntoResponse {
    let _ = state.task_tx.send(ServerTask::DuplicateSession {
        workspace: PathBuf::from(req.workspace),
        session_id: req.session_id,
    });
    Json(serde_json::json!({ "ok": true }))
}

async fn post_delete_session(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<OpenSessionReq>,
) -> impl IntoResponse {
    let _ = state.task_tx.send(ServerTask::DeleteSession {
        workspace: PathBuf::from(req.workspace),
        session_id: req.session_id,
    });
    Json(serde_json::json!({ "ok": true }))
}

async fn post_export_session(Json(req): Json<OpenSessionReq>) -> impl IntoResponse {
    let ws = clean_canonical_path(Path::new(&req.workspace));
    let file_path = ws
        .join(".gcode")
        .join("sessions")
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

async fn refresh_projects_only(state: &Arc<ServerState>) {
    let ws = {
        let snap = state.snapshot.read().await;
        PathBuf::from(&snap.workspace)
    };
    let sessions = collect_workspace_sessions(&ws);
    let (projects, recent_threads) = collect_projects_and_recent(&ws);
    let mut snap = state.snapshot.write().await;
    snap.sessions = sessions;
    snap.projects = projects;
    snap.recent_threads = recent_threads;
}

#[derive(Deserialize)]
struct SwitchSessionReq {
    session_id: String,
}

async fn post_switch_session(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<SwitchSessionReq>,
) -> impl IntoResponse {
    let _ = state.task_tx.send(ServerTask::SwitchSession {
        session_id: req.session_id,
    });
    Json(serde_json::json!({ "ok": true }))
}

async fn post_undo(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let cancel = CancellationToken::new();
    state.cancel_queue.lock().unwrap().push_back(cancel);
    state.snapshot.write().await.is_running = true;
    let _ = state.task_tx.send(ServerTask::Undo);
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
    let cancel = CancellationToken::new();
    state.cancel_queue.lock().unwrap().push_back(cancel);
    state.snapshot.write().await.is_running = true;
    let _ = state.task_tx.send(ServerTask::Fork {
        target_turn_id: req.target_turn_id,
    });
    Json(serde_json::json!({ "ok": true }))
}

async fn post_compact(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let turn_id = *state.turn_counter.lock().unwrap();
    let cancel = CancellationToken::new();
    state.cancel_queue.lock().unwrap().push_back(cancel.clone());
    state.snapshot.write().await.is_running = true;
    let _ = state.task_tx.send(ServerTask::Compact { turn_id, cancel });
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
    let cancel = CancellationToken::new();
    state.cancel_queue.lock().unwrap().push_back(cancel.clone());
    state.snapshot.write().await.is_running = true;
    let _ = state
        .task_tx
        .send(ServerTask::Handoff { goal_hint, cancel });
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
    let ws = PathBuf::from(state.snapshot.read().await.workspace.clone());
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
    let (ws, model_id) = {
        let snap = state.snapshot.read().await;
        (PathBuf::from(snap.workspace.clone()), snap.model_id.clone())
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
            let mut snap = state.snapshot.write().await;
            snap.inbox_count = remaining.len();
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
    let ws = {
        let snap = state.snapshot.read().await;
        PathBuf::from(&snap.workspace)
    };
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

    let sessions_dir = workspace.join(".gcode").join("sessions");
    let (mut store, session_id, resumed) = if continue_latest
        && let Ok(Some((id, path))) = EventStore::find_latest_session_path(workspace)
    {
        (EventStore::open_or_create(&path)?, id, true)
    } else {
        let id = Utc::now().format("%Y%m%d_%H%M%S").to_string();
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

fn build_snapshot(
    runtime: &AgentRuntime,
    current_session_id: String,
    current_profile: Option<String>,
) -> AppStateSnapshot {
    let events = runtime.store.active_events();
    let last_usage = extract_last_usage(&events);
    let sessions = collect_workspace_sessions(&runtime.workspace_root);
    let (projects, recent_threads) = collect_projects_and_recent(&runtime.workspace_root);
    let cfg = load_gcode_config(&runtime.workspace_root);
    let tools = runtime
        .tools
        .definitions()
        .into_iter()
        .map(|d| {
            let enabled = !cfg.disabled_tools.iter().any(|dis| dis == &d.name);
            let is_builtin = is_builtin_core_tool(&d.name);
            ToolItemDto {
                name: d.name,
                description: d.description,
                is_builtin,
                enabled,
            }
        })
        .collect();
    let skills = collect_skill_items(&runtime.workspace_root, &cfg.disabled_skills);
    let is_no_project = is_no_project_path(&runtime.workspace_root);
    let workspace_name = if is_no_project {
        "无项目".to_string()
    } else {
        runtime
            .workspace_root
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| runtime.workspace_root.display().to_string())
    };

    let (available_profiles, profile_items) = collect_profile_items(&runtime.workspace_root);
    let reminder = gcode_core::compute_reflect_reminder(&runtime.workspace_root);

    AppStateSnapshot {
        workspace: runtime.workspace_root.display().to_string(),
        workspace_name,
        is_no_project,
        current_session_id,
        model_id: runtime.profile.model_id.clone(),
        current_profile,
        available_profiles,
        profile_items,
        permission_mode: runtime.policy.mode().label().to_string(),
        reasoning_effort: runtime.reasoning_effort.read().unwrap().label().to_string(),
        context_window: runtime.context_window,
        is_running: false,
        queued_count: 0,
        last_usage,
        events,
        sessions,
        projects,
        recent_threads,
        tools,
        skills,
        mcp_status: runtime.mcp_manager.format_status(),
        pending_approval: None,
        pending_question: None,
        inbox_count: reminder.inbox_count,
        reflect_due_count: if reminder.due {
            reminder.new_feedback_count
        } else {
            0
        },
    }
}

async fn refresh_sessions_in_snapshot(
    runtime: &AgentRuntime,
    snapshot: &Arc<RwLock<AppStateSnapshot>>,
    current_session_id: &str,
) {
    let sessions = collect_workspace_sessions(&runtime.workspace_root);
    let (projects, recent_threads) = collect_projects_and_recent(&runtime.workspace_root);
    let reminder = gcode_core::compute_reflect_reminder(&runtime.workspace_root);
    let mut snap = snapshot.write().await;
    snap.current_session_id = current_session_id.to_string();
    snap.sessions = sessions;
    snap.inbox_count = reminder.inbox_count;
    snap.reflect_due_count = if reminder.due {
        reminder.new_feedback_count
    } else {
        0
    };
    snap.projects = projects;
    snap.recent_threads = recent_threads;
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

fn register_known_workspace(workspace: &Path) {
    let clean = clean_canonical_path(workspace);
    let mut list = load_known_workspaces();
    list.retain(|p| clean_canonical_path(p) != clean);
    list.insert(0, clean);
    list.truncate(20);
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
    workspace.join(".gcode").join("session_meta.json")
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
