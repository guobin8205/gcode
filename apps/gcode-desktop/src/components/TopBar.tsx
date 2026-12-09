import React from "react";
import {
  PanelLeftClose,
  PanelLeftOpen,
  PanelRight,
  ChevronRight,
  FolderOpen,
  Radio,
} from "lucide-react";

interface TopBarProps {
  sidebarOpen: boolean;
  onToggleSidebar: () => void;
  changesOpen: boolean;
  changedCount: number;
  onToggleChanges: () => void;
  liveOpen?: boolean;
  onToggleLive?: () => void;
  onRevealWorkspace: () => void;
  workspaceName: string;
  sessionTitle: string;
}

/** 右侧内容页导航栏（44px 齐平）：侧边栏折叠、项目/会话面包屑、打开目录与右侧拆分面板开关。 */
export const TopBar: React.FC<TopBarProps> = ({
  sidebarOpen,
  onToggleSidebar,
  changesOpen,
  changedCount,
  onToggleChanges,
  liveOpen,
  onToggleLive,
  onRevealWorkspace,
  workspaceName,
  sessionTitle,
}) => {
  return (
    <header className="flex h-11 shrink-0 items-center justify-between border-b border-[var(--border-subtle)] bg-[var(--bg-primary)] px-3 select-none">
      {/* 左侧：侧边栏折叠按钮 + 项目 / 会话面包屑 */}
      <div className="flex items-center gap-2 min-w-0">
        <button
          onClick={onToggleSidebar}
          title={sidebarOpen ? "收起左侧栏 (Ctrl+B)" : "展开左侧栏 (Ctrl+B)"}
          className="flex h-8 w-8 shrink-0 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          {sidebarOpen ? (
            <PanelLeftClose className="h-4 w-4" />
          ) : (
            <PanelLeftOpen className="h-4 w-4" />
          )}
        </button>

        <div className="flex items-center gap-1.5 min-w-0 text-base">
          <span className="shrink-0 font-medium text-[var(--text-secondary)]">
            {workspaceName}
          </span>
          <ChevronRight className="h-4 w-4 shrink-0 text-[var(--text-muted)]" />
          <span
            className="truncate font-medium text-[var(--text-primary)]"
            title={sessionTitle}
          >
            {sessionTitle}
          </span>
        </div>
      </div>

      {/* 右侧：实时预览 + 打开目录 + 拆分右侧变更面板按钮（Codex 布局） */}
      <div className="flex shrink-0 items-center gap-1">
        {onToggleLive && (
          <button
            onClick={onToggleLive}
            title={liveOpen ? "关闭实时画面预览" : "打开实时画面预览（MJPEG + 人机交互）"}
            className={`flex h-8 items-center gap-1.5 rounded-md px-2 text-xs font-medium transition ${
              liveOpen
                ? "bg-emerald-500/20 text-emerald-300"
                : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            }`}
          >
            <Radio className="h-4 w-4" />
            <span>Live</span>
          </button>
        )}

        <button
          onClick={onRevealWorkspace}
          title="在资源管理器中打开项目文件夹"
          className="flex h-8 w-8 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          <FolderOpen className="h-4 w-4" />
        </button>

        <button
          onClick={onToggleChanges}
          title={changesOpen ? "收起拆分变更面板 (Ctrl+\\)" : "拆分显示右侧变更面板 (Ctrl+\\)"}
          className={`flex h-8 items-center gap-1.5 rounded-md px-2 text-base font-medium transition ${
            changesOpen
              ? "bg-[var(--bg-hover)] text-[var(--text-primary)]"
              : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          }`}
        >
          <PanelRight className="h-4 w-4" />
          {changedCount > 0 && (
            <span className="rounded bg-[var(--bg-elevated)] px-1.5 py-0.5 font-mono text-xs text-amber-300 tabular-nums">
              {changedCount}
            </span>
          )}
        </button>
      </div>
    </header>
  );
};
