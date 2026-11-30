import React from "react";
import { PanelLeft, Undo2, Minimize2, Minus, Square, X } from "lucide-react";
import {
  isTauriEnv,
  windowClose,
  windowMinimize,
  windowToggleMaximize,
} from "../api";
import type { TokenUsage } from "../types";

interface TopBarProps {
  sidebarOpen: boolean;
  onToggleSidebar: () => void;
  connected: boolean;
  workspaceName: string;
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

export const TopBar: React.FC<TopBarProps> = ({
  sidebarOpen,
  onToggleSidebar,
  connected,
  workspaceName,
  contextWindow,
  lastUsage,
  isRunning,
  onCompact,
  onUndo,
}) => {
  const inTauri = isTauriEnv();
  const ctxPct = Math.min(
    100,
    Math.round(((lastUsage.prompt_tokens || 0) * 100) / Math.max(1, contextWindow))
  );
  const cachePct =
    lastUsage.prompt_tokens > 0
      ? Math.round((lastUsage.cache_hit_tokens * 100) / lastUsage.prompt_tokens)
      : 0;

  return (
    <header
      data-tauri-drag-region
      onDoubleClick={(e) => {
        if ((e.target as HTMLElement).closest("button")) return;
        void windowToggleMaximize();
      }}
      className="flex h-11 shrink-0 items-center justify-between border-b border-[var(--border-subtle)] bg-[var(--bg-primary)] pl-2.5 pr-0 select-none"
    >
      {/* 左侧：侧边栏切换 + 工作区标题与连接状态 */}
      <div className="flex items-center gap-2">
        <button
          onClick={onToggleSidebar}
          title={sidebarOpen ? "收起侧边栏 (Ctrl+B)" : "展开侧边栏 (Ctrl+B)"}
          className="flex h-8 w-8 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          <PanelLeft className="h-4 w-4" />
        </button>

        <div data-tauri-drag-region className="flex items-center gap-2 px-1">
          <span
            className={`h-2 w-2 rounded-full ${
              connected ? "bg-emerald-400" : "bg-amber-400"
            }`}
            title={connected ? "已连接本地引擎" : "正在重连…"}
          />
          <span className="text-sm font-medium text-[var(--text-primary)] truncate max-w-[240px]">
            {workspaceName}
          </span>
        </div>
      </div>

      {/* 中间可拖拽留白区 */}
      <div data-tauri-drag-region className="flex-1 h-full" />

      {/* 右侧：上下文遥测 + 快捷操作 + 原生窗口控制按钮 */}
      <div className="flex items-center gap-1.5">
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

        {inTauri && (
          <div className="ml-1 flex h-11 items-center border-l border-[var(--border-subtle)]">
            <button
              onClick={() => void windowMinimize()}
              title="最小化"
              className="flex h-full w-11 items-center justify-center text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            >
              <Minus className="h-4 w-4" />
            </button>
            <button
              onClick={() => void windowToggleMaximize()}
              title="最大化 / 还原"
              className="flex h-full w-11 items-center justify-center text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            >
              <Square className="h-3.5 w-3.5" />
            </button>
            <button
              onClick={() => void windowClose()}
              title="关闭"
              className="flex h-full w-11 items-center justify-center text-[var(--text-secondary)] transition hover:bg-[#c42b1c] hover:text-white"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        )}
      </div>
    </header>
  );
};
