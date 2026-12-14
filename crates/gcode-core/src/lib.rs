pub mod ask_user;
pub mod compaction;
pub mod event_store;
pub mod governance;
pub mod hooks;
pub mod loop_engine;
pub mod mcp;
pub mod memory;
pub mod snapshot;
pub mod subagent;

pub fn init_diagnostics() -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let dir = gcode_protocol::gcode_home_dir()?.join("logs");
    let appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("gcode")
        .filename_suffix("log")
        .max_log_files(7)
        .build(dir)
        .ok()?;
    let (writer, guard) = tracing_appender::non_blocking(appender);
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .try_init()
        .ok()?;
    Some(guard)
}

pub use ask_user::AskUserTool;
pub use compaction::CompactionReport;
pub use event_store::{EventStore, SessionStats, SessionSummary};
pub use governance::{
    ApprovalHandler, ApprovalOutcome, AutoApproveHandler, AutoQuestionHandler,
    ChannelApprovalHandler, ChannelQuestionHandler, PermissionDecision, PermissionMode,
    PermissionPolicy, QuestionHandler,
};
pub use hooks::{HookRule, HookRunner, HooksConfig, PreHookDecision};
pub use loop_engine::{AgentRuntime, HandoffReport, RollbackReport, build_default_system_prompt};
pub use mcp::{McpConfigFile, McpManager, McpServerConfig, McpServerStatus};
pub use memory::{
    MemoryInboxItem, MemoryScope, ModelPerformanceStats, QuickMemoryAction, ReflectReminderStatus,
    SituationalMemory, accept_memory_inbox, add_memory_entry, collect_recent_feedback_summary,
    compute_reflect_reminder, compute_workspace_model_stats, detect_user_correction,
    drop_memory_inbox, forget_memory_entries, format_memory_inbox, format_memory_overview,
    format_model_stats_report, load_base_workspace_memory, load_memory_inbox, load_model_memory,
    load_user_memory, load_workspace_memory, mark_reflect_completed, match_situational_memories,
    parse_quick_memory_command, push_memory_inbox, record_reflect_rejection, reflect_rejected_path,
    split_workspace_memory,
};
pub use subagent::SpawnAgentTool;

mod project_trust;
mod state_file;
pub use project_trust::{is_project_trusted, set_project_trusted};
