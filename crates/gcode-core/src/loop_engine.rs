#[path = "turn_support.rs"]
mod turn_support;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use turn_support::*;

use anyhow::Result;
use futures::StreamExt;
use gcode_models::{
    ModelError, ModelProfile, ModelProvider, ModelRequest, ReasoningEffort, StreamChunk,
};
use gcode_protocol::{EventKind, FeedbackSignal, Message, Role, ServerNotification, TokenUsage};
use gcode_tools::{
    ToolContext, ToolRegistry, discover_skills, format_skills_prompt, format_with_hashlines,
    match_skills_for_turn, upsert_skill_with_audit,
};
use tokio::sync::{RwLock, mpsc};
use tokio_util::sync::CancellationToken;

use crate::ask_user::AskUserTool;
use crate::compaction::{
    CompactionReport, DEFAULT_AUTO_COMPACT_THRESHOLD, DEFAULT_CONTEXT_WINDOW,
    DEFAULT_KEEP_RECENT_TOOLS, DEFAULT_MAX_OLD_TOOL_CHARS, DEFAULT_MICRO_COMPACT_THRESHOLD,
    append_memory_markdown, build_compaction_prompt, estimate_messages_tokens,
    find_compaction_split, micro_compact_messages, parse_compaction_output,
    render_events_for_compaction,
};
use crate::event_store::EventStore;
use crate::governance::{
    ApprovalHandler, ApprovalOutcome, PermissionDecision, PermissionMode, PermissionPolicy,
    QuestionHandler,
};
use crate::hooks::{HookRunner, PreHookDecision};
use crate::mcp::McpManager;
use crate::memory::{
    MemoryScope, QuickMemoryAction, accept_memory_inbox, add_memory_entry,
    collect_recent_feedback_summary, compute_reflect_reminder, compute_workspace_model_stats,
    detect_user_correction, drop_memory_inbox, forget_memory_entries, format_memory_inbox,
    format_memory_overview, format_model_stats_report, load_base_workspace_memory,
    load_model_memory, load_user_memory, load_workspace_memory, mark_reflect_completed,
    match_situational_memories, parse_quick_memory_command, record_reflect_rejection,
    reflect_rejected_path, workspace_memory_path,
};
use crate::snapshot::{capture_tree_snapshot, restore_tree_snapshot_checked};
use crate::subagent::SpawnAgentTool;

/// 回滚/分叉操作的执行结果摘要。
#[derive(Debug, Clone)]
pub struct RollbackReport {
    pub target_turn_id: u64,
    pub restored_git_tree: Option<String>,
    pub message: String,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct RollbackCheckpoint {
    revision: u64,
    first_turn_seq: u64,
    tree: String,
}

/// `/handoff` 结构化交接结果。
#[derive(Debug, Clone)]
pub struct HandoffReport {
    pub new_session_id: String,
    pub summary: String,
}

/// 默认最大自动重试次数（针对 429 限流、5xx 过载、网络抖动）。
const DEFAULT_MAX_RETRIES: usize = 4;
/// 默认指数退避基数（毫秒）：2s -> 4s -> 8s -> 16s。
const DEFAULT_RETRY_BASE_MS: u64 = 2_000;
/// 单次退避等待上限（秒），避免异常大的 `Retry-After` 无限阻塞。
const MAX_RETRY_DELAY_SECS: u64 = 60;
/// 单个 Turn 默认最大推理步数：`0` 表示默认不设硬上限（改由软收敛提醒与精确死循环熔断兜底）；
/// 若用户在 `config.toml` 中显式配置了大于 0 的 `max_steps_per_turn`，则按该硬上限执行。
pub const DEFAULT_MAX_STEPS_PER_TURN: usize = 0;
/// 软收敛节奏提醒步数间隔（第 30、60、90... 步注入温和收敛提示，不中断正常长任务）。
const SOFT_CONVERGENCE_INTERVAL: u64 = 30;
/// 反复覆写同一临时文件的节奏提醒阈值（连续 5 次写同一路径时提醒合并探测脚本）。
const REPEATED_WRITE_NUDGE_THRESHOLD: usize = 5;
/// 连续重复调用相同工具与参数的告警阈值（注入确定性纠偏提示）。
const DOOM_LOOP_WARN_THRESHOLD: usize = 3;
/// 连续重复调用相同工具与参数的熔断阈值（强制终止本轮）。
const DOOM_LOOP_ABORT_THRESHOLD: usize = 5;
/// 输出触及长度上限（`finish_reason=length` / `max_tokens`）时的最大自动续写恢复次数。
const MAX_TRUNCATION_CONTINUES: usize = 2;

/// 无头单线程主循环，协调模型推理、工具调度与事件持久化。
pub struct AgentRuntime {
    pub workspace_root: PathBuf,
    pub provider: Arc<dyn ModelProvider>,
    pub profile: ModelProfile,
    pub tools: ToolRegistry,
    pub store: EventStore,
    pub policy: Arc<PermissionPolicy>,
    pub hooks: HookRunner,
    pub mcp_manager: McpManager,
    pub approval: Arc<dyn ApprovalHandler>,
    pub system_prompt: String,
    pub max_retries: usize,
    pub retry_base_ms: u64,
    pub max_steps_per_turn: usize,
    /// 可选：代码修改完成后的自动验证命令（显式配置于 config.toml 时启用）。
    pub verify_command: Option<String>,
    pub context_window: usize,
    pub micro_compact_threshold: usize,
    pub auto_compact_threshold: usize,
    /// 可实时热切换的模型思考深度（off / low / medium / high）。
    pub reasoning_effort: Arc<std::sync::RwLock<ReasoningEffort>>,
    active_cancel: Arc<RwLock<CancellationToken>>,
}

impl AgentRuntime {
    pub fn new(
        workspace_root: impl Into<PathBuf>,
        provider: Arc<dyn ModelProvider>,
        profile: ModelProfile,
        tools: ToolRegistry,
        store: EventStore,
        approval: Arc<dyn ApprovalHandler>,
        system_prompt: impl Into<String>,
    ) -> Self {
        let workspace_root = workspace_root.into();
        let hooks = HookRunner::load_from_workspace(&workspace_root);
        let policy = Arc::new(PermissionPolicy::load_for_workspace(&workspace_root));
        let cfg = gcode_models::load_gcode_config(&workspace_root);
        let max_steps_per_turn = cfg
            .max_steps_per_turn
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_MAX_STEPS_PER_TURN);
        let context_window = cfg
            .context_window
            .filter(|&v| v >= 8_000)
            .unwrap_or(DEFAULT_CONTEXT_WINDOW);
        let verify_command = crate::is_project_trusted(&workspace_root)
            .then_some(cfg.verify_command)
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            workspace_root,
            provider,
            profile,
            tools,
            store,
            policy,
            hooks,
            mcp_manager: McpManager::default(),
            approval,
            system_prompt: system_prompt.into(),
            max_retries: DEFAULT_MAX_RETRIES,
            retry_base_ms: DEFAULT_RETRY_BASE_MS,
            max_steps_per_turn,
            verify_command,
            context_window,
            micro_compact_threshold: DEFAULT_MICRO_COMPACT_THRESHOLD,
            auto_compact_threshold: DEFAULT_AUTO_COMPACT_THRESHOLD,
            reasoning_effort: Arc::new(std::sync::RwLock::new(ReasoningEffort::Auto)),
            active_cancel: Arc::new(RwLock::new(CancellationToken::new())),
        }
    }

    /// 按 `config.toml` 的 `[roles]` 解析指定角色（`main` / `planner` / `cheap` / `reader`）的模型与 Provider；
    /// 未配置或缺少凭证时自动回退至当前主模型。
    pub fn provider_for_role(&self, role: &str) -> (Arc<dyn ModelProvider>, ModelProfile) {
        if let Some(cfg) = gcode_models::resolve_role_profile(&self.workspace_root, role)
            && !cfg.api_key.trim().is_empty()
        {
            let prov = gcode_models::build_provider(&cfg);
            let prof = ModelProfile::for_model(cfg.family, &cfg.model_id);
            return (prov, prof);
        }
        (self.provider.clone(), self.profile.clone())
    }

    /// 启用 `spawn_agent` 隔离上下文子代理工具（优先采用 `roles.reader` 角色模型；子代理不递归开启）。
    pub fn enable_subagent_tool(&mut self) {
        let (sub_provider, sub_profile) = self.provider_for_role("reader");
        self.tools.register(Arc::new(SpawnAgentTool::new(
            sub_provider,
            sub_profile,
            self.policy.clone(),
            self.approval.clone(),
            self.active_cancel.clone(),
        )));
    }

    /// 启用 `ask_user` 结构化交互提问工具。
    pub fn enable_ask_user_tool(&mut self, handler: Arc<dyn QuestionHandler>) {
        self.tools.register(Arc::new(AskUserTool::new(handler)));
    }

    /// 连接工作区与全局 `.gcode/mcp.json` 中配置的全部 stdio MCP Server，并将其工具注册进工具表。
    pub async fn load_mcp_servers(&mut self) {
        self.mcp_manager.remove_from(&mut self.tools);
        self.mcp_manager = McpManager::default();
        if self.policy.mode() == PermissionMode::Plan {
            return;
        }
        let manager = McpManager::connect_from_workspace(&self.workspace_root).await;
        manager.register_into(&mut self.tools);
        self.mcp_manager = manager;
    }

    /// 应用最新的项目信任状态并替换已有的 MCP 连接。
    pub async fn refresh_project_trust(&mut self) {
        self.hooks = HookRunner::load_from_workspace(&self.workspace_root);
        self.verify_command = crate::is_project_trusted(&self.workspace_root)
            .then(|| gcode_models::load_gcode_config(&self.workspace_root).verify_command)
            .flatten()
            .map(|command| command.trim().to_owned())
            .filter(|command| !command.is_empty());
        self.load_mcp_servers().await;
    }

    /// 运行时热切换模型与 Provider（不重启进程、保留当前会话历史），并同步刷新子代理模型配置。
    pub fn switch_model(
        &mut self,
        config: &gcode_models::ProviderConfig,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) {
        self.provider = gcode_models::build_provider(config);
        self.profile = ModelProfile::for_model(config.family, &config.model_id);
        if self.tools.get("spawn_agent").is_some() {
            self.enable_subagent_tool();
        }
        let _ = tx.send(ServerNotification::ModelSwitched {
            model_id: self.profile.model_id.clone(),
        });
    }

    /// 运行时热切换到指定 `session_id` 的历史会话，并通知前端按活跃事件流重建视图。
    pub fn switch_session(
        &mut self,
        session_id: &str,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> Result<u64> {
        let path = gcode_protocol::workspace_sessions_dir(&self.workspace_root)
            .join(format!("{session_id}.jsonl"));
        if !path.exists() {
            anyhow::bail!("未找到会话 `{session_id}`，请先使用 `/sessions` 查看可用会话 ID");
        }
        self.store = EventStore::open_or_create(&path)?;
        let active = self.store.active_events();
        let last_turn = self.store.last_turn_id();
        let _ = tx.send(ServerNotification::SessionRebuilt { events: active });
        Ok(last_turn)
    }

    /// 执行单个用户 Turn，直到模型自然结束、出错或被 Abort Tree 令牌取消。
    pub async fn run_turn(
        &mut self,
        turn_id: u64,
        user_input: String,
        cancel: CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> Result<()> {
        self.run_turn_with_images(turn_id, user_input, Vec::new(), cancel, tx)
            .await
    }

    /// 执行单个用户 Turn（可附带本地图片附件列表），直到模型自然结束、出错或被 Abort Tree 令牌取消。
    pub async fn run_turn_with_images(
        &mut self,
        turn_id: u64,
        user_input: String,
        images: Vec<gcode_protocol::ImageAttachment>,
        cancel: CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> Result<()> {
        let initial_revision = self.rollback_revision();
        let previous_checkpoint =
            initial_revision.and_then(|revision| self.read_rollback_checkpoint(revision).ok());
        let result = self
            .run_turn_inner(turn_id, user_input, images, cancel, tx)
            .await;
        if let Some((revision, Some(start_tree))) = self.store.find_revertible_turn(turn_id)
            && Some(revision) != initial_revision
        {
            let first_turn_seq = previous_checkpoint
                .filter(|previous| previous.tree == start_tree)
                .map_or(revision, |previous| previous.first_turn_seq);
            let root = self.workspace_root.clone();
            let checkpoint = async {
                let tree = tokio::task::spawn_blocking(move || capture_tree_snapshot(&root))
                    .await??
                    .ok_or_else(|| anyhow::anyhow!("工作区已失去 Git 快照能力"))?;
                self.save_rollback_checkpoint(revision, first_turn_seq, &tree)
            }
            .await;
            if let Err(error) = checkpoint {
                let _ = tx.send(ServerNotification::StatusMessage {
                    message: format!(
                        "无法记录本轮回滚基线（本轮对话已完成，仅跳过回滚点）：{error:#}"
                    ),
                });
            }
        }
        result
    }

    async fn run_turn_inner(
        &mut self,
        turn_id: u64,
        user_input: String,
        images: Vec<gcode_protocol::ImageAttachment>,
        cancel: CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> Result<()> {
        {
            let mut guard = self.active_cancel.write().await;
            *guard = cancel.clone();
        }

        // 零摩擦本地快捷与自迭代指令拦截：
        // 不污染模型主对话历史（ignorable=true），同时在 UI 中以 Markdown 清晰回显结果。
        if let Some(action) = parse_quick_memory_command(&user_input) {
            let mutating = !matches!(
                action,
                QuickMemoryAction::ShowMemory
                    | QuickMemoryAction::ReviewInbox
                    | QuickMemoryAction::ShowModelStats
            );
            let reply = if self.policy.mode() == PermissionMode::Plan && mutating {
                "规划模式禁止修改记忆或技能。".to_owned()
            } else {
                match action {
                    QuickMemoryAction::Remember { scope, content } => {
                        match add_memory_entry(scope, &self.workspace_root, &content) {
                            Ok((id, path)) => {
                                let label = match scope {
                                    MemoryScope::User => "全局个人画像 (`USER.md`)",
                                    MemoryScope::Project => "项目长期记忆 (`MEMORY.md`)",
                                    MemoryScope::Model(_) => "分模型经验 (`models/*.md`)",
                                };
                                format!(
                                    "已记住到 {label}（条目 `[{id}]`，将在下次新建会话时自动注入前缀）：\n> {content}\n\n文件路径：`{}`",
                                    path.display()
                                )
                            }
                            Err(e) => format!("写入记忆失败：{e}"),
                        }
                    }
                    QuickMemoryAction::Forget { query } => {
                        match forget_memory_entries(&self.workspace_root, &query) {
                            Ok(0) => format!("未在全局或项目记忆中找到包含 `{query}` 的条目。"),
                            Ok(n) => format!(
                                "已删除 {n} 条匹配 `{query}` 的记忆条目（下次新建会话生效）。"
                            ),
                            Err(e) => format!("删除记忆失败：{e}"),
                        }
                    }
                    QuickMemoryAction::ShowMemory => format_memory_overview(&self.workspace_root),
                    QuickMemoryAction::ReviewInbox => format_memory_inbox(&self.workspace_root),
                    QuickMemoryAction::AcceptInbox { target } => {
                        match accept_memory_inbox(
                            &self.workspace_root,
                            &target,
                            self.profile.family,
                        ) {
                            Ok(0) => format!("未在候选收件箱中找到匹配 `{target}` 的条目。"),
                            Ok(n) => {
                                format!("已采纳并转正 {n} 条候选记忆（下次新建会话自动生效）。")
                            }
                            Err(e) => format!("采纳候选记忆失败：{e}"),
                        }
                    }
                    QuickMemoryAction::DropInbox { target } => {
                        match drop_memory_inbox(&self.workspace_root, &target) {
                            Ok(0) => format!("未在候选收件箱中找到匹配 `{target}` 的条目。"),
                            Ok(n) => format!("已丢弃 {n} 条候选记忆。"),
                            Err(e) => format!("丢弃候选记忆失败：{e}"),
                        }
                    }
                    QuickMemoryAction::TidyMemory => self.run_memory_tidy(&cancel, tx).await,
                    QuickMemoryAction::LearnSkill { name } => {
                        self.run_learn_skill(&name, &cancel, tx).await
                    }
                    QuickMemoryAction::Reflect => self.run_reflect(&cancel, tx).await,
                    QuickMemoryAction::ReflectReject { reason } => {
                        match record_reflect_rejection(&self.workspace_root, &reason) {
                            Ok(p) => format!(
                                "已将拒绝原因记录至 `{}`，后续 `/reflect` 将自动避开同类提案。",
                                p.display()
                            ),
                            Err(e) => format!("记录拒绝原因失败：{e}"),
                        }
                    }
                    QuickMemoryAction::ShowModelStats => {
                        match compute_workspace_model_stats(&self.workspace_root) {
                            Ok(stats) => format_model_stats_report(&stats),
                            Err(e) => format!("统计分模型数据失败：{e}"),
                        }
                    }
                }
            };
            let ev1 = self.store.append_ignorable(
                turn_id,
                None,
                EventKind::TurnStarted {
                    user_input,
                    git_tree_hash: None,
                    images: Vec::new(),
                },
            )?;
            let _ = tx.send(ServerNotification::EventAppended { event: ev1 });
            let ev2 = self.store.append_ignorable(
                turn_id,
                Some(1),
                EventKind::AssistantMessage {
                    content: reply,
                    reasoning_content: None,
                    anthropic_blocks: Vec::new(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    model_id: None,
                },
            )?;
            let _ = tx.send(ServerNotification::EventAppended { event: ev2 });
            let ev3 = self.store.append_ignorable(
                turn_id,
                Some(1),
                EventKind::TurnFinished { aborted: false },
            )?;
            let _ = tx.send(ServerNotification::EventAppended { event: ev3 });
            return Ok(());
        }
        let is_correction = detect_user_correction(&user_input);
        let correction_preview: String = user_input.chars().take(120).collect();
        let raw_user_input = user_input.clone();
        let git_tree_hash = if self.policy.mode() == PermissionMode::Plan {
            None
        } else {
            let root = self.workspace_root.clone();
            match tokio::task::spawn_blocking(move || capture_tree_snapshot(&root)).await {
                Ok(Ok(hash)) => hash,
                Ok(Err(error)) => {
                    let _ = tx.send(ServerNotification::StatusMessage {
                        message: format!("已跳过本轮 Git 回滚快照（不影响对话）：{error:#}"),
                    });
                    None
                }
                Err(error) => {
                    let _ = tx.send(ServerNotification::StatusMessage {
                        message: format!("已跳过本轮 Git 回滚快照（不影响对话）：{error}"),
                    });
                    None
                }
            }
        };
        if cancel.is_cancelled() {
            return Ok(());
        }
        let ev = self.store.append(
            turn_id,
            None,
            EventKind::TurnStarted {
                user_input,
                git_tree_hash,
                images,
            },
        )?;
        let _ = tx.send(ServerNotification::EventAppended { event: ev });

        let mut had_feedback_in_turn = false;
        if is_correction {
            had_feedback_in_turn = true;
            let fb = self.store.append(
                turn_id,
                None,
                EventKind::Feedback {
                    signal: FeedbackSignal::UserCorrection,
                    model_id: self.profile.model_id.clone(),
                    detail: correction_preview,
                },
            )?;
            let _ = tx.send(ServerNotification::EventAppended { event: fb });
        }

        // 确定性上下文装填：`@file` / `@diff` 展开 + Skill triggers/paths/斜杠命中 + SMR `[when:...]` 情境记忆尾部注入
        let cfg_now = gcode_models::load_gcode_config(&self.workspace_root);
        if self.hooks.is_project_runner() {
            self.hooks = HookRunner::load_from_workspace(&self.workspace_root);
        }
        let verify_command = cfg_now
            .verify_command
            .as_deref()
            .map(str::trim)
            .filter(|command| !command.is_empty())
            .or(self.verify_command.as_deref())
            .map(str::to_owned);
        let (at_context_blocks, referenced_paths) =
            expand_at_mentions(&self.workspace_root, &raw_user_input);
        let skills: Vec<_> = discover_skills(&self.workspace_root)
            .into_iter()
            .filter(|s| !cfg_now.disabled_skills.iter().any(|d| d == &s.name))
            .collect();
        let matched_skills = match_skills_for_turn(&skills, &raw_user_input, &referenced_paths);
        let matched_memories =
            match_situational_memories(&self.workspace_root, &raw_user_input, &referenced_paths);
        if !at_context_blocks.is_empty()
            || !matched_skills.is_empty()
            || !matched_memories.is_empty()
        {
            let mut tail_parts = Vec::new();
            if !at_context_blocks.is_empty() {
                tail_parts.push(at_context_blocks.join("\n\n"));
            }
            if !matched_memories.is_empty() {
                let _ = tx.send(ServerNotification::StatusMessage {
                    message: format!("已按当前情境激活 {} 条项目记忆", matched_memories.len()),
                });
                tail_parts.push(format!(
                    "[当前情境激活的项目记忆 (SMR)]\n{}",
                    matched_memories.join("\n")
                ));
            }
            for (skill, body) in &matched_skills {
                let _ = tx.send(ServerNotification::StatusMessage {
                    message: format!("已自动加载命中技能：`{}`", skill.name),
                });
                tail_parts.push(format!(
                    "[自动路由加载技能 `{}` ({})]\n{body}",
                    skill.name,
                    skill.path.display()
                ));
            }
            let nudge = self.store.append(
                turn_id,
                None,
                EventKind::SystemNudge {
                    content: tail_parts.join("\n\n---\n\n"),
                },
            )?;
            let _ = tx.send(ServerNotification::EventAppended { event: nudge });
        }

        let tool_defs: Vec<_> = self
            .tools
            .definitions()
            .into_iter()
            .filter(|d| !cfg_now.disabled_tools.iter().any(|dis| dis == &d.name))
            .collect();
        let has_tools = !tool_defs.is_empty();
        let system_prompt_text = self.build_system_prompt();
        let mut step_id: u64 = 1;
        let mut last_auto_compact_tokens: usize = 0;
        let mut doom_detector = DoomLoopDetector::default();
        let mut truncation_continues: usize = 0;
        let mut did_modify_files = false;
        let mut verify_retries: usize = 0;
        let mut consecutive_tool_errors: usize = 0;
        let mut last_written_path: Option<String> = None;
        let mut repeated_write_count: usize = 0;

        loop {
            if cancel.is_cancelled() {
                let ev = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::TurnFinished { aborted: true },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: ev });
                break;
            }

            if self.max_steps_per_turn > 0 && step_id > self.max_steps_per_turn as u64 {
                let err_ev = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::Error {
                        message: format!(
                            "当前轮次已达到最大推理步数上限（{} 步，可在 config.toml 的 max_steps_per_turn 调整），已安全终止。如需继续，请发送“继续”。",
                            self.max_steps_per_turn
                        ),
                    },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: err_ev });
                let ev = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::TurnFinished { aborted: false },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: ev });
                break;
            }

            // 软收敛节奏提醒：每满 30 步注入温和提示，引导合并零碎探测并尽快收尾，但不强行掐断长任务
            if step_id > 1 && (step_id - 1).is_multiple_of(SOFT_CONVERGENCE_INTERVAL) {
                let completed_steps = step_id - 1;
                let _ = tx.send(ServerNotification::StatusMessage {
                    message: format!("本轮已执行 {completed_steps} 步，已向模型发送软收敛提醒…"),
                });
                let nudge = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::SystemNudge {
                        content: format!(
                            "【节奏提醒】本轮已执行 {completed_steps} 步。请审视当前进展：\n\
                             1. 尽量将零碎的试探性操作合并为一次完整脚本或批量只读调用，减少无谓往返；\n\
                             2. 若核心目标已接近完成，请优先完成关键落盘、清理临时探测文件并汇总结果；\n\
                             3. 若遇到外部环境阻塞无法继续，请直接向用户说明阻塞点与备选方案。"
                        ),
                    },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: nudge });
            }

            // 第一步：先按模型规范清洗旧思考链，并在超阈值时执行无损 Micro-Compaction 折叠早期大工具输出
            let mut raw_history = self
                .profile
                .prepare_messages(&self.store.project_messages(), has_tools);
            if estimate_messages_tokens(&raw_history) >= self.micro_compact_threshold {
                raw_history = micro_compact_messages(
                    raw_history,
                    DEFAULT_KEEP_RECENT_TOOLS,
                    DEFAULT_MAX_OLD_TOOL_CHARS,
                );
            }

            // 第二步：结合本地估算（含系统提示词）与最近一次模型 API 返回的真实 prompt_tokens（上次压缩之后），
            // 只要真实用量或估算达到全量压缩阈值即触发自动压缩，避免估算偏低导致超过 200k 仍不压缩。
            let est_tokens = estimate_messages_tokens(&raw_history)
                + crate::compaction::estimate_text_tokens(&system_prompt_text);
            let active_events = self.store.active_events();
            let active_after_compact = match active_events
                .iter()
                .rposition(|e| matches!(e.kind, EventKind::CompactionPerformed { .. }))
            {
                Some(idx) => &active_events[idx + 1..],
                None => &active_events[..],
            };
            let last_real_prompt_tokens: usize = active_after_compact
                .iter()
                .rev()
                .find_map(|e| match &e.kind {
                    EventKind::AssistantMessage { usage, .. } if usage.prompt_tokens > 0 => {
                        Some(usage.prompt_tokens as usize)
                    }
                    _ => None,
                })
                .unwrap_or(0);
            let effective_tokens = est_tokens.max(last_real_prompt_tokens);
            let keep_turns_opt = if find_compaction_split(&active_events, 2).is_some() {
                Some(2)
            } else if find_compaction_split(&active_events, 1).is_some() {
                Some(1)
            } else if effective_tokens >= self.auto_compact_threshold
                && find_compaction_split(&active_events, 0).is_some()
            {
                Some(0)
            } else {
                None
            };
            if effective_tokens >= self.auto_compact_threshold
                && let Some(keep_turns) = keep_turns_opt
                && effective_tokens >= last_auto_compact_tokens.saturating_add(20_000)
            {
                let _ = tx.send(ServerNotification::StatusMessage {
                    message: format!(
                        "上下文已达 ~{effective_tokens} tokens（阈值 {}），正在自动执行静默记忆落盘与上下文压缩…",
                        self.auto_compact_threshold
                    ),
                });
                let report = self
                    .compact(turn_id, keep_turns, cancel.clone(), tx)
                    .await?;
                if cancel.is_cancelled() {
                    let ev = self.store.append(
                        turn_id,
                        Some(step_id),
                        EventKind::TurnFinished { aborted: true },
                    )?;
                    let _ = tx.send(ServerNotification::EventAppended { event: ev });
                    break;
                }
                if report.compacted {
                    let _ = tx.send(ServerNotification::StatusMessage {
                        message: report.reason,
                    });
                }
                // 压缩后重新投影并记录水位线，防止同 Turn 内反复触发
                raw_history = self
                    .profile
                    .prepare_messages(&self.store.project_messages(), has_tools);
                if estimate_messages_tokens(&raw_history) >= self.micro_compact_threshold {
                    raw_history = micro_compact_messages(
                        raw_history,
                        DEFAULT_KEEP_RECENT_TOOLS,
                        DEFAULT_MAX_OLD_TOOL_CHARS,
                    );
                }
                last_auto_compact_tokens = estimate_messages_tokens(&raw_history);
            }

            // 字节级稳定的前缀缓存拼装顺序：System -> Tools (BTreeMap) -> History
            let mut messages = vec![Message {
                role: Role::System,
                content: system_prompt_text.clone(),
                reasoning_content: None,
                anthropic_blocks: Vec::new(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                images: Vec::new(),
            }];
            messages.extend(raw_history);

            let current_effort = *self.reasoning_effort.read().unwrap();
            let req = ModelRequest {
                model_id: self.profile.model_id.clone(),
                messages,
                tools: tool_defs.clone(),
                reasoning_effort: Some(current_effort),
            };

            let model_started = std::time::Instant::now();
            let Some(mut stream) = self.stream_chat_with_retry(req, &cancel, tx).await? else {
                let ev = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::TurnFinished { aborted: true },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: ev });
                break;
            };
            let mut content = String::new();
            let mut reasoning = String::new();
            let mut anthropic_blocks = Vec::new();
            let mut tool_calls = Vec::new();
            let mut usage = TokenUsage::default();
            let mut truncated_reason: Option<String> = None;

            while let Some(chunk) = tokio::select! {
                _ = cancel.cancelled() => None,
                next = stream.next() => next,
            } {
                match chunk? {
                    StreamChunk::TextDelta(delta) => {
                        content.push_str(&delta);
                        let _ = tx.send(ServerNotification::StreamDelta {
                            turn_id,
                            step_id,
                            text_delta: Some(delta),
                            reasoning_delta: None,
                        });
                    }
                    StreamChunk::ReasoningDelta(delta) => {
                        reasoning.push_str(&delta);
                        let _ = tx.send(ServerNotification::StreamDelta {
                            turn_id,
                            step_id,
                            text_delta: None,
                            reasoning_delta: Some(delta),
                        });
                    }
                    StreamChunk::ToolCallCompleted(call) => tool_calls.push(call),
                    StreamChunk::Truncated(reason) => truncated_reason = Some(reason),
                    StreamChunk::Done(u) => usage = u,
                    StreamChunk::AnthropicBlocks(blocks) => anthropic_blocks = blocks,
                }
            }
            tracing::info!(
                turn_id,
                step_id,
                model = %self.profile.model_id,
                elapsed_ms = model_started.elapsed().as_millis() as u64,
                prompt_tokens = usage.prompt_tokens,
                completion_tokens = usage.completion_tokens,
                cache_hit_tokens = usage.cache_hit_tokens,
                "model step completed"
            );

            let aborted_during_stream = cancel.is_cancelled();
            let persisted_tool_calls = if aborted_during_stream {
                // 流式阶段被打断时丢弃未执行的 tool_calls，避免历史中残留无对应 ToolResult 的孤立调用导致上游 400
                Vec::new()
            } else {
                tool_calls.clone()
            };
            let is_empty_response = content.trim().is_empty() && persisted_tool_calls.is_empty();
            // 截断且无正文/无工具调用时填入非空占位，防止部分上游接口拒绝空 content 的 assistant 消息（HTTP 400）
            let persisted_content =
                if !aborted_during_stream && truncated_reason.is_some() && is_empty_response {
                    "[输出在生成正文前触及模型长度上限被截断]".to_string()
                } else {
                    content
                };
            if !aborted_during_stream || !persisted_content.is_empty() || !reasoning.is_empty() {
                let ev = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::AssistantMessage {
                        content: persisted_content,
                        reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
                        anthropic_blocks: if aborted_during_stream || truncated_reason.is_some() {
                            Vec::new()
                        } else {
                            anthropic_blocks
                        },
                        tool_calls: persisted_tool_calls.clone(),
                        usage,
                        model_id: Some(self.profile.model_id.clone()),
                    },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: ev });
            }

            if aborted_during_stream {
                let ev = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::TurnFinished { aborted: true },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: ev });
                break;
            }

            if persisted_tool_calls.is_empty() {
                if let Some(reason) = truncated_reason {
                    had_feedback_in_turn = true;
                    let fb = self.store.append(
                        turn_id,
                        Some(step_id),
                        EventKind::Feedback {
                            signal: FeedbackSignal::Truncated,
                            model_id: self.profile.model_id.clone(),
                            detail: reason.clone(),
                        },
                    )?;
                    let _ = tx.send(ServerNotification::EventAppended { event: fb });

                    if truncation_continues < MAX_TRUNCATION_CONTINUES {
                        truncation_continues += 1;
                        let _ = tx.send(ServerNotification::StatusMessage {
                            message: format!(
                                "模型输出触及长度上限（{reason}），正在自动续写恢复（第 {truncation_continues}/{MAX_TRUNCATION_CONTINUES} 次）…"
                            ),
                        });
                        // Model-visible means logged：将自动续写提示持久化写入事件流，而非仅存于内存
                        let nudge_ev = self.store.append(
                            turn_id,
                            Some(step_id),
                            EventKind::SystemNudge {
                                content: "你上一次输出因触及长度上限被截断（若正在调用工具，残缺参数已被丢弃）。请精简思考过程，紧接上文继续输出剩余内容，或将改动拆分为更小的单次工具调用。".to_string(),
                            },
                        )?;
                        let _ = tx.send(ServerNotification::EventAppended { event: nudge_ev });
                        step_id += 1;
                        continue;
                    }
                    let err_ev = self.store.append(
                        turn_id,
                        Some(step_id),
                        EventKind::Error {
                            message: format!(
                                "模型输出连续触及长度上限（{reason}）被截断，已停止自动续写。请回复“继续”或将任务拆分后重试。"
                            ),
                        },
                    )?;
                    let _ = tx.send(ServerNotification::EventAppended { event: err_ev });
                } else if is_empty_response {
                    let err_ev = self.store.append(
                        turn_id,
                        Some(step_id),
                        EventKind::Error {
                            message: "模型仅输出了思考过程而未生成正文或工具调用（可能因思考过长触及输出上限），建议重试或拆分任务。".to_string(),
                        },
                    )?;
                    let _ = tx.send(ServerNotification::EventAppended { event: err_ev });
                } else if did_modify_files
                    && verify_retries < 2
                    && self.policy.mode() != PermissionMode::Plan
                    && crate::is_project_trusted(&self.workspace_root)
                    && let Some(verify_cmd) = verify_command.as_deref()
                {
                    // 完成前自动验证门禁（显式配置 verify_command 时启用）：失败则把报错回喂给模型修复
                    let _ = tx.send(ServerNotification::StatusMessage {
                        message: format!("正在执行自动验证门禁：`{verify_cmd}` …"),
                    });
                    match run_verify_command(&self.workspace_root, verify_cmd, &cancel).await {
                        Ok(None) => {
                            let _ = tx.send(ServerNotification::StatusMessage {
                                message: format!("自动验证门禁通过：`{verify_cmd}`"),
                            });
                        }
                        Ok(Some(err_output)) => {
                            had_feedback_in_turn = true;
                            verify_retries += 1;
                            let short_err: String = err_output.chars().take(240).collect();
                            let fb = self.store.append(
                                turn_id,
                                Some(step_id),
                                EventKind::Feedback {
                                    signal: FeedbackSignal::VerifyFailed,
                                    model_id: self.profile.model_id.clone(),
                                    detail: format!("{verify_cmd}: {short_err}"),
                                },
                            )?;
                            let _ = tx.send(ServerNotification::EventAppended { event: fb });
                            let nudge = self.store.append(
                                turn_id,
                                Some(step_id),
                                EventKind::SystemNudge {
                                    content: format!(
                                        "自动验证门禁 `{verify_cmd}` 未通过（第 {verify_retries}/2 次检查），请根据以下报错修复代码后再完成回复：\n```\n{err_output}\n```"
                                    ),
                                },
                            )?;
                            let _ = tx.send(ServerNotification::EventAppended { event: nudge });
                            step_id += 1;
                            continue;
                        }
                        Err(_) => {
                            // 取消或执行器不可用时直接放行结束
                        }
                    }
                }
                let ev = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::TurnFinished { aborted: false },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: ev });

                // Turn 结束轻反思（仅在出现隐式反馈信号或复杂多步修改时触发，日常闲聊不消耗 Token）
                if had_feedback_in_turn || (step_id >= 6 && did_modify_files) {
                    self.maybe_light_reflect(turn_id, &cancel, tx).await;
                }
                if step_id >= 8 && did_modify_files {
                    let _ = tx.send(ServerNotification::StatusMessage {
                        message: "本次复杂任务已顺利完成，可输入 `/learn <技能名>` 将本轮流程沉淀为可复用 Skill。".to_string(),
                    });
                }
                let reminder = compute_reflect_reminder(&self.workspace_root);
                if reminder.due {
                    let _ = tx.send(ServerNotification::StatusMessage {
                        message: format!(
                            "近期已累计 {} 条新反馈信号，建议输入 `/reflect` 进行一次离线复盘。",
                            reminder.new_feedback_count
                        ),
                    });
                }
                break;
            }

            // 执行本步全部工具（纯只读批次并发执行，其余按顺序执行）
            let call_sig = tool_batch_signature(&persisted_tool_calls);
            let can_run_parallel = persisted_tool_calls.len() > 1
                && !cancel.is_cancelled()
                && persisted_tool_calls.iter().all(|c| {
                    is_parallel_readonly_tool(&c.name)
                        && self.policy.evaluate_call(&c.name, &c.arguments)
                            == PermissionDecision::Allow
                });

            let mut executed: Vec<(
                gcode_protocol::ToolCall,
                String,
                bool,
                Vec<gcode_protocol::ImageAttachment>,
            )> = Vec::with_capacity(persisted_tool_calls.len());
            let mut denied_calls: Vec<String> = Vec::new();

            if can_run_parallel {
                let runtime_ref: &AgentRuntime = &*self;
                let futs = persisted_tool_calls.iter().map(|call| {
                    let cancel = cancel.clone();
                    let tx = tx.clone();
                    async move { runtime_ref.dispatch_tool(call, &cancel, &tx).await }
                });
                let results = futures::future::join_all(futs).await;
                for (call, (output, is_error, denied, images)) in
                    persisted_tool_calls.into_iter().zip(results.into_iter())
                {
                    if denied {
                        denied_calls.push(call.name.clone());
                    }
                    executed.push((call, output, is_error, images));
                }
            } else {
                for call in persisted_tool_calls {
                    let (output, is_error, denied, images) = if cancel.is_cancelled() {
                        ("工具执行已被用户打断".to_string(), true, false, Vec::new())
                    } else {
                        self.dispatch_tool(&call, &cancel, tx).await
                    };
                    if denied {
                        denied_calls.push(call.name.clone());
                    }
                    if !is_error && matches!(call.name.as_str(), "edit_file" | "write_file") {
                        did_modify_files = true;
                    }
                    executed.push((call, output, is_error, images));
                }
            }

            for denied_tool in denied_calls {
                had_feedback_in_turn = true;
                let fb = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::Feedback {
                        signal: FeedbackSignal::ApprovalDenied,
                        model_id: self.profile.model_id.clone(),
                        detail: denied_tool,
                    },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: fb });
            }

            // 统计工具连续失败突发（ToolErrorBurst），用于识别隐式失败信号（即使模型微调参数未触发死循环熔断）
            if !cancel.is_cancelled() && !executed.is_empty() {
                let all_failed = executed.iter().all(|(_, _, is_err, _)| *is_err);
                if all_failed {
                    consecutive_tool_errors += 1;
                    if consecutive_tool_errors >= 3 {
                        had_feedback_in_turn = true;
                        let summary = executed
                            .first()
                            .map(|(c, out, _, _)| {
                                let short: String = out.chars().take(120).collect();
                                format!("{}: {short}", c.name)
                            })
                            .unwrap_or_default();
                        let fb = self.store.append(
                            turn_id,
                            Some(step_id),
                            EventKind::Feedback {
                                signal: FeedbackSignal::ToolErrorBurst,
                                model_id: self.profile.model_id.clone(),
                                detail: summary,
                            },
                        )?;
                        let _ = tx.send(ServerNotification::EventAppended { event: fb });
                        consecutive_tool_errors = 0;
                    }
                } else {
                    consecutive_tool_errors = 0;
                }
            }

            // 反复覆写同一文件（如不断重写 .tmp_probe.py 探测）时，给予温和的软收敛纠偏提示
            if !cancel.is_cancelled() {
                for (call, output, is_err, _) in executed.iter_mut() {
                    if !*is_err
                        && call.name == "write_file"
                        && let Some(p) = call.arguments.get("path").and_then(|v| v.as_str())
                    {
                        if last_written_path.as_deref() == Some(p) {
                            repeated_write_count += 1;
                            if repeated_write_count == REPEATED_WRITE_NUDGE_THRESHOLD {
                                output.push_str(&format!(
                                        "\n\n[节奏建议：你已连续 {repeated_write_count} 次覆写 `{p}`。建议把剩余探测逻辑一次性写全再运行，避免单步微调浪费轮次；任务结束前记得清理临时文件。]"
                                    ));
                                repeated_write_count = 0;
                            }
                        } else {
                            last_written_path = Some(p.to_string());
                            repeated_write_count = 1;
                        }
                    }
                }
            }

            let doom_state = if cancel.is_cancelled() {
                DoomLoopState::Normal
            } else {
                let result_hash = hash_tool_results(&executed);
                doom_detector.record(format!("{call_sig}==>{result_hash:016x}"))
            };

            if let DoomLoopState::Warn(ref warn_msg) = doom_state
                && let Some((_, last_output, _, _)) = executed.last_mut()
            {
                last_output.push_str("\n\n");
                last_output.push_str(warn_msg);
            }

            for (call, output, is_error, images) in executed {
                let ev = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::ToolResult {
                        call_id: call.id,
                        tool_name: call.name,
                        output,
                        is_error,
                        images,
                    },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: ev });
            }

            if let DoomLoopState::Abort(abort_msg) = doom_state {
                let fb = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::Feedback {
                        signal: FeedbackSignal::DoomLoop,
                        model_id: self.profile.model_id.clone(),
                        detail: call_sig,
                    },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: fb });
                let err_ev = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::Error { message: abort_msg },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: err_ev });
                let ev = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::TurnFinished { aborted: false },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: ev });
                break;
            }

            if cancel.is_cancelled() {
                let ev = self.store.append(
                    turn_id,
                    Some(step_id),
                    EventKind::TurnFinished { aborted: true },
                )?;
                let _ = tx.send(ServerNotification::EventAppended { event: ev });
                break;
            }

            step_id += 1;
        }

        Ok(())
    }

    async fn dispatch_tool(
        &self,
        call: &gcode_protocol::ToolCall,
        cancel: &CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> (String, bool, bool, Vec<gcode_protocol::ImageAttachment>) {
        match self.policy.evaluate_call(&call.name, &call.arguments) {
            PermissionDecision::Deny => {
                if self.policy.mode() == crate::governance::PermissionMode::Plan {
                    return (
                        format!(
                            "当前处于 plan 只读规划模式，禁止执行写入/命令工具 `{}`；请先完成调研并输出完整修改方案，待用户确认后切换为 auto/yolo 模式再实施。",
                            call.name
                        ),
                        true,
                        false,
                        Vec::new(),
                    );
                }
                return (
                    format!("权限策略拒绝执行工具 {}", call.name),
                    true,
                    false,
                    Vec::new(),
                );
            }
            PermissionDecision::Ask => {
                let summary =
                    format_approval_summary(&self.workspace_root, &call.name, &call.arguments);
                let outcome = tokio::select! {
                    _ = cancel.cancelled() => return ("工具审批已被用户打断".to_string(), true, false, Vec::new()),
                    res = self.approval.request_approval(&call.id, &call.name, &summary) => res,
                };
                match outcome {
                    ApprovalOutcome::AllowOnce => {}
                    ApprovalOutcome::AllowSession => {
                        if let Err(error) = self
                            .policy
                            .try_allow_call_for_session(&call.name, &call.arguments)
                        {
                            let _ = tx.send(ServerNotification::StatusMessage {
                                message: format!("审批仅在当前会话生效，保存失败：{error}"),
                            });
                        }
                    }
                    ApprovalOutcome::Deny => {
                        return (
                            format!("用户拒绝执行工具 {}", call.name),
                            true,
                            true,
                            Vec::new(),
                        );
                    }
                }
            }
            PermissionDecision::Allow => {}
        }

        let Some(tool) = self.tools.get(&call.name) else {
            return (
                format!("未注册的工具: {}", call.name),
                true,
                false,
                Vec::new(),
            );
        };

        // 生命周期钩子：PreToolUse（支持外部脚本确定性拦截）
        if self.policy.mode() != PermissionMode::Plan
            && let PreHookDecision::Block(reason) = self
                .hooks
                .run_pre_tool_use(&self.workspace_root, &call.name, &call.arguments)
                .await
        {
            return (reason, true, false, Vec::new());
        }

        let ctx = ToolContext {
            workspace_root: self.workspace_root.clone(),
            call_id: call.id.clone(),
        };

        let _ = tx.send(ServerNotification::ToolStarted {
            call_id: call.id.clone(),
            tool_name: call.name.clone(),
            action: summarize_tool_action(&call.name, &call.arguments),
        });

        let tool_started = std::time::Instant::now();
        let (mut content, is_error, images) = tokio::select! {
            _ = cancel.cancelled() => ("工具执行已被用户取消".to_string(), true, Vec::new()),
            out = tool.execute(ctx, call.arguments.clone()) => (out.content, out.is_error, out.images),
        };
        tracing::info!(
            tool = %call.name,
            elapsed_ms = tool_started.elapsed().as_millis() as u64,
            is_error,
            "tool completed"
        );

        // 生命周期钩子：PostToolUse（可将格式化/检查输出附加回传给模型）
        if self.policy.mode() != PermissionMode::Plan
            && !cancel.is_cancelled()
            && let Some(hook_note) = self
                .hooks
                .run_post_tool_use(
                    &self.workspace_root,
                    &call.name,
                    &call.arguments,
                    &content,
                    is_error,
                )
                .await
        {
            content.push('\n');
            content.push_str(&hook_note);
        }

        // 工具输出过长时自动落盘至 `.gcode/outputs/<call_id>.log`，保留首尾摘要与文件路径指针（Overflow-to-File）
        let content = spool_large_tool_output(&self.workspace_root, &call.id, content);

        (content, is_error, false, images)
    }

    /// 撤销最后一个活跃 Turn：同步回滚对话记忆与磁盘工作区快照。
    pub fn undo_last_turn(
        &mut self,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> Result<RollbackReport> {
        let turns = self.store.active_turns();
        let Some(last_turn_id) = turns.last().map(|t| t.0) else {
            anyhow::bail!("当前没有可撤销的历史轮次");
        };
        self.rollback_to_turn(last_turn_id, tx)
    }

    fn rollback_revision(&self) -> Option<u64> {
        self.store.events().iter().rev().find_map(|event| {
            (!event.ignorable
                && matches!(
                    event.kind,
                    EventKind::TurnStarted {
                        git_tree_hash: Some(_),
                        ..
                    } | EventKind::TurnForked {
                        restored_git_tree: Some(_),
                        ..
                    }
                ))
            .then_some(event.seq)
        })
    }

    fn rollback_checkpoint_path(&self) -> PathBuf {
        self.store.log_path().with_extension("rollback.json")
    }

    fn read_rollback_checkpoint(&self, revision: u64) -> Result<RollbackCheckpoint> {
        let bytes = std::fs::read(self.rollback_checkpoint_path())
            .map_err(|error| anyhow::anyhow!("没有可验证的回滚基线：{error}"))?;
        let checkpoint: RollbackCheckpoint = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(checkpoint.revision == revision, "回滚基线已失效");
        Ok(checkpoint)
    }

    fn save_rollback_checkpoint(
        &self,
        revision: u64,
        first_turn_seq: u64,
        tree: &str,
    ) -> Result<()> {
        let data = serde_json::to_vec(&RollbackCheckpoint {
            revision,
            first_turn_seq,
            tree: tree.to_owned(),
        })?;
        crate::state_file::atomic_write(&self.rollback_checkpoint_path(), &data)?;
        Ok(())
    }

    /// 回滚/分叉至指定 `target_turn_id` 执行之前的状态（撤销 `target_turn_id` 及之后所有轮次），
    /// 若该轮次记录了 Git Tree 快照，同步还原工作区磁盘文件。
    pub fn rollback_to_turn(
        &mut self,
        target_turn_id: u64,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> Result<RollbackReport> {
        let Some((target_seq, snapshot_hash)) = self.store.find_revertible_turn(target_turn_id)
        else {
            anyhow::bail!("未找到活跃的 Turn #{target_turn_id}，可使用 `/turns` 查看可用轮次");
        };

        let snapshot_hash = snapshot_hash.map(str::to_owned);
        let checkpoint = if let Some(hash) = &snapshot_hash {
            let revision = self
                .rollback_revision()
                .ok_or_else(|| anyhow::anyhow!("没有可验证的回滚基线"))?;
            let checkpoint = self.read_rollback_checkpoint(revision)?;
            anyhow::ensure!(
                target_seq >= checkpoint.first_turn_seq,
                "回滚冲突：目标轮次早于连续快照基线，期间可能存在会话外改动"
            );
            restore_tree_snapshot_checked(&self.workspace_root, &checkpoint.tree, hash)?;
            Some(checkpoint)
        } else {
            None
        };

        let append = self.store.append(
            target_turn_id,
            None,
            EventKind::TurnForked {
                target_turn_id,
                restored_git_tree: snapshot_hash.clone(),
            },
        );
        let ev = match append {
            Ok(event) => event,
            Err(error) => {
                if let (Some(hash), Some(checkpoint)) = (&snapshot_hash, &checkpoint) {
                    restore_tree_snapshot_checked(&self.workspace_root, hash, &checkpoint.tree)
                        .map_err(|restore_error| {
                            anyhow::anyhow!(
                                "写入回滚事件失败：{error:#}；恢复原工作区失败：{restore_error:#}"
                            )
                        })?;
                }
                return Err(error);
            }
        };
        if let (Some(hash), Some(checkpoint)) = (&snapshot_hash, &checkpoint)
            && let Err(error) =
                self.save_rollback_checkpoint(ev.seq, checkpoint.first_turn_seq, hash)
        {
            let _ = tx.send(ServerNotification::StatusMessage {
                message: format!("已回滚，但无法保存后续回滚基线：{error:#}"),
            });
        }
        let _ = tx.send(ServerNotification::EventAppended { event: ev });
        // 写入 Undo 反馈埋点（仅记录用于分模型统计与离线复盘，不影响事件投影）
        if let Ok(fb) = self.store.append(
            target_turn_id,
            None,
            EventKind::Feedback {
                signal: FeedbackSignal::Undo,
                model_id: self.profile.model_id.clone(),
                detail: format!("rollback_to_turn:{target_turn_id}"),
            },
        ) {
            let _ = tx.send(ServerNotification::EventAppended { event: fb });
        }
        let _ = tx.send(ServerNotification::SessionRebuilt {
            events: self.store.active_events(),
        });

        let msg = match &snapshot_hash {
            Some(h) => format!(
                "已回滚至 Turn #{target_turn_id} 执行前，并还原磁盘快照 ({})。",
                &h[..h.len().min(8)]
            ),
            None => format!("已回滚对话记忆至 Turn #{target_turn_id} 执行前（该轮无磁盘快照）。"),
        };

        Ok(RollbackReport {
            target_turn_id,
            restored_git_tree: snapshot_hash,
            message: msg,
        })
    }

    /// 执行两段式全量上下文压缩：
    /// 1. 静默轮次调用模型提取长期记忆并生成精简摘要（Silent Memory Flush）；
    /// 2. 将提取出的长期记忆追加写入 `<workspace>/.gcode/MEMORY.md`；
    /// 3. 将 `EventKind::CompactionPerformed` 写入事件流，释放早期历史上下文。
    pub async fn compact(
        &mut self,
        turn_id: u64,
        keep_recent_turns: usize,
        cancel: CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> Result<CompactionReport> {
        let before_tokens = estimate_messages_tokens(&self.store.project_messages());
        let active_events = self.store.active_events();
        let Some((first_kept_seq, to_compact)) =
            find_compaction_split(&active_events, keep_recent_turns)
        else {
            return Ok(CompactionReport {
                compacted: false,
                before_tokens,
                after_tokens: before_tokens,
                memory_saved: false,
                reason: "当前历史轮次较少，无需压缩。".to_string(),
            });
        };

        let previous_summary = active_events.iter().rev().find_map(|ev| match &ev.kind {
            EventKind::CompactionPerformed { summary, .. } => Some(summary.as_str()),
            _ => None,
        });
        let transcript = render_events_for_compaction(previous_summary, to_compact);
        let prompt = build_compaction_prompt(&transcript);

        let (compact_provider, compact_profile) = self.provider_for_role("cheap");
        let req = ModelRequest {
            model_id: compact_profile.model_id.clone(),
            messages: vec![
                Message {
                    role: Role::System,
                    content:
                        "你是严谨的上下文压缩与长期记忆整理助手，只输出事实摘要，不调用任何工具。"
                            .to_string(),
                    reasoning_content: None,
                    anthropic_blocks: Vec::new(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    images: Vec::new(),
                },
                Message {
                    role: Role::User,
                    content: prompt,
                    reasoning_content: None,
                    anthropic_blocks: Vec::new(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    images: Vec::new(),
                },
            ],
            tools: Vec::new(),
            reasoning_effort: Some(ReasoningEffort::Low),
        };

        let Some(mut stream) = self
            .stream_chat_with_provider(&compact_provider, req, &cancel, tx)
            .await?
        else {
            return Ok(CompactionReport {
                compacted: false,
                before_tokens,
                after_tokens: before_tokens,
                memory_saved: false,
                reason: "压缩已取消。".to_string(),
            });
        };

        let mut raw_output = String::new();
        while let Some(chunk) = tokio::select! {
            _ = cancel.cancelled() => None,
            next = stream.next() => next,
        } {
            if let StreamChunk::TextDelta(delta) = chunk? {
                raw_output.push_str(&delta);
            }
        }

        if cancel.is_cancelled() || raw_output.trim().is_empty() {
            return Ok(CompactionReport {
                compacted: false,
                before_tokens,
                after_tokens: before_tokens,
                memory_saved: false,
                reason: if cancel.is_cancelled() {
                    "压缩已取消。".to_string()
                } else {
                    "模型未返回有效摘要，保持原上下文不变。".to_string()
                },
            });
        }

        let (memory, summary) = parse_compaction_output(&raw_output);
        let mut memory_saved = false;
        if self.policy.mode() != PermissionMode::Plan
            && let Some(mem) = memory
        {
            append_memory_markdown(&self.workspace_root, &mem)?;
            memory_saved = true;
        }

        let ev = self.store.append(
            turn_id,
            None,
            EventKind::CompactionPerformed {
                summary,
                first_kept_seq,
            },
        )?;
        let _ = tx.send(ServerNotification::EventAppended { event: ev });

        let after_tokens = estimate_messages_tokens(&self.store.project_messages());
        Ok(CompactionReport {
            compacted: true,
            before_tokens,
            after_tokens,
            memory_saved,
            reason: format!(
                "上下文压缩完成：约 {before_tokens} → {after_tokens} tokens{}",
                if memory_saved {
                    "（已同步写入 .gcode/MEMORY.md）"
                } else {
                    ""
                }
            ),
        })
    }

    /// 显式跨会话/跨模型结构化交接（`/handoff [下一步目标]`）：
    /// 提炼当前会话的目标、已改文件、验证状态、约束与下一步，创建全新干净会话并切换过去。
    pub async fn handoff_to_new_session(
        &mut self,
        goal_hint: Option<&str>,
        cancel: CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> Result<HandoffReport> {
        let active_events = self.store.active_events();
        let has_turns = active_events
            .iter()
            .any(|e| !e.ignorable && matches!(e.kind, EventKind::TurnStarted { .. }));
        if !has_turns {
            anyhow::bail!("当前会话尚无对话记录，无需交接");
        }

        let previous_summary = active_events.iter().rev().find_map(|ev| match &ev.kind {
            EventKind::CompactionPerformed { summary, .. } => Some(summary.as_str()),
            _ => None,
        });
        let transcript = render_events_for_compaction(previous_summary, &active_events);

        let git_status = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.workspace_root)
            .args(["status", "--short"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "（无未提交变更或非 Git 仓库）".to_string());

        let hint_block = goal_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|h| format!("\n\n### 用户指定的交接关注点 / 下一步目标\n{h}"))
            .unwrap_or_default();

        let _ = tx.send(ServerNotification::StatusMessage {
            message: "正在提炼结构化交接单 (/handoff)…".to_string(),
        });

        let prompt = format!(
            "请把以下正在进行的编程会话提炼为一份精炼、高信息密度的**结构化交接单（Handoff Card）**，以便下一个干净会话或新模型无需阅读历史即可无缝接手。\n\
             严格使用以下五个二级标题（每节 2~5 条要点，写清精确文件路径与命令）：\n\
             `## 目标与当前进度`\n\
             `## 已修改文件`\n\
             `## 已验证结果`\n\
             `## 约束与注意事项`\n\
             `## 下一步行动`\n\
             只输出交接单 Markdown 正文，不调用任何工具。{hint_block}\n\n\
             ### 当前工作区 Git 状态\n{git_status}\n\n\
             ### 会话记录\n{transcript}"
        );

        let summary = match self
            .run_single_prompt_with_role(
                "planner",
                "你是严谨的软件工程交接专家，只输出准确、可执行的交接单 Markdown。",
                &prompt,
                ReasoningEffort::Low,
                &cancel,
                tx,
            )
            .await?
        {
            Some(s) if !s.trim().is_empty() => s.trim().to_string(),
            _ => anyhow::bail!("交接已取消或模型未返回有效交接单"),
        };

        let sessions_dir = gcode_protocol::workspace_sessions_dir(&self.workspace_root);
        std::fs::create_dir_all(&sessions_dir)?;
        let base_id = chrono::Utc::now().format("%Y%m%d_%H%M%S").to_string();
        let mut new_session_id = base_id.clone();
        let mut new_path = sessions_dir.join(format!("{new_session_id}.jsonl"));
        let mut suffix = 1u32;
        while new_path.exists() {
            new_session_id = format!("{base_id}_h{suffix}");
            new_path = sessions_dir.join(format!("{new_session_id}.jsonl"));
            suffix += 1;
        }

        let mut new_store = EventStore::open_or_create(&new_path)?;
        new_store.append(
            0,
            None,
            EventKind::SessionStarted {
                session_id: new_session_id.clone(),
                workspace: self.workspace_root.display().to_string(),
                model_id: self.profile.model_id.clone(),
            },
        )?;
        // 模型可见的结构化交接上下文（作为干净新会话的唯一起始背景）
        new_store.append(
            0,
            None,
            EventKind::SystemNudge {
                content: format!("[上一会话结构化交接单 (Handoff)]\n{summary}"),
            },
        )?;
        // UI 可见的交接单卡片（标记 ignorable=true，避免重复投影进模型上下文）
        new_store.append_ignorable(
            0,
            None,
            EventKind::AssistantMessage {
                content: format!(
                    "### 已完成结构化交接（新会话 `{new_session_id}`）\n\n{summary}\n\n---\n当前为全新干净上下文，可直接输入下一步指令或切换模型后继续执行。"
                ),
                reasoning_content: None,
                anthropic_blocks: Vec::new(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                model_id: None,
            },
        )?;

        self.store = new_store;
        let rebuilt = self.store.active_events();
        let _ = tx.send(ServerNotification::SessionRebuilt { events: rebuilt });

        Ok(HandoffReport {
            new_session_id,
            summary,
        })
    }

    /// 带指数退避的模型请求重试；遇到 429 限流、5xx 过载或瞬时网络故障时自动等待并重试。
    /// 若等待期间用户取消（Esc / Ctrl+C），返回 `Ok(None)` 以便优雅结束当前轮次。
    async fn stream_chat_with_retry(
        &self,
        req: ModelRequest,
        cancel: &CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> Result<Option<gcode_models::provider::ModelStream>> {
        self.stream_chat_with_provider(&self.provider, req, cancel, tx)
            .await
    }

    async fn stream_chat_with_provider(
        &self,
        provider: &Arc<dyn ModelProvider>,
        req: ModelRequest,
        cancel: &CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> Result<Option<gcode_models::provider::ModelStream>> {
        let mut attempt = 0usize;
        loop {
            let call_res = tokio::select! {
                _ = cancel.cancelled() => return Ok(None),
                res = provider.stream_chat(req.clone()) => res,
            };

            match call_res {
                Ok(stream) => return Ok(Some(stream)),
                Err(err) if err.is_retryable() && attempt < self.max_retries => {
                    attempt += 1;
                    let delay = compute_retry_delay(&err, attempt, self.retry_base_ms);
                    tracing::warn!(
                        attempt,
                        delay_ms = delay.as_millis() as u64,
                        "retrying model request"
                    );
                    let wait_secs = delay.as_secs_f64();
                    let label = match &err {
                        ModelError::RateLimited { .. } => "触发限流/配额限制",
                        ModelError::ServerOverloaded { status, .. } => {
                            if *status == 529 {
                                "上游服务过载 (529)"
                            } else {
                                "上游服务暂时不可用"
                            }
                        }
                        ModelError::Transport(_) => "网络连接抖动",
                        ModelError::Protocol(_) => "协议错误",
                    };
                    let detail_hint = match &err {
                        ModelError::RateLimited { detail, .. }
                        | ModelError::ServerOverloaded { detail, .. }
                            if !detail.is_empty() =>
                        {
                            let short: String = detail.chars().take(80).collect();
                            format!("（{short}）")
                        }
                        _ => String::new(),
                    };
                    let _ = tx.send(ServerNotification::StatusMessage {
                        message: format!(
                            "{label}{detail_hint}，{wait_secs:.0} 秒后自动第 {attempt}/{} 次重试（按 Esc 可取消）…",
                            self.max_retries
                        ),
                    });

                    tokio::select! {
                        _ = cancel.cancelled() => return Ok(None),
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
                Err(err) => return Err(err.into()),
            }
        }
    }

    /// 使用指定角色模型（`cheap` / `planner` / `reader` / `main`）执行单轮纯文本推理。
    async fn run_single_prompt_with_role(
        &self,
        role: &str,
        system: &str,
        user: &str,
        effort: ReasoningEffort,
        cancel: &CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> Result<Option<String>> {
        let (provider, profile) = self.provider_for_role(role);
        let req = ModelRequest {
            model_id: profile.model_id,
            messages: vec![
                Message {
                    role: Role::System,
                    content: system.to_string(),
                    reasoning_content: None,
                    anthropic_blocks: Vec::new(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    images: Vec::new(),
                },
                Message {
                    role: Role::User,
                    content: user.to_string(),
                    reasoning_content: None,
                    anthropic_blocks: Vec::new(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    images: Vec::new(),
                },
            ],
            tools: Vec::new(),
            reasoning_effort: Some(effort),
        };

        let Some(mut stream) = self
            .stream_chat_with_provider(&provider, req, cancel, tx)
            .await?
        else {
            return Ok(None);
        };
        let mut out = String::new();
        while let Some(chunk) = tokio::select! {
            _ = cancel.cancelled() => None,
            next = stream.next() => next,
        } {
            if let StreamChunk::TextDelta(delta) = chunk? {
                out.push_str(&delta);
            }
        }
        if cancel.is_cancelled() || out.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(out))
    }

    /// 自动去重写入记忆文件（默认自动沉淀、事后可 `/forget` 撤销，避免反复弹窗打扰用户手动审批）。
    fn auto_save_memory_item(&self, scope: &str, text: &str) -> bool {
        if self.policy.mode() == PermissionMode::Plan {
            return false;
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return false;
        }
        let (mem_scope, existing) = match scope {
            "user" => (MemoryScope::User, load_user_memory().unwrap_or_default()),
            "model" => (
                MemoryScope::Model(self.profile.family),
                load_model_memory(self.profile.family).unwrap_or_default(),
            ),
            _ => (
                MemoryScope::Project,
                load_workspace_memory(&self.workspace_root).unwrap_or_default(),
            ),
        };
        if existing.contains(trimmed) {
            return false;
        }
        add_memory_entry(mem_scope, &self.workspace_root, trimmed).is_ok()
    }

    /// Turn 结束轻反思：用 `cheap` 角色模型从本 Turn 轨迹提炼 0~2 条经验并自动沉淀到对应记忆文件。
    async fn maybe_light_reflect(
        &self,
        turn_id: u64,
        cancel: &CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) {
        if self.policy.mode() == PermissionMode::Plan {
            return;
        }
        let turn_events: Vec<_> = self
            .store
            .active_events()
            .into_iter()
            .filter(|e| e.turn_id == turn_id)
            .collect();
        if turn_events.is_empty() {
            return;
        }
        let transcript = render_events_for_compaction(None, &turn_events);
        let prompt = format!(
            "请快速复盘以下单轮编程对话，仅提取值得长期记住的新经验（最多 2 条；若无明显新教训或偏好，请直接返回空数组 `[]`）。\n\
             严格只输出 JSON 数组，每项格式为 `{{\"scope\":\"user\"|\"project\"|\"model\",\"text\":\"一句话具体经验\"}}`，不要输出任何其他解释。\n\n\
             ---\n{transcript}"
        );
        let Ok(Some(raw)) = self
            .run_single_prompt_with_role(
                "cheap",
                "你是克制的经验提炼助手，宁缺毋滥，只输出严格 JSON 数组。",
                &prompt,
                ReasoningEffort::Off,
                cancel,
                tx,
            )
            .await
        else {
            return;
        };

        let parsed_val = gcode_models::json_repair::parse_tool_arguments(&raw);
        let items: Vec<&serde_json::Value> = if let Some(arr) = parsed_val.as_array() {
            arr.iter().collect()
        } else if parsed_val.is_object() {
            vec![&parsed_val]
        } else {
            return;
        };
        let mut added = 0usize;
        for item in items.into_iter().take(2) {
            let scope = item
                .get("scope")
                .and_then(|v| v.as_str())
                .unwrap_or("project");
            let text = item
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if self.auto_save_memory_item(scope, text) {
                added += 1;
            }
        }
        if added > 0 {
            let _ = tx.send(ServerNotification::StatusMessage {
                message: format!(
                    "已自动沉淀 {added} 条经验记忆（输入 `/memory` 查看，或 `/forget` 撤销）。"
                ),
            });
        }
    }

    /// `/memory tidy`：调用 `planner` 角色模型对 `.gcode/MEMORY.md` 去重、合并冲突并分节整理（自动备份 `.bak`）。
    async fn run_memory_tidy(
        &self,
        cancel: &CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> String {
        let Some(current) = load_workspace_memory(&self.workspace_root) else {
            return "当前项目尚无 `.gcode/MEMORY.md`，无需整理。".to_string();
        };
        let _ = tx.send(ServerNotification::StatusMessage {
            message: "正在调用 planner 模型整理项目长期记忆…".to_string(),
        });
        let prompt = format!(
            "请整理以下项目记忆 Markdown：合并重复条目、解决冲突（以较新的为准）、精简措辞，并严格按四个二级标题输出：\n\
             `# gcode 项目长期记忆 (MEMORY.md)`\n\
             `## 命令`\n`## 约定`\n`## 踩坑`\n`## 决策`\n\
             SMR 情境分层规则：仅对特定目录/模块/工具链生效的经验，请在条目前加上 `[when: 关键词1, 关键词2]` 标签（例如 `- [m-xxxx] [when: cocos_engine, cli] ...`），以便仅在命中情境时按需激活、不污染常规对话前缀；全局通用规则不加 `[when:]`。\n\
             保留原有 `[m-xxxx]` 短 ID，无 ID 的新条目无需编造。只输出整理后的完整 Markdown。\n\n---\n{current}"
        );
        match self
            .run_single_prompt_with_role(
                "planner",
                "你是严谨的知识库整理助手，只输出整理后的干净 Markdown。",
                &prompt,
                ReasoningEffort::Low,
                cancel,
                tx,
            )
            .await
        {
            Ok(Some(cleaned)) => {
                let path = workspace_memory_path(&self.workspace_root);
                let backup = path.with_extension("md.bak");
                let _ = std::fs::write(&backup, &current);
                if let Err(e) = std::fs::write(&path, format!("{}\n", cleaned.trim())) {
                    return format!("写回整理后的 MEMORY.md 失败：{e}");
                }
                format!(
                    "已完成项目记忆去重与分节整理（原文件已备份至 `{}`）：\n\n{}",
                    backup.display(),
                    cleaned.trim()
                )
            }
            Ok(None) => "记忆整理已取消或模型未返回有效内容。".to_string(),
            Err(e) => format!("记忆整理失败：{e}"),
        }
    }

    /// `/learn <技能名>`：提取最近一次活跃 Turn 的成功轨迹，由 `planner` 模型沉淀为可复用 `SKILL.md`（带审计账本）。
    async fn run_learn_skill(
        &self,
        skill_name: &str,
        cancel: &CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> String {
        let active = self.store.active_events();
        let Some(last_turn) = active
            .iter()
            .rev()
            .find(|e| !e.ignorable && matches!(e.kind, EventKind::TurnStarted { .. }))
            .map(|e| e.turn_id)
        else {
            return "当前会话暂无可提炼的历史任务轨迹，请先完成一个任务后再执行 `/learn <技能名>`。".to_string();
        };
        let turn_events: Vec<_> = active
            .into_iter()
            .filter(|e| e.turn_id == last_turn)
            .collect();
        let transcript = render_events_for_compaction(None, &turn_events);

        let _ = tx.send(ServerNotification::StatusMessage {
            message: format!("正在从 Turn #{last_turn} 提炼技能 `{skill_name}`…"),
        });
        let prompt = format!(
            "请根据以下成功完成的编程会话轨迹，提炼一份可复用的 `SKILL.md` 技能手册（名称：`{skill_name}`）。\n\
             必须包含 YAML Frontmatter：`name`、`description`、`triggers`（3~5 个中文/英文触发关键词数组）和可选 `paths`；\n\
             正文剔除试错弯路，只保留清晰的操作步骤、关键命令与避坑要点。\n\n---\n{transcript}"
        );
        match self
            .run_single_prompt_with_role(
                "planner",
                "你是严谨的工程技能沉淀助手，只输出标准 SKILL.md 内容。",
                &prompt,
                ReasoningEffort::Low,
                cancel,
                tx,
            )
            .await
        {
            Ok(Some(md)) => {
                match upsert_skill_with_audit(
                    &self.workspace_root,
                    skill_name,
                    md.trim(),
                    &format!("learned from Turn #{last_turn}"),
                ) {
                    Ok((path, is_patch)) => {
                        let mode = if is_patch {
                            "增量补充（已备份旧版）"
                        } else {
                            "新建"
                        };
                        format!(
                            "已{mode}技能 `{skill_name}` 并记录审计账本（`.curator_ledger.jsonl`）：\n文件路径：`{}`\n\n下次用户输入命中 `triggers` 或显式输入 `/{skill_name}` 时将自动加载。",
                            path.display()
                        )
                    }
                    Err(e) => format!("保存技能文件失败：{e}"),
                }
            }
            Ok(None) => "技能提炼已取消或模型未返回有效内容。".to_string(),
            Err(e) => format!("技能提炼失败：{e}"),
        }
    }

    /// `/reflect`：离线深度复盘近 15 个会话的隐式 `Feedback` 与分模型指标，输出改进提案并将候选写入 `memory_inbox.md`。
    async fn run_reflect(
        &self,
        cancel: &CancellationToken,
        tx: &mpsc::UnboundedSender<ServerNotification>,
    ) -> String {
        let feedback = collect_recent_feedback_summary(&self.workspace_root, 15);
        let stats_text = compute_workspace_model_stats(&self.workspace_root)
            .map(|s| format_model_stats_report(&s))
            .unwrap_or_default();
        let rejected = std::fs::read_to_string(reflect_rejected_path(&self.workspace_root))
            .unwrap_or_default();

        if feedback.is_empty() && stats_text.contains("暂无分模型统计数据") {
            return "当前工作区尚无足够的会话与反馈数据，多使用几轮后再执行 `/reflect` 即可生成针对性复盘提案。".to_string();
        }

        let _ = tx.send(ServerNotification::StatusMessage {
            message: "正在调用 planner 模型执行离线深度复盘 (`/reflect`)…".to_string(),
        });
        let prompt = format!(
            "请基于以下近 15 个会话的隐式失败反馈与分模型表现数据，输出简洁的改进提案：\n\
             1. 总结主要瓶颈（按模型/工具归类）；\n\
             2. 给出最多 3 条可落地的改进建议（记住：严禁重复以下“历史已拒绝提案”中的建议）；\n\
             3. 按 SMR 情境分层原则区分记忆：全局常驻偏好直接写规则；仅针对特定模块/工具链/目录的经验请在 `text` 开头加上 `[when: 关键词1, 关键词2]`（或建议用户通过 `/learn` 沉淀为带 `paths/triggers` 的 Skill）；\n\
             4. 在回复最末尾附一个 ```json ... ``` 数组，列出值得写入候选记忆的条目，格式：`[{{\"scope\":\"user\"|\"project\"|\"model\",\"text\":\"具体规则\"}}]`。\n\n\
             ### 分模型统计\n{stats_text}\n\n\
             ### 近期隐式反馈信号\n{feedback}\n\n\
             ### 历史已拒绝提案（请避开）\n{rejected}"
        );

        match self
            .run_single_prompt_with_role(
                "planner",
                "你是严谨的 Agent 工程复盘专家，只基于真实统计数据提出可执行、克制的改进建议。",
                &prompt,
                ReasoningEffort::Medium,
                cancel,
                tx,
            )
            .await
        {
            Ok(Some(report)) => {
                let _ = mark_reflect_completed(&self.workspace_root);
                // 从末尾 JSON 块提取经验并直接自动沉淀（免手动审批，可随时 /forget 撤销）
                let mut saved_count = 0usize;
                if let Some(json_start) = report.rfind("```json") {
                    let snippet = &report[json_start..];
                    let val = gcode_models::json_repair::parse_tool_arguments(snippet);
                    if let Some(arr) = val.as_array() {
                        for item in arr.iter().take(3) {
                            let scope = item
                                .get("scope")
                                .and_then(|v| v.as_str())
                                .unwrap_or("project");
                            let text = item
                                .get("text")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .trim();
                            if self.auto_save_memory_item(scope, text) {
                                saved_count += 1;
                            }
                        }
                    }
                }
                let footer = if saved_count > 0 {
                    format!(
                        "\n\n---\n已自动将 {saved_count} 条经验写入记忆文件（输入 `/memory` 查看、`/forget <关键词>` 撤销，或 `/reflect reject <原因>` 屏蔽方向）。"
                    )
                } else {
                    "\n\n---\n如对某条提案不满意，可输入 `/reflect reject <原因>` 避免下次重复提议。".to_string()
                };
                format!("{}{footer}", report.trim())
            }
            Ok(None) => "离线复盘已取消或模型未返回有效内容。".to_string(),
            Err(e) => format!("离线复盘失败：{e}"),
        }
    }

    fn build_system_prompt(&self) -> String {
        let mut out = self.system_prompt.clone();
        if let Some(model_notes) = load_model_memory(self.profile.family) {
            out.push_str(&format!("\n\n## 当前模型经验提示\n{model_notes}"));
        }
        if !self.profile.system_nudge.is_empty() {
            out.push_str("\n\n");
            out.push_str(self.profile.system_nudge);
        }
        out
    }
}

/// 生成基础系统提示词，附带运行环境与工作区规则。
pub fn build_default_system_prompt(workspace_root: &Path) -> String {
    let env_guidance = if cfg!(windows) {
        "运行环境（固定）：\n\
         - 操作系统：Windows；`shell` 工具底层执行器为 **Windows PowerShell**（非 bash/sh）。\n\
         - 严禁使用 `&&` 连接命令（PowerShell 5.1 不支持），请使用 `;` 或 `; if ($?) { ... }`。\n\
         - 严禁使用 Linux 专属命令或参数（如 `ls -la`、`cat`、`grep`、`head`、`tail`、`rm -rf`、`sed`）；文件浏览、读取与搜索请优先使用内置工具 `list_dir`、`read_file`、`grep`、`glob`。"
    } else {
        "运行环境（固定）：\n\
         - 操作系统：Unix/Linux/macOS；`shell` 工具底层执行器为 POSIX `sh`。\n\
         - 文件浏览、读取与搜索请优先使用内置工具 `list_dir`、`read_file`、`grep`、`glob`。"
    };

    let mut prompt = format!(
        "你是 `gcode`，一个严谨、高效的终端编程 Agent。\n\
         {env_guidance}\n\n\
         核心工作纪律：\n\
         1. 修改任何代码前，先用 `grep`/`glob` 定位，再用 `read_file` 读取目标行范围。\n\
         2. `read_file` 会在每行前输出 `<行号>:<4位哈希>|` 锚点；调用 `edit_file` 时优先使用 `start_anchor`/`end_anchor` + `new_content` 进行精确修改，无需复述原代码。每次 `edit_file` 成功后会返回改动区域最新的 Hashline 锚点，连续编辑请直接使用返回的新锚点。\n\
         3. 修改完成后，主动用 `shell` 运行相关构建或测试验证结果；只陈述你实际观察到的文件与命令输出。\n\
         4. 思考过程只做简短规划与决策，严禁在思考中提前写出大段完整代码；确定方案后直接调用 `write_file` 或 `edit_file` 落盘。\n\
         5. 保持回答简洁直接，默认使用中文与用户交流。\n\
         6. 回复中引用本地文件、报告、文档、代码或图片/视频时，优先使用可点击 Markdown 链接 `[文件名](file:///绝对路径)`（Windows 路径用正斜杠 `/`；代码可附 `#L10-L25`），桌面端点击即可在右侧预览面板直接查看，无需让用户手动执行打开命令。"
    );

    if let Some(user_mem) = load_user_memory() {
        prompt.push_str(&format!(
            "\n\n## 用户个人画像 (~/.gcode/USER.md)\n{user_mem}"
        ));
    }

    for rule_file in ["GCODE.md", "AGENTS.md"] {
        let path = workspace_root.join(rule_file);
        if let Ok(content) = std::fs::read_to_string(&path)
            && !content.trim().is_empty()
        {
            prompt.push_str(&format!("\n\n## 项目规则 ({rule_file})\n{content}"));
        }
    }

    if let Some(mem) = load_base_workspace_memory(workspace_root) {
        prompt.push_str(&format!("\n\n## 项目长期记忆 (.gcode/MEMORY.md)\n{mem}"));
    }

    let cfg = gcode_models::load_gcode_config(workspace_root);
    let skills: Vec<_> = discover_skills(workspace_root)
        .into_iter()
        .filter(|s| !cfg.disabled_skills.iter().any(|d| d == &s.name))
        .collect();
    if let Some(skills_section) = format_skills_prompt(&skills) {
        prompt.push_str("\n\n");
        prompt.push_str(&skills_section);
    }

    prompt
}

#[cfg(test)]
#[path = "loop_engine_tests.rs"]
mod tests;
