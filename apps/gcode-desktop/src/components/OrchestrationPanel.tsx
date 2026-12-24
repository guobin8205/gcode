import React, { useEffect, useMemo, useRef, useState } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import {
  AlertTriangle,
  ArrowLeft,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  GitBranch,
  GitMerge,
  Layers,
  Loader2,
  RefreshCw,
  Send,
  Square,
  Terminal,
  Trash2,
  XCircle,
} from "lucide-react";
import type { RunRecordDto, RunTaskDto, TaskStatus } from "../types";

export function workerStatusMeta(status: TaskStatus): {
  label: string;
  pillClass: string;
  icon: React.ReactNode;
} {
  switch (status) {
    case "running":
      return {
        label: "运行中",
        pillClass: "border-sky-500/40 bg-sky-500/10 text-sky-400",
        icon: <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-sky-400" />,
      };
    case "waiting_input":
      return {
        label: "待决策",
        pillClass: "border-amber-500/50 bg-amber-500/15 text-amber-400",
        icon: <AlertTriangle className="h-3.5 w-3.5 shrink-0 text-amber-400" />,
      };
    case "ready":
      return {
        label: "待验收",
        pillClass: "border-emerald-500/40 bg-emerald-500/10 text-emerald-400",
        icon: <CheckCircle2 className="h-3.5 w-3.5 shrink-0 text-emerald-400" />,
      };
    case "merged":
      return {
        label: "已合并",
        pillClass: "border-violet-500/40 bg-violet-500/10 text-violet-400",
        icon: <GitMerge className="h-3.5 w-3.5 shrink-0 text-violet-400" />,
      };
    case "failed":
      return {
        label: "失败",
        pillClass: "border-rose-500/40 bg-rose-500/10 text-rose-400",
        icon: <XCircle className="h-3.5 w-3.5 shrink-0 text-rose-400" />,
      };
    case "cancelled":
      return {
        label: "已取消",
        pillClass: "border-[var(--border-subtle)] bg-[var(--bg-elevated)] text-[var(--text-muted)]",
        icon: <Square className="h-3 w-3 shrink-0 text-[var(--text-muted)]" />,
      };
    default:
      return {
        label: "排队中",
        pillClass: "border-[var(--border-subtle)] bg-[var(--bg-elevated)] text-[var(--text-muted)]",
        icon: <Clock className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />,
      };
  }
}

export function workerBackendBadge(backend: string): string {
  switch (backend) {
    case "codex":
      return "border-emerald-500/30 bg-emerald-500/10 text-emerald-400";
    case "agy":
      return "border-indigo-500/30 bg-indigo-500/10 text-indigo-400";
    default:
      return "border-[var(--border-subtle)] bg-[var(--bg-elevated)] text-[var(--text-secondary)]";
  }
}

/** 清理历史已落盘的过长 escalation（截断到 --- 或 ## 正文之前） */
function cleanEscalationText(raw: string): string {
  const trimmed = raw.trim();
  let end = trimmed.length;
  for (const sep of ["\n---", " --- ", "\n## ", "\n# "]) {
    const idx = trimmed.indexOf(sep);
    if (idx > 0 && idx < end) end = idx;
  }
  const head = trimmed.slice(0, end).trim();
  return head.length > 700 ? `${head.slice(0, 700)}…` : head;
}

type LogBlock =
  | { kind: "turn"; label: string }
  | { kind: "steer"; text: string }
  | {
      kind: "activity";
      lines: string[];
      readCount: number;
      cmdCount: number;
      editCount: number;
      otherCount: number;
      lastAction: string;
    }
  | { kind: "markdown"; text: string };

function isActivityLine(line: string): boolean {
  const t = line.trim();
  return (
    t.startsWith("[step ") ||
    t.startsWith("[agy]") ||
    t.startsWith("[codex]") ||
    t.startsWith("[tool]") ||
    t.startsWith("[tool ✓]") ||
    t.startsWith("[cmd]") ||
    t.startsWith("[edit]") ||
    t.startsWith("[think]") ||
    t.startsWith("[stderr]") ||
    t.startsWith("[error]")
  );
}

/** 将原始 Worker 日志解析为「轮次分隔 / 折叠工具过程卡片 / Markdown 正文」结构 */
function parseWorkerLogBlocks(raw: string): {
  blocks: LogBlock[];
  liveAction: string | null;
} {
  if (!raw.trim()) return { blocks: [], liveAction: null };
  const lines = raw.split(/\r?\n/);
  const blocks: LogBlock[] = [];
  let liveAction: string | null = null;

  const pushActivity = (line: string) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    if (trimmed.includes("→ ") || trimmed.startsWith("[cmd]") || trimmed.startsWith("[tool] ")) {
      liveAction = trimmed
        .replace(/^\[step \d+\]\s*→\s*/, "")
        .replace(/^\[tool\]\s*/, "")
        .replace(/^\[cmd\]\s*/, "");
    }
    let last = blocks[blocks.length - 1];
    if (!last || last.kind !== "activity") {
      last = {
        kind: "activity",
        lines: [],
        readCount: 0,
        cmdCount: 0,
        editCount: 0,
        otherCount: 0,
        lastAction: "",
      };
      blocks.push(last);
    }
    last.lines.push(trimmed);
    last.lastAction = trimmed;
    if (
      trimmed.includes("→ read_file") ||
      trimmed.includes("→ view_file") ||
      trimmed.startsWith("[tool] read_file") ||
      trimmed.startsWith("[tool] view_file")
    ) {
      last.readCount++;
    } else if (
      trimmed.includes("→ run_command") ||
      trimmed.startsWith("[tool] run_command") ||
      trimmed.startsWith("[cmd]")
    ) {
      last.cmdCount++;
    } else if (
      trimmed.includes("→ edit_file") ||
      trimmed.includes("→ write_file") ||
      trimmed.includes("→ replace_file") ||
      trimmed.startsWith("[tool] edit_file") ||
      trimmed.startsWith("[tool] write_file") ||
      trimmed.startsWith("[tool] replace_file") ||
      trimmed.startsWith("[edit]")
    ) {
      last.editCount++;
    } else if (trimmed.includes("→ ") || trimmed.startsWith("[tool] ")) {
      last.otherCount++;
    }
  };

  const pushMarkdown = (line: string) => {
    const last = blocks[blocks.length - 1];
    if (last && last.kind === "markdown") {
      last.text = `${last.text}\n${line}`;
    } else if (line.trim()) {
      blocks.push({ kind: "markdown", text: line });
    }
  };

  for (const line of lines) {
    const t = line.trim();
    if (t.startsWith("=== ") && t.endsWith(" ===")) {
      blocks.push({ kind: "turn", label: t.slice(4, -4).trim() });
      continue;
    }
    if (t.startsWith(">>> 追发指令:")) {
      blocks.push({ kind: "steer", text: t.replace(/^>>> 追发指令:\s*/, "") });
      continue;
    }
    if (isActivityLine(line)) {
      pushActivity(line);
      continue;
    }
    pushMarkdown(line);
  }

  return { blocks, liveAction };
}

const ActivityGroupCard: React.FC<{
  block: Extract<LogBlock, { kind: "activity" }>;
}> = ({ block }) => {
  const [open, setOpen] = useState(false);
  const parts: string[] = [];
  if (block.readCount > 0) parts.push(`查阅 ${block.readCount} 个文件`);
  if (block.cmdCount > 0) parts.push(`执行 ${block.cmdCount} 次命令`);
  if (block.editCount > 0) parts.push(`修改 ${block.editCount} 处文件`);
  if (block.otherCount > 0) parts.push(`${block.otherCount} 次其他工具`);
  const summaryText =
    parts.length > 0 ? parts.join(" · ") : `${block.lines.length} 条过程日志`;

  return (
    <div className="my-2 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-sidebar)]/50">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center justify-between gap-2 px-3 py-2 text-left text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)]/60 hover:text-[var(--text-primary)]"
      >
        <span className="flex items-center gap-2 min-w-0">
          {open ? (
            <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
          ) : (
            <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
          )}
          <Terminal className="h-3.5 w-3.5 shrink-0 text-sky-400/80" />
          <span className="font-medium">执行过程</span>
          <span className="text-[var(--text-muted)]">{summaryText}</span>
        </span>
        <span className="shrink-0 text-[11px] text-[var(--text-muted)]">
          {open ? "收起明细" : "展开明细"}
        </span>
      </button>
      {open && (
        <pre className="max-h-72 overflow-y-auto border-t border-[var(--border-subtle)] px-3 py-2 font-mono text-[11px] leading-relaxed text-[var(--text-secondary)] whitespace-pre-wrap break-words">
          {block.lines.join("\n")}
        </pre>
      )}
    </div>
  );
};

interface OrchestrationStatusStripProps {
  runs: RunRecordDto[];
  onOpenWorker: (runId: string, taskId: string) => void;
}

/**
 * 主会话顶部的超轻单行编排状态条（不再向下展开大抽屉），点击任意任务胶囊即全屏切换至该 Worker 视图。
 */
export const OrchestrationStatusStrip: React.FC<OrchestrationStatusStripProps> = ({
  runs,
  onOpenWorker,
}) => {
  const activeRun = runs[0];
  if (!activeRun) return null;

  const doneCount = activeRun.tasks.filter(
    (t) => t.status === "ready" || t.status === "merged"
  ).length;

  return (
    <div className="flex items-center gap-2 border-b border-[var(--border-subtle)] bg-[var(--bg-sidebar)]/60 px-3 py-1.5 text-xs overflow-x-auto">
      <div className="flex shrink-0 items-center gap-1.5 text-[var(--text-secondary)] font-medium">
        <Layers className="h-3.5 w-3.5 text-sky-400" />
        <span>编排</span>
        <span className="font-mono text-[11px] text-[var(--text-muted)]">
          {doneCount}/{activeRun.tasks.length}
        </span>
      </div>

      <div className="flex items-center gap-1.5 min-w-0">
        {activeRun.tasks.map((task) => {
          const meta = workerStatusMeta(task.status);
          return (
            <button
              key={task.id}
              type="button"
              onClick={() => onOpenWorker(activeRun.run_id, task.id)}
              className={`inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-[11px] transition hover:brightness-110 ${meta.pillClass}`}
              title={`点击全屏查看 ${task.id} (${task.backend}) · ${task.title}`}
            >
              {meta.icon}
              <span className="font-mono font-semibold">{task.id}</span>
              <span className="opacity-75">{task.backend}</span>
              <span className="max-w-[140px] truncate">{task.title}</span>
            </button>
          );
        })}
      </div>
    </div>
  );
};

interface WorkerDetailViewProps {
  run: RunRecordDto;
  task: RunTaskDto;
  log: string;
  logLoading: boolean;
  onBackToCoordinator: () => void;
  onSelectTask: (runId: string, taskId: string) => void;
  onRefreshLog: (runId: string, taskId: string) => void;
  onSteerTask: (runId: string, taskId: string, message: string) => Promise<void>;
  onCancelTask: (runId: string, taskId: string) => Promise<void>;
  onMergeTask: (runId: string, taskId: string) => Promise<void>;
  onOpenTaskDiff: (runId: string, task: RunTaskDto) => void;
  onCleanupRun: (runId: string) => Promise<void>;
}

/**
 * Orca + Antigravity 风格全屏 Worker 视图：底层工具折叠成过程卡片，正文与待决策用 Markdown 清晰排版。
 */
export const WorkerDetailView: React.FC<WorkerDetailViewProps> = ({
  run,
  task,
  log,
  logLoading,
  onBackToCoordinator,
  onSelectTask,
  onRefreshLog,
  onSteerTask,
  onCancelTask,
  onMergeTask,
  onOpenTaskDiff,
  onCleanupRun,
}) => {
  const [steerInput, setSteerInput] = useState("");
  const [busyAction, setBusyAction] = useState(false);
  const [escalationExpanded, setEscalationExpanded] = useState(true);
  const logRef = useRef<HTMLDivElement | null>(null);
  const meta = workerStatusMeta(task.status);

  const { blocks, liveAction } = useMemo(() => parseWorkerLogBlocks(log), [log]);
  const escalationDisplay = useMemo(
    () => (task.escalation ? cleanEscalationText(task.escalation) : null),
    [task.escalation]
  );

  useEffect(() => {
    if (logRef.current && task.status === "running") {
      logRef.current.scrollTop = logRef.current.scrollHeight;
    }
  }, [log, task.id, task.status]);

  const handleSteerSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!steerInput.trim() || busyAction) return;
    const msg = steerInput.trim();
    setBusyAction(true);
    try {
      await onSteerTask(run.run_id, task.id, msg);
      setSteerInput("");
    } finally {
      setBusyAction(false);
    }
  };

  return (
    <div className="flex flex-1 flex-col min-h-0 bg-[var(--bg-primary)]">
      {/* Worker 顶部信息与操作栏 */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border-subtle)] bg-[var(--bg-sidebar)]/50 px-4 py-2.5">
        <div className="flex items-center gap-2.5 min-w-0">
          <button
            type="button"
            onClick={onBackToCoordinator}
            className="inline-flex shrink-0 items-center gap-1 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-2.5 py-1 text-xs font-medium text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <ArrowLeft className="h-3.5 w-3.5" />
            返回主会话
          </button>

          <span className="inline-flex items-center gap-1.5 font-mono text-sm font-semibold text-[var(--text-primary)]">
            {meta.icon}
            {task.id}
          </span>
          <span
            className={`rounded border px-1.5 py-0.5 text-[11px] font-medium ${workerBackendBadge(
              task.backend
            )}`}
          >
            {task.backend}
          </span>
          <span className="truncate text-sm font-medium text-[var(--text-primary)]">
            {task.title}
          </span>
          <span
            className={`rounded-full border px-2 py-0.5 text-[11px] ${meta.pillClass}`}
          >
            {meta.label}
          </span>
          {task.branch && (
            <span className="hidden sm:inline-flex items-center gap-1 rounded bg-[var(--bg-elevated)] px-2 py-0.5 font-mono text-[11px] text-[var(--text-muted)]">
              <GitBranch className="h-3 w-3" />
              {task.branch}
            </span>
          )}
        </div>

        <div className="flex items-center gap-1.5 shrink-0">
          <button
            type="button"
            onClick={() => onRefreshLog(run.run_id, task.id)}
            className="inline-flex items-center gap-1 rounded-md border border-[var(--border-subtle)] px-2.5 py-1 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            title="刷新输出日志"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${logLoading ? "animate-spin" : ""}`} />
            刷新
          </button>
          {(task.use_worktree || task.changed_files.length > 0) && (
            <button
              type="button"
              onClick={() => onOpenTaskDiff(run.run_id, task)}
              className="inline-flex items-center gap-1 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-2.5 py-1 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
              title="在右侧 Diff 面板查看改动并支持行级批注打回"
            >
              <GitBranch className="h-3.5 w-3.5 text-sky-400" />
              查看 Diff
              {task.changed_files.length > 0 && (
                <span className="font-mono text-[11px] text-[var(--text-muted)]">
                  ({task.changed_files.length})
                </span>
              )}
            </button>
          )}
          {task.status === "running" && (
            <button
              type="button"
              disabled={busyAction}
              onClick={async () => {
                setBusyAction(true);
                try {
                  await onCancelTask(run.run_id, task.id);
                } finally {
                  setBusyAction(false);
                }
              }}
              className="inline-flex items-center gap-1 rounded-md border border-rose-500/40 bg-rose-500/10 px-2.5 py-1 text-xs font-medium text-rose-400 transition hover:bg-rose-500/20 disabled:opacity-50"
            >
              <Square className="h-3 w-3" />
              中止
            </button>
          )}
          {task.status === "ready" && task.branch && (
            <button
              type="button"
              disabled={busyAction}
              onClick={async () => {
                setBusyAction(true);
                try {
                  await onMergeTask(run.run_id, task.id);
                } finally {
                  setBusyAction(false);
                }
              }}
              className="inline-flex items-center gap-1 rounded-md border border-emerald-500/40 bg-emerald-500/15 px-2.5 py-1 text-xs font-medium text-emerald-400 transition hover:bg-emerald-500/25 disabled:opacity-50"
            >
              <GitMerge className="h-3.5 w-3.5" />
              合并分支
            </button>
          )}
          <button
            type="button"
            onClick={() => void onCleanupRun(run.run_id)}
            className="inline-flex items-center justify-center rounded-md border border-[var(--border-subtle)] p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            title="清理该编排单已结束任务的临时 worktree"
          >
            <Trash2 className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* 同一次 Run 内的任务快速切换条 */}
      {run.tasks.length > 1 && (
        <div className="flex items-center gap-1.5 border-b border-[var(--border-subtle)] bg-[var(--bg-sidebar)]/30 px-4 py-1.5 overflow-x-auto text-xs">
          <span className="shrink-0 text-[11px] text-[var(--text-muted)]">同组任务：</span>
          {run.tasks.map((t) => {
            const tm = workerStatusMeta(t.status);
            const active = t.id === task.id;
            return (
              <button
                key={t.id}
                type="button"
                onClick={() => onSelectTask(run.run_id, t.id)}
                className={`inline-flex shrink-0 items-center gap-1 rounded-md border px-2 py-0.5 text-[11px] transition ${
                  active
                    ? "border-sky-500/60 bg-sky-500/15 text-[var(--text-primary)] font-medium"
                    : "border-[var(--border-subtle)] bg-[var(--bg-elevated)] text-[var(--text-secondary)] hover:bg-[var(--bg-hover)]"
                }`}
              >
                {tm.icon}
                <span className="font-mono">{t.id}</span>
                <span className="max-w-[120px] truncate">{t.title}</span>
              </button>
            );
          })}
        </div>
      )}

      {/* 紧凑可折叠的「待决策」卡片（限高可滚 + Markdown 渲染，不再占满全屏） */}
      {escalationDisplay && (
        <div className="border-b border-amber-500/30 bg-amber-500/10 px-4 py-2">
          <div className="mx-auto max-w-4xl">
            <button
              type="button"
              onClick={() => setEscalationExpanded((v) => !v)}
              className="flex w-full items-center justify-between gap-2 text-xs font-medium text-amber-300"
            >
              <span className="flex items-center gap-1.5">
                <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
                <span>
                  {task.id.toUpperCase() === "T0"
                    ? "架构师需要你拍板（可在下方回复，或返回主会话决策）"
                    : "已上报给架构师 T0 内部决策中（无需手动干预，也可在此直接插话）"}
                </span>
              </span>
              <span className="text-[11px] opacity-80">
                {escalationExpanded ? "收起" : "展开"}
              </span>
            </button>
            {escalationExpanded && (
              <div className="mt-1.5 max-h-40 overflow-y-auto rounded-md border border-amber-500/20 bg-[var(--bg-primary)]/70 px-3 py-2 text-xs leading-relaxed text-[var(--text-primary)] markdown-body">
                <ReactMarkdown remarkPlugins={[remarkGfm]}>
                  {escalationDisplay}
                </ReactMarkdown>
              </div>
            )}
          </div>
        </div>
      )}

      {task.last_error && (
        <div className="border-b border-rose-500/30 bg-rose-500/10 px-4 py-2 text-xs text-rose-300">
          <div className="mx-auto max-w-4xl">
            <strong className="mr-1.5">[执行异常]</strong>
            {task.last_error}
          </div>
        </div>
      )}

      {/* 主内容流：过程卡片折叠 + 正文 Markdown 排版 */}
      <div ref={logRef} className="flex-1 overflow-y-auto px-5 py-4">
        <div className="mx-auto max-w-4xl space-y-3">
          <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)]/60 px-3.5 py-2 text-xs text-[var(--text-secondary)]">
            <div className="flex flex-wrap items-center gap-3 text-[11px] text-[var(--text-muted)]">
              <span>编排目标：{run.goal}</span>
              {task.deps.length > 0 && <span>依赖：{task.deps.join(", ")}</span>}
              {task.turns > 0 && <span>Turn {task.turns}</span>}
              {task.worker_session_id && (
                <span className="font-mono">
                  会话：{task.worker_session_id.slice(0, 10)}
                </span>
              )}
            </div>
          </div>

          {blocks.length === 0 ? (
            <div className="py-8 text-center text-sm text-[var(--text-muted)]">
              {logLoading ? "正在加载执行记录..." : "等待 Worker 输出…"}
            </div>
          ) : (
            blocks.map((block, idx) => {
              if (block.kind === "turn") {
                return (
                  <div
                    key={idx}
                    className="flex items-center gap-2 pt-2 text-[11px] text-[var(--text-muted)]"
                  >
                    <div className="h-px flex-1 bg-[var(--border-subtle)]" />
                    <span>{block.label}</span>
                    <div className="h-px flex-1 bg-[var(--border-subtle)]" />
                  </div>
                );
              }
              if (block.kind === "steer") {
                return (
                  <div
                    key={idx}
                    className="rounded-lg border border-sky-500/30 bg-sky-500/10 px-3.5 py-2 text-xs text-[var(--text-primary)]"
                  >
                    <div className="mb-1 text-[11px] font-medium text-sky-400">追发指令</div>
                    <div className="whitespace-pre-wrap">{block.text}</div>
                  </div>
                );
              }
              if (block.kind === "activity") {
                return <ActivityGroupCard key={idx} block={block} />;
              }
              return (
                <div
                  key={idx}
                  className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-sidebar)]/40 px-4 py-3 text-sm leading-relaxed text-[var(--text-primary)] markdown-body overflow-x-auto"
                >
                  <ReactMarkdown remarkPlugins={[remarkGfm]}>{block.text}</ReactMarkdown>
                </div>
              );
            })
          )}

          {/* 运行中底部轻量实时状态条（Antigravity 风格） */}
          {task.status === "running" && (
            <div className="flex items-center gap-2 rounded-lg border border-sky-500/30 bg-sky-500/10 px-3 py-2 text-xs text-sky-300">
              <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin" />
              <span className="truncate">
                {liveAction ? `正在执行：${liveAction}` : "Worker 思考与执行中…"}
              </span>
            </div>
          )}
        </div>
      </div>

      {/* 底部统一风格输入框 */}
      <div className="border-t border-[var(--border-subtle)] bg-[var(--bg-primary)] px-4 py-3">
        <form
          onSubmit={(e) => void handleSteerSubmit(e)}
          className="mx-auto flex max-w-4xl items-center gap-2 rounded-xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] px-3 py-2 focus-within:border-sky-500/60"
        >
          <input
            type="text"
            value={steerInput}
            onChange={(e) => setSteerInput(e.target.value)}
            disabled={busyAction}
            placeholder={
              task.status === "running"
                ? `给运行中的 ${task.id} (${task.backend}) 补充要求…发送后将中止本轮并 resume 续跑`
                : `给 ${task.id} (${task.backend}) 回复决策或追发返工要求（自动保留上下文）…`
            }
            className="flex-1 bg-transparent text-sm text-[var(--text-primary)] placeholder:text-[var(--text-muted)] outline-none disabled:opacity-50"
          />
          <button
            type="submit"
            disabled={!steerInput.trim() || busyAction}
            className="inline-flex items-center gap-1.5 rounded-lg bg-sky-500 px-3 py-1.5 text-xs font-medium text-white transition hover:bg-sky-400 disabled:opacity-40"
          >
            <Send className="h-3.5 w-3.5" />
            {task.status === "running" ? "插话改向" : "发送"}
          </button>
        </form>
      </div>
    </div>
  );
};
