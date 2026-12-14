use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::media::ImageAttachment;
use crate::message::ToolCall;

/// 记录单次推理 Step 的 Token 消耗与前缀缓存命中指标。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cache_hit_tokens: u64,
    pub cache_miss_tokens: u64,
}

/// 持久化到 `.gcode/sessions/<id>.jsonl` 的只追加（Append-Only）事件信封。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEvent {
    pub seq: u64,
    pub timestamp: DateTime<Utc>,
    pub turn_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<u64>,
    #[serde(default)]
    pub ignorable: bool,
    pub kind: EventKind,
}

/// 隐式反馈信号类型：用于分模型统计与后续轻反思 / `/reflect` 复盘。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackSignal {
    Undo,
    Rollback,
    ApprovalDenied,
    UserCorrection,
    ToolErrorBurst,
    DoomLoop,
    Truncated,
    VerifyFailed,
}

/// 核心领域事件；UI、对话上下文与统计指标均是对该事件流的投影。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    SessionStarted {
        session_id: String,
        workspace: String,
        model_id: String,
    },
    TurnStarted {
        user_input: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        git_tree_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachment>,
    },
    AssistantMessage {
        content: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        reasoning_content: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        anthropic_blocks: Vec<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
        usage: TokenUsage,
        /// 生成该消息的模型 ID（支持 `/model` 热切换后的分模型归因统计）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_id: Option<String>,
    },
    ToolResult {
        call_id: String,
        tool_name: String,
        output: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachment>,
    },
    TurnFinished {
        aborted: bool,
    },
    CompactionPerformed {
        summary: String,
        first_kept_seq: u64,
    },
    /// 对话与磁盘回滚/分叉事件：截断 `target_turn_id` 及之后的活跃轨迹，同时保留完整只追加日志。
    TurnForked {
        target_turn_id: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        restored_git_tree: Option<String>,
    },
    /// 系统内部自动注入的纠偏/续写/验证提示（Model-visible means logged：持久化写入事件流，投影为 User 消息，但不计入用户 Turn）。
    SystemNudge {
        content: String,
    },
    /// 隐式反馈埋点事件（Undo/拒绝/纠正/熔断/截断/验证失败等），供 `/stats models` 与 `/reflect` 使用。
    Feedback {
        signal: FeedbackSignal,
        model_id: String,
        detail: String,
    },
    Error {
        message: String,
    },
}
