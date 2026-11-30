import React, { useState } from "react";
import {
  Folder,
  SquarePen,
  Settings,
  Wrench,
  Check,
  X,
  FolderSync,
} from "lucide-react";
import { isTauriEnv, pickWorkspaceFolder } from "../api";
import type { SessionItemDto } from "../types";

interface SidebarProps {
  width: number;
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
  width,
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

  const handleChooseWorkspace = async () => {
    if (isTauriEnv()) {
      const picked = await pickWorkspaceFolder();
      if (picked && picked !== workspace) {
        onSwitchWorkspace(picked);
      }
      return;
    }
    setWsDraft(workspace);
    setEditingWs(true);
  };

  return (
    <aside
      style={{ width }}
      className="flex h-full shrink-0 flex-col border-r border-[var(--border-subtle)] bg-[var(--bg-sidebar)] select-none"
    >
      {/* 与右侧 TopBar 齐平的 38px 可拖拽顶部栏 */}
      <div
        data-tauri-drag-region
        className="flex h-[38px] shrink-0 items-center justify-between px-3 border-b border-[var(--border-subtle)]"
      >
        <div data-tauri-drag-region className="flex items-center gap-2">
          <div className="flex h-5 w-5 items-center justify-center rounded-[5px] bg-[var(--text-primary)] text-[11px] font-bold text-[var(--bg-primary)]">
            G
          </div>
          <span className="text-xs font-semibold tracking-tight text-[var(--text-primary)]">
            gcode
          </span>
        </div>

        <button
          onClick={onNewSession}
          title="新建线程 (Ctrl+N)"
          className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          <SquarePen className="h-3.5 w-3.5" />
        </button>
      </div>

      {/* 工作区极简选择行 */}
      <div className="px-2 pt-2 pb-1">
        {editingWs ? (
          <div className="flex items-center gap-1 rounded-md border border-[var(--border-strong)] bg-[var(--bg-primary)] px-2 py-1">
            <input
              value={wsDraft}
              onChange={(e) => setWsDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") commitWorkspace();
                if (e.key === "Escape") setEditingWs(false);
              }}
              autoFocus
              className="w-full bg-transparent text-xs text-[var(--text-primary)] outline-none"
              placeholder="输入目录路径..."
            />
            <button
              onClick={commitWorkspace}
              className="text-emerald-400 hover:opacity-80"
            >
              <Check className="h-3.5 w-3.5" />
            </button>
            <button
              onClick={() => setEditingWs(false)}
              className="text-[var(--text-muted)] hover:text-[var(--text-primary)]"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        ) : (
          <button
            onClick={() => void handleChooseWorkspace()}
            title={`${workspace}\n点击切换工作区`}
            className="group flex w-full items-center justify-between rounded-md px-2 py-1.5 text-left transition hover:bg-[var(--bg-hover)]"
          >
            <span className="flex items-center gap-2 min-w-0">
              <Folder className="h-4 w-4 shrink-0 text-[var(--text-secondary)]" />
              <span className="truncate text-[13px] font-medium text-[var(--text-primary)]">
                {workspaceName}
              </span>
            </span>
            <FolderSync className="h-3 w-3 shrink-0 text-[var(--text-muted)] opacity-0 transition group-hover:opacity-100" />
          </button>
        )}
      </div>

      {/* 历史线程列表 */}
      <div className="px-4 pt-2 pb-1 text-[10px] font-medium uppercase tracking-wider text-[var(--text-muted)]">
        Threads ({sessions.length})
      </div>
      <div className="flex-1 overflow-y-auto px-2 pb-2 space-y-0.5">
        {sessions.length === 0 ? (
          <div className="px-2 py-6 text-center text-xs text-[var(--text-muted)]">
            暂无历史线程
          </div>
        ) : (
          sessions.map((s) => {
            const active = s.session_id === currentSessionId;
            return (
              <button
                key={s.session_id}
                onClick={() => onSelectSession(s.session_id)}
                className={`group flex w-full items-center justify-between gap-2 rounded-md px-2.5 py-1.5 text-left transition ${
                  active
                    ? "bg-[var(--bg-hover)] text-[var(--text-primary)]"
                    : "text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
                }`}
              >
                <span className="truncate text-[13px]">
                  {s.preview || "新线程"}
                </span>
                <span className="shrink-0 text-[10px] text-[var(--text-muted)] tabular-nums">
                  {s.turns}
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
          className="flex w-full items-center justify-between rounded-md px-2.5 py-1.5 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          <span className="flex items-center gap-2">
            <Wrench className="h-3.5 w-3.5" />
            <span>工具与 MCP</span>
          </span>
          <span className="text-[11px] text-[var(--text-muted)] tabular-nums">
            {toolCount}
          </span>
        </button>
        <button
          onClick={() => onOpenSettings("general")}
          className="flex w-full items-center justify-between rounded-md px-2.5 py-1.5 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          <span className="flex items-center gap-2">
            <Settings className="h-3.5 w-3.5" />
            <span>设置</span>
          </span>
          <span className="text-[10px] text-[var(--text-muted)] font-mono">Ctrl+,</span>
        </button>
      </div>
    </aside>
  );
};
