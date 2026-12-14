use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use gcode_core::compaction::estimate_text_tokens;
use gcode_core::{
    AgentRuntime, ApprovalOutcome, ChannelApprovalHandler, ChannelQuestionHandler, EventStore,
    PermissionMode,
};
use gcode_models::{list_available_profiles, resolve_profile};
use gcode_protocol::{EventKind, ServerNotification, SessionEvent, TokenUsage, ToolCall};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::input::InputState;
use crate::markdown::{render_diff_lines, render_markdown_lines};

#[derive(Debug, Clone)]
enum TranscriptEntry {
    User(String),
    Thinking(String),
    Assistant(String),
    ToolResult {
        name: String,
        /// 从对应 `ToolCall` 参数中提取的可读动作描述（如 shell 命令、文件路径、搜索词）。
        action: Option<String>,
        output: String,
        is_error: bool,
    },
    SystemInfo(String),
    /// 可点击原地展开/折叠的多行系统面板（如 `/tools` 工具清单、`/sessions` 列表等）。
    CollapsiblePanel {
        title: String,
        lines: Vec<String>,
        expanded: bool,
    },
}

#[derive(Debug, Clone)]
struct PendingApproval {
    call_id: String,
    tool_name: String,
    summary: String,
}

#[derive(Debug, Clone)]
struct PendingQuestion {
    call_id: String,
    question: String,
    options: Vec<String>,
    selected: usize,
}

struct SlashCommandDef {
    cmd: &'static str,
    args_hint: &'static str,
    desc: &'static str,
    needs_arg: bool,
}

const SLASH_COMMANDS: &[SlashCommandDef] = &[
    SlashCommandDef {
        cmd: "/compact",
        args_hint: "",
        desc: "静默记忆落盘并压缩上下文",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/undo",
        args_hint: "",
        desc: "撤销上一轮对话并还原 Git 快照",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/turns",
        args_hint: "",
        desc: "查看活跃历史轮次与快照状态",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/fork",
        args_hint: "<轮次号>",
        desc: "回滚至指定轮次执行前",
        needs_arg: true,
    },
    SlashCommandDef {
        cmd: "/yolo",
        args_hint: "",
        desc: "切换为全自动免确认模式",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/plan",
        args_hint: "",
        desc: "切换为只读规划模式（禁止改文件/跑命令）",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/mode",
        args_hint: "<auto|yolo|plan|ask>",
        desc: "切换权限模式",
        needs_arg: true,
    },
    SlashCommandDef {
        cmd: "/model",
        args_hint: "[profile]",
        desc: "查看可用模型配置或热切换模型",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/sessions",
        args_hint: "[id]",
        desc: "查看历史会话列表或热切换会话",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/resume",
        args_hint: "<id>",
        desc: "按 ID 热切换到历史会话",
        needs_arg: true,
    },
    SlashCommandDef {
        cmd: "/mcp",
        args_hint: "",
        desc: "查看已挂载的 MCP Server 与工具列表",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/stats",
        args_hint: "",
        desc: "查看当前会话 Token、缓存与工具统计",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/copy",
        args_hint: "[all]",
        desc: "复制最后回复（或全部记录）到剪贴板",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/tools",
        args_hint: "",
        desc: "列出当前已加载的所有可用工具",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/expand",
        args_hint: "",
        desc: "展开/折叠历史工具调用与输出明细 (Ctrl+O / F3)",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/thinking",
        args_hint: "",
        desc: "展开/折叠思考过程 (Tab)",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/mouse",
        args_hint: "",
        desc: "开关鼠标捕获 (F2)",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/clear",
        args_hint: "",
        desc: "清空当前屏幕显示",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/help",
        args_hint: "",
        desc: "查看全部命令与快捷键",
        needs_arg: false,
    },
    SlashCommandDef {
        cmd: "/quit",
        args_hint: "",
        desc: "退出 gcode",
        needs_arg: false,
    },
];

/// 根据当前输入框文本筛选匹配的斜杠命令列表（仅当以 `/` 开头且为单行命令前缀时激活）。
fn match_slash_commands(input: &str) -> Vec<&'static SlashCommandDef> {
    if !input.starts_with('/') || input.contains('\n') || input.contains(' ') {
        return Vec::new();
    }
    let query = input.to_lowercase();
    SLASH_COMMANDS
        .iter()
        .filter(|c| c.cmd.starts_with(&query))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClickTarget {
    /// 点击展开/折叠某一段工具执行块（按块在 `entries` 中的起始索引标识）。
    ToolGroup(usize),
    /// 点击展开/折叠某一段思考链（按 `entries` 中的起始索引标识）。
    ThinkingGroup(usize),
    /// 点击展开/折叠多行系统清单面板（如 `/tools`、`/sessions`、`/turns`）。
    Panel(usize),
}

struct TuiState {
    model_id: String,
    workspace_name: String,
    context_window: usize,
    entries: Vec<TranscriptEntry>,
    input: InputState,
    /// 斜杠命令补全菜单当前高亮索引。
    slash_selected: usize,
    /// 当前排队或运行中的后台任务计数（`pending_tasks > 1` 表示有排队任务）。
    pending_tasks: usize,
    /// 等待依次执行的排队指令预览（独立渲染在底部状态区，不插入 `entries` 避免劈裂正在流式输出的回复）。
    queued_inputs: VecDeque<String>,
    /// 当前正在进行的实时活动描述与起始时间（用于渲染动态 Spinner 与耗时秒表）。
    activity: Option<(String, Instant)>,
    /// 本次流式生成的起始时间与累计估算输出 Token（用于实时计算 tok/s）。
    stream_started: Option<Instant>,
    stream_est_tokens: usize,
    last_tok_per_sec: f64,
    spinner_tick: usize,
    last_tick: Instant,
    show_thinking: bool,
    /// 是否全局展开全部历史工具调用明细（Ctrl+O / F3 / /expand 切换）。
    show_tools: bool,
    /// 单独通过鼠标单击切换了展开/折叠状态的块索引集合（与全局开关异或生效）。
    toggled_tool_groups: HashSet<usize>,
    toggled_thinking_groups: HashSet<usize>,
    /// 当前帧对话区内每行屏幕 Y 坐标对应的可点击折叠目标。
    clickable_rows: HashMap<u16, ClickTarget>,
    /// 缓存 `call_id -> 可读动作描述`，用于在 `ToolResult` 到来时展示真实命令/参数。
    call_actions: HashMap<String, String>,
    scroll_offset: u16,
    auto_scroll: bool,
    last_usage: TokenUsage,
    pending_approval: Option<PendingApproval>,
    pending_question: Option<PendingQuestion>,
    permission_mode: PermissionMode,
    /// 是否捕获鼠标用于滚轮滚动与原生左键划选复制。
    mouse_capture: bool,
    /// 当前对话区内容矩形（不含四周边框），用于精准划选与自动剥离边框。
    transcript_inner: Rect,
    /// 最近一帧渲染后的完整屏幕缓冲区快照（Ratatui `draw()` 结束后会 swap 并清空 `current_buffer`，因此必须保存快照供选区提取）。
    last_frame_buf: Option<ratatui::buffer::Buffer>,
    /// 鼠标左键拖拽选区 `(起点(x,y), 终点(x,y))`。
    selection: Option<((u16, u16), (u16, u16))>,
    /// 短暂状态提示（显示在对话区标题栏，2.5 秒自动消失，不污染对话记录）。
    toast: Option<(String, Instant)>,
    turn_counter: u64,
}

impl TuiState {
    fn is_running(&self) -> bool {
        self.pending_tasks > 0
    }

    fn current_tok_per_sec(&self) -> f64 {
        if let Some(started) = self.stream_started {
            let secs = started.elapsed().as_secs_f64();
            if secs >= 0.15 && self.stream_est_tokens > 0 {
                return self.stream_est_tokens as f64 / secs;
            }
        }
        self.last_tok_per_sec
    }

    fn from_store(
        store: &gcode_core::EventStore,
        model_id: String,
        workspace_name: String,
        context_window: usize,
        permission_mode: PermissionMode,
    ) -> Self {
        let turn_counter = store.last_turn_id();
        let active = store.active_events();
        let (entries, last_usage) = build_entries_from_events(&active, turn_counter > 0);

        Self {
            model_id,
            workspace_name,
            context_window,
            entries,
            input: InputState::default(),
            slash_selected: 0,
            pending_tasks: 0,
            queued_inputs: VecDeque::new(),
            activity: None,
            stream_started: None,
            stream_est_tokens: 0,
            last_tok_per_sec: 0.0,
            spinner_tick: 0,
            last_tick: Instant::now(),
            show_thinking: false,
            show_tools: false,
            toggled_tool_groups: HashSet::new(),
            toggled_thinking_groups: HashSet::new(),
            clickable_rows: HashMap::new(),
            call_actions: HashMap::new(),
            scroll_offset: 0,
            auto_scroll: true,
            last_usage,
            pending_approval: None,
            pending_question: None,
            permission_mode,
            mouse_capture: true,
            transcript_inner: Rect::default(),
            last_frame_buf: None,
            selection: None,
            toast: None,
            turn_counter,
        }
    }

    fn rebuild_from_events(&mut self, events: &[SessionEvent]) {
        let (entries, last_usage) = build_entries_from_events(events, false);
        self.entries = entries;
        self.last_usage = last_usage;
        self.scroll_offset = 0;
        self.auto_scroll = true;
    }

    fn set_activity(&mut self, label: impl Into<String>) {
        let label = label.into();
        if self.activity.as_ref().map(|(s, _)| s.as_str()) != Some(label.as_str()) {
            self.activity = Some((label, Instant::now()));
        }
    }

    fn append_thinking_delta(&mut self, delta: &str) {
        if let Some(TranscriptEntry::Thinking(buf)) = self.entries.last_mut() {
            buf.push_str(delta);
        } else {
            self.entries
                .push(TranscriptEntry::Thinking(delta.to_string()));
        }
    }

    fn append_text_delta(&mut self, delta: &str) {
        if let Some(TranscriptEntry::Assistant(buf)) = self.entries.last_mut() {
            buf.push_str(delta);
        } else {
            self.entries
                .push(TranscriptEntry::Assistant(delta.to_string()));
        }
    }
}

fn build_entries_from_events(
    events: &[SessionEvent],
    show_resume_banner: bool,
) -> (Vec<TranscriptEntry>, TokenUsage) {
    let mut entries = vec![TranscriptEntry::SystemInfo(
        "gcode 就绪。输入任务开始，输入 / 查看可用命令。".to_string(),
    )];
    let mut last_usage = TokenUsage::default();
    let active_turns = events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::TurnStarted { .. }))
        .count();

    if show_resume_banner && active_turns > 0 {
        entries.push(TranscriptEntry::SystemInfo(format!(
            "已恢复历史会话（当前活跃 {active_turns} 个轮次）："
        )));
    }

    let mut call_actions: HashMap<String, String> = HashMap::new();
    for ev in events {
        match &ev.kind {
            EventKind::TurnStarted { user_input, .. } => {
                entries.push(TranscriptEntry::User(user_input.clone()));
            }
            EventKind::AssistantMessage {
                content,
                reasoning_content,
                tool_calls,
                usage,
                ..
            } => {
                for tc in tool_calls {
                    call_actions.insert(tc.id.clone(), summarize_tool_call(tc));
                }
                if let Some(r) = reasoning_content
                    && !r.is_empty()
                {
                    entries.push(TranscriptEntry::Thinking(r.clone()));
                }
                if !content.is_empty() {
                    entries.push(TranscriptEntry::Assistant(content.clone()));
                }
                last_usage = usage.clone();
            }
            EventKind::ToolResult {
                call_id,
                tool_name,
                output,
                is_error,
                ..
            } => {
                entries.push(TranscriptEntry::ToolResult {
                    name: tool_name.clone(),
                    action: call_actions.remove(call_id),
                    output: output.clone(),
                    is_error: *is_error,
                });
            }
            EventKind::TurnFinished { aborted: true } => {
                entries.push(TranscriptEntry::SystemInfo(
                    "（该轮次曾被中断）".to_string(),
                ));
            }
            EventKind::CompactionPerformed { .. } => {
                entries.push(TranscriptEntry::SystemInfo(
                    "── [已执行上下文压缩与长期记忆落盘] ──".to_string(),
                ));
            }
            _ => {}
        }
    }

    (entries, last_usage)
}

enum WorkerTask {
    Prompt {
        turn_id: u64,
        prompt: String,
        cancel: CancellationToken,
    },
    Compact {
        turn_id: u64,
        cancel: CancellationToken,
    },
    Undo,
    Fork {
        target_turn_id: u64,
    },
    ListTurns,
    ShowStats,
    ModelCmd(Option<String>),
    SessionsCmd(Option<String>),
    ShowMcp,
    ListTools,
}

/// 启动完整的 Ratatui 交互式终端界面，并与 `AgentRuntime` 异步联动。
pub async fn run_tui_with_runtime(
    mut runtime: AgentRuntime,
    approval_broker: Option<Arc<ChannelApprovalHandler>>,
    question_broker: Option<Arc<ChannelQuestionHandler>>,
    notif_tx: mpsc::UnboundedSender<ServerNotification>,
    mut notif_rx: mpsc::UnboundedReceiver<ServerNotification>,
) -> Result<()> {
    let model_id = runtime.profile.model_id.clone();
    let workspace_name = runtime
        .workspace_root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| runtime.workspace_root.display().to_string());
    let context_window = runtime.context_window;
    let policy = runtime.policy.clone();
    let initial_mode = policy.mode();
    let mut state = TuiState::from_store(
        &runtime.store,
        model_id,
        workspace_name,
        context_window,
        initial_mode,
    );

    let (task_tx, mut task_rx) = mpsc::unbounded_channel::<WorkerTask>();
    let runtime_notif_tx = notif_tx.clone();
    tokio::spawn(async move {
        while let Some(task) = task_rx.recv().await {
            match task {
                WorkerTask::Prompt {
                    turn_id,
                    prompt,
                    cancel,
                } => {
                    if let Err(e) = runtime
                        .run_turn(turn_id, prompt, cancel, &runtime_notif_tx)
                        .await
                    {
                        let _ = runtime_notif_tx.send(ServerNotification::EventAppended {
                            event: gcode_protocol::SessionEvent {
                                seq: 0,
                                timestamp: chrono::Utc::now(),
                                turn_id,
                                step_id: None,
                                ignorable: true,
                                kind: EventKind::Error {
                                    message: e.to_string(),
                                },
                            },
                        });
                        let _ = runtime_notif_tx.send(ServerNotification::EventAppended {
                            event: gcode_protocol::SessionEvent {
                                seq: 0,
                                timestamp: chrono::Utc::now(),
                                turn_id,
                                step_id: None,
                                ignorable: true,
                                kind: EventKind::TurnFinished { aborted: true },
                            },
                        });
                    }
                }
                WorkerTask::Compact { turn_id, cancel } => {
                    let _ = runtime_notif_tx.send(ServerNotification::StatusMessage {
                        message: "正在执行静默记忆落盘与上下文压缩…".to_string(),
                    });
                    match runtime.compact(turn_id, 1, cancel, &runtime_notif_tx).await {
                        Ok(report) => {
                            let _ = runtime_notif_tx.send(ServerNotification::StatusMessage {
                                message: report.reason,
                            });
                        }
                        Err(e) => {
                            let _ = runtime_notif_tx.send(ServerNotification::EventAppended {
                                event: gcode_protocol::SessionEvent {
                                    seq: 0,
                                    timestamp: chrono::Utc::now(),
                                    turn_id,
                                    step_id: None,
                                    ignorable: true,
                                    kind: EventKind::Error {
                                        message: format!("压缩失败: {e}"),
                                    },
                                },
                            });
                        }
                    }
                    let _ = runtime_notif_tx.send(ServerNotification::EventAppended {
                        event: gcode_protocol::SessionEvent {
                            seq: 0,
                            timestamp: chrono::Utc::now(),
                            turn_id,
                            step_id: None,
                            ignorable: true,
                            kind: EventKind::TurnFinished { aborted: false },
                        },
                    });
                }
                WorkerTask::Undo => {
                    match runtime.undo_last_turn(&runtime_notif_tx) {
                        Ok(report) => {
                            let _ = runtime_notif_tx.send(ServerNotification::StatusMessage {
                                message: report.message,
                            });
                        }
                        Err(e) => {
                            let _ = runtime_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("撤销失败: {e}"),
                            });
                        }
                    }
                    let _ = runtime_notif_tx.send(ServerNotification::EventAppended {
                        event: gcode_protocol::SessionEvent {
                            seq: 0,
                            timestamp: chrono::Utc::now(),
                            turn_id: 0,
                            step_id: None,
                            ignorable: true,
                            kind: EventKind::TurnFinished { aborted: false },
                        },
                    });
                }
                WorkerTask::Fork { target_turn_id } => {
                    match runtime.rollback_to_turn(target_turn_id, &runtime_notif_tx) {
                        Ok(report) => {
                            let _ = runtime_notif_tx.send(ServerNotification::StatusMessage {
                                message: report.message,
                            });
                        }
                        Err(e) => {
                            let _ = runtime_notif_tx.send(ServerNotification::StatusMessage {
                                message: format!("回滚失败: {e}"),
                            });
                        }
                    }
                    let _ = runtime_notif_tx.send(ServerNotification::EventAppended {
                        event: gcode_protocol::SessionEvent {
                            seq: 0,
                            timestamp: chrono::Utc::now(),
                            turn_id: 0,
                            step_id: None,
                            ignorable: true,
                            kind: EventKind::TurnFinished { aborted: false },
                        },
                    });
                }
                WorkerTask::ListTurns => {
                    let turns = runtime.store.active_turns();
                    let msg = if turns.is_empty() {
                        "当前没有活跃的历史轮次。".to_string()
                    } else {
                        let mut lines = vec![
                            "当前活跃轮次（可用 `/fork <轮次号>` 回滚至该轮之前）：".to_string(),
                        ];
                        for (tid, input, has_snap) in turns {
                            let snap_tag = if has_snap {
                                "[含快照]"
                            } else {
                                "[无快照]"
                            };
                            let preview: String = input.chars().take(48).collect();
                            lines.push(format!("  #{tid} {snap_tag} {preview}"));
                        }
                        lines.join("\n")
                    };
                    let _ =
                        runtime_notif_tx.send(ServerNotification::StatusMessage { message: msg });
                    let _ = runtime_notif_tx.send(ServerNotification::EventAppended {
                        event: gcode_protocol::SessionEvent {
                            seq: 0,
                            timestamp: chrono::Utc::now(),
                            turn_id: 0,
                            step_id: None,
                            ignorable: true,
                            kind: EventKind::TurnFinished { aborted: false },
                        },
                    });
                }
                WorkerTask::ShowStats => {
                    let s = runtime.store.compute_stats();
                    let hit_pct = if s.total_prompt_tokens > 0 {
                        (s.total_cache_hit_tokens * 100) / s.total_prompt_tokens
                    } else {
                        0
                    };
                    let total_tools: usize = s.tool_counts.values().map(|(ok, err)| ok + err).sum();
                    let ok_tools: usize = s.tool_counts.values().map(|(ok, _)| *ok).sum();
                    let mut lines = vec![
                        "── 当前会话统计 (/stats) ──".to_string(),
                        format!(
                            "  活跃轮次: {} | 模型推理步数: {} | 压缩次数: {}",
                            s.active_turns, s.model_steps, s.compactions
                        ),
                        format!(
                            "  累计输入: {} tokens | 累计输出: {} tokens | 缓存命中: {} ({hit_pct}%)",
                            s.total_prompt_tokens,
                            s.total_completion_tokens,
                            s.total_cache_hit_tokens
                        ),
                    ];
                    if total_tools > 0 {
                        let ok_pct = (ok_tools * 100) / total_tools;
                        lines.push(format!(
                            "  工具调用: 共 {total_tools} 次（成功 {ok_tools}，成功率 {ok_pct}%）"
                        ));
                        let detail: Vec<String> = s
                            .tool_counts
                            .iter()
                            .map(|(name, (ok, err))| {
                                if *err > 0 {
                                    format!("{name}({ok}✓/{err}✗)")
                                } else {
                                    format!("{name}({ok}✓)")
                                }
                            })
                            .collect();
                        lines.push(format!("  明细: {}", detail.join(", ")));
                    }
                    let _ = runtime_notif_tx.send(ServerNotification::StatusMessage {
                        message: lines.join("\n"),
                    });
                    let _ = runtime_notif_tx.send(ServerNotification::EventAppended {
                        event: gcode_protocol::SessionEvent {
                            seq: 0,
                            timestamp: chrono::Utc::now(),
                            turn_id: 0,
                            step_id: None,
                            ignorable: true,
                            kind: EventKind::TurnFinished { aborted: false },
                        },
                    });
                }
                WorkerTask::ModelCmd(target) => {
                    let msg = match target {
                        None => {
                            let profiles = list_available_profiles(&runtime.workspace_root);
                            format!(
                                "当前模型: {}\n可用 profile（输入 `/model <名称>` 实时切换）：\n  {}",
                                runtime.profile.model_id,
                                profiles.join("  ")
                            )
                        }
                        Some(name) => match resolve_profile(&runtime.workspace_root, &name) {
                            Ok(cfg) => {
                                let new_id = cfg.model_id.clone();
                                runtime.switch_model(&cfg, &runtime_notif_tx);
                                format!("已热切换模型 → {new_id}（profile: {name}）")
                            }
                            Err(e) => format!("切换模型失败: {e}"),
                        },
                    };
                    let _ =
                        runtime_notif_tx.send(ServerNotification::StatusMessage { message: msg });
                    let _ = runtime_notif_tx.send(ServerNotification::EventAppended {
                        event: gcode_protocol::SessionEvent {
                            seq: 0,
                            timestamp: chrono::Utc::now(),
                            turn_id: 0,
                            step_id: None,
                            ignorable: true,
                            kind: EventKind::TurnFinished { aborted: false },
                        },
                    });
                }
                WorkerTask::SessionsCmd(target) => {
                    let msg = match target {
                        None => match EventStore::list_sessions(&runtime.workspace_root) {
                            Ok(list) if list.is_empty() => {
                                "当前工作区暂无历史会话记录。".to_string()
                            }
                            Ok(list) => {
                                let mut lines = vec![
                                    "历史会话列表（输入 `/resume <ID>` 热切换）：".to_string(),
                                ];
                                for s in list.into_iter().take(12) {
                                    lines.push(format!(
                                        "  {}  ({} 轮)  {}",
                                        s.session_id, s.turns, s.preview
                                    ));
                                }
                                lines.join("\n")
                            }
                            Err(e) => format!("读取会话列表失败: {e}"),
                        },
                        Some(sid) => match runtime.switch_session(&sid, &runtime_notif_tx) {
                            Ok(turns) => format!("已切换至历史会话 `{sid}`（共 {turns} 轮）。"),
                            Err(e) => format!("切换会话失败: {e}"),
                        },
                    };
                    let _ =
                        runtime_notif_tx.send(ServerNotification::StatusMessage { message: msg });
                    let _ = runtime_notif_tx.send(ServerNotification::EventAppended {
                        event: gcode_protocol::SessionEvent {
                            seq: 0,
                            timestamp: chrono::Utc::now(),
                            turn_id: 0,
                            step_id: None,
                            ignorable: true,
                            kind: EventKind::TurnFinished { aborted: false },
                        },
                    });
                }
                WorkerTask::ShowMcp => {
                    let msg = runtime.mcp_manager.format_status();
                    let _ =
                        runtime_notif_tx.send(ServerNotification::StatusMessage { message: msg });
                    let _ = runtime_notif_tx.send(ServerNotification::EventAppended {
                        event: gcode_protocol::SessionEvent {
                            seq: 0,
                            timestamp: chrono::Utc::now(),
                            turn_id: 0,
                            step_id: None,
                            ignorable: true,
                            kind: EventKind::TurnFinished { aborted: false },
                        },
                    });
                }
                WorkerTask::ListTools => {
                    let defs = runtime.tools.definitions();
                    let mut lines = vec![format!("当前已加载工具清单（共 {} 个）", defs.len())];
                    for d in defs {
                        let first_desc = d.description.lines().next().unwrap_or("");
                        lines.push(format!(
                            "  {:<18} {}",
                            d.name,
                            truncate_chars(first_desc, 72)
                        ));
                    }
                    let _ = runtime_notif_tx.send(ServerNotification::StatusMessage {
                        message: lines.join("\n"),
                    });
                    let _ = runtime_notif_tx.send(ServerNotification::EventAppended {
                        event: gcode_protocol::SessionEvent {
                            seq: 0,
                            timestamp: chrono::Utc::now(),
                            turn_id: 0,
                            step_id: None,
                            ignorable: true,
                            kind: EventKind::TurnFinished { aborted: false },
                        },
                    });
                }
            }
        }
    });

    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    // 默认开启 Bracketed Paste（粘贴多行文本不会逐行自动提交）和鼠标滚轮捕获
    execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;
    set_mouse_capture(&mut stdout, true)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut cancel_queue: VecDeque<CancellationToken> = VecDeque::new();
    let mut last_char_at: Option<Instant> = None;
    let mut in_paste_burst = false;

    let res = loop {
        if in_paste_burst && last_char_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(40))
        {
            in_paste_burst = false;
        }
        if state.is_running() && state.last_tick.elapsed() >= Duration::from_millis(90) {
            state.spinner_tick = state.spinner_tick.wrapping_add(1);
            state.last_tick = Instant::now();
        }

        while let Ok(notif) = notif_rx.try_recv() {
            match notif {
                ServerNotification::TaskFinished => {}
                ServerNotification::StreamDelta {
                    text_delta,
                    reasoning_delta,
                    ..
                } => {
                    if state.stream_started.is_none() {
                        state.stream_started = Some(Instant::now());
                        state.stream_est_tokens = 0;
                    }
                    if let Some(r) = reasoning_delta {
                        state.stream_est_tokens += estimate_text_tokens(&r);
                        state.set_activity("模型思考中…");
                        state.append_thinking_delta(&r);
                    }
                    if let Some(t) = text_delta {
                        state.stream_est_tokens += estimate_text_tokens(&t);
                        state.set_activity("正在生成回复…");
                        state.append_text_delta(&t);
                    }
                    state.auto_scroll = true;
                }
                ServerNotification::ToolStarted {
                    tool_name, action, ..
                } => {
                    let label = if action.is_empty() {
                        format!("正在执行 {tool_name}…")
                    } else {
                        format!("正在执行 {tool_name}: {action}")
                    };
                    state.activity = Some((label, Instant::now()));
                    state.auto_scroll = true;
                }
                ServerNotification::ApprovalRequired {
                    call_id,
                    tool_name,
                    summary,
                } => {
                    state.set_activity(format!("等待权限确认: {tool_name}"));
                    state.pending_approval = Some(PendingApproval {
                        call_id,
                        tool_name,
                        summary,
                    });
                }
                ServerNotification::QuestionRequired {
                    call_id,
                    question,
                    options,
                } => {
                    state.set_activity("等待用户选择方案…");
                    state.pending_question = Some(PendingQuestion {
                        call_id,
                        question,
                        options,
                        selected: 0,
                    });
                }
                ServerNotification::ModelSwitched { model_id } => {
                    state.model_id = model_id;
                }
                ServerNotification::StatusMessage { message } => {
                    let msg_lines: Vec<String> = message.lines().map(str::to_string).collect();
                    if msg_lines.len() >= 5 {
                        let title = msg_lines[0].trim().trim_matches('─').trim().to_string();
                        state.entries.push(TranscriptEntry::CollapsiblePanel {
                            title,
                            lines: msg_lines[1..].to_vec(),
                            expanded: true,
                        });
                    } else {
                        for line in msg_lines {
                            state.entries.push(TranscriptEntry::SystemInfo(line));
                        }
                    }
                    state.auto_scroll = true;
                }
                ServerNotification::SessionRebuilt { events } => {
                    state.rebuild_from_events(&events);
                }
                ServerNotification::EventAppended { event } => match event.kind {
                    EventKind::TurnStarted { user_input, .. } => {
                        if state.queued_inputs.front().map(String::as_str)
                            == Some(user_input.as_str())
                        {
                            state.queued_inputs.pop_front();
                        }
                        let already_shown = matches!(
                            state.entries.last(),
                            Some(TranscriptEntry::User(s)) if s == &user_input
                        );
                        if !already_shown {
                            state.entries.push(TranscriptEntry::User(user_input));
                        }
                        state.activity = Some(("等待模型响应…".to_string(), Instant::now()));
                        state.auto_scroll = true;
                    }
                    EventKind::AssistantMessage {
                        usage, tool_calls, ..
                    } => {
                        for tc in tool_calls {
                            state
                                .call_actions
                                .insert(tc.id.clone(), summarize_tool_call(&tc));
                        }
                        if let Some(started) = state.stream_started.take() {
                            let secs = started.elapsed().as_secs_f64();
                            if secs >= 0.05 {
                                let out_toks = if usage.completion_tokens > 0 {
                                    usage.completion_tokens as f64
                                } else {
                                    state.stream_est_tokens as f64
                                };
                                if out_toks > 0.0 {
                                    state.last_tok_per_sec = out_toks / secs;
                                }
                            }
                        }
                        state.stream_est_tokens = 0;
                        if usage.prompt_tokens > 0 || usage.completion_tokens > 0 {
                            state.last_usage = usage;
                        }
                    }
                    EventKind::ToolResult {
                        call_id,
                        tool_name,
                        output,
                        is_error,
                        ..
                    } => {
                        let action = state.call_actions.remove(&call_id);
                        state.entries.push(TranscriptEntry::ToolResult {
                            name: tool_name,
                            action,
                            output,
                            is_error,
                        });
                        state.activity = Some(("等待模型继续推理…".to_string(), Instant::now()));
                        state.auto_scroll = true;
                    }
                    EventKind::TurnFinished { aborted } => {
                        state.pending_tasks = state.pending_tasks.saturating_sub(1);
                        let _ = cancel_queue.pop_front();
                        state.stream_started = None;
                        state.stream_est_tokens = 0;
                        if state.pending_tasks == 0 {
                            state.activity = None;
                            state.queued_inputs.clear();
                        } else {
                            state.activity =
                                Some(("开始执行下一条排队指令…".to_string(), Instant::now()));
                        }
                        if aborted {
                            state.entries.push(TranscriptEntry::SystemInfo(
                                "（上一轮执行已中断）".to_string(),
                            ));
                        }
                        state.auto_scroll = true;
                    }
                    EventKind::Error { message } => {
                        state
                            .entries
                            .push(TranscriptEntry::SystemInfo(format!("错误: {message}")));
                        state.auto_scroll = true;
                    }
                    _ => {}
                },
            }
        }

        if let Err(e) = terminal.draw(|frame| draw_ui(frame, &mut state)) {
            break Err(e.into());
        }

        if event::poll(Duration::from_millis(20))? {
            let ev = event::read()?;
            if let Event::Mouse(mouse) = ev {
                match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        state.selection = None;
                        state.auto_scroll = false;
                        state.scroll_offset = state.scroll_offset.saturating_sub(3);
                    }
                    MouseEventKind::ScrollDown => {
                        state.selection = None;
                        state.scroll_offset = state.scroll_offset.saturating_add(3);
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if point_in_rect(mouse.column, mouse.row, state.transcript_inner) {
                            state.selection =
                                Some(((mouse.column, mouse.row), (mouse.column, mouse.row)));
                        } else {
                            state.selection = None;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if let Some((start, _)) = state.selection {
                            let cx = clamp_x(mouse.column, state.transcript_inner);
                            let cy = clamp_y(mouse.row, state.transcript_inner);
                            state.selection = Some((start, (cx, cy)));
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if let Some((start, _)) = state.selection.take() {
                            let end = (
                                clamp_x(mouse.column, state.transcript_inner),
                                clamp_y(mouse.row, state.transcript_inner),
                            );
                            if start.1 == end.1 && start.0.abs_diff(end.0) <= 1 {
                                // 纯左键单击（容忍同行 1 格防抖）：命中可折叠工具块或思考块则原地切换展开/折叠
                                toggle_click_target_at(&mut state, end.1);
                            } else if let Some(buf) = &state.last_frame_buf {
                                let selected =
                                    extract_selected_text(buf, state.transcript_inner, start, end);
                                let trimmed_sel = selected.trim();
                                // 过滤误触单击抖动（至少选中 2 个非空白字符才复制），且通过标题栏短提示反馈，不污染对话流
                                if trimmed_sel.chars().count() >= 2 {
                                    match copy_to_clipboard(&selected) {
                                        Ok(()) => {
                                            state.toast = Some((
                                                format!("已复制 {} 字", selected.chars().count()),
                                                Instant::now(),
                                            ));
                                        }
                                        Err(e) => {
                                            state.toast =
                                                Some((format!("复制失败: {e}"), Instant::now()));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if let Event::Paste(pasted) = ev {
                if state.pending_approval.is_none() {
                    state.input.insert_paste(&pasted);
                }
                continue;
            }
            if let Event::Key(key) = ev
                && matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
            {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    for c in cancel_queue.drain(..) {
                        c.cancel();
                    }
                    break Ok(());
                }

                if let Some(mut q) = state.pending_question.clone() {
                    match key.code {
                        KeyCode::Up => {
                            q.selected = if q.selected == 0 {
                                q.options.len().saturating_sub(1)
                            } else {
                                q.selected - 1
                            };
                            state.pending_question = Some(q);
                        }
                        KeyCode::Down => {
                            if !q.options.is_empty() {
                                q.selected = (q.selected + 1) % q.options.len();
                            }
                            state.pending_question = Some(q);
                        }
                        KeyCode::Char(c) if ('1'..='6').contains(&c) => {
                            let idx = (c as usize) - ('1' as usize);
                            if let Some(choice) = q.options.get(idx).cloned() {
                                if let Some(qb) = &question_broker {
                                    qb.resolve(&q.call_id, Some(choice));
                                }
                                state.pending_question = None;
                            }
                        }
                        KeyCode::Enter => {
                            let choice = q.options.get(q.selected).cloned();
                            if let Some(qb) = &question_broker {
                                qb.resolve(&q.call_id, choice);
                            }
                            state.pending_question = None;
                        }
                        KeyCode::Esc => {
                            if let Some(qb) = &question_broker {
                                qb.resolve(&q.call_id, None);
                            }
                            state.pending_question = None;
                        }
                        _ => {}
                    }
                    continue;
                }

                if let Some(approval) = state.pending_approval.clone() {
                    match key.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                            if let Some(broker) = &approval_broker {
                                broker.resolve(&approval.call_id, ApprovalOutcome::AllowOnce);
                            }
                            state.pending_approval = None;
                        }
                        KeyCode::Char('a') | KeyCode::Char('A') => {
                            if let Some(broker) = &approval_broker {
                                broker.resolve(&approval.call_id, ApprovalOutcome::AllowSession);
                            }
                            state.pending_approval = None;
                        }
                        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                            if let Some(broker) = &approval_broker {
                                broker.resolve(&approval.call_id, ApprovalOutcome::Deny);
                            }
                            state.pending_approval = None;
                        }
                        KeyCode::F(3) => {
                            state.show_tools = !state.show_tools;
                            state.toggled_tool_groups.clear();
                            state.toast = Some((
                                if state.show_tools {
                                    "工具明细: 已全部展开".to_string()
                                } else {
                                    "工具明细: 已全部折叠".to_string()
                                },
                                Instant::now(),
                            ));
                        }
                        KeyCode::BackTab => {
                            let next = state.permission_mode.cycle();
                            state.permission_mode = next;
                            policy.set_mode(next);
                            state.entries.push(TranscriptEntry::SystemInfo(format!(
                                "已实时切换权限模式 → {}",
                                next.label()
                            )));
                            if next == PermissionMode::Yolo {
                                if let Some(broker) = &approval_broker {
                                    broker.resolve(&approval.call_id, ApprovalOutcome::AllowOnce);
                                }
                                state.pending_approval = None;
                            }
                        }
                        KeyCode::Up => {
                            state.auto_scroll = false;
                            state.scroll_offset = state.scroll_offset.saturating_sub(2);
                        }
                        KeyCode::Down => {
                            state.scroll_offset = state.scroll_offset.saturating_add(2);
                        }
                        KeyCode::PageUp => {
                            state.auto_scroll = false;
                            state.scroll_offset = state.scroll_offset.saturating_sub(10);
                        }
                        KeyCode::PageDown => {
                            state.scroll_offset = state.scroll_offset.saturating_add(10);
                        }
                        _ => {}
                    }
                    continue;
                }

                let slash_matches = match_slash_commands(state.input.text());
                if !slash_matches.is_empty() && state.slash_selected >= slash_matches.len() {
                    state.slash_selected = slash_matches.len() - 1;
                }

                match key.code {
                    KeyCode::Esc => {
                        if let Some(c) = cancel_queue.front() {
                            c.cancel();
                            state
                                .entries
                                .push(TranscriptEntry::SystemInfo("正在中断当前执行…".to_string()));
                            state.auto_scroll = true;
                        } else if !state.input.is_empty() {
                            // 空闲状态下按 Esc 一键清空当前输入框（方便误粘贴大段文本时快速重来）
                            state.input.clear_all();
                            state.slash_selected = 0;
                        }
                    }
                    KeyCode::Tab => {
                        if let Some(cmd) = slash_matches.get(state.slash_selected) {
                            let filled = if cmd.needs_arg {
                                format!("{} ", cmd.cmd)
                            } else {
                                cmd.cmd.to_string()
                            };
                            state.input.set_text(&filled);
                            state.slash_selected = 0;
                        } else {
                            state.show_thinking = !state.show_thinking;
                        }
                    }
                    KeyCode::F(2) => {
                        state.mouse_capture = !state.mouse_capture;
                        let _ = set_mouse_capture(terminal.backend_mut(), state.mouse_capture);
                        if state.mouse_capture {
                            state.entries.push(TranscriptEntry::SystemInfo(
                                "鼠标模式：滚轮滚动对话（按住 Shift+左键可划选复制，F2 切换）。"
                                    .to_string(),
                            ));
                        } else {
                            state.entries.push(TranscriptEntry::SystemInfo(
                                "鼠标模式：自由左键划选复制（按 F2 恢复滚轮滚动）。".to_string(),
                            ));
                        }
                        state.auto_scroll = true;
                    }
                    KeyCode::F(3) => {
                        state.show_tools = !state.show_tools;
                        state.toggled_tool_groups.clear();
                        state.toast = Some((
                            if state.show_tools {
                                "工具明细: 已全部展开".to_string()
                            } else {
                                "工具明细: 已全部折叠".to_string()
                            },
                            Instant::now(),
                        ));
                    }
                    KeyCode::BackTab => {
                        let next = state.permission_mode.cycle();
                        state.permission_mode = next;
                        policy.set_mode(next);
                        state.entries.push(TranscriptEntry::SystemInfo(format!(
                        "已实时切换权限模式 → {}（auto=编辑免问 / yolo=全自动 / plan=只读规划 / ask=严格询问）",
                        next.label()
                    )));
                        state.auto_scroll = true;
                    }
                    KeyCode::Up
                        if key.modifiers.contains(KeyModifiers::SHIFT)
                            || key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        state.auto_scroll = false;
                        state.scroll_offset = state.scroll_offset.saturating_sub(2);
                    }
                    KeyCode::Down
                        if key.modifiers.contains(KeyModifiers::SHIFT)
                            || key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        state.scroll_offset = state.scroll_offset.saturating_add(2);
                    }
                    KeyCode::Up => {
                        if !slash_matches.is_empty() {
                            state.slash_selected = if state.slash_selected == 0 {
                                slash_matches.len() - 1
                            } else {
                                state.slash_selected - 1
                            };
                        } else {
                            state.input.history_prev();
                        }
                    }
                    KeyCode::Down => {
                        if !slash_matches.is_empty() {
                            state.slash_selected = (state.slash_selected + 1) % slash_matches.len();
                        } else {
                            state.input.history_next();
                        }
                    }
                    KeyCode::PageUp => {
                        state.auto_scroll = false;
                        state.scroll_offset = state.scroll_offset.saturating_sub(10);
                    }
                    KeyCode::PageDown => {
                        state.scroll_offset = state.scroll_offset.saturating_add(10);
                    }
                    KeyCode::Left => {
                        state.input.move_left();
                    }
                    KeyCode::Right => {
                        state.input.move_right();
                    }
                    KeyCode::Home => {
                        state.input.move_home();
                    }
                    KeyCode::End => {
                        state.input.move_end();
                    }
                    KeyCode::Delete => {
                        state.input.delete();
                    }
                    KeyCode::Backspace => {
                        state.input.backspace();
                    }
                    KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.input.move_home();
                    }
                    KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.input.move_end();
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.input.clear_to_start();
                    }
                    KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.input.clear_to_end();
                    }
                    KeyCode::Char('o' | 'O') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.show_tools = !state.show_tools;
                        state.toggled_tool_groups.clear();
                        state.toast = Some((
                            if state.show_tools {
                                "工具明细: 已全部展开".to_string()
                            } else {
                                "工具明细: 已全部折叠".to_string()
                            },
                            Instant::now(),
                        ));
                    }
                    KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.input.history_prev();
                    }
                    KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.input.history_next();
                    }
                    KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.input.insert_char('\n');
                    }
                    KeyCode::Char('v') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if let Ok(text) = paste_from_clipboard() {
                            state.input.insert_paste(&text);
                        }
                    }
                    KeyCode::Char(c) => {
                        let now = Instant::now();
                        // Windows 右键/Ctrl+Shift+V 粘贴会产生高速连续按键队列：
                        // 若后续队列立刻有更多按键，直接一次性收拢为整段文本并折叠成 `[Pasted text #N +M lines]` 块！
                        if event::poll(Duration::ZERO).unwrap_or(false) {
                            let mut burst = String::new();
                            burst.push(c);
                            while event::poll(Duration::from_millis(8)).unwrap_or(false) {
                                match event::read()? {
                                    Event::Key(k)
                                        if matches!(
                                            k.kind,
                                            KeyEventKind::Press | KeyEventKind::Repeat
                                        ) =>
                                    {
                                        match k.code {
                                            KeyCode::Char(ch) => burst.push(ch),
                                            KeyCode::Enter => burst.push('\n'),
                                            KeyCode::Tab => burst.push('\t'),
                                            _ => break,
                                        }
                                    }
                                    Event::Paste(p) => burst.push_str(&p),
                                    _ => {}
                                }
                            }
                            in_paste_burst = true;
                            last_char_at = Some(Instant::now());
                            state.input.insert_paste(&burst);
                        } else {
                            if last_char_at
                                .is_some_and(|t| now.duration_since(t) < Duration::from_millis(12))
                            {
                                in_paste_burst = true;
                            }
                            last_char_at = Some(now);
                            state.input.insert_char(c);
                        }
                    }
                    KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                        state.input.insert_char('\n');
                    }
                    KeyCode::Enter => {
                        // Windows 下终端右键/Ctrl+Shift+V 粘贴会以爆发式 Key 事件涌入队列：
                        // 若 8ms 内紧跟后续按键，或刚处于高速粘贴流中，则把 Enter 当作换行而非提交。
                        let is_paste_newline = !key.modifiers.contains(KeyModifiers::CONTROL)
                            && (event::poll(Duration::from_millis(8)).unwrap_or(false)
                                || (in_paste_burst
                                    && last_char_at
                                        .is_some_and(|t| t.elapsed() < Duration::from_millis(30))));
                        if is_paste_newline {
                            in_paste_burst = true;
                            last_char_at = Some(Instant::now());
                            state.input.insert_char('\n');
                            continue;
                        }
                        in_paste_burst = false;
                        if state.input.text().trim().is_empty() {
                            continue;
                        }
                        // 若斜杠命令补全菜单处于激活态，回车直接选用当前高亮项
                        if let Some(cmd) = slash_matches.get(state.slash_selected) {
                            if cmd.needs_arg {
                                state.input.set_text(&format!("{} ", cmd.cmd));
                                state.slash_selected = 0;
                                continue;
                            }
                            if state.input.text().trim() != cmd.cmd {
                                state.input.set_text(cmd.cmd);
                            }
                        }
                        state.slash_selected = 0;
                        let raw_input = state.input.take_and_record();
                        if matches!(raw_input.as_str(), "/quit" | "/exit") {
                            for c in cancel_queue.drain(..) {
                                c.cancel();
                            }
                            break Ok(());
                        }

                        // 纯本地界面命令无需打断或排队
                        match raw_input.as_str() {
                            "/help" => {
                                for l in [
                                    "可用命令：",
                                    "  /compact         执行静默记忆落盘与上下文压缩",
                                    "  /undo            撤销最近一轮对话并还原 Git 磁盘快照",
                                    "  /turns           查看所有活跃历史轮次与快照状态",
                                    "  /fork <轮次号>   回滚至指定轮次执行前（别名 /rollback）",
                                    "  /yolo            切换为全自动免确认模式（等同 /mode yolo）",
                                    "  /mode <模式>     切换权限模式：auto（默认编辑免问）| yolo | ask",
                                    "  /copy [all]      复制最后一条助手回复（加 all 复制全部对话记录）到剪贴板",
                                    "  /mouse           开关鼠标滚轮捕获（等同 F2；开启时按住 Shift+左键可复制）",
                                    "  /tools           展开/折叠工具调用执行明细（等同 Ctrl+O）",
                                    "  /thinking        切换思考过程展开/折叠（等同 Tab）",
                                    "  /clear           清空当前屏幕显示（不影响会话历史）",
                                    "  /quit            退出 gcode",
                                    "运行中发指令：Enter=加入队列等待完成 | Ctrl+Enter 或 `!指令`=立即打断切入 | Esc=中断",
                                    "快捷键：滚轮/PgUp/PgDn 滚动 | ↑/↓ 历史 | Shift+左键复制(或 F2) | Shift+Tab 权限模式",
                                ] {
                                    state
                                        .entries
                                        .push(TranscriptEntry::SystemInfo(l.to_string()));
                                }
                                state.auto_scroll = true;
                                continue;
                            }
                            "/clear" => {
                                state.entries.clear();
                                state.scroll_offset = 0;
                                continue;
                            }
                            "/thinking" => {
                                state.show_thinking = !state.show_thinking;
                                state.entries.push(TranscriptEntry::SystemInfo(format!(
                                    "思考过程显示：{}。",
                                    if state.show_thinking {
                                        "已展开"
                                    } else {
                                        "已折叠"
                                    }
                                )));
                                state.auto_scroll = true;
                                continue;
                            }
                            "/tools" => {
                                cancel_queue.push_back(CancellationToken::new());
                                state.pending_tasks += 1;
                                state.auto_scroll = true;
                                let _ = task_tx.send(WorkerTask::ListTools);
                                continue;
                            }
                            "/expand" => {
                                state.show_tools = !state.show_tools;
                                state.toggled_tool_groups.clear();
                                state.toast = Some((
                                    if state.show_tools {
                                        "工具明细: 已全部展开".to_string()
                                    } else {
                                        "工具明细: 已全部折叠".to_string()
                                    },
                                    Instant::now(),
                                ));
                                continue;
                            }
                            "/copy" | "/copy all" => {
                                let is_all = raw_input == "/copy all";
                                let text_opt = if is_all {
                                    let dump = render_plain_transcript(&state.entries);
                                    (!dump.trim().is_empty()).then_some(dump)
                                } else {
                                    state.entries.iter().rev().find_map(|e| match e {
                                        TranscriptEntry::Assistant(s) if !s.trim().is_empty() => {
                                            Some(s.clone())
                                        }
                                        _ => None,
                                    })
                                };
                                match text_opt {
                                    Some(text) => match copy_to_clipboard(&text) {
                                        Ok(()) => state.entries.push(TranscriptEntry::SystemInfo(
                                            format!(
                                                "已复制{}到剪贴板（{} 字）。",
                                                if is_all {
                                                    "全部对话记录"
                                                } else {
                                                    "最后一条助手回复"
                                                },
                                                text.chars().count()
                                            ),
                                        )),
                                        Err(e) => state.entries.push(TranscriptEntry::SystemInfo(
                                            format!("复制失败: {e}"),
                                        )),
                                    },
                                    None => state.entries.push(TranscriptEntry::SystemInfo(
                                        "当前没有可复制的内容。".to_string(),
                                    )),
                                }
                                state.auto_scroll = true;
                                continue;
                            }
                            "/mouse" => {
                                state.mouse_capture = !state.mouse_capture;
                                let _ =
                                    set_mouse_capture(terminal.backend_mut(), state.mouse_capture);
                                if state.mouse_capture {
                                    state.entries.push(TranscriptEntry::SystemInfo(
                                    "已开启鼠标滚轮滚动（划选复制需按住 Shift+左键，或再次按 F2 / 输入 /mouse 关闭）。".to_string(),
                                ));
                                } else {
                                    state.entries.push(TranscriptEntry::SystemInfo(
                                    "已关闭鼠标捕获，现在可直接用鼠标左键划选复制文本（按 F2 恢复滚轮滚动）。".to_string(),
                                ));
                                }
                                state.auto_scroll = true;
                                continue;
                            }
                            "/yolo" => {
                                state.permission_mode = PermissionMode::Yolo;
                                policy.set_mode(PermissionMode::Yolo);
                                state.entries.push(TranscriptEntry::SystemInfo(
                                "已实时切换权限模式 → yolo（所有工具自动放行，按 Shift+Tab 可切回）".to_string(),
                            ));
                                state.auto_scroll = true;
                                continue;
                            }
                            "/plan" => {
                                state.permission_mode = PermissionMode::Plan;
                                policy.set_mode(PermissionMode::Plan);
                                state.entries.push(TranscriptEntry::SystemInfo(
                                "已实时切换权限模式 → plan（只读规划模式：禁止修改文件与执行命令，确认方案后按 Shift+Tab 切回 auto/yolo）".to_string(),
                            ));
                                state.auto_scroll = true;
                                continue;
                            }
                            cmd if cmd.starts_with("/mode ") => {
                                let arg = cmd.split_whitespace().nth(1).unwrap_or("");
                                if let Some(m) = PermissionMode::parse(arg) {
                                    state.permission_mode = m;
                                    policy.set_mode(m);
                                    state.entries.push(TranscriptEntry::SystemInfo(format!(
                                        "已实时切换权限模式 → {}",
                                        m.label()
                                    )));
                                } else {
                                    state.entries.push(TranscriptEntry::SystemInfo(
                                        "用法: /mode auto | yolo | plan | ask".to_string(),
                                    ));
                                }
                                state.auto_scroll = true;
                                continue;
                            }
                            _ => {}
                        }

                        // 判断运行中是「立即打断」(Ctrl+Enter 或以 `!` 开头) 还是「默认排队」(直接 Enter)
                        let (interrupt_now, trimmed) =
                            if let Some(rest) = raw_input.strip_prefix('!') {
                                let cleaned = rest.trim().to_string();
                                if cleaned.is_empty() {
                                    continue;
                                }
                                (true, cleaned)
                            } else {
                                (key.modifiers.contains(KeyModifiers::CONTROL), raw_input)
                            };

                        let was_running = state.is_running();
                        if was_running && interrupt_now {
                            if let Some(c) = cancel_queue.front() {
                                c.cancel();
                            }
                            if let Some(approval) = state.pending_approval.take()
                                && let Some(broker) = &approval_broker
                            {
                                broker.resolve(&approval.call_id, ApprovalOutcome::Deny);
                            }
                            state.entries.push(TranscriptEntry::SystemInfo(
                                "⚡ 已打断当前执行，切入新指令…".to_string(),
                            ));
                        } else if was_running {
                            // 放入独立排队区显示，不往 entries 插入提示以免把正在流式输出的回复劈成两半
                            state.queued_inputs.push_back(trimmed.clone());
                        }

                        match trimmed.as_str() {
                            "/compact" => {
                                let cancel = CancellationToken::new();
                                cancel_queue.push_back(cancel.clone());
                                state.pending_tasks += 1;
                                if !was_running {
                                    state.activity =
                                        Some(("正在压缩上下文…".to_string(), Instant::now()));
                                }
                                state.auto_scroll = true;
                                let _ = task_tx.send(WorkerTask::Compact {
                                    turn_id: state.turn_counter,
                                    cancel,
                                });
                            }
                            "/undo" => {
                                cancel_queue.push_back(CancellationToken::new());
                                state.pending_tasks += 1;
                                if !was_running {
                                    state.activity =
                                        Some(("正在撤销上一轮…".to_string(), Instant::now()));
                                }
                                state.auto_scroll = true;
                                let _ = task_tx.send(WorkerTask::Undo);
                            }
                            "/turns" => {
                                cancel_queue.push_back(CancellationToken::new());
                                state.pending_tasks += 1;
                                state.auto_scroll = true;
                                let _ = task_tx.send(WorkerTask::ListTurns);
                            }
                            "/stats" => {
                                cancel_queue.push_back(CancellationToken::new());
                                state.pending_tasks += 1;
                                state.auto_scroll = true;
                                let _ = task_tx.send(WorkerTask::ShowStats);
                            }
                            "/mcp" => {
                                cancel_queue.push_back(CancellationToken::new());
                                state.pending_tasks += 1;
                                state.auto_scroll = true;
                                let _ = task_tx.send(WorkerTask::ShowMcp);
                            }
                            "/model" => {
                                cancel_queue.push_back(CancellationToken::new());
                                state.pending_tasks += 1;
                                state.auto_scroll = true;
                                let _ = task_tx.send(WorkerTask::ModelCmd(None));
                            }
                            cmd if cmd.starts_with("/model ") => {
                                let arg = cmd.split_whitespace().nth(1).map(str::to_string);
                                cancel_queue.push_back(CancellationToken::new());
                                state.pending_tasks += 1;
                                state.auto_scroll = true;
                                let _ = task_tx.send(WorkerTask::ModelCmd(arg));
                            }
                            "/sessions" => {
                                cancel_queue.push_back(CancellationToken::new());
                                state.pending_tasks += 1;
                                state.auto_scroll = true;
                                let _ = task_tx.send(WorkerTask::SessionsCmd(None));
                            }
                            cmd if cmd.starts_with("/sessions ") || cmd.starts_with("/resume ") => {
                                let arg = cmd.split_whitespace().nth(1).map(str::to_string);
                                cancel_queue.push_back(CancellationToken::new());
                                state.pending_tasks += 1;
                                state.auto_scroll = true;
                                let _ = task_tx.send(WorkerTask::SessionsCmd(arg));
                            }
                            cmd if cmd.starts_with("/fork ") || cmd.starts_with("/rollback ") => {
                                let arg = cmd.split_whitespace().nth(1).unwrap_or("");
                                match arg.trim_start_matches('#').parse::<u64>() {
                                    Ok(target_turn_id) => {
                                        cancel_queue.push_back(CancellationToken::new());
                                        state.pending_tasks += 1;
                                        if !was_running {
                                            state.activity = Some((
                                                format!("正在回滚至 Turn #{target_turn_id}…"),
                                                Instant::now(),
                                            ));
                                        }
                                        state.auto_scroll = true;
                                        let _ = task_tx.send(WorkerTask::Fork { target_turn_id });
                                    }
                                    Err(_) => {
                                        state.entries.push(TranscriptEntry::SystemInfo(
                                            "用法: /fork <轮次号>（先输入 /turns 查看可用轮次）"
                                                .to_string(),
                                        ));
                                        state.auto_scroll = true;
                                    }
                                }
                            }
                            _ => {
                                state.turn_counter += 1;
                                let cancel = CancellationToken::new();
                                cancel_queue.push_back(cancel.clone());
                                state.pending_tasks += 1;
                                if !was_running {
                                    state.activity =
                                        Some(("等待模型响应…".to_string(), Instant::now()));
                                    state.entries.push(TranscriptEntry::User(trimmed.clone()));
                                } else if interrupt_now {
                                    state.entries.push(TranscriptEntry::User(trimmed.clone()));
                                }
                                state.auto_scroll = true;
                                let _ = task_tx.send(WorkerTask::Prompt {
                                    turn_id: state.turn_counter,
                                    prompt: trimmed,
                                    cancel,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    };

    disable_raw_mode()?;
    let _ = set_mouse_capture(terminal.backend_mut(), false);
    execute!(
        terminal.backend_mut(),
        DisableBracketedPaste,
        LeaveAlternateScreen
    )?;
    terminal.show_cursor()?;
    res
}

/// 统一开关终端鼠标捕获：兼顾 Win32 Console API 与 VT ANSI 控制序列（禁用 `?1007l` 防止滚轮被转成上下箭头）。
fn set_mouse_capture<W: std::io::Write>(w: &mut W, enabled: bool) -> std::io::Result<()> {
    if enabled {
        execute!(w, EnableMouseCapture)?;
        // ?1007l 禁用滚轮→上下箭头转换；?1000h+?1002h+?1006h 启用点击/拖拽/滚轮 SGR 事件
        w.write_all(b"\x1b[?1007l\x1b[?1000h\x1b[?1002h\x1b[?1006h")?;
    } else {
        w.write_all(b"\x1b[?1006l\x1b[?1002l\x1b[?1000l")?;
        execute!(w, DisableMouseCapture)?;
    }
    w.flush()
}

fn draw_ui(frame: &mut ratatui::Frame<'_>, state: &mut TuiState) {
    let slash_matches = if state.pending_approval.is_none() && state.pending_question.is_none() {
        match_slash_commands(state.input.text())
    } else {
        Vec::new()
    };
    let slash_height = if slash_matches.is_empty() {
        0
    } else {
        (slash_matches.len().min(7) as u16) + 2
    };
    let bottom_height = if let Some(q) = &state.pending_question {
        (q.options.len() as u16 + 5).clamp(7, 13)
    } else if let Some(approval) = &state.pending_approval {
        let diff_lines = approval.summary.lines().count().min(8);
        (diff_lines as u16 + 4).clamp(6, 12)
    } else {
        (state.input.line_count() as u16 + 2).clamp(3, 8)
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(slash_height),
            Constraint::Length(bottom_height),
        ])
        .split(frame.area());

    let ctx_tokens = state.last_usage.prompt_tokens as usize;
    let max_ctx = state.context_window.max(1);
    let ctx_pct = ((ctx_tokens * 100) / max_ctx).min(999);
    let ctx_color = if ctx_pct >= 80 {
        Color::Red
    } else if ctx_pct >= 65 {
        Color::Yellow
    } else {
        Color::Green
    };

    let total_prompt = state.last_usage.prompt_tokens.max(1);
    let cache_pct = (state.last_usage.cache_hit_tokens * 100) / total_prompt;
    let tps = state.current_tok_per_sec();
    let tps_text = if tps > 0.05 {
        format!("{tps:.1} tok/s")
    } else {
        "-- tok/s".to_string()
    };

    let mode_color = match state.permission_mode {
        PermissionMode::Yolo => Color::Yellow,
        PermissionMode::Auto => Color::Green,
        PermissionMode::Plan => Color::Magenta,
        PermissionMode::Ask => Color::Cyan,
    };

    let header_line = Line::from(vec![
        Span::styled(
            format!(" {} ", state.model_id),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("│ ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("{} ", state.permission_mode.label()),
            Style::default().fg(mode_color).add_modifier(Modifier::BOLD),
        ),
        Span::styled("│ ", Style::default().fg(Color::DarkGray)),
        Span::styled("上下文 ", Style::default().fg(Color::Gray)),
        Span::styled(
            format!(
                "{}/{} ({ctx_pct}%) ",
                format_compact_tokens(ctx_tokens),
                format_compact_tokens(max_ctx)
            ),
            Style::default().fg(ctx_color).add_modifier(Modifier::BOLD),
        ),
        Span::styled("│ ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("{tps_text} "),
            Style::default().fg(Color::LightCyan),
        ),
        Span::styled("│ ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("缓存 {cache_pct}% "),
            Style::default().fg(Color::Gray),
        ),
        Span::styled("│ ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            state.workspace_name.clone(),
            Style::default().fg(Color::DarkGray),
        ),
    ]);
    let header =
        Paragraph::new(header_line).block(Block::default().title(" gcode ").borders(Borders::ALL));
    frame.render_widget(header, chunks[0]);

    let mut lines: Vec<Line<'_>> = Vec::new();
    // 与 `lines` 平行记录每行对应的点击目标（用于鼠标左键单击原地展开/折叠任意工具块或思考块）
    let mut line_targets: Vec<Option<ClickTarget>> = Vec::new();
    let entries_len = state.entries.len();
    let mut i = 0;
    while i < entries_len {
        match &state.entries[i] {
            TranscriptEntry::User(text) => {
                if !lines.is_empty() {
                    lines.push(Line::raw(""));
                    line_targets.push(None);
                }
                lines.push(Line::from(Span::styled(
                    format!("> {text}"),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )));
                line_targets.push(None);
                lines.push(Line::raw(""));
                line_targets.push(None);
                i += 1;
            }
            TranscriptEntry::Assistant(text) => {
                let mut md_lines = render_markdown_lines(text);
                if let Some(first) = md_lines.first_mut() {
                    first.spans.insert(
                        0,
                        Span::styled(
                            "● ",
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                    );
                }
                let added = md_lines.len();
                lines.extend(md_lines);
                line_targets.extend(std::iter::repeat_n(None, added));
                lines.push(Line::raw(""));
                line_targets.push(None);
                i += 1;
            }
            TranscriptEntry::SystemInfo(info) => {
                lines.push(Line::from(Span::styled(
                    info.clone(),
                    Style::default().fg(Color::Blue),
                )));
                line_targets.push(None);
                i += 1;
            }
            TranscriptEntry::CollapsiblePanel {
                title,
                lines: panel_lines,
                expanded,
            } => {
                if *expanded {
                    lines.push(Line::from(Span::styled(
                        format!("▾ {title}（单击折叠）"),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    )));
                    line_targets.push(Some(ClickTarget::Panel(i)));
                    for pl in panel_lines {
                        lines.push(Line::from(Span::styled(
                            pl.clone(),
                            Style::default().fg(Color::Blue),
                        )));
                        line_targets.push(Some(ClickTarget::Panel(i)));
                    }
                } else {
                    lines.push(Line::from(Span::styled(
                        format!("▸ {title}（已折叠 {} 项，单击展开）", panel_lines.len()),
                        Style::default().fg(Color::DarkGray),
                    )));
                    line_targets.push(Some(ClickTarget::Panel(i)));
                }
                lines.push(Line::raw(""));
                line_targets.push(None);
                i += 1;
            }
            TranscriptEntry::Thinking(_) | TranscriptEntry::ToolResult { .. } => {
                // 收集一段连续的执行轨迹（Thinking + ToolResult）做统一视觉分组与独立点击折叠
                let start = i;
                while i < entries_len
                    && matches!(
                        state.entries[i],
                        TranscriptEntry::Thinking(_) | TranscriptEntry::ToolResult { .. }
                    )
                {
                    i += 1;
                }
                let group = &state.entries[start..i];
                let group_show_thinking =
                    state.show_thinking ^ state.toggled_thinking_groups.contains(&start);
                let group_show_tools =
                    state.show_tools ^ state.toggled_tool_groups.contains(&start);
                render_execution_group(
                    start,
                    group,
                    group_show_thinking,
                    group_show_tools,
                    &mut lines,
                    &mut line_targets,
                );
                lines.push(Line::raw(""));
                line_targets.push(None);
            }
        }
    }

    if state.is_running() {
        const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let frame_ch = SPINNER[state.spinner_tick % SPINNER.len()];
        let (desc, elapsed_secs) = match &state.activity {
            Some((label, started)) => (label.as_str(), started.elapsed().as_secs()),
            None => ("正在处理中…", 0),
        };
        let queued = state.pending_tasks.saturating_sub(1);
        let queue_hint = if queued > 0 {
            format!(" | 队列待执行: {queued} 条")
        } else {
            String::new()
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!("{frame_ch} {desc} "),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("({elapsed_secs}s{queue_hint})"),
                Style::default().fg(Color::DarkGray),
            ),
        ]));
        for (idx, q) in state.queued_inputs.iter().enumerate() {
            let one_line = q.lines().next().unwrap_or(q);
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  ⏳ 排队 #{}: ", idx + 1),
                    Style::default().fg(Color::Cyan),
                ),
                Span::styled(
                    truncate_chars(one_line, 72),
                    Style::default().fg(Color::Gray),
                ),
            ]));
        }
    }

    let view_height = chunks[1].height.saturating_sub(2);
    let inner_width = chunks[1].width.saturating_sub(2).max(1) as usize;
    // 自行按精确终端字符宽度预折行（保留 Span 样式并正确处理 \n），
    // 使 visual_lines 与屏幕行号 1:1 严格对齐，彻底消除中英混排折行导致的点击坐标偏移与底行裁切。
    let (visual_lines, visual_targets) = wrap_lines_with_targets(lines, &line_targets, inner_width);
    let total_visual_lines = visual_lines.len();
    let max_scroll = (total_visual_lines.min(u16::MAX as usize) as u16).saturating_sub(view_height);

    if state.auto_scroll {
        state.scroll_offset = max_scroll;
    } else {
        state.scroll_offset = state.scroll_offset.min(max_scroll);
    }

    state.transcript_inner = Rect {
        x: chunks[1].x + 1,
        y: chunks[1].y + 1,
        width: chunks[1].width.saturating_sub(2),
        height: chunks[1].height.saturating_sub(2),
    };

    // 直接将当前视口内每一行屏幕 Y 坐标与 visual_targets 1:1 绑定，0 像素误差
    state.clickable_rows.clear();
    let scroll_top = state.scroll_offset as usize;
    for row in 0..(view_height as usize) {
        if let Some(Some(target)) = visual_targets.get(scroll_top + row) {
            state
                .clickable_rows
                .insert(state.transcript_inner.y + row as u16, *target);
        }
    }

    let active_toast = state
        .toast
        .as_ref()
        .filter(|(_, ts)| ts.elapsed() < Duration::from_millis(2500))
        .map(|(msg, _)| msg.as_str());
    let transcript_title = match active_toast {
        Some(msg) => format!(" 对话轨迹 │ {msg} "),
        None => " 对话轨迹 ".to_string(),
    };

    let transcript = Paragraph::new(visual_lines)
        .block(
            Block::default()
                .title(transcript_title)
                .borders(Borders::ALL),
        )
        .scroll((state.scroll_offset, 0));
    frame.render_widget(transcript, chunks[1]);

    // 保存未加选区高亮前的纯净帧缓冲区，供鼠标松开时提取选中文字
    state.last_frame_buf = Some(frame.buffer_mut().clone());

    // 实时高亮鼠标左键拖拽选区
    if let Some((start, end)) = state.selection
        && start != end
    {
        highlight_selection(frame.buffer_mut(), state.transcript_inner, start, end);
    }

    // 输入 `/` 时弹出斜杠命令自动补全提示面板
    if !slash_matches.is_empty() && chunks[2].height >= 3 {
        let selected = state.slash_selected.min(slash_matches.len() - 1);
        let max_visible = (chunks[2].height.saturating_sub(2)) as usize;
        let scroll_start = selected.saturating_sub(max_visible.saturating_sub(1));
        let menu_lines: Vec<Line<'_>> = slash_matches
            .iter()
            .enumerate()
            .skip(scroll_start)
            .take(max_visible)
            .map(|(idx, c)| {
                let is_sel = idx == selected;
                let cmd_col = if c.args_hint.is_empty() {
                    format!("  {:<22}", c.cmd)
                } else {
                    format!("  {:<22}", format!("{} {}", c.cmd, c.args_hint))
                };
                if is_sel {
                    Line::from(vec![
                        Span::styled(
                            cmd_col,
                            Style::default()
                                .fg(Color::White)
                                .bg(Color::Blue)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(" {} ", c.desc),
                            Style::default().fg(Color::White).bg(Color::Blue),
                        ),
                    ])
                } else {
                    Line::from(vec![
                        Span::styled(cmd_col, Style::default().fg(Color::Cyan)),
                        Span::styled(format!(" {}", c.desc), Style::default().fg(Color::Gray)),
                    ])
                }
            })
            .collect();

        let menu = Paragraph::new(menu_lines).block(
            Block::default()
                .title(" 命令补全 (↑↓ 选择 / Tab 补全 / Enter 执行) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        );
        frame.render_widget(menu, chunks[2]);
    }

    let bottom_area = chunks[3];
    if let Some(q) = &state.pending_question {
        let mut q_lines = vec![
            Line::from(Span::styled(
                format!(" {}", q.question),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::raw(""),
        ];
        for (idx, opt) in q.options.iter().enumerate() {
            let is_sel = idx == q.selected;
            let prefix = format!("  [{}] ", idx + 1);
            if is_sel {
                q_lines.push(Line::from(Span::styled(
                    format!("{prefix}{opt} "),
                    Style::default()
                        .fg(Color::White)
                        .bg(Color::Blue)
                        .add_modifier(Modifier::BOLD),
                )));
            } else {
                q_lines.push(Line::from(vec![
                    Span::styled(prefix, Style::default().fg(Color::Cyan)),
                    Span::raw(opt.clone()),
                ]));
            }
        }
        q_lines.push(Line::from(Span::styled(
            "  (按数字键 1-6 或 ↑/↓ + Enter 选择，Esc 取消)",
            Style::default().fg(Color::DarkGray),
        )));
        let panel = Paragraph::new(q_lines)
            .block(
                Block::default()
                    .title(" 请选择方案 (ask_user) ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Cyan)),
            )
            .wrap(Wrap { trim: false });
        frame.render_widget(panel, bottom_area);
    } else if let Some(approval) = &state.pending_approval {
        let max_diff = bottom_height.saturating_sub(4) as usize;
        let mut panel_lines = render_diff_lines(&approval.summary, max_diff.max(2));
        panel_lines.push(Line::raw(""));
        panel_lines.push(Line::from(vec![
            Span::styled(
                " [Y / Enter] ",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("允许本次   "),
            Span::styled(
                "[A] ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!("记住并始终允许 `{}`   ", approval.tool_name)),
            Span::styled(
                "[N / Esc] ",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::raw("拒绝"),
        ]));

        let panel = Paragraph::new(panel_lines)
            .block(
                Block::default()
                    .title(format!(" 权限确认: {} ", approval.tool_name))
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Yellow)),
            )
            .wrap(Wrap { trim: false });
        frame.render_widget(panel, bottom_area);
    } else {
        let input_title = if state.is_running() {
            " 运行中 (Enter 排队 | Ctrl+Enter 打断) "
        } else {
            " 输入 (/ 命令) "
        };
        let (cursor_row, cursor_col) = state.input.cursor_line_and_col();
        let inner_rows = bottom_area.height.saturating_sub(2).max(1);
        let input_scroll_y = cursor_row.saturating_sub(inner_rows.saturating_sub(1));

        let display_lines: Vec<Line<'_>> = state
            .input
            .text()
            .split('\n')
            .enumerate()
            .map(|(idx, line)| {
                let prefix = if idx == 0 { "> " } else { "  " };
                Line::raw(format!("{prefix}{line}"))
            })
            .collect();
        let input = Paragraph::new(display_lines)
            .block(Block::default().title(input_title).borders(Borders::ALL))
            .scroll((input_scroll_y, 0));
        frame.render_widget(input, bottom_area);

        // 将终端硬件光标精准定位到多行输入中的当前编辑位置（+1 左边框，+2 "> "/"  " 前缀）
        let max_x = bottom_area.x + bottom_area.width.saturating_sub(2);
        let max_y = bottom_area.y + bottom_area.height.saturating_sub(2);
        let cursor_x = (bottom_area.x + 3 + cursor_col).min(max_x);
        let cursor_y = (bottom_area.y + 1 + cursor_row.saturating_sub(input_scroll_y)).min(max_y);
        frame.set_cursor_position((cursor_x, cursor_y));
    }
}

fn format_compact_tokens(tokens: usize) -> String {
    if tokens >= 1000 {
        format!("{:.1}k", tokens as f64 / 1000.0)
    } else {
        tokens.to_string()
    }
}

/// 将逻辑行按终端显示宽度精确预折行（保留每个 Span 的样式，正确处理 `\n` 与宽字符），
/// 同步产出与每条视觉行 1:1 对应的点击目标，彻底消除 Ratatui 内部折行造成的坐标偏移。
fn wrap_lines_with_targets(
    lines: Vec<Line<'static>>,
    targets: &[Option<ClickTarget>],
    max_width: usize,
) -> (Vec<Line<'static>>, Vec<Option<ClickTarget>>) {
    let max_width = max_width.max(1);
    let mut out_lines: Vec<Line<'static>> = Vec::with_capacity(lines.len());
    let mut out_targets: Vec<Option<ClickTarget>> = Vec::with_capacity(lines.len());
    let mut utf8_buf = [0u8; 4];

    for (idx, line) in lines.into_iter().enumerate() {
        let target = targets.get(idx).copied().flatten();
        if line.spans.is_empty() {
            out_lines.push(Line::raw(""));
            out_targets.push(target);
            continue;
        }

        let mut cur_spans: Vec<Span<'static>> = Vec::new();
        let mut cur_w = 0usize;

        for span in line.spans {
            let style = span.style;
            let mut seg = String::new();
            for ch in span.content.chars() {
                if ch == '\r' {
                    continue;
                }
                if ch == '\n' {
                    if !seg.is_empty() {
                        cur_spans.push(Span::styled(std::mem::take(&mut seg), style));
                    }
                    out_lines.push(Line::from(std::mem::take(&mut cur_spans)));
                    out_targets.push(target);
                    cur_w = 0;
                    continue;
                }
                let s: &str = ch.encode_utf8(&mut utf8_buf);
                let w = Span::raw(s).width();
                if cur_w > 0 && cur_w + w > max_width {
                    if !seg.is_empty() {
                        cur_spans.push(Span::styled(std::mem::take(&mut seg), style));
                    }
                    out_lines.push(Line::from(std::mem::take(&mut cur_spans)));
                    out_targets.push(target);
                    cur_w = 0;
                }
                seg.push(ch);
                cur_w += w;
            }
            if !seg.is_empty() {
                cur_spans.push(Span::styled(seg, style));
            }
        }

        out_lines.push(Line::from(cur_spans));
        out_targets.push(target);
    }

    (out_lines, out_targets)
}

/// 将 `ToolCall` 参数格式化为简洁可读的单行动作摘要（如 shell 命令、文件路径、搜索词）。
fn summarize_tool_call(tc: &ToolCall) -> String {
    match tc.name.as_str() {
        "shell" => tc
            .arguments
            .get("command")
            .and_then(|v| v.as_str())
            .map(|c| {
                let one_line = c.lines().next().unwrap_or(c).trim();
                truncate_chars(one_line, 72)
            })
            .unwrap_or_default(),
        "read_file" => {
            let path = tc
                .arguments
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            match (
                tc.arguments.get("start_line").and_then(|v| v.as_u64()),
                tc.arguments.get("limit").and_then(|v| v.as_u64()),
            ) {
                (Some(s), Some(l)) => format!("{path}:{s}-{}", s + l.saturating_sub(1)),
                (Some(s), None) => format!("{path}:{s}+"),
                _ => path.to_string(),
            }
        }
        "edit_file" | "write_file" | "list_dir" => tc
            .arguments
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or(".")
            .to_string(),
        "web_fetch" => tc
            .arguments
            .get("url")
            .and_then(|v| v.as_str())
            .map(|u| truncate_chars(u, 64))
            .unwrap_or_default(),
        "bg_task" => {
            let act = tc
                .arguments
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list");
            let tid = tc
                .arguments
                .get("task_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if tid.is_empty() {
                act.to_string()
            } else {
                format!("{act} {tid}")
            }
        }
        "grep" => {
            let pat = tc
                .arguments
                .get("pattern")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            format!("\"{}\"", truncate_chars(pat, 48))
        }
        "glob" => tc
            .arguments
            .get("pattern")
            .and_then(|v| v.as_str())
            .unwrap_or("*")
            .to_string(),
        "spawn_agent" => tc
            .arguments
            .get("task")
            .and_then(|v| v.as_str())
            .map(|t| truncate_chars(t, 60))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// 渲染一段连续的思考与工具执行轨迹：
/// - 支持鼠标左键单击任意工具行或思考行，原地展开/折叠该块（展开时显示全部条目与输出正文）；
/// - 默认智能折叠：超过 3 项工具调用时始终展示最近 3 项，仅折叠前面多余的条目。
fn render_execution_group(
    group_start_idx: usize,
    group: &[TranscriptEntry],
    show_thinking: bool,
    show_tools: bool,
    lines: &mut Vec<Line<'static>>,
    targets: &mut Vec<Option<ClickTarget>>,
) {
    let mut tool_items: Vec<(&str, Option<&str>, &str, bool)> = Vec::new();
    let mut total_thinking_chars = 0usize;

    for entry in group {
        match entry {
            TranscriptEntry::Thinking(t) => total_thinking_chars += t.chars().count(),
            TranscriptEntry::ToolResult {
                name,
                action,
                output,
                is_error,
            } => tool_items.push((name.as_str(), action.as_deref(), output.as_str(), *is_error)),
            _ => {}
        }
    }

    // 思考过程块（单击可独立展开/折叠）
    if total_thinking_chars > 0 {
        if show_thinking {
            lines.push(Line::from(Span::styled(
                "  ▾ 思考过程（单击收起）:",
                Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC),
            )));
            targets.push(Some(ClickTarget::ThinkingGroup(group_start_idx)));
            for entry in group {
                if let TranscriptEntry::Thinking(text) = entry {
                    for l in text.lines() {
                        lines.push(Line::from(Span::styled(
                            format!("  │ {l}"),
                            Style::default().fg(Color::DarkGray),
                        )));
                        targets.push(Some(ClickTarget::ThinkingGroup(group_start_idx)));
                    }
                }
            }
        } else if tool_items.is_empty() || show_tools || tool_items.len() <= 3 {
            lines.push(Line::from(Span::styled(
                format!("  ▸ 思考过程已折叠 ({total_thinking_chars} 字) — 单击或按 Tab 展开"),
                Style::default().fg(Color::DarkGray),
            )));
            targets.push(Some(ClickTarget::ThinkingGroup(group_start_idx)));
        }
    }

    if tool_items.is_empty() {
        return;
    }

    // 情况 1：该工具块处于展开态（单击任意工具行可收起），展示全部工具项与前 15 行输出正文
    if show_tools {
        lines.push(Line::from(Span::styled(
            format!("  ▾ 工具调用明细（共 {} 项，单击收起）", tool_items.len()),
            Style::default().fg(Color::Cyan),
        )));
        targets.push(Some(ClickTarget::ToolGroup(group_start_idx)));
        for &(name, action, output, is_error) in &tool_items {
            let before = lines.len();
            render_single_tool_line(name, action, output, is_error, true, lines);
            targets.extend(std::iter::repeat_n(
                Some(ClickTarget::ToolGroup(group_start_idx)),
                lines.len() - before,
            ));
        }
        return;
    }

    // 情况 2：折叠态——超过 3 项时折叠前面多余项，保留显示最近 3 项；单击任意行即可原地展开输出详情
    let split = tool_items.len().saturating_sub(3);
    let (collapsed_slice, visible_tail) = (&tool_items[..split], &tool_items[split..]);

    if !collapsed_slice.is_empty() {
        let summary = format_tool_group_summary(collapsed_slice, total_thinking_chars);
        lines.push(Line::from(Span::styled(
            format!(
                "  ▸ 已折叠前面 {summary}（共 {} 项）— 单击展开全部",
                tool_items.len()
            ),
            Style::default().fg(Color::DarkGray),
        )));
        targets.push(Some(ClickTarget::ToolGroup(group_start_idx)));
    } else {
        lines.push(Line::from(Span::styled(
            format!(
                "  ▸ 工具调用（共 {} 项）— 单击展开输出详情",
                tool_items.len()
            ),
            Style::default().fg(Color::DarkGray),
        )));
        targets.push(Some(ClickTarget::ToolGroup(group_start_idx)));
    }

    for &(name, action, output, is_error) in visible_tail {
        let before = lines.len();
        render_single_tool_line(name, action, output, is_error, false, lines);
        targets.extend(std::iter::repeat_n(
            Some(ClickTarget::ToolGroup(group_start_idx)),
            lines.len() - before,
        ));
    }
}

fn format_tool_group_summary(
    items: &[(&str, Option<&str>, &str, bool)],
    thinking_chars: usize,
) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut errors = 0usize;
    for &(name, _, _, is_err) in items {
        *counts.entry(name).or_insert(0) += 1;
        if is_err {
            errors += 1;
        }
    }
    let breakdown: Vec<String> = counts
        .into_iter()
        .map(|(k, v)| format!("{k}×{v}"))
        .collect();
    let err_part = if errors > 0 {
        format!(" | {errors} 项失败")
    } else {
        String::new()
    };
    let think_part = if thinking_chars > 0 {
        format!("，思考 {thinking_chars} 字")
    } else {
        String::new()
    };
    format!(
        "已执行 {} 项工具（{}{err_part}）{think_part}",
        items.len(),
        breakdown.join(", ")
    )
}

fn render_single_tool_line(
    name: &str,
    action: Option<&str>,
    output: &str,
    is_error: bool,
    show_output: bool,
    lines: &mut Vec<Line<'static>>,
) {
    let (mark, color) = if is_error {
        ("✗", Color::Red)
    } else {
        ("✓", Color::Green)
    };
    let detail = match (name, action) {
        ("shell", Some(cmd)) if !cmd.is_empty() => {
            let exit_tag = output.lines().next().unwrap_or("");
            format!("{cmd}  {exit_tag}")
        }
        (_, Some(act)) if !act.is_empty() => {
            let first = output.lines().next().unwrap_or("");
            if name == "edit_file" || name == "write_file" {
                truncate_chars(first, 80)
            } else {
                act.to_string()
            }
        }
        _ => truncate_chars(output.lines().next().unwrap_or("(空)"), 80),
    };

    lines.push(Line::from(vec![
        Span::styled("  │ ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("{mark} {:<10} ", name),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(detail, Style::default().fg(Color::Gray)),
    ]));

    if show_output {
        // 展开态下展示工具实际输出正文（最多前 15 行，超出提示剩余行数）
        let out_lines: Vec<&str> = output.lines().collect();
        let max_preview = 15usize;
        let text_color = if is_error {
            Color::Red
        } else {
            Color::DarkGray
        };
        for l in out_lines.iter().take(max_preview) {
            lines.push(Line::from(vec![
                Span::styled("  │   ", Style::default().fg(Color::DarkGray)),
                Span::styled(truncate_chars(l, 120), Style::default().fg(text_color)),
            ]));
        }
        if out_lines.len() > max_preview {
            lines.push(Line::from(Span::styled(
                format!(
                    "  │   …（共 {} 行，其余 {} 行已省略）",
                    out_lines.len(),
                    out_lines.len() - max_preview
                ),
                Style::default().fg(Color::DarkGray),
            )));
        }
        return;
    }

    // 折叠态下，工具失败时在下一行以暗红缩进展示首行真实错误内容，避免只看到 [exit_code: 1]
    if is_error {
        let err_snippet = output
            .lines()
            .skip_while(|l| l.trim().is_empty() || l.starts_with("[exit_code:"))
            .find(|l| !l.trim().is_empty())
            .map(|l| truncate_chars(l.trim(), 90));
        if let Some(snippet) = err_snippet {
            lines.push(Line::from(vec![
                Span::styled("  │   ↳ ", Style::default().fg(Color::DarkGray)),
                Span::styled(snippet, Style::default().fg(Color::Red)),
            ]));
        }
    }
}

/// 将当前界面对话与工具轨迹导出为纯文本，供 `/copy all` 一键复制。
fn render_plain_transcript(entries: &[TranscriptEntry]) -> String {
    let mut out = Vec::new();
    for entry in entries {
        match entry {
            TranscriptEntry::User(s) => out.push(format!("> {s}")),
            TranscriptEntry::Assistant(s) => out.push(s.clone()),
            TranscriptEntry::ToolResult {
                name,
                action,
                output,
                is_error,
            } => {
                let mark = if *is_error { "✗" } else { "✓" };
                let detail = action
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| output.lines().next().unwrap_or("(空)"));
                out.push(format!("[{mark} {name}] {detail}"));
            }
            TranscriptEntry::Thinking(_)
            | TranscriptEntry::SystemInfo(_)
            | TranscriptEntry::CollapsiblePanel { .. } => {}
        }
    }
    out.join("\n\n")
}

/// 跨平台将文本写入系统剪贴板（Windows 使用 `clip`，macOS 使用 `pbcopy`，Linux 使用 `xclip`）。
fn copy_to_clipboard(text: &str) -> Result<()> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("powershell");
        c.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::InputEncoding = [System.Text.Encoding]::UTF8; [Console]::In.ReadToEnd() | Set-Clipboard",
        ]);
        c
    } else if cfg!(target_os = "macos") {
        Command::new("pbcopy")
    } else {
        let mut c = Command::new("xclip");
        c.args(["-selection", "clipboard"]);
        c
    };

    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes())?;
    }
    let status = child.wait()?;
    if !status.success() {
        anyhow::bail!("剪贴板命令退出码: {status}");
    }
    Ok(())
}

/// 跨平台从系统剪贴板读取 UTF-8 文本，供 `Ctrl+V` 无损粘贴多行内容。
fn paste_from_clipboard() -> Result<String> {
    use std::process::Command;

    let out = if cfg!(windows) {
        Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Get-Clipboard -Raw",
            ])
            .output()?
    } else if cfg!(target_os = "macos") {
        Command::new("pbpaste").output()?
    } else {
        Command::new("xclip")
            .args(["-o", "-selection", "clipboard"])
            .output()?
    };

    if !out.status.success() {
        anyhow::bail!("读取剪贴板失败: {}", out.status);
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn point_in_rect(x: u16, y: u16, r: Rect) -> bool {
    r.width > 0 && r.height > 0 && x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

fn clamp_x(x: u16, r: Rect) -> u16 {
    if r.width == 0 {
        r.x
    } else {
        x.clamp(r.x, r.x + r.width - 1)
    }
}

fn clamp_y(y: u16, r: Rect) -> u16 {
    if r.height == 0 {
        r.y
    } else {
        y.clamp(r.y, r.y + r.height - 1)
    }
}

fn normalize_selection(a: (u16, u16), b: (u16, u16)) -> ((u16, u16), (u16, u16)) {
    if a.1 < b.1 || (a.1 == b.1 && a.0 <= b.0) {
        (a, b)
    } else {
        (b, a)
    }
}

fn highlight_selection(
    buf: &mut ratatui::buffer::Buffer,
    area: Rect,
    a: (u16, u16),
    b: (u16, u16),
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let ((sx, sy), (ex, ey)) = normalize_selection(a, b);
    let y_min = sy.max(area.y);
    let y_max = ey.min(area.y + area.height - 1);
    for y in y_min..=y_max {
        let x_start = if y == sy { sx.max(area.x) } else { area.x };
        let x_end = if y == ey {
            ex.min(area.x + area.width - 1)
        } else {
            area.x + area.width - 1
        };
        for x in x_start..=x_end {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_bg(Color::Blue).set_fg(Color::White);
            }
        }
    }
}

fn extract_selected_text(
    buf: &ratatui::buffer::Buffer,
    area: Rect,
    a: (u16, u16),
    b: (u16, u16),
) -> String {
    if area.width == 0 || area.height == 0 {
        return String::new();
    }
    let ((sx, sy), (ex, ey)) = normalize_selection(a, b);
    let y_min = sy.max(area.y);
    let y_max = ey.min(area.y + area.height - 1);
    let mut lines = Vec::new();
    for y in y_min..=y_max {
        let x_start = if y == sy { sx.max(area.x) } else { area.x };
        let x_end = if y == ey {
            ex.min(area.x + area.width - 1)
        } else {
            area.x + area.width - 1
        };
        let mut row_str = String::new();
        let mut x = x_start;
        while x <= x_end {
            if let Some(cell) = buf.cell((x, y)) {
                let sym = cell.symbol();
                if !sym.is_empty() {
                    row_str.push_str(sym);
                    let w = Line::raw(sym).width().max(1) as u16;
                    x = x.saturating_add(w);
                    continue;
                }
            }
            x += 1;
        }
        lines.push(row_str.trim_end().to_string());
    }
    lines.join("\n")
}

fn toggle_click_target_at(state: &mut TuiState, row: u16) -> bool {
    if let Some(&target) = state.clickable_rows.get(&row) {
        // 锚定当前视口不自动跳底，防止展开工具明细后被 auto_scroll 瞬间顶飞出屏幕上方
        state.auto_scroll = false;
        let toast_msg = match target {
            ClickTarget::ToolGroup(idx) => {
                if !state.toggled_tool_groups.remove(&idx) {
                    state.toggled_tool_groups.insert(idx);
                }
                let expanded = state.show_tools ^ state.toggled_tool_groups.contains(&idx);
                if expanded {
                    "已展开该工具块"
                } else {
                    "已收起该工具块"
                }
            }
            ClickTarget::ThinkingGroup(idx) => {
                if !state.toggled_thinking_groups.remove(&idx) {
                    state.toggled_thinking_groups.insert(idx);
                }
                let expanded = state.show_thinking ^ state.toggled_thinking_groups.contains(&idx);
                if expanded {
                    "已展开思考过程"
                } else {
                    "已收起思考过程"
                }
            }
            ClickTarget::Panel(idx) => {
                if let Some(TranscriptEntry::CollapsiblePanel { expanded, .. }) =
                    state.entries.get_mut(idx)
                {
                    *expanded = !*expanded;
                    if *expanded {
                        "已展开清单"
                    } else {
                        "已折叠清单"
                    }
                } else {
                    ""
                }
            }
        };
        state.toast = Some((toast_msg.to_string(), Instant::now()));
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    fn render_buffer_lines(buf: &Buffer, area: Rect) -> Vec<String> {
        let mut out = Vec::new();
        for y in area.y..area.y + area.height {
            let mut row = String::new();
            let mut x = area.x;
            while x < area.x + area.width {
                if let Some(cell) = buf.cell((x, y)) {
                    let sym = cell.symbol();
                    if !sym.is_empty() {
                        row.push_str(sym);
                        let w = Line::raw(sym).width().max(1) as u16;
                        x = x.saturating_add(w);
                        continue;
                    }
                }
                x += 1;
            }
            out.push(row.trim_end().to_string());
        }
        out
    }

    fn make_test_state(entries: Vec<TranscriptEntry>) -> TuiState {
        TuiState {
            model_id: "glm-5.4".to_string(),
            workspace_name: "gcode_test".to_string(),
            context_window: 200_000,
            entries,
            input: InputState::default(),
            slash_selected: 0,
            pending_tasks: 0,
            queued_inputs: VecDeque::new(),
            activity: None,
            stream_started: None,
            stream_est_tokens: 0,
            last_tok_per_sec: 0.0,
            spinner_tick: 0,
            last_tick: Instant::now(),
            show_thinking: false,
            show_tools: false,
            toggled_tool_groups: HashSet::new(),
            toggled_thinking_groups: HashSet::new(),
            clickable_rows: HashMap::new(),
            call_actions: HashMap::new(),
            scroll_offset: 0,
            auto_scroll: true,
            last_usage: TokenUsage::default(),
            pending_approval: None,
            pending_question: None,
            permission_mode: PermissionMode::Auto,
            mouse_capture: true,
            transcript_inner: Rect::default(),
            last_frame_buf: None,
            selection: None,
            toast: None,
            turn_counter: 1,
        }
    }

    #[test]
    fn click_toggles_tool_and_thinking_blocks_in_place() {
        // 构造真实复杂场景：多行用户输入 + 长中英混排历史 + 5 项工具 + 底部长篇回复（初始 auto_scroll = true）
        let long_reply = (1..=10)
            .map(|n| format!("第 {n} 条总结：已完成模块校验与回归检查。"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut state = make_test_state(vec![
            TranscriptEntry::User("第一行需求说明\n第二行补充：请检查全部文件与测试状态".to_string()),
            TranscriptEntry::Assistant(
                "收到，这是一段很长的中英文混排说明文字：we will inspect crates/gcode-tui/src/app.rs and verify mouse click coordinate alignment across wrapped CJK lines.".to_string(),
            ),
            TranscriptEntry::Thinking("先列出目录再读取关键文件。".to_string()),
            TranscriptEntry::ToolResult {
                name: "list_dir".to_string(),
                action: Some(".".to_string()),
                output: "Cargo.toml\nsrc/main.rs".to_string(),
                is_error: false,
            },
            TranscriptEntry::ToolResult {
                name: "read_file".to_string(),
                action: Some("Cargo.toml".to_string()),
                output: "[package]\nname = \"demo\"".to_string(),
                is_error: false,
            },
            TranscriptEntry::ToolResult {
                name: "grep".to_string(),
                action: Some("\"main\"".to_string()),
                output: "src/main.rs:1: fn main() {}".to_string(),
                is_error: false,
            },
            TranscriptEntry::ToolResult {
                name: "edit_file".to_string(),
                action: Some("src/main.rs".to_string()),
                output: "已更新 src/main.rs (+2 / -1 行)".to_string(),
                is_error: false,
            },
            TranscriptEntry::ToolResult {
                name: "shell".to_string(),
                action: Some("cargo test".to_string()),
                output: "[exit_code: 0]\ntest result: ok. 3 passed".to_string(),
                is_error: false,
            },
            TranscriptEntry::Assistant(long_reply),
        ]);

        let mut terminal = Terminal::new(TestBackend::new(80, 26)).unwrap();

        // 第 1 帧：默认折叠态且 auto_scroll = true 停在最底部
        terminal.draw(|f| draw_ui(f, &mut state)).unwrap();
        let frame1 = render_buffer_lines(terminal.backend().buffer(), state.transcript_inner);
        let text1 = frame1.join("\n");
        assert!(text1.contains("▸ 已折叠前面 已执行 2 项工具"));
        assert!(!text1.contains("▾ 工具调用明细"));

        // 单击屏幕上真实可见的 `▸ 已折叠前面` 行
        let collapsed_row_offset = frame1
            .iter()
            .position(|l| l.contains("▸ 已折叠前面"))
            .expect("应找到折叠汇总行");
        let click_y = state.transcript_inner.y + collapsed_row_offset as u16;
        assert!(toggle_click_target_at(&mut state, click_y));
        assert!(!state.auto_scroll, "点击后必须取消 auto_scroll 锚定视口");

        // 第 2 帧：点击后在当前视口原地立刻看到展开后的工具明细，不被底部长回复顶飞！
        terminal.draw(|f| draw_ui(f, &mut state)).unwrap();
        let frame2 = render_buffer_lines(terminal.backend().buffer(), state.transcript_inner);
        let text2 = frame2.join("\n");
        assert!(text2.contains("▾ 工具调用明细（共 5 项，单击收起）"));
        assert!(text2.contains("list_dir"));
        assert!(text2.contains("name = \"demo\""));

        // 再次单击展开标题行，验证原地收起
        let header_row_offset = frame2
            .iter()
            .position(|l| l.contains("▾ 工具调用明细"))
            .expect("应找到展开标题行");
        let click_y2 = state.transcript_inner.y + header_row_offset as u16;
        assert!(toggle_click_target_at(&mut state, click_y2));

        // 第 3 帧：再次点击后重新折叠
        terminal.draw(|f| draw_ui(f, &mut state)).unwrap();
        let frame3 = render_buffer_lines(terminal.backend().buffer(), state.transcript_inner);
        let text3 = frame3.join("\n");
        assert!(text3.contains("▸ 已折叠前面 已执行 2 项工具"));
        assert!(!text3.contains("▾ 工具调用明细"));
    }

    #[test]
    fn click_collapses_and_expands_tools_list_panel() {
        let mut state = make_test_state(vec![
            TranscriptEntry::Assistant("两个需要你先拍板的事".to_string()),
            TranscriptEntry::CollapsiblePanel {
                title: "当前已加载工具清单（共 13 个）".to_string(),
                lines: vec![
                    "  ask_user           提问".to_string(),
                    "  bg_task            后台任务".to_string(),
                    "  edit_file          编辑文件".to_string(),
                    "  read_file          读取文件".to_string(),
                    "  shell              执行命令".to_string(),
                ],
                expanded: true,
            },
        ]);

        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();

        // 第 1 帧：初始展开
        terminal.draw(|f| draw_ui(f, &mut state)).unwrap();
        let frame1 = render_buffer_lines(terminal.backend().buffer(), state.transcript_inner);
        assert!(
            frame1
                .iter()
                .any(|l| l.contains("▾ 当前已加载工具清单（共 13 个）（单击折叠）"))
        );
        assert!(frame1.iter().any(|l| l.contains("ask_user")));

        // 单击列表中的某一行（如 edit_file），验证立即折叠为 1 行
        let row_idx = frame1
            .iter()
            .position(|l| l.contains("edit_file"))
            .expect("应找到 edit_file 行");
        let click_y1 = state.transcript_inner.y + row_idx as u16;
        assert!(toggle_click_target_at(&mut state, click_y1));

        terminal.draw(|f| draw_ui(f, &mut state)).unwrap();
        let frame2 = render_buffer_lines(terminal.backend().buffer(), state.transcript_inner);
        assert!(
            frame2
                .iter()
                .any(|l| l.contains("▸ 当前已加载工具清单（共 13 个）（已折叠 5 项，单击展开）"))
        );
        assert!(!frame2.iter().any(|l| l.contains("ask_user")));

        // 再单击折叠行，验证重新展开
        let collapsed_idx = frame2
            .iter()
            .position(|l| l.contains("▸ 当前已加载工具清单"))
            .expect("应找到折叠标题行");
        let click_y2 = state.transcript_inner.y + collapsed_idx as u16;
        assert!(toggle_click_target_at(&mut state, click_y2));

        terminal.draw(|f| draw_ui(f, &mut state)).unwrap();
        let frame3 = render_buffer_lines(terminal.backend().buffer(), state.transcript_inner);
        assert!(frame3.iter().any(|l| l.contains("▾ 当前已加载工具清单")));
        assert!(frame3.iter().any(|l| l.contains("ask_user")));
    }

    #[test]
    fn extracts_selected_text_without_borders() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 4));
        buf.set_string(1, 1, "hello 世界", Style::default());
        buf.set_string(1, 2, "second line", Style::default());
        let area = Rect::new(1, 1, 18, 2);
        let text = extract_selected_text(&buf, area, (1, 1), (6, 2));
        assert_eq!(text, "hello 世界\nsecond");
    }

    #[test]
    fn matches_slash_commands_by_prefix_only() {
        assert_eq!(match_slash_commands("/").len(), SLASH_COMMANDS.len());
        let co = match_slash_commands("/co");
        assert_eq!(co.len(), 2);
        assert!(co.iter().any(|c| c.cmd == "/compact"));
        assert!(co.iter().any(|c| c.cmd == "/copy"));
        assert!(match_slash_commands("/mode auto").is_empty());
        assert!(match_slash_commands("hello").is_empty());
    }

    #[test]
    fn wrap_lines_preserves_newlines_and_click_targets() {
        let lines = vec![
            Line::raw("第一行\n第二行"),
            Line::raw("1234567890abcdefghij"),
        ];
        let targets = vec![None, Some(ClickTarget::ToolGroup(3))];
        let (wrapped, out_targets) = wrap_lines_with_targets(lines, &targets, 10);
        assert_eq!(wrapped.len(), 4);
        assert_eq!(
            out_targets,
            vec![
                None,
                None,
                Some(ClickTarget::ToolGroup(3)),
                Some(ClickTarget::ToolGroup(3)),
            ]
        );
    }
}
