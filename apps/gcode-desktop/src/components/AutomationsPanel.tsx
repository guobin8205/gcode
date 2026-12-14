import React, { useState } from "react";
import {
  CalendarClock,
  Play,
  Plus,
  Pencil,
  Trash2,
  Folder,
  ExternalLink,
  CheckCircle2,
  XCircle,
  Loader2,
  Clock,
  ChevronDown,
  ChevronRight,
  X,
  FolderOpen,
} from "lucide-react";
import {
  isTauriEnv,
  pickWorkspaceFolder,
  type UpsertAutomationPayload,
} from "../api";
import type { AutomationTaskDto, ProjectThreadsDto } from "../types";

interface AutomationsPanelProps {
  tasks: AutomationTaskDto[];
  currentWorkspace: string;
  projects: ProjectThreadsDto[];
  trustUpdating: boolean;
  onReviewTrust: (task: AutomationTaskDto) => void;
  onSave: (payload: UpsertAutomationPayload) => Promise<void>;
  onToggle: (id: string, enabled: boolean) => Promise<void>;
  onDelete: (id: string) => Promise<void>;
  onRunNow: (id: string) => Promise<void>;
  onOpenSession: (workspace: string, sessionId: string) => void;
  onClose: () => void;
}

const WEEKDAY_LABELS: Array<{ num: number; label: string }> = [
  { num: 1, label: "一" },
  { num: 2, label: "二" },
  { num: 3, label: "三" },
  { num: 4, label: "四" },
  { num: 5, label: "五" },
  { num: 6, label: "六" },
  { num: 7, label: "日" },
];

function formatScheduleText(t: AutomationTaskDto): string {
  switch (t.schedule_kind) {
    case "daily":
      return `每天 ${t.time_of_day || "09:00"}`;
    case "weekly": {
      const days = (t.weekdays || [])
        .map((d) => WEEKDAY_LABELS.find((w) => w.num === d)?.label)
        .filter(Boolean)
        .join("、");
      return `每周${days || "一"} ${t.time_of_day || "09:00"}`;
    }
    case "interval":
      return `每 ${t.interval_minutes || 60} 分钟`;
    case "manual":
      return "仅手动运行";
    default:
      return t.schedule_kind;
  }
}

function formatDateTime(ms?: number | null): string {
  if (!ms) return "-";
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(
    d.getMinutes()
  )}`;
}

function workspaceBasename(ws: string): string {
  const cleaned = ws.replace(/[\\/]+$/, "");
  const parts = cleaned.split(/[\\/]/);
  return parts[parts.length - 1] || ws;
}

export const AutomationsPanel: React.FC<AutomationsPanelProps> = ({
  tasks,
  currentWorkspace,
  projects,
  onSave,
  onToggle,
  onDelete,
  onRunNow,
  trustUpdating,
  onReviewTrust,
  onOpenSession,
  onClose,
}) => {
  const [editing, setEditing] = useState<UpsertAutomationPayload | null>(null);
  const [saving, setSaving] = useState(false);
  const [expandedRuns, setExpandedRuns] = useState<Record<string, boolean>>({});
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);

  const openCreateModal = () => {
    setEditing({
      name: "",
      workspace: currentWorkspace,
      prompt: "",
      schedule_kind: "daily",
      time_of_day: "08:30",
      weekdays: [1, 2, 3, 4, 5],
      interval_minutes: 60,
      enabled: true,
    });
  };

  const openEditModal = (task: AutomationTaskDto) => {
    setEditing({
      id: task.id,
      name: task.name,
      workspace: task.workspace,
      prompt: task.prompt,
      schedule_kind: task.schedule_kind,
      time_of_day: task.time_of_day || "08:30",
      weekdays: task.weekdays && task.weekdays.length > 0 ? task.weekdays : [1],
      interval_minutes: task.interval_minutes || 60,
      enabled: task.enabled,
      profile: task.profile || undefined,
    });
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!editing || !editing.name.trim() || !editing.prompt.trim()) return;
    setSaving(true);
    try {
      await onSave(editing);
      setEditing(null);
    } finally {
      setSaving(false);
    }
  };

  const toggleWeekday = (num: number) => {
    if (!editing) return;
    const cur = editing.weekdays || [];
    const next = cur.includes(num)
      ? cur.filter((d) => d !== num)
      : [...cur, num].sort((a, b) => a - b);
    setEditing({ ...editing, weekdays: next.length > 0 ? next : [num] });
  };

  return (
    <div className="flex flex-1 flex-col min-w-0 bg-[var(--bg-primary)]">
      {/* 顶栏（与侧边栏顶栏严格 44px 齐平） */}
      <div className="flex h-11 shrink-0 items-center justify-between border-b border-[var(--border-subtle)] px-4">
        <div className="flex items-center gap-2">
          <CalendarClock className="h-4 w-4 text-[var(--text-secondary)]" />
          <span className="text-sm font-semibold text-[var(--text-primary)]">
            定时任务
          </span>
          <span className="rounded-full bg-[var(--bg-elevated)] px-2 py-0.5 text-xs text-[var(--text-muted)] tabular-nums">
            {tasks.length}
          </span>
        </div>

        <div className="flex items-center gap-2">
          <button
            onClick={openCreateModal}
            className="flex items-center gap-1.5 rounded-md bg-[var(--text-primary)] px-3 py-1 text-xs font-medium text-[var(--bg-primary)] transition hover:opacity-90"
          >
            <Plus className="h-3.5 w-3.5" />
            <span>新建任务</span>
          </button>
          <button
            onClick={onClose}
            title="返回对话"
            className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* 任务列表主区 */}
      <div className="flex-1 overflow-y-auto px-6 py-5">
        <div className="mx-auto max-w-4xl space-y-3">
          {tasks.length === 0 ? (
            <div className="flex flex-col items-center justify-center rounded-xl border border-dashed border-[var(--border-strong)] bg-[var(--bg-elevated)]/40 px-6 py-14 text-center">
              <CalendarClock className="h-10 w-10 text-[var(--text-muted)]" />
              <div className="mt-3 text-base font-medium text-[var(--text-primary)]">
                还没有定时任务
              </div>
              <p className="mt-1.5 max-w-md text-xs leading-relaxed text-[var(--text-muted)]">
                你可以让 gcode 按每天、每周或固定间隔自动在后台执行指令（例如每日资讯抓取与总结、定时巡检等）。每次运行都会保存为一条独立会话，随时可点开查看完整过程。
              </p>
              <button
                onClick={openCreateModal}
                className="mt-4 flex items-center gap-1.5 rounded-lg bg-[var(--text-primary)] px-4 py-2 text-xs font-medium text-[var(--bg-primary)] transition hover:opacity-90"
              >
                <Plus className="h-3.5 w-3.5" />
                <span>创建第一个定时任务</span>
              </button>
            </div>
          ) : (
            tasks.map((task) => {
              const isRunning = task.last_status === "running";
              const trustBlocked = task.workspace_trusted === false;
              const isExpanded = Boolean(expandedRuns[task.id]);
              return (
                <div
                  key={task.id}
                  className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)]/70 p-4 transition hover:border-[var(--border-strong)]"
                >
                  <div className="flex items-start justify-between gap-3">
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="text-sm font-semibold text-[var(--text-primary)]">
                          {task.name}
                        </span>
                        {isRunning ? (
                          <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[11px] font-medium text-emerald-400">
                            <Loader2 className="h-3 w-3 animate-spin" />
                            运行中
                          </span>
                        ) : task.last_status === "success" ? (
                          <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/10 px-2 py-0.5 text-[11px] text-emerald-400">
                            <CheckCircle2 className="h-3 w-3" />
                            上次成功
                          </span>
                        ) : task.last_status === "failed" ? (
                          <span className="inline-flex items-center gap-1 rounded-full bg-red-500/10 px-2 py-0.5 text-[11px] text-red-400">
                            <XCircle className="h-3 w-3" />
                            上次失败
                          </span>
                        ) : (
                          <span className="inline-flex items-center gap-1 rounded-full bg-[var(--bg-hover)] px-2 py-0.5 text-[11px] text-[var(--text-muted)]">
                            未运行
                          </span>
                        )}
                      </div>

                      <div className="mt-1.5 flex flex-wrap items-center gap-3 text-xs text-[var(--text-muted)]">
                        <span className="inline-flex items-center gap-1">
                          <Clock className="h-3.5 w-3.5" />
                          {formatScheduleText(task)}
                        </span>
                        <span
                          title={task.workspace}
                          className="inline-flex items-center gap-1"
                        >
                          <Folder className="h-3.5 w-3.5" />
                          {workspaceBasename(task.workspace)}
                        </span>
                        {task.enabled && task.next_run_at_ms && (
                          <span>下次：{formatDateTime(task.next_run_at_ms)}</span>
                        )}
                        {task.last_run_at_ms && (
                          <span>上次：{formatDateTime(task.last_run_at_ms)}</span>
                        )}
                      </div>

                      <p className="mt-2 line-clamp-2 text-xs leading-relaxed text-[var(--text-secondary)]">
                        {task.prompt}
                      </p>
                      {trustBlocked && (
                        <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs">
                          <span className="text-amber-300">工作区未信任，任务无法运行</span>
                          <button type="button" disabled={trustUpdating} onClick={() => onReviewTrust(task)}
                            className="text-[var(--text-primary)] underline underline-offset-2 disabled:opacity-50">
                            查看并信任
                          </button>
                        </div>
                      )}
                    </div>

                    {/* 右侧开关与快捷按钮 */}
                    <div className="flex shrink-0 items-center gap-1.5">
                      <button
                        onClick={() => void onToggle(task.id, !task.enabled)}
                        title={task.enabled ? "已启用（点击暂停）" : "已暂停（点击启用）"}
                        className={`relative inline-flex h-5 w-9 items-center rounded-full transition ${
                          task.enabled
                            ? "bg-emerald-500/80"
                            : "bg-[var(--border-strong)]"
                        }`}
                      >
                        <span
                          className={`inline-block h-3.5 w-3.5 transform rounded-full bg-white transition ${
                            task.enabled ? "translate-x-4.5" : "translate-x-1"
                          }`}
                        />
                      </button>

                      <button
                        onClick={() => void onRunNow(task.id)}
                        disabled={isRunning || trustBlocked}
                        title={trustBlocked ? "需先信任工作区" : "立即运行一次"}
                        className="flex h-7 items-center gap-1 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2 text-xs text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)] disabled:opacity-40"
                      >
                        <Play className="h-3 w-3" />
                        <span>运行</span>
                      </button>

                      {task.last_session_id && (
                        <button
                          onClick={() =>
                            onOpenSession(task.workspace, task.last_session_id!)
                          }
                          title="查看最近一次执行会话"
                          className="flex h-7 items-center gap-1 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                        >
                          <ExternalLink className="h-3 w-3" />
                          <span>会话</span>
                        </button>
                      )}

                      <button
                        onClick={() => openEditModal(task)}
                        title="编辑任务"
                        className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                      >
                        <Pencil className="h-3.5 w-3.5" />
                      </button>

                      {confirmDeleteId === task.id ? (
                        <button
                          onClick={() => {
                            setConfirmDeleteId(null);
                            void onDelete(task.id);
                          }}
                          className="rounded-md bg-red-500/20 px-2 py-1 text-xs font-medium text-red-400 hover:bg-red-500/30"
                        >
                          确认删除
                        </button>
                      ) : (
                        <button
                          onClick={() => setConfirmDeleteId(task.id)}
                          title="删除任务"
                          className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-red-400"
                        >
                          <Trash2 className="h-3.5 w-3.5" />
                        </button>
                      )}
                    </div>
                  </div>

                  {/* 最近执行记录折叠区 */}
                  {task.recent_runs && task.recent_runs.length > 0 && (
                    <div className="mt-3 border-t border-[var(--border-subtle)] pt-2">
                      <button
                        onClick={() =>
                          setExpandedRuns((prev) => ({
                            ...prev,
                            [task.id]: !prev[task.id],
                          }))
                        }
                        className="flex items-center gap-1 text-[11px] text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                      >
                        {isExpanded ? (
                          <ChevronDown className="h-3 w-3" />
                        ) : (
                          <ChevronRight className="h-3 w-3" />
                        )}
                        <span>最近执行记录（{task.recent_runs.length}）</span>
                      </button>

                      {isExpanded && (
                        <div className="mt-2 space-y-1.5">
                          {task.recent_runs.slice(0, 5).map((run) => (
                            <div
                              key={run.run_id}
                              onClick={() =>
                                onOpenSession(run.workspace, run.session_id)
                              }
                              className="flex cursor-pointer items-start justify-between gap-3 rounded-lg bg-[var(--bg-primary)]/70 px-3 py-2 text-xs transition hover:bg-[var(--bg-hover)]"
                            >
                              <div className="min-w-0 flex-1">
                                <div className="flex items-center gap-2">
                                  <span
                                    className={
                                      run.status === "success"
                                        ? "text-emerald-400"
                                        : run.status === "failed"
                                        ? "text-red-400"
                                        : "text-amber-400"
                                    }
                                  >
                                    {run.status === "success"
                                      ? "成功"
                                      : run.status === "failed"
                                      ? "失败"
                                      : "运行中"}
                                  </span>
                                  <span className="text-[var(--text-muted)] tabular-nums">
                                    {formatDateTime(run.started_at_ms)}
                                  </span>
                                </div>
                                {(run.summary || run.error) && (
                                  <div className="mt-0.5 truncate text-[11px] text-[var(--text-secondary)]">
                                    {run.error || run.summary}
                                  </div>
                                )}
                              </div>
                              <ExternalLink className="mt-0.5 h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                            </div>
                          ))}
                        </div>
                      )}
                    </div>
                  )}
                </div>
              );
            })
          )}
        </div>
      </div>

      {/* 新建 / 编辑定时任务弹窗 */}
      {editing && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/55 p-4">
          <form
            onSubmit={handleSubmit}
            className="w-full max-w-lg rounded-xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-5 shadow-2xl space-y-4"
          >
            <div className="flex items-center justify-between">
              <h3 className="text-sm font-semibold text-[var(--text-primary)]">
                {editing.id ? "编辑定时任务" : "新建定时任务"}
              </h3>
              <button
                type="button"
                onClick={() => setEditing(null)}
                className="text-[var(--text-muted)] hover:text-[var(--text-primary)]"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div className="space-y-1">
              <label className="text-xs font-medium text-[var(--text-secondary)]">
                任务名称
              </label>
              <input
                value={editing.name}
                onChange={(e) => setEditing({ ...editing, name: e.target.value })}
                placeholder="例如：每日资讯收集与日报"
                required
                className="w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-3 py-2 text-sm text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
              />
            </div>

            <div className="space-y-1">
              <label className="text-xs font-medium text-[var(--text-secondary)]">
                执行工作区目录
              </label>
              <div className="flex items-center gap-1.5">
                <input
                  value={editing.workspace}
                  onChange={(e) =>
                    setEditing({ ...editing, workspace: e.target.value })
                  }
                  placeholder="工作区绝对路径"
                  className="flex-1 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-3 py-2 text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                />
                {isTauriEnv() && (
                  <button
                    type="button"
                    onClick={() => {
                      void pickWorkspaceFolder().then((picked) => {
                        if (picked) setEditing({ ...editing, workspace: picked });
                      });
                    }}
                    title="选择文件夹"
                    className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-secondary)] hover:bg-[var(--bg-hover)]"
                  >
                    <FolderOpen className="h-4 w-4" />
                  </button>
                )}
              </div>
              {projects.length > 0 && (
                <div className="flex flex-wrap gap-1 pt-1">
                  {projects.slice(0, 6).map((p) => (
                    <button
                      key={p.path}
                      type="button"
                      onClick={() => setEditing({ ...editing, workspace: p.path })}
                      className={`rounded px-2 py-0.5 text-[11px] transition ${
                        editing.workspace === p.path
                          ? "bg-[var(--text-primary)] text-[var(--bg-primary)]"
                          : "bg-[var(--bg-primary)] text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                      }`}
                    >
                      {p.name}
                    </button>
                  ))}
                </div>
              )}
            </div>

            <div className="space-y-2">
              <label className="text-xs font-medium text-[var(--text-secondary)]">
                调度频率
              </label>
              <div className="grid grid-cols-4 gap-1.5">
                {(
                  [
                    { k: "daily", label: "每天" },
                    { k: "weekly", label: "每周" },
                    { k: "interval", label: "间隔" },
                    { k: "manual", label: "仅手动" },
                  ] as const
                ).map((item) => (
                  <button
                    key={item.k}
                    type="button"
                    onClick={() =>
                      setEditing({ ...editing, schedule_kind: item.k })
                    }
                    className={`rounded-lg border px-2 py-1.5 text-xs transition ${
                      editing.schedule_kind === item.k
                        ? "border-[var(--text-primary)] bg-[var(--bg-hover)] font-medium text-[var(--text-primary)]"
                        : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-secondary)]"
                    }`}
                  >
                    {item.label}
                  </button>
                ))}
              </div>

              {(editing.schedule_kind === "daily" ||
                editing.schedule_kind === "weekly") && (
                <div className="flex items-center gap-3 pt-1">
                  <span className="text-xs text-[var(--text-muted)]">触发时间</span>
                  <input
                    type="time"
                    value={editing.time_of_day || "08:30"}
                    onChange={(e) =>
                      setEditing({ ...editing, time_of_day: e.target.value })
                    }
                    className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2.5 py-1 text-xs text-[var(--text-primary)] outline-none"
                  />
                </div>
              )}

              {editing.schedule_kind === "weekly" && (
                <div className="flex items-center gap-1.5 pt-1">
                  <span className="text-xs text-[var(--text-muted)] mr-1">
                    星期
                  </span>
                  {WEEKDAY_LABELS.map((w) => {
                    const active = (editing.weekdays || []).includes(w.num);
                    return (
                      <button
                        key={w.num}
                        type="button"
                        onClick={() => toggleWeekday(w.num)}
                        className={`h-7 w-7 rounded-md text-xs transition ${
                          active
                            ? "bg-[var(--text-primary)] font-medium text-[var(--bg-primary)]"
                            : "bg-[var(--bg-primary)] text-[var(--text-secondary)] hover:bg-[var(--bg-hover)]"
                        }`}
                      >
                        {w.label}
                      </button>
                    );
                  })}
                </div>
              )}

              {editing.schedule_kind === "interval" && (
                <div className="flex items-center gap-2 pt-1">
                  <span className="text-xs text-[var(--text-muted)]">每隔</span>
                  <input
                    type="number"
                    min={1}
                    max={10080}
                    value={editing.interval_minutes || 60}
                    onChange={(e) =>
                      setEditing({
                        ...editing,
                        interval_minutes: Math.max(1, Number(e.target.value) || 60),
                      })
                    }
                    className="w-24 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2.5 py-1 text-xs text-[var(--text-primary)] outline-none"
                  />
                  <span className="text-xs text-[var(--text-muted)]">分钟运行一次</span>
                </div>
              )}
            </div>

            <div className="space-y-1">
              <label className="text-xs font-medium text-[var(--text-secondary)]">
                执行指令（Prompt）
              </label>
              <textarea
                rows={4}
                required
                value={editing.prompt}
                onChange={(e) =>
                  setEditing({ ...editing, prompt: e.target.value })
                }
                placeholder="例如：运行今日信息抓取脚本并按 interests.md 生成中文日报。"
                className="w-full resize-none rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-3 py-2 text-xs leading-relaxed text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
              />
            </div>

            <div className="flex items-center justify-end gap-2 pt-1">
              <button
                type="button"
                onClick={() => setEditing(null)}
                className="rounded-lg px-3 py-1.5 text-xs text-[var(--text-secondary)] hover:bg-[var(--bg-hover)]"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={saving}
                className="rounded-lg bg-[var(--text-primary)] px-4 py-1.5 text-xs font-medium text-[var(--bg-primary)] transition hover:opacity-90 disabled:opacity-50"
              >
                {saving ? "保存中…" : "保存任务"}
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
};
