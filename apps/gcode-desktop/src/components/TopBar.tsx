import React from "react";
import { PanelLeft, Undo2, Minimize2, ChevronRight } from "lucide-react";
import type { TokenUsage } from "../types";

interface TopBarProps {
  sidebarOpen: boolean;
  onToggleSidebar: () => void;
  connected: boolean;
  workspaceName: string;
  sessionTitle: string;
  contextWindow: number;
  lastUsage: TokenUsage;
  isRunning: boolean;
  onCompact: () => void;
  onUndo: () => void;
}

function formatTokens(n: number): string {
  if (n >= 1000) return `${(n / 1000).toFixed(1)}k`;
  return String(n);
}

/** 右侧内容页导航栏（与左侧栏顶部工具栏严格 44px 齐平）：展示项目 / 当前会话面包屑、上下文遥测与快捷操作。 */
export const TopBar: React.FC<TopBarProps> = ({
  sidebarOpen,
  onToggleSidebar,
  connected,
  workspaceName,
  sessionTitle,
  contextWindow,
  lastUsage,
  isRunning,
  onCompact,
  onUndo,
}) => {
  const ctxPct = Math.min(
    100,
    Math.round(((lastUsage.prompt_tokens || 0) * 100) / Math.max(1, contextWindow))
  );
  const cachePct =
    lastUsage.prompt_tokens > 0
      ? Math.round((lastUsage.cache_hit_tokens * 100) / lastUsage.prompt_tokens)
      : 0;

  return (
    <header className="flex h-11 shrink-0 items-center justify-between border-b border-[var(--border-subtle)] bg-[var(--bg-primary)] px-3 select-none">
      {/* 左侧：侧边栏开关 + 项目 / 会话面包屑导航 */}
      <div className="flex items-center gap-2 min-w-0">
        <button
          onClick={onToggleSidebar}
          title={sidebarOpen ? "收起侧边栏 (Ctrl+B)" : "展开侧边栏 (Ctrl+B)"}
          className="flex h-8 w-8 shrink-0 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          <PanelLeft className="h-4 w-4" />
        </button>

        <div className="flex items-center gap-1.5 min-w-0 text-sm">
          <span
            className={`h-2 w-2 shrink-0 rounded-full ${
              connected ? "bg-emerald-400" : "bg-amber-400"
            }`}
            title={connected ? "已连接本地引擎" : "正在重连…"}
          />
          <span className="shrink-0 font-medium text-[var(--text-secondary)]">
            {workspaceName}
          </span>
          <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
          <span
            className="truncate font-medium text-[var(--text-primary)]"
            title={sessionTitle}
          >
            {sessionTitle}
          </span>
        </div>
      </div>

      {/* 右侧：上下文遥测 + 快捷操作 */}
      <div className="flex shrink-0 items-center gap-1.5">
        <div
          className="hidden sm:flex items-center gap-2 px-2 text-xs text-[var(--text-muted)] tabular-nums"
          title={`上下文占用 ${ctxPct}% · 缓存命中率 ${cachePct}%`}
        >
          <div className="h-1.5 w-16 overflow-hidden rounded-full bg-[var(--bg-hover)]">
            <div
              className={`h-full transition-all ${
                ctxPct >= 80
                  ? "bg-red-400"
                  : ctxPct >= 60
                    ? "bg-amber-400"
                    : "bg-[var(--text-secondary)]"
              }`}
              style={{ width: `${Math.max(3, ctxPct)}%` }}
            />
          </div>
          <span>
            {formatTokens(lastUsage.prompt_tokens)} / {formatTokens(contextWindow)}
          </span>
        </div>

        <button
          onClick={onCompact}
          disabled={isRunning}
          title="压缩上下文并写入长期记忆"
          className="flex h-8 items-center gap-1.5 rounded-md px-2.5 text-sm text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] disabled:opacity-35"
        >
          <Minimize2 className="h-3.5 w-3.5" />
          <span className="hidden lg:inline">压缩</span>
        </button>

        <button
          onClick={onUndo}
          disabled={isRunning}
          title="撤销上一轮并还原 Git 快照"
          className="flex h-8 items-center gap-1.5 rounded-md px-2.5 text-sm text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] disabled:opacity-35"
        >
          <Undo2 className="h-3.5 w-3.5" />
          <span className="hidden lg:inline">撤销</span>
        </button>
      </div>
    </header>
  );
};
