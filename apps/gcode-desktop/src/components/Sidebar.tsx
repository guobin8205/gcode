import React, { useState } from "react";
import {
  FolderGit2,
  MessageSquarePlus,
  Settings,
  Wrench,
  Check,
  X,
  FolderOpen,
} from "lucide-react";
import type { SessionItemDto } from "../types";

interface SidebarProps {
  workspace: string;
  workspaceName: string;
  sessions: SessionItemDto[];
  currentSessionId: string;
  toolCount: number;
  onNewSession: () => void;
  onSelectSession: (id: string) => void;
  onSwitchWorkspace: (path: string) => void;
  onOpenSettings: (tab?: "general" | "models" | "permissions" | "tools") => void;
}

export const Sidebar: React.FC<SidebarProps> = ({
  workspace,
  workspaceName,
  sessions,
  currentSessionId,
  toolCount,
  onNewSession,
  onSelectSession,
  onSwitchWorkspace,
  onOpenSettings,
}) => {
  const [editingWs, setEditingWs] = useState(false);
  const [wsDraft, setWsDraft] = useState(workspace);

  const commitWorkspace = () => {
    const trimmed = wsDraft.trim();
    if (trimmed && trimmed !== workspace) {
      onSwitchWorkspace(trimmed);
    }
    setEditingWs(false);
  };

  return (
    <aside className="flex h-full w-64 shrink-0 flex-col border-r border-[var(--border-subtle)] bg-[var(--bg-sidebar)] select-none">
      {/* 品牌与新建线程 */}
      <div className="flex items-center justify-between px-3.5 pt-3.5 pb-2">
        <div className="flex items-center gap-2">
          <div className="flex h-6 w-6 items-center justify-center rounded-md bg-blue-600 text-xs font-bold text-white shadow-sm">
            G
          </div>
          <span className="text-sm font-semibold tracking-tight">gcode</span>
        </div>
        <button
          onClick={onNewSession}
          title="新建对话线程"
          className="flex items-center gap-1 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-2 py-1 text-xs font-medium text-[var(--text-primary)] transition hover:border-[var(--border-strong)] hover:bg-[var(--bg-hover)]"
        >
          <MessageSquarePlus className="h-3.5 w-3.5" />
          <span>新对话</span>
        </button>
      </div>

      {/* 工作区卡片 */}
      <div className="px-3 py-2">
        <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-2.5">
          <div className="flex items-center justify-between text-[11px] font-medium text-[var(--text-muted)]">
            <span className="flex items-center gap-1">
              <FolderGit2 className="h-3.5 w-3.5" />
              工作区
            </span>
            {!editingWs && (
              <button
                onClick={() => {
                  setWsDraft(workspace);
                  setEditingWs(true);
                }}
                className="text-blue-400 hover:underline"
              >
                切换
              </button>
            )}
          </div>
          {editingWs ? (
            <div className="mt-1.5 flex items-center gap-1">
              <input
                value={wsDraft}
                onChange={(e) => setWsDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") commitWorkspace();
                  if (e.key === "Escape") setEditingWs(false);
                }}
                autoFocus
                className="w-full rounded border border-[var(--border-strong)] bg-[var(--bg-primary)] px-1.5 py-1 text-xs text-[var(--text-primary)] outline-none focus:border-blue-500"
                placeholder="输入目录路径..."
              />
              <button
                onClick={commitWorkspace}
                className="rounded p-1 text-emerald-400 hover:bg-[var(--bg-hover)]"
              >
                <Check className="h-3.5 w-3.5" />
              </button>
              <button
                onClick={() => setEditingWs(false)}
                className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-hover)]"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
          ) : (
            <div className="mt-1">
              <div className="flex items-center gap-1.5 text-xs font-semibold text-[var(--text-primary)] truncate">
                <FolderOpen className="h-3.5 w-3.5 shrink-0 text-blue-400" />
                <span className="truncate">{workspaceName}</span>
              </div>
              <div
                className="mt-0.5 truncate text-[11px] text-[var(--text-muted)]"
                title={workspace}
              >
                {workspace}
              </div>
            </div>
          )}
        </div>
      </div>

      {/* 历史会话列表 */}
      <div className="px-3 pt-2 pb-1 text-[11px] font-medium uppercase tracking-wider text-[var(--text-muted)]">
        历史线程 ({sessions.length})
      </div>
      <div className="flex-1 overflow-y-auto px-2 pb-2 space-y-0.5">
        {sessions.length === 0 ? (
          <div className="px-2 py-4 text-center text-xs text-[var(--text-muted)]">
            暂无历史记录
          </div>
        ) : (
          sessions.map((s) => {
            const active = s.session_id === currentSessionId;
            return (
              <button
                key={s.session_id}
                onClick={() => onSelectSession(s.session_id)}
                className={`group flex w-full flex-col rounded-lg px-2.5 py-2 text-left transition ${
                  active
                    ? "bg-[var(--bg-hover)] text-[var(--text-primary)]"
                    : "text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
                }`}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="truncate text-xs font-medium">
                    {s.preview || "空会话"}
                  </span>
                  <span className="shrink-0 rounded bg-[var(--bg-primary)] px-1.5 py-0.5 text-[10px] text-[var(--text-muted)]">
                    {s.turns} 轮
                  </span>
                </div>
                <span className="mt-0.5 text-[10px] text-[var(--text-muted)] font-mono">
                  {s.session_id}
                </span>
              </button>
            );
          })
        )}
      </div>

      {/* 底部工具与设置入口 */}
      <div className="border-t border-[var(--border-subtle)] p-2 space-y-0.5">
        <button
          onClick={() => onOpenSettings("tools")}
          className="flex w-full items-center justify-between rounded-lg px-2.5 py-2 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
        >
          <span className="flex items-center gap-2">
            <Wrench className="h-3.5 w-3.5" />
            已加载工具与 MCP
          </span>
          <span className="rounded-full bg-[var(--bg-elevated)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--text-muted)]">
            {toolCount}
          </span>
        </button>
        <button
          onClick={() => onOpenSettings("general")}
          className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
        >
          <Settings className="h-3.5 w-3.5" />
          <span>设置</span>
        </button>
      </div>
    </aside>
  );
};
