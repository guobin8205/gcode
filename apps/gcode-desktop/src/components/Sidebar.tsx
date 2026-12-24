import React, { useEffect, useRef, useState } from "react";
import {
  Folder,
  FolderOpen,
  FolderPlus,
  SquarePen,
  Settings,
  Wrench,
  Check,
  X,
  ChevronRight,
  ChevronDown,
  Clock,
  Layers,
  Plus,
  Pin,
  PinOff,
  Pencil,
  CopyPlus,
  FileText,
  Hash,
  FolderSearch,
  Trash2,
  MessageSquare,
  CalendarClock,
  BellRing,
  AlertTriangle,
  ShieldAlert,
  HelpCircle,
} from "lucide-react";
import { isTauriEnv, pickWorkspaceFolder } from "../api";
import type {
  AutomationTaskDto,
  ProjectThreadsDto,
  RecentThreadDto,
  RunRecordDto,
  RunningSessionDto,
  SessionItemDto,
} from "../types";
import { workerStatusMeta } from "./OrchestrationPanel";

interface SidebarProps {
  width: number;
  workspace: string;
  workspaceName: string;
  sessions: SessionItemDto[];
  projects: ProjectThreadsDto[];
  recentThreads: RecentThreadDto[];
  runningSessions: RunningSessionDto[];
  currentSessionId: string;
  toolCount: number;
  automationsCount: number;
  automationsRunningCount: number;
  automationsOpen: boolean;
  automations?: AutomationTaskDto[];
  runs?: RunRecordDto[];
  activeWorker?: { runId: string; taskId: string } | null;
  onSelectWorker?: (runId: string, taskId: string) => void;
  onOpenAutomations: () => void;
  onNewSession: (workspace?: string) => void;
  onOpenSession: (workspace: string, sessionId: string) => void;
  onSwitchWorkspace: (path: string) => void;
  onRemoveProject: (path: string) => void;
  onRenameSession: (workspace: string, sessionId: string, title: string) => void;
  onPinSession: (workspace: string, sessionId: string, pinned: boolean) => void;
  onDuplicateSession: (workspace: string, sessionId: string) => void;
  onCopySessionMarkdown: (workspace: string, sessionId: string) => void;
  onCopySessionId: (sessionId: string) => void;
  onRevealPath: (path: string, selectFile: boolean) => void;
  onDeleteSession: (workspace: string, sessionId: string) => void;
  onOpenSettings: (tab?: "general" | "models" | "permissions" | "tools") => void;
}

type SidebarView = "projects" | "recent";

interface ContextMenuState {
  x: number;
  y: number;
  workspace: string;
  sessionId: string;
  displayTitle: string;
  pinned: boolean;
}

function formatRelativeTime(ms: number, nowMs: number): string {
  if (!ms) return "";
  const diffSec = Math.max(0, Math.floor((nowMs - ms) / 1000));
  if (diffSec < 60) return "刚刚";
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}分钟前`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}小时前`;
  const days = Math.floor(hours / 24);
  if (days < 30) return `${days}天前`;
  const months = Math.floor(days / 30);
  if (months < 12) return `${months}个月前`;
  const years = Math.floor(days / 365);
  return `${years}年前`;
}

const INITIAL_PROJECTS = 6;
const INITIAL_SESSIONS_PER_PROJECT = 5;
const INITIAL_RECENT_THREADS = 8;
const LOAD_MORE_STEP = 10;

export const Sidebar: React.FC<SidebarProps> = ({
  width,
  workspace,
  workspaceName,
  sessions,
  projects,
  recentThreads,
  runningSessions,
  currentSessionId,
  toolCount,
  automationsCount,
  automationsRunningCount,
  automationsOpen,
  automations = [],
  runs = [],
  activeWorker = null,
  onSelectWorker,
  onOpenAutomations,
  onNewSession,
  onOpenSession,
  onSwitchWorkspace,
  onRemoveProject,
  onRenameSession,
  onPinSession,
  onDuplicateSession,
  onCopySessionMarkdown,
  onCopySessionId,
  onRevealPath,
  onDeleteSession,
  onOpenSettings,
}) => {
  const [view, setView] = useState<SidebarView>("projects");
  const [addingProject, setAddingProject] = useState(false);
  const [wsDraft, setWsDraft] = useState("");
  const [collapsedProjects, setCollapsedProjects] = useState<Record<string, boolean>>({});
  const [projectLimit, setProjectLimit] = useState(INITIAL_PROJECTS);
  const [sessionLimits, setSessionLimits] = useState<Record<string, number>>({});
  const [recentLimit, setRecentLimit] = useState(INITIAL_RECENT_THREADS);

  // 右键菜单与内联重命名状态
  const [ctxMenu, setCtxMenu] = useState<ContextMenuState | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [renamingKey, setRenamingKey] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState("");
  const [nowMs, setNowMs] = useState(() => Date.now());
  const menuRef = useRef<HTMLDivElement | null>(null);

  // 每分钟刷新一次相对时间显示（如“刚刚”→“1分钟前”）
  useEffect(() => {
    const timer = window.setInterval(() => setNowMs(Date.now()), 60_000);
    return () => window.clearInterval(timer);
  }, []);

  useEffect(() => {
    setCollapsedProjects((prev) =>
      prev[workspace] ? { ...prev, [workspace]: false } : prev
    );
  }, [workspace]);

  useEffect(() => {
    if (!ctxMenu) return;
    const onDown = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        setCtxMenu(null);
        setConfirmDelete(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setCtxMenu(null);
        setConfirmDelete(false);
      }
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [ctxMenu]);

  const effectiveProjects: ProjectThreadsDto[] =
    projects.length > 0
      ? projects
      : [{ path: workspace, name: workspaceName, sessions }];

  const effectiveRecent: RecentThreadDto[] =
    recentThreads.length > 0
      ? recentThreads
      : sessions.map((s) => ({
          workspace,
          workspace_name: workspaceName,
          session_id: s.session_id,
          turns: s.turns,
          preview: s.preview,
          title: s.title,
          pinned: s.pinned,
          updated_at_ms: s.updated_at_ms || 0,
        }));

  const runningByKey = new Map<string, RunningSessionDto>();
  for (const r of runningSessions) {
    runningByKey.set(`${r.workspace.toLowerCase()}::${r.session_id}`, r);
  }
  const getRunningInfo = (ws: string, sid: string) =>
    runningByKey.get(`${ws.toLowerCase()}::${sid}`);

  const pendingAttentionSessions = runningSessions.filter((r) => r.has_pending_input);
  const failedAutomations = automations.filter(
    (a) => a.enabled && a.last_status === "failed"
  );
  const attentionCount = pendingAttentionSessions.length + failedAutomations.length;

  const lookupSessionDisplay = (ws: string, sid: string) => {
    const wsLower = ws.toLowerCase();
    for (const proj of effectiveProjects) {
      if (proj.path.toLowerCase() === wsLower) {
        const found = proj.sessions.find((s) => s.session_id === sid);
        if (found) {
          return {
            projectName: proj.name,
            title: (found.title || found.preview || sid).trim(),
          };
        }
        return { projectName: proj.name, title: sid };
      }
    }
    const recent = effectiveRecent.find(
      (r) => r.workspace.toLowerCase() === wsLower && r.session_id === sid
    );
    if (recent) {
      return {
        projectName: recent.workspace_name,
        title: (recent.title || recent.preview || sid).trim(),
      };
    }
    const fallbackName = ws.split(/[\\/]/).filter(Boolean).pop() || ws;
    return { projectName: fallbackName, title: sid };
  };

  const handleAddProject = async () => {
    if (isTauriEnv()) {
      const picked = await pickWorkspaceFolder();
      if (picked) {
        onSwitchWorkspace(picked);
      }
      return;
    }
    setWsDraft("");
    setAddingProject(true);
  };

  const commitAddProject = () => {
    const trimmed = wsDraft.trim();
    if (trimmed) {
      onSwitchWorkspace(trimmed);
    }
    setAddingProject(false);
    setWsDraft("");
  };

  const toggleProject = (path: string) => {
    setCollapsedProjects((prev) => ({ ...prev, [path]: !prev[path] }));
  };

  const openContextMenu = (
    e: React.MouseEvent,
    ws: string,
    sessionId: string,
    displayTitle: string,
    pinned: boolean
  ) => {
    e.preventDefault();
    e.stopPropagation();
    const menuWidth = 220;
    const menuHeight = 320;
    const x = Math.min(e.clientX, window.innerWidth - menuWidth - 8);
    const y = Math.min(e.clientY, window.innerHeight - menuHeight - 8);
    setConfirmDelete(false);
    setCtxMenu({
      x: Math.max(8, x),
      y: Math.max(8, y),
      workspace: ws,
      sessionId,
      displayTitle,
      pinned,
    });
  };

  const startInlineRename = (ws: string, sessionId: string, currentTitle: string) => {
    setRenamingKey(`${ws}::${sessionId}`);
    setRenameDraft(currentTitle);
    setCtxMenu(null);
  };

  const commitInlineRename = (ws: string, sessionId: string) => {
    onRenameSession(ws, sessionId, renameDraft.trim());
    setRenamingKey(null);
  };

  const sessionLogPath = (ws: string, sid: string) => {
    const sep = ws.includes("\\") ? "\\" : "/";
    return `${ws.replace(/[\\/]+$/, "")}${sep}.gcode${sep}sessions${sep}${sid}.jsonl`;
  };

  return (
    <aside
      style={{ width }}
      className="flex h-full shrink-0 flex-col border-r border-[var(--border-subtle)] bg-[var(--bg-sidebar)] select-none"
    >
      {/* 侧边栏顶部工具栏（与右侧内容页导航栏严格 44px 齐平）：按项目/最近切换 + 添加项目 + 新建对话 */}
      <div className="flex h-11 shrink-0 items-center justify-between gap-1.5 border-b border-[var(--border-subtle)] px-2.5">
        <div className="flex items-center rounded-md bg-[var(--bg-elevated)] p-0.5">
          <button
            onClick={() => setView("projects")}
            className={`flex items-center gap-1 rounded px-2.5 py-1 text-sm font-medium transition ${
              view === "projects"
                ? "bg-[var(--bg-hover)] text-[var(--text-primary)] shadow-xs"
                : "text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
            }`}
          >
            <Layers className="h-4 w-4" />
            <span>项目</span>
          </button>
          <button
            onClick={() => setView("recent")}
            className={`flex items-center gap-1 rounded px-2.5 py-1 text-sm font-medium transition ${
              view === "recent"
                ? "bg-[var(--bg-hover)] text-[var(--text-primary)] shadow-xs"
                : "text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
            }`}
          >
            <Clock className="h-4 w-4" />
            <span>最近</span>
          </button>
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          <button
            onClick={() => void handleAddProject()}
            title="打开 / 添加项目文件夹"
            className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <FolderPlus className="h-4 w-4" />
          </button>
          <button
            onClick={() => onNewSession(workspace)}
            title="在当前项目新建对话 (Ctrl+N)"
            className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <SquarePen className="h-4 w-4" />
          </button>
        </div>
      </div>

      {addingProject && (
        <div className="px-2.5 pt-2">
          <div className="flex items-center gap-1 rounded-md border border-[var(--border-strong)] bg-[var(--bg-primary)] px-2 py-1.5">
            <input
              value={wsDraft}
              onChange={(e) => setWsDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") commitAddProject();
                if (e.key === "Escape") setAddingProject(false);
              }}
              autoFocus
              className="w-full bg-transparent text-sm text-[var(--text-primary)] outline-none"
              placeholder="输入项目目录路径..."
            />
            <button onClick={commitAddProject} className="text-emerald-400">
              <Check className="h-4 w-4" />
            </button>
            <button
              onClick={() => setAddingProject(false)}
              className="text-[var(--text-muted)]"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>
      )}

      {/* 待你处理（Needs You）：汇总等待审批/提问的会话与失败定时任务，一键直达 */}
      {attentionCount > 0 && (
        <div className="mx-2 mt-2 rounded-lg border border-amber-500/35 bg-amber-500/8 p-2 space-y-1.5">
          <div className="flex items-center justify-between px-1">
            <div className="flex items-center gap-1.5 text-xs font-semibold text-amber-300">
              <BellRing className="h-3.5 w-3.5 animate-pulse" />
              <span>待你处理</span>
            </div>
            <span className="rounded-full bg-amber-500/20 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-amber-300">
              {attentionCount}
            </span>
          </div>
          <div className="space-y-1">
            {pendingAttentionSessions.map((item) => {
              const info = lookupSessionDisplay(item.workspace, item.session_id);
              const isApproval = item.pending_kind === "approval";
              return (
                <button
                  key={`${item.workspace}::${item.session_id}`}
                  onClick={() => onOpenSession(item.workspace, item.session_id)}
                  className="flex w-full items-start gap-2 rounded-md border border-amber-500/20 bg-[var(--bg-elevated)]/85 px-2 py-1.5 text-left transition hover:border-amber-400/50 hover:bg-[var(--bg-hover)]"
                  title={`${info.projectName} · ${info.title}`}
                >
                  {isApproval ? (
                    <ShieldAlert className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
                  ) : (
                    <HelpCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-sky-400" />
                  )}
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5">
                      <span className="truncate text-xs font-medium text-[var(--text-primary)]">
                        {info.title}
                      </span>
                      <span className="shrink-0 rounded bg-[var(--bg-surface)] px-1 text-[10px] text-[var(--text-muted)]">
                        {info.projectName}
                      </span>
                    </div>
                    <div className="truncate text-[11px] text-amber-300/90">
                      {item.pending_summary ||
                        (isApproval ? "等待工具权限确认" : "等待你的回复")}
                    </div>
                  </div>
                </button>
              );
            })}
            {failedAutomations.map((task) => (
              <button
                key={task.id}
                onClick={onOpenAutomations}
                className="flex w-full items-start gap-2 rounded-md border border-red-500/25 bg-[var(--bg-elevated)]/85 px-2 py-1.5 text-left transition hover:border-red-400/50 hover:bg-[var(--bg-hover)]"
                title={task.recent_runs?.[0]?.error || "定时任务执行失败"}
              >
                <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-red-400" />
                <div className="min-w-0 flex-1">
                  <div className="truncate text-xs font-medium text-[var(--text-primary)]">
                    {task.name}
                  </div>
                  <div className="truncate text-[11px] text-red-300/90">
                    定时任务上次执行失败，点击查看
                  </div>
                </div>
              </button>
            ))}
          </div>
        </div>
      )}

      {/* 列表主区 */}
      <div className="flex-1 overflow-y-auto px-2 pt-2 pb-2 space-y-1">
        {view === "projects" ? (
          (() => {
            const visibleProjects = effectiveProjects.slice(0, projectLimit);
            if (
              effectiveProjects.length > projectLimit &&
              !visibleProjects.some((p) => p.path === workspace)
            ) {
              const cur = effectiveProjects.find((p) => p.path === workspace);
              if (cur) visibleProjects.push(cur);
            }
            const hiddenProjCount = Math.max(0, effectiveProjects.length - visibleProjects.length);
            return (
              <>
                {visibleProjects.map((proj) => {
                  const isCurrentProj = proj.path === workspace;
                  const collapsed = Boolean(collapsedProjects[proj.path]);
                  const sessLimit = sessionLimits[proj.path] ?? INITIAL_SESSIONS_PER_PROJECT;
                  const visibleSessions = proj.sessions.slice(0, sessLimit);
                  if (
                    isCurrentProj &&
                    proj.sessions.length > sessLimit &&
                    !visibleSessions.some((s) => s.session_id === currentSessionId)
                  ) {
                    const activeItem = proj.sessions.find(
                      (s) => s.session_id === currentSessionId
                    );
                    if (activeItem) visibleSessions.push(activeItem);
                  }
                  const hiddenSessCount = Math.max(
                    0,
                    proj.sessions.length - visibleSessions.length
                  );
                  return (
                    <div key={proj.path} className="space-y-0.5">
                      <div className="group flex items-center justify-between rounded-md px-1.5 py-1.5 transition hover:bg-[var(--bg-elevated)]">
                        <button
                          onClick={() => toggleProject(proj.path)}
                          title={proj.path}
                          className="flex flex-1 items-center gap-1.5 min-w-0 text-left"
                        >
                          {collapsed ? (
                            <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                          ) : (
                            <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                          )}
                          {proj.name === "无项目" ? (
                            <MessageSquare className="h-4 w-4 shrink-0 text-[var(--text-secondary)]" />
                          ) : collapsed ? (
                            <Folder className="h-4 w-4 shrink-0 text-[var(--text-secondary)]" />
                          ) : (
                            <FolderOpen className="h-4 w-4 shrink-0 text-[var(--text-primary)]" />
                          )}
                          <span
                            className={`truncate text-base ${
                              isCurrentProj
                                ? "font-semibold text-[var(--text-primary)]"
                                : "font-medium text-[var(--text-secondary)]"
                            }`}
                          >
                            {proj.name}
                          </span>
                        </button>

                        <div className="flex shrink-0 items-center gap-0.5 opacity-0 transition group-hover:opacity-100">
                          <button
                            onClick={(e) => {
                              e.stopPropagation();
                              onNewSession(proj.path);
                            }}
                            title={`在 ${proj.name} 中新建对话`}
                            className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                          >
                            <Plus className="h-3.5 w-3.5" />
                          </button>
                          {!isCurrentProj && proj.name !== "无项目" && (
                            <button
                              onClick={(e) => {
                                e.stopPropagation();
                                onRemoveProject(proj.path);
                              }}
                              title="从列表中移除该项目（不删除文件）"
                              className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-red-400"
                            >
                              <X className="h-3.5 w-3.5" />
                            </button>
                          )}
                        </div>
                      </div>

                      {!collapsed && (
                        <div className="ml-3.5 border-l border-[var(--border-subtle)] pl-2 space-y-0.5">
                          {proj.sessions.length === 0 ? (
                            <div className="px-2 py-1.5 text-xs text-[var(--text-muted)]">
                              暂无对话
                            </div>
                          ) : (
                            <>
                              {visibleSessions.map((s) => {
                        const active =
                          !automationsOpen &&
                          !activeWorker &&
                          isCurrentProj &&
                          s.session_id === currentSessionId;
                        const sessionRuns = isCurrentProj
                          ? runs.filter((r) => r.coordinator_session_id === s.session_id)
                          : [];
                        const latestRun = sessionRuns[0];
                        const runInfo = getRunningInfo(proj.path, s.session_id);
                        const displayTitle = s.title || s.preview || "新对话";
                        const itemKey = `${proj.path}::${s.session_id}`;
                        const isRenaming = renamingKey === itemKey;

                        if (isRenaming) {
                          return (
                            <div
                              key={s.session_id}
                              className="flex items-center gap-1 rounded-md border border-[var(--border-strong)] bg-[var(--bg-primary)] px-2 py-1"
                            >
                              <input
                                value={renameDraft}
                                onChange={(e) => setRenameDraft(e.target.value)}
                                onKeyDown={(e) => {
                                  if (e.key === "Enter")
                                    commitInlineRename(proj.path, s.session_id);
                                  if (e.key === "Escape") setRenamingKey(null);
                                }}
                                onBlur={() => commitInlineRename(proj.path, s.session_id)}
                                autoFocus
                                className="w-full bg-transparent text-sm text-[var(--text-primary)] outline-none"
                              />
                            </div>
                          );
                        }

                        return (
                          <div key={s.session_id} className="space-y-0.5">
                            <button
                              onClick={() => onOpenSession(proj.path, s.session_id)}
                              onContextMenu={(e) =>
                                openContextMenu(
                                  e,
                                  proj.path,
                                  s.session_id,
                                  displayTitle,
                                  Boolean(s.pinned)
                                )
                              }
                              className={`flex w-full items-center justify-between gap-2 rounded-md px-2 py-1.5 text-left transition ${
                                active
                                  ? "bg-[var(--bg-hover)] text-[var(--text-primary)] font-medium"
                                  : "text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
                              }`}
                            >
                              <span className="flex items-center gap-1.5 min-w-0">
                                {runInfo && (
                                  <span
                                    title={
                                      runInfo.has_pending_input
                                        ? "等待确认或回答"
                                        : "后台运行中"
                                    }
                                    className={`h-2 w-2 shrink-0 rounded-full animate-pulse ${
                                      runInfo.has_pending_input
                                        ? "bg-amber-400"
                                        : "bg-emerald-400"
                                    }`}
                                  />
                                )}
                                {s.pinned && (
                                  <Pin className="h-3 w-3 shrink-0 text-[var(--text-muted)]" />
                                )}
                                <span className="truncate text-[15px]">{displayTitle}</span>
                              </span>
                              <span
                                title={
                                  s.updated_at_ms
                                    ? `${new Date(s.updated_at_ms).toLocaleString()} · ${s.turns} 轮`
                                    : `${s.turns} 轮`
                                }
                                className="shrink-0 text-xs text-[var(--text-muted)] tabular-nums"
                              >
                                {s.updated_at_ms
                                  ? formatRelativeTime(s.updated_at_ms, nowMs)
                                  : `${s.turns} 轮`}
                              </span>
                            </button>

                            {latestRun && latestRun.tasks.length > 0 && onSelectWorker && (
                              <div className="ml-3 border-l border-[var(--border-subtle)] pl-2 space-y-0.5 py-0.5">
                                {latestRun.tasks.map((task) => {
                                  const meta = workerStatusMeta(task.status);
                                  const isWorkerActive =
                                    !automationsOpen &&
                                    activeWorker?.runId === latestRun.run_id &&
                                    activeWorker?.taskId === task.id;
                                  return (
                                    <button
                                      key={task.id}
                                      type="button"
                                      onClick={() => onSelectWorker(latestRun.run_id, task.id)}
                                      className={`flex w-full items-center justify-between gap-1.5 rounded-md px-2 py-1 text-left text-xs transition ${
                                        isWorkerActive
                                          ? "bg-[var(--bg-hover)] text-[var(--text-primary)] font-medium"
                                          : "text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
                                      }`}
                                      title={`${task.id} (${task.backend}) · ${task.title} · ${meta.label}`}
                                    >
                                      <span className="flex items-center gap-1.5 min-w-0">
                                        {meta.icon}
                                        <span className="font-mono text-[11px] font-semibold">
                                          {task.id}
                                        </span>
                                        <span className="truncate">{task.title}</span>
                                      </span>
                                      <span className="shrink-0 font-mono text-[10px] text-[var(--text-muted)]">
                                        {task.backend}
                                      </span>
                                    </button>
                                  );
                                })}
                              </div>
                            )}
                          </div>
                        );
                      })}
                              {(hiddenSessCount > 0 ||
                                sessLimit > INITIAL_SESSIONS_PER_PROJECT) && (
                                <div className="flex items-center gap-2 px-2 pt-0.5 pb-1">
                                  {hiddenSessCount > 0 && (
                                    <button
                                      type="button"
                                      onClick={() =>
                                        setSessionLimits((prev) => ({
                                          ...prev,
                                          [proj.path]:
                                            (prev[proj.path] ?? INITIAL_SESSIONS_PER_PROJECT) +
                                            LOAD_MORE_STEP,
                                        }))
                                      }
                                      className="text-xs text-[var(--text-muted)] transition hover:text-[var(--text-primary)]"
                                    >
                                      再显示 {Math.min(hiddenSessCount, LOAD_MORE_STEP)} 项（共剩余{" "}
                                      {hiddenSessCount} 项）
                                    </button>
                                  )}
                                  {sessLimit > INITIAL_SESSIONS_PER_PROJECT && (
                                    <button
                                      type="button"
                                      onClick={() =>
                                        setSessionLimits((prev) => ({
                                          ...prev,
                                          [proj.path]: INITIAL_SESSIONS_PER_PROJECT,
                                        }))
                                      }
                                      className="ml-auto text-xs text-[var(--text-muted)] transition hover:text-[var(--text-primary)]"
                                    >
                                      收起
                                    </button>
                                  )}
                                </div>
                              )}
                            </>
                          )}
                        </div>
                      )}
                    </div>
                  );
                })}
                {(hiddenProjCount > 0 || projectLimit > INITIAL_PROJECTS) && (
                  <div className="flex items-center gap-2 px-2 pt-1 pb-1">
                    {hiddenProjCount > 0 && (
                      <button
                        type="button"
                        onClick={() => setProjectLimit((n) => n + LOAD_MORE_STEP)}
                        className="text-xs text-[var(--text-muted)] transition hover:text-[var(--text-primary)]"
                      >
                        再显示 {Math.min(hiddenProjCount, LOAD_MORE_STEP)} 个项目（剩余{" "}
                        {hiddenProjCount} 个）
                      </button>
                    )}
                    {projectLimit > INITIAL_PROJECTS && (
                      <button
                        type="button"
                        onClick={() => setProjectLimit(INITIAL_PROJECTS)}
                        className="ml-auto text-xs text-[var(--text-muted)] transition hover:text-[var(--text-primary)]"
                      >
                        收起
                      </button>
                    )}
                  </div>
                )}
              </>
            );
          })()
        ) : effectiveRecent.length === 0 ? (
          <div className="px-2 py-6 text-center text-sm text-[var(--text-muted)]">
            暂无最近对话
          </div>
        ) : (
          (() => {
            const visibleRecent = effectiveRecent.slice(0, recentLimit);
            const hiddenRecentCount = Math.max(0, effectiveRecent.length - visibleRecent.length);
            return (
              <>
                {visibleRecent.map((item) => {
            const active =
              !automationsOpen &&
              item.workspace === workspace &&
              item.session_id === currentSessionId;
            const runInfo = getRunningInfo(item.workspace, item.session_id);
            const displayTitle = item.title || item.preview || "新对话";
            const itemKey = `${item.workspace}::${item.session_id}`;
            const isRenaming = renamingKey === itemKey;

            if (isRenaming) {
              return (
                <div
                  key={itemKey}
                  className="flex items-center gap-1 rounded-md border border-[var(--border-strong)] bg-[var(--bg-primary)] px-2.5 py-1.5"
                >
                  <input
                    value={renameDraft}
                    onChange={(e) => setRenameDraft(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter")
                        commitInlineRename(item.workspace, item.session_id);
                      if (e.key === "Escape") setRenamingKey(null);
                    }}
                    onBlur={() => commitInlineRename(item.workspace, item.session_id)}
                    autoFocus
                    className="w-full bg-transparent text-sm text-[var(--text-primary)] outline-none"
                  />
                </div>
              );
            }

            return (
              <button
                key={itemKey}
                onClick={() => onOpenSession(item.workspace, item.session_id)}
                onContextMenu={(e) =>
                  openContextMenu(
                    e,
                    item.workspace,
                    item.session_id,
                    displayTitle,
                    Boolean(item.pinned)
                  )
                }
                className={`flex w-full flex-col rounded-md px-2.5 py-2 text-left transition ${
                  active
                    ? "bg-[var(--bg-hover)] text-[var(--text-primary)]"
                    : "text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
                }`}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="flex items-center gap-1.5 min-w-0">
                    {runInfo && (
                      <span
                        title={
                          runInfo.has_pending_input ? "等待确认或回答" : "后台运行中"
                        }
                        className={`h-2 w-2 shrink-0 rounded-full animate-pulse ${
                          runInfo.has_pending_input ? "bg-amber-400" : "bg-emerald-400"
                        }`}
                      />
                    )}
                    {item.pinned && (
                      <Pin className="h-3 w-3 shrink-0 text-[var(--text-muted)]" />
                    )}
                    <span
                      className={`truncate text-[15px] ${
                        active ? "font-medium text-[var(--text-primary)]" : ""
                      }`}
                    >
                      {displayTitle}
                    </span>
                  </span>
                  <span
                    title={
                      item.updated_at_ms
                        ? new Date(item.updated_at_ms).toLocaleString()
                        : undefined
                    }
                    className="shrink-0 text-xs text-[var(--text-muted)] tabular-nums"
                  >
                    {formatRelativeTime(item.updated_at_ms, nowMs)}
                  </span>
                </div>
                <div className="mt-0.5 flex items-center justify-between text-xs text-[var(--text-muted)]">
                  <span className="truncate">{item.workspace_name}</span>
                  <span className="shrink-0 tabular-nums">{item.turns} 轮</span>
                </div>
              </button>
            );
          })}
                {(hiddenRecentCount > 0 || recentLimit > INITIAL_RECENT_THREADS) && (
                  <div className="flex items-center gap-2 px-2.5 pt-1 pb-1">
                    {hiddenRecentCount > 0 && (
                      <button
                        type="button"
                        onClick={() => setRecentLimit((n) => n + LOAD_MORE_STEP)}
                        className="text-xs text-[var(--text-muted)] transition hover:text-[var(--text-primary)]"
                      >
                        再显示 {Math.min(hiddenRecentCount, LOAD_MORE_STEP)} 项（共剩余{" "}
                        {hiddenRecentCount} 项）
                      </button>
                    )}
                    {recentLimit > INITIAL_RECENT_THREADS && (
                      <button
                        type="button"
                        onClick={() => setRecentLimit(INITIAL_RECENT_THREADS)}
                        className="ml-auto text-xs text-[var(--text-muted)] transition hover:text-[var(--text-primary)]"
                      >
                        收起
                      </button>
                    )}
                  </div>
                )}
              </>
            );
          })()
        )}
      </div>

      {/* 底部工具与设置入口 */}
      <div className="border-t border-[var(--border-subtle)] p-2.5 space-y-1">
        <button
          onClick={onOpenAutomations}
          className={`flex w-full items-center justify-between rounded-md px-2.5 py-2 text-[15px] transition ${
            automationsOpen
              ? "bg-[var(--bg-hover)] text-[var(--text-primary)] font-medium"
              : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          }`}
        >
          <span className="flex items-center gap-2">
            <CalendarClock className="h-4 w-4" />
            <span>定时任务</span>
          </span>
          <span className="flex items-center gap-1.5 text-xs text-[var(--text-muted)] tabular-nums">
            {automationsRunningCount > 0 && (
              <span
                title={`${automationsRunningCount} 个任务运行中`}
                className="h-2 w-2 rounded-full bg-emerald-400 animate-pulse"
              />
            )}
            <span>{automationsCount}</span>
          </span>
        </button>
        <button
          onClick={() => onOpenSettings("tools")}
          className="flex w-full items-center justify-between rounded-md px-2.5 py-2 text-[15px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          <span className="flex items-center gap-2">
            <Wrench className="h-4 w-4" />
            <span>技能与扩展</span>
          </span>
          <span className="text-xs text-[var(--text-muted)] tabular-nums">
            {toolCount}
          </span>
        </button>
        <button
          onClick={() => onOpenSettings("general")}
          className="flex w-full items-center justify-between rounded-md px-2.5 py-2 text-[15px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          <span className="flex items-center gap-2">
            <Settings className="h-4 w-4" />
            <span>设置</span>
          </span>
          <span className="text-xs text-[var(--text-muted)] font-mono">Ctrl+,</span>
        </button>
      </div>

      {/* Codex 风格会话右键上下文菜单 */}
      {ctxMenu && (
        <div
          ref={menuRef}
          style={{ left: ctxMenu.x, top: ctxMenu.y }}
          className="fixed z-50 w-56 rounded-xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-1.5 shadow-2xl"
        >
          <button
            onClick={() =>
              startInlineRename(
                ctxMenu.workspace,
                ctxMenu.sessionId,
                ctxMenu.displayTitle
              )
            }
            className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
          >
            <Pencil className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
            <span>重命名</span>
          </button>

          <button
            onClick={() => {
              onPinSession(ctxMenu.workspace, ctxMenu.sessionId, !ctxMenu.pinned);
              setCtxMenu(null);
            }}
            className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
          >
            {ctxMenu.pinned ? (
              <PinOff className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
            ) : (
              <Pin className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
            )}
            <span>{ctxMenu.pinned ? "取消置顶" : "置顶会话"}</span>
          </button>

          <button
            onClick={() => {
              onDuplicateSession(ctxMenu.workspace, ctxMenu.sessionId);
              setCtxMenu(null);
            }}
            className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
          >
            <CopyPlus className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
            <span>分叉为新会话</span>
          </button>

          <button
            onClick={() => {
              onCopySessionMarkdown(ctxMenu.workspace, ctxMenu.sessionId);
              setCtxMenu(null);
            }}
            className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
          >
            <FileText className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
            <span>复制完整对话 (MD)</span>
          </button>

          <div className="my-1 border-t border-[var(--border-subtle)]" />

          <button
            onClick={() => {
              onCopySessionId(ctxMenu.sessionId);
              setCtxMenu(null);
            }}
            className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <Hash className="h-3.5 w-3.5" />
            <span>复制会话 ID</span>
          </button>

          <button
            onClick={() => {
              onRevealPath(sessionLogPath(ctxMenu.workspace, ctxMenu.sessionId), true);
              setCtxMenu(null);
            }}
            className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <FolderSearch className="h-3.5 w-3.5" />
            <span>定位会话日志文件</span>
          </button>

          <button
            onClick={() => {
              onRevealPath(ctxMenu.workspace, false);
              setCtxMenu(null);
            }}
            className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <FolderOpen className="h-3.5 w-3.5" />
            <span>打开项目文件夹</span>
          </button>

          <div className="my-1 border-t border-[var(--border-subtle)]" />

          <button
            onClick={() => {
              if (!confirmDelete) {
                setConfirmDelete(true);
                return;
              }
              onDeleteSession(ctxMenu.workspace, ctxMenu.sessionId);
              setCtxMenu(null);
              setConfirmDelete(false);
            }}
            className={`flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left text-sm transition ${
              confirmDelete
                ? "bg-red-500/20 font-medium text-red-300"
                : "text-red-400 hover:bg-red-500/15"
            }`}
          >
            <Trash2 className="h-3.5 w-3.5" />
            <span>{confirmDelete ? "再次点击确认删除" : "删除会话"}</span>
          </button>
        </div>
      )}
    </aside>
  );
};
