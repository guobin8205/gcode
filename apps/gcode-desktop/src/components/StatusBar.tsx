import React from "react";
import { GitBranch, Inbox, Sparkles } from "lucide-react";
import type { TokenUsage } from "../types";

interface StatusBarProps {
  connected: boolean;
  workspace: string;
  branch?: string;
  changedCount: number;
  contextWindow: number;
  lastUsage: TokenUsage;
  uiScale: number;
  isRunning: boolean;
  inboxCount: number;
  reflectDueCount: number;
  onToggleChanges: () => void;
  onCompact: () => void;
  onReviewInbox: () => void;
  onRunReflect: () => void;
  onOpenAppearance: () => void;
}

function formatTokens(n: number): string {
  if (n >= 1000) return `${(n / 1000).toFixed(1)}k`;
  return String(n);
}

/** 底部全局状态栏（26px）：承接连接状态、分支/变更数、上下文窗口用量 (200k) 与缩放比例。 */
export const StatusBar: React.FC<StatusBarProps> = ({
  connected,
  workspace,
  branch,
  changedCount,
  contextWindow,
  lastUsage,
  uiScale,
  isRunning,
  inboxCount,
  reflectDueCount,
  onToggleChanges,
  onCompact,
  onReviewInbox,
  onRunReflect,
  onOpenAppearance,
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
    <footer className="flex h-7 shrink-0 items-center justify-between border-t border-[var(--border-subtle)] bg-[var(--bg-sidebar)] px-3 text-[13px] text-[var(--text-muted)] select-none">
      {/* 左侧：连接状态 + Git 分支与变更数 + 路径 */}
      <div className="flex items-center gap-3 min-w-0">
        <span className="flex items-center gap-1.5 shrink-0">
          <span
            className={`h-1.5 w-1.5 rounded-full ${
              connected ? "bg-emerald-400" : "bg-amber-400"
            }`}
          />
          <span>{connected ? "就绪" : "重连中…"}</span>
        </span>

        {branch && (
          <button
            onClick={onToggleChanges}
            title="点击打开/收起右侧变更面板 (Ctrl+\)"
            className="flex shrink-0 items-center gap-1 rounded px-1 py-0.5 transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <GitBranch className="h-3 w-3" />
            <span className="font-mono">{branch}</span>
            {changedCount > 0 && (
              <span className="text-amber-300 tabular-nums">({changedCount})</span>
            )}
          </button>
        )}

        <span className="hidden md:inline truncate font-mono opacity-75" title={workspace}>
          {workspace}
        </span>
      </div>

      {/* 右侧：待审记忆/复盘提醒徽标 + 上下文 200k 用量条 + 缩放比例 */}
      <div className="flex shrink-0 items-center gap-3 tabular-nums">
        {inboxCount > 0 && (
          <button
            onClick={onReviewInbox}
            disabled={isRunning}
            title={`有 ${inboxCount} 条后台提炼的候选记忆等待确认（点击执行 /memory review）`}
            className="flex items-center gap-1 rounded px-1.5 py-0.5 text-amber-300 transition hover:bg-[var(--bg-hover)] disabled:opacity-50"
          >
            <Inbox className="h-3.5 w-3.5" />
            <span>待审记忆 · {inboxCount}</span>
          </button>
        )}

        {reflectDueCount > 0 && (
          <button
            onClick={onRunReflect}
            disabled={isRunning}
            title={`近期已累计 ${reflectDueCount} 条新反馈信号，点击运行 /reflect 离线复盘`}
            className="flex items-center gap-1 rounded px-1.5 py-0.5 text-sky-300 transition hover:bg-[var(--bg-hover)] disabled:opacity-50"
          >
            <Sparkles className="h-3.5 w-3.5" />
            <span>建议复盘 · {reflectDueCount}</span>
          </button>
        )}

        <button
          onClick={onCompact}
          disabled={isRunning}
          title={`上下文占用 ${ctxPct}% · 缓存命中 ${cachePct}%（点击可压缩上下文）`}
          className="flex items-center gap-1.5 rounded px-1.5 py-0.5 transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] disabled:opacity-50"
        >
          <div className="h-1.5 w-14 overflow-hidden rounded-full bg-[var(--bg-hover)]">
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
        </button>

        <button
          onClick={onOpenAppearance}
          title="调整界面缩放与外观设置 (Ctrl+,)"
          className="rounded px-1 py-0.5 font-mono transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          {uiScale}%
        </button>
      </div>
    </footer>
  );
};
