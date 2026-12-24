export interface TokenUsage {
  prompt_tokens: number;
  completion_tokens: number;
  cache_hit_tokens: number;
}

export interface ToolCall {
  id: string;
  name: string;
  arguments: Record<string, unknown>;
}

export interface ImageAttachment {
  path: string;
  mime_type: string;
}

export type EventKind =
  | {
      type: "session_started";
      session_id: string;
      workspace: string;
      model_id: string;
    }
  | {
      type: "turn_started";
      user_input: string;
      git_tree_hash?: string | null;
      images?: ImageAttachment[];
    }
  | {
      type: "assistant_message";
      content: string;
      reasoning_content?: string | null;
      tool_calls: ToolCall[];
      usage: TokenUsage;
    }
  | {
      type: "tool_result";
      call_id: string;
      tool_name: string;
      output: string;
      is_error: boolean;
      images?: ImageAttachment[];
    }
  | {
      type: "turn_finished";
      aborted: boolean;
    }
  | {
      type: "compaction_performed";
      summary?: string;
    }
  | {
      type: "turn_forked";
      target_turn_id: number;
    }
  | {
      type: "error";
      message: string;
    };

export interface SessionEvent {
  seq: number;
  timestamp: string;
  turn_id: number;
  step_id?: number | null;
  ignorable?: boolean;
  kind: EventKind;
}

export interface SessionItemDto {
  session_id: string;
  turns: number;
  preview: string;
  title?: string | null;
  pinned?: boolean;
  updated_at_ms?: number;
}

export interface ProjectThreadsDto {
  path: string;
  name: string;
  sessions: SessionItemDto[];
}

export interface RecentThreadDto {
  workspace: string;
  workspace_name: string;
  session_id: string;
  turns: number;
  preview: string;
  title?: string | null;
  pinned?: boolean;
  updated_at_ms: number;
}

export interface ToolItemDto {
  name: string;
  description: string;
  is_builtin?: boolean;
  enabled?: boolean;
}

export interface SkillItemDto {
  name: string;
  description: string;
  source: string;
  path: string;
  triggers: string[];
  enabled: boolean;
}

export interface PendingApprovalDto {
  call_id: string;
  tool_name: string;
  summary: string;
}

export interface PendingQuestionDto {
  call_id: string;
  question: string;
  options: string[];
}

export interface ActiveToolDto {
  tool_name: string;
  action: string;
}

export interface RunningSessionDto {
  workspace: string;
  session_id: string;
  has_pending_input: boolean;
  pending_kind?: "approval" | "question" | null;
  pending_summary?: string | null;
}

export interface QuotaLimitDto {
  label: string;
  percentage: number;
  next_reset_ms?: number | null;
  reset_text?: string | null;
  level: "ok" | "warn" | "danger" | string;
}

export interface QuotaItemDto {
  profile: string;
  provider_kind: "deepseek" | "zhipu" | "moonshot" | string;
  label: string;
  level: "ok" | "warn" | "danger" | string;
  detail: string;
  limits: QuotaLimitDto[];
  balance?: number | null;
  currency?: string | null;
  updated_at_ms: number;
}

export interface AutomationRunRecord {
  run_id: string;
  started_at_ms: number;
  finished_at_ms?: number | null;
  status: "running" | "success" | "failed" | string;
  session_id: string;
  workspace: string;
  summary?: string | null;
  error?: string | null;
}

export interface AutomationTaskDto {
  workspace_trusted?: boolean;
  id: string;
  name: string;
  workspace: string;
  prompt: string;
  schedule_kind: "daily" | "weekly" | "interval" | "manual";
  time_of_day?: string | null;
  weekdays: number[];
  interval_minutes?: number | null;
  enabled: boolean;
  profile?: string | null;
  created_at_ms: number;
  updated_at_ms: number;
  last_run_at_ms?: number | null;
  last_status?: "running" | "success" | "failed" | string | null;
  last_session_id?: string | null;
  next_run_at_ms?: number | null;
  recent_runs: AutomationRunRecord[];
}

export interface ProfileItemDto {
  name: string;
  model_id: string;
  models?: string[];
  base_url?: string;
  protocol?: string;
  has_api_key?: boolean;
  source?: string;
  editable?: boolean;
}

export interface AppStateSnapshot {
  workspace: string;
  workspace_name: string;
  project_trusted: boolean;
  is_no_project?: boolean;
  current_session_id: string;
  model_id: string;
  current_profile: string | null;
  available_profiles: string[];
  profile_items: ProfileItemDto[];
  permission_mode: string;
  reasoning_effort: string;
  context_window: number;
  is_running: boolean;
  queued_count: number;
  streaming_text?: string;
  streaming_reasoning?: string;
  active_tool?: ActiveToolDto | null;
  running_sessions?: RunningSessionDto[];
  last_usage: TokenUsage;
  events: SessionEvent[];
  events_included: boolean;
  sessions: SessionItemDto[];
  projects?: ProjectThreadsDto[];
  recent_threads?: RecentThreadDto[];
  tools: ToolItemDto[];
  skills?: SkillItemDto[];
  mcp_status: string;
  pending_approval: PendingApprovalDto | null;
  pending_question: PendingQuestionDto | null;
  inbox_count?: number;
  reflect_due_count?: number;
  coordinator_backend?: string | null;
}

export interface OrchestrationConfigDto {
  coordinator_backend: "agy" | "codex" | "session" | string;
  default_worker_backend: "auto" | "agy" | "codex" | "gcode" | string;
  reviewer_backend: "codex" | "agy" | "none" | string;
  max_concurrent_workers: number;
  escalation_policy: "coordinator_first" | "always_ask_user" | string;
  default_worktree: boolean;
  low_quota_threshold: number;
}

export type ServerNotification =
  | { type: "task_finished"; session_id?: string; workspace?: string }
  | { type: "event_appended"; event: SessionEvent; session_id?: string; workspace?: string }
  | {
      type: "stream_delta";
      turn_id: number;
      step_id: number;
      text_delta?: string | null;
      reasoning_delta?: string | null;
      session_id?: string;
      workspace?: string;
    }
  | {
      type: "approval_required";
      call_id: string;
      tool_name: string;
      summary: string;
      session_id?: string;
      workspace?: string;
    }
  | {
      type: "question_required";
      call_id: string;
      question: string;
      options: string[];
      session_id?: string;
      workspace?: string;
    }
  | {
      type: "tool_started";
      call_id: string;
      tool_name: string;
      action: string;
      session_id?: string;
      workspace?: string;
    }
  | { type: "status_message"; message: string; session_id?: string; workspace?: string }
  | { type: "session_rebuilt"; events: SessionEvent[]; session_id?: string; workspace?: string }
  | { type: "model_switched"; model_id: string; session_id?: string; workspace?: string }
  | { type: "automations_updated" }
  | { type: "runs_updated"; workspace?: string }
  | {
      type: "worker_output";
      workspace?: string;
      run_id: string;
      task_id: string;
      line: string;
    }
  | {
      type: "worker_alert";
      workspace?: string;
      run_id: string;
      task_id: string;
      status: string;
      title: string;
      message: string;
    }
  | {
      type: "browser_open";
      tab_id: string;
      url: string;
      width?: number;
      height?: number;
      label?: string;
    }
  | {
      type: "browser_frame";
      tab_id: string;
      data: string;
      width: number;
      height: number;
    };

export type WorkerBackend = "gcode" | "codex" | "agy";
export type TaskStatus =
  | "pending"
  | "running"
  | "waiting_input"
  | "ready"
  | "merged"
  | "failed"
  | "cancelled";

export interface RunTaskDto {
  id: string;
  title: string;
  prompt: string;
  backend: WorkerBackend;
  deps: string[];
  use_worktree: boolean;
  status: TaskStatus;
  branch?: string | null;
  worktree_path?: string | null;
  base_commit?: string | null;
  worker_session_id?: string | null;
  summary?: string | null;
  escalation?: string | null;
  last_error?: string | null;
  changed_files: string[];
  started_at_ms?: number | null;
  finished_at_ms?: number | null;
  turns: number;
}

export interface RunRecordDto {
  run_id: string;
  workspace: string;
  coordinator_session_id: string;
  goal: string;
  created_at_ms: number;
  updated_at_ms: number;
  tasks: RunTaskDto[];
}

export type ThemeId =
  | "obsidian"
  | "midnight"
  | "graphite"
  | "forest"
  | "light"
  | "warm";

export interface UiPreferences {
  theme: ThemeId;
  /** 界面全局缩放百分比（85 ~ 140，默认 100） */
  uiScale: number;
  /** 对话正文字号（px，默认 14） */
  fontSize: number;
  /** 代码与工具输出字号（px，默认 13） */
  codeFontSize: number;
  /** 对话内容区最大宽度 */
  contentWidth: "standard" | "wide" | "full";
  /** 发送快捷键模式：true 为 Enter 发送，false 为 Ctrl+Enter 发送 */
  sendOnEnter: boolean;
  defaultExpandTools: boolean;
  defaultExpandThinking: boolean;
}
