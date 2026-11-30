import React, { useEffect, useState } from "react";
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
} from "lucide-react";
import { isTauriEnv, pickWorkspaceFolder } from "../api";
import type {
  ProjectThreadsDto,
  RecentThreadDto,
  SessionItemDto,
} from "../types";

interface SidebarProps {
  width: number;
  workspace: string;
  workspaceName: string;
  sessions: SessionItemDto[];
  projects: ProjectThreadsDto[];
  recentThreads: RecentThreadDto[];
  currentSessionId: string;
  toolCount: number;
  onNewSession: (workspace?: string) => void;
  onOpenSession: (workspace: string, sessionId: string) => void;
  onSwitchWorkspace: (path: string) => void;
  onRemoveProject: (path: string) => void;
  onOpenSettings: (tab?: "general" | "models" | "permissions" | "tools") => void;
}

type SidebarView = "projects" | "recent";

function formatRelativeTime(ms: number): string {
  if (!ms) return "";
  const diffSec = Math.max(0, Math.floor((Date.now() - ms) / 1000));
  if (diffSec < 60) return "刚刚";
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  if (days < 30) return `${days}d`;
  return new Date(ms).toLocaleDateString();
}

export const Sidebar: React.FC<SidebarProps> = ({
  width,
  workspace,
  workspaceName,
  sessions,
  projects,
  recentThreads,
  currentSessionId,
  toolCount,
  onNewSession,
  onOpenSession,
  onSwitchWorkspace,
  onRemoveProject,
  onOpenSettings,
}) => {
  const [view, setView] = useState<SidebarView>("projects");
  const [addingProject, setAddingProject] = useState(false);
  const [wsDraft, setWsDraft] = useState("");
  const [collapsedProjects, setCollapsedProjects] = useState<Record<string, boolean>>({});

  // 当前活跃项目自动保持展开
  useEffect(() => {
    setCollapsedProjects((prev) =>
      prev[workspace] ? { ...prev, [workspace]: false } : prev
    );
  }, [workspace]);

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
          updated_at_ms: s.updated_at_ms || 0,
        }));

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

  return (
    <aside
      style={{ width }}
      className="flex h-full shrink-0 flex-col border-r border-[var(--border-subtle)] bg-[var(--bg-sidebar)] select-none"
    >
      {/* 与右侧 TopBar 齐平的 44px 可拖拽顶部栏 */}
      <div
        data-tauri-drag-region
        className="flex h-11 shrink-0 items-center justify-between px-3.5 border-b border-[var(--border-subtle)]"
      >
        <div data-tauri-drag-region className="flex items-center gap-2">
          <div className="flex h-6 w-6 items-center justify-center rounded-md bg-[var(--text-primary)] text-xs font-bold text-[var(--bg-primary)]">
            G
          </div>
          <span className="text-sm font-semibold tracking-tight text-[var(--text-primary)]">
            gcode
          </span>
        </div>

        <div className="flex items-center gap-1">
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

      {/* 手动输入项目路径（浏览器模式回退） */}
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

      {/* Codex 风格双栏切换：按项目 | 最近 */}
      <div className="px-2.5 pt-2.5 pb-2">
        <div className="grid grid-cols-2 rounded-lg bg-[var(--bg-elevated)] p-0.5">
          <button
            onClick={() => setView("projects")}
            className={`flex items-center justify-center gap-1.5 rounded-md py-1.5 text-xs font-medium transition ${
              view === "projects"
                ? "bg-[var(--bg-hover)] text-[var(--text-primary)] shadow-xs"
                : "text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
            }`}
          >
            <Layers className="h-3.5 w-3.5" />
            <span>按项目</span>
          </button>
          <button
            onClick={() => setView("recent")}
            className={`flex items-center justify-center gap-1.5 rounded-md py-1.5 text-xs font-medium transition ${
              view === "recent"
                ? "bg-[var(--bg-hover)] text-[var(--text-primary)] shadow-xs"
                : "text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
            }`}
          >
            <Clock className="h-3.5 w-3.5" />
            <span>最近</span>
          </button>
        </div>
      </div>

      {/* 列表主区 */}
      <div className="flex-1 overflow-y-auto px-2 pb-2 space-y-1">
        {view === "projects" ? (
          effectiveProjects.map((proj) => {
            const isCurrentProj = proj.path === workspace;
            const collapsed = Boolean(collapsedProjects[proj.path]);
            return (
              <div key={proj.path} className="space-y-0.5">
                {/* 项目分组头 */}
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
                    {collapsed ? (
                      <Folder className="h-4 w-4 shrink-0 text-[var(--text-secondary)]" />
                    ) : (
                      <FolderOpen className="h-4 w-4 shrink-0 text-[var(--text-primary)]" />
                    )}
                    <span
                      className={`truncate text-sm ${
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
                    {!isCurrentProj && (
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

                {/* 该项目下的历史对话 */}
                {!collapsed && (
                  <div className="ml-3.5 border-l border-[var(--border-subtle)] pl-2 space-y-0.5">
                    {proj.sessions.length === 0 ? (
                      <div className="px-2 py-1.5 text-xs text-[var(--text-muted)]">
                        暂无对话
                      </div>
                    ) : (
                      proj.sessions.map((s) => {
                        const active =
                          isCurrentProj && s.session_id === currentSessionId;
                        return (
                          <button
                            key={s.session_id}
                            onClick={() => onOpenSession(proj.path, s.session_id)}
                            className={`flex w-full items-center justify-between gap-2 rounded-md px-2 py-1.5 text-left transition ${
                              active
                                ? "bg-[var(--bg-hover)] text-[var(--text-primary)] font-medium"
                                : "text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
                            }`}
                          >
                            <span className="truncate text-sm">
                              {s.preview || "新对话"}
                            </span>
                            <span className="shrink-0 text-xs text-[var(--text-muted)] tabular-nums">
                              {s.turns}
                            </span>
                          </button>
                        );
                      })
                    )}
                  </div>
                )}
              </div>
            );
          })
        ) : effectiveRecent.length === 0 ? (
          <div className="px-2 py-6 text-center text-sm text-[var(--text-muted)]">
            暂无最近对话
          </div>
        ) : (
          effectiveRecent.map((item) => {
            const active =
              item.workspace === workspace &&
              item.session_id === currentSessionId;
            return (
              <button
                key={`${item.workspace}-${item.session_id}`}
                onClick={() => onOpenSession(item.workspace, item.session_id)}
                className={`flex w-full flex-col rounded-md px-2.5 py-2 text-left transition ${
                  active
                    ? "bg-[var(--bg-hover)] text-[var(--text-primary)]"
                    : "text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
                }`}
              >
                <div className="flex items-center justify-between gap-2">
                  <span
                    className={`truncate text-sm ${
                      active ? "font-medium text-[var(--text-primary)]" : ""
                    }`}
                  >
                    {item.preview || "新对话"}
                  </span>
                  <span className="shrink-0 text-xs text-[var(--text-muted)] tabular-nums">
                    {formatRelativeTime(item.updated_at_ms)}
                  </span>
                </div>
                <div className="mt-0.5 flex items-center justify-between text-xs text-[var(--text-muted)]">
                  <span className="truncate">{item.workspace_name}</span>
                  <span className="shrink-0 tabular-nums">{item.turns} 轮</span>
                </div>
              </button>
            );
          })
        )}
      </div>

      {/* 底部工具与设置入口 */}
      <div className="border-t border-[var(--border-subtle)] p-2.5 space-y-1">
        <button
          onClick={() => onOpenSettings("tools")}
          className="flex w-full items-center justify-between rounded-md px-2.5 py-2 text-sm text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          <span className="flex items-center gap-2">
            <Wrench className="h-4 w-4" />
            <span>工具与 MCP</span>
          </span>
          <span className="text-xs text-[var(--text-muted)] tabular-nums">
            {toolCount}
          </span>
        </button>
        <button
          onClick={() => onOpenSettings("general")}
          className="flex w-full items-center justify-between rounded-md px-2.5 py-2 text-sm text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          <span className="flex items-center gap-2">
            <Settings className="h-4 w-4" />
            <span>设置</span>
          </span>
          <span className="text-xs text-[var(--text-muted)] font-mono">Ctrl+,</span>
        </button>
      </div>
    </aside>
  );
};
