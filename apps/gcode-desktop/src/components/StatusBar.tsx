import React, { useEffect, useRef, useState } from "react";
import { ArrowUpCircle, Gauge, GitBranch, Inbox, RefreshCw, Sparkles } from "lucide-react";
import type { QuotaItemDto, TokenUsage } from "../types";

interface StatusBarProps {
  connected: boolean;
  workspace: string;
  branch?: string;
  changedCount: number;
  contextWindow: number;
  lastUsage: TokenUsage;
  currentProfile: string | null;
  quotas: QuotaItemDto[];
  quotasLoading: boolean;
  uiScale: number;
  isRunning: boolean;
  inboxCount: number;
  reflectDueCount: number;
  availableUpdateVersion?: string | null;
  onRefreshQuotas: (force?: boolean) => void;
  onQuotaOpenChange?: (open: boolean) => void;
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

function levelTextClass(level: string): string {
  if (level === "danger") return "text-red-400";
  if (level === "warn") return "text-amber-300";
  return "text-emerald-400";
}

function levelBarClass(level: string): string {
  if (level === "danger") return "bg-red-400";
  if (level === "warn") return "bg-amber-400";
  return "bg-emerald-400";
}

/** 底部全局状态栏：连接状态、Git 分支/变更、模型余量/余额弹层、上下文窗口用量与缩放比例。 */
export const StatusBar: React.FC<StatusBarProps> = ({
  connected,
  workspace,
  branch,
  changedCount,
  contextWindow,
  lastUsage,
  currentProfile,
  quotas,
  quotasLoading,
  uiScale,
  isRunning,
  inboxCount,
  reflectDueCount,
  availableUpdateVersion,
  onRefreshQuotas,
  onQuotaOpenChange,
  onToggleChanges,
  onCompact,
  onReviewInbox,
  onRunReflect,
  onOpenAppearance,
}) => {
  const [quotaOpen, setQuotaOpen] = useState(false);
  const popoverRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    onQuotaOpenChange?.(quotaOpen);
  }, [quotaOpen, onQuotaOpenChange]);

  useEffect(() => {
    if (!quotaOpen) return;
    const onDown = (e: MouseEvent) => {
      if (popoverRef.current && !popoverRef.current.contains(e.target as Node)) {
        setQuotaOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setQuotaOpen(false);
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [quotaOpen]);

  const ctxPct = Math.min(
    100,
    Math.round(((lastUsage.prompt_tokens || 0) * 100) / Math.max(1, contextWindow))
  );
  const cachePct =
    lastUsage.prompt_tokens > 0
      ? Math.round((lastUsage.cache_hit_tokens * 100) / lastUsage.prompt_tokens)
      : 0;

  const activeQuota =
    (currentProfile && quotas.find((q) => q.profile === currentProfile)) || null;
  const displayQuota = activeQuota || quotas[0] || null;

  return (
    <footer className="relative flex h-9 shrink-0 items-center justify-between border-t border-[var(--border-subtle)] bg-[var(--bg-sidebar)] px-3 text-base text-[var(--text-muted)] select-none">
      {/* 左侧：连接状态 + Git 分支与变更数 + 路径 */}
      <div className="flex items-center gap-3 min-w-0">
        <span className="flex items-center gap-1.5 shrink-0">
          <span
            className={`h-2 w-2 rounded-full ${
              connected ? "bg-emerald-400" : "bg-amber-400"
            }`}
          />
          <span>{connected ? "就绪" : "重连中…"}</span>
        </span>

        {branch && (
          <button
            onClick={onToggleChanges}
            title="点击打开/收起右侧变更面板 (Ctrl+\)"
            className="flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <GitBranch className="h-3.5 w-3.5" />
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

      {/* 右侧：待审记忆/复盘 + 模型额度/余额 + 上下文 200k 用量条 + 缩放比例 */}
      <div className="flex shrink-0 items-center gap-3 tabular-nums">
        {inboxCount > 0 && (
          <button
            onClick={onReviewInbox}
            title={`有 ${inboxCount} 条后台提炼的候选记忆等待确认（点击在右侧打开审批面板）`}
            className="flex items-center gap-1.5 rounded px-2 py-0.5 text-amber-300 transition hover:bg-[var(--bg-hover)]"
          >
            <Inbox className="h-4 w-4" />
            <span>待审记忆 · {inboxCount}</span>
          </button>
        )}

        {reflectDueCount > 0 && (
          <button
            onClick={onRunReflect}
            disabled={isRunning}
            title={`近期已累计 ${reflectDueCount} 条新反馈信号，点击运行 /reflect 离线复盘`}
            className="flex items-center gap-1.5 rounded px-2 py-0.5 text-sky-300 transition hover:bg-[var(--bg-hover)] disabled:opacity-50"
          >
            <Sparkles className="h-4 w-4" />
            <span>建议复盘 · {reflectDueCount}</span>
          </button>
        )}

        {/* 模型余量 / 余额按钮 + 多模型详情弹层 */}
        <div ref={popoverRef} className="relative">
          <button
            onClick={() => {
              const next = !quotaOpen;
              setQuotaOpen(next);
              if (next) onRefreshQuotas(false);
            }}
            title={
              activeQuota
                ? `${activeQuota.detail}（点击查看全部模型余量/余额）`
                : displayQuota
                  ? `点击查看全部模型余量与余额（共 ${quotas.length} 个已接入）`
                  : "点击查询各模型余量与余额"
            }
            className={`flex items-center gap-1.5 rounded px-1.5 py-0.5 text-sm transition hover:bg-[var(--bg-hover)] ${
              activeQuota
                ? levelTextClass(activeQuota.level)
                : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
            }`}
          >
            <Gauge className="h-3.5 w-3.5 shrink-0" />
            <span>
              {activeQuota
                ? activeQuota.label
                : displayQuota
                  ? `${displayQuota.profile} ${displayQuota.label}`
                  : "用量"}
            </span>
          </button>

          {quotaOpen && (
            <div className="absolute right-0 bottom-10 z-50 w-80 rounded-xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-3 shadow-2xl">
              <div className="mb-2.5 flex items-center justify-between">
                <span className="text-xs font-semibold text-[var(--text-primary)]">
                  模型余量与余额
                </span>
                <button
                  onClick={() => onRefreshQuotas(true)}
                  disabled={quotasLoading}
                  title="强制刷新（跳过 2 分钟缓存）"
                  className="flex items-center gap-1 rounded px-1.5 py-0.5 text-xs text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] disabled:opacity-50"
                >
                  <RefreshCw
                    className={`h-3 w-3 ${quotasLoading ? "animate-spin" : ""}`}
                  />
                  <span>刷新</span>
                </button>
              </div>

              {quotas.length === 0 ? (
                <div className="py-4 text-center text-xs text-[var(--text-muted)]">
                  {quotasLoading
                    ? "正在查询各模型额度与余额…"
                    : "暂无可查询的额度信息（支持 智谱/Z.ai、DeepSeek、Kimi、Antigravity、Codex）"}
                </div>
              ) : (
                <div className="max-h-[70vh] space-y-2.5 overflow-y-auto pr-0.5">
                  {quotas.map((item) => {
                    const isCur = item.profile === currentProfile;
                    const isCliTool =
                      item.provider_kind === "antigravity" ||
                      item.provider_kind === "codex";
                    return (
                      <div
                        key={item.profile}
                        className={`rounded-lg border p-2.5 ${
                          isCur
                            ? "border-[var(--border-strong)] bg-[var(--bg-primary)]"
                            : "border-[var(--border-subtle)] bg-[var(--bg-primary)]/60"
                        }`}
                      >
                        <div className="flex items-center justify-between gap-2">
                          <span className="flex items-center gap-1.5 text-xs font-medium text-[var(--text-primary)]">
                            <span>{item.profile}</span>
                            {isCur && (
                              <span className="rounded bg-[var(--bg-hover)] px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)]">
                                当前
                              </span>
                            )}
                            {isCliTool && (
                              <span className="rounded bg-sky-500/15 px-1.5 py-0.5 text-[10px] text-sky-300">
                                外援 CLI
                              </span>
                            )}
                          </span>
                          {item.balance != null && (
                            <span
                              className={`font-mono text-xs font-semibold ${levelTextClass(
                                item.level
                              )}`}
                            >
                              {item.label}
                            </span>
                          )}
                        </div>

                        {item.limits && item.limits.length > 0 && (
                          <div className="mt-2 space-y-1.5">
                            {item.limits.map((lim) => (
                              <div key={lim.label} className="space-y-1">
                                <div className="flex items-center justify-between text-[11px]">
                                  <span className="text-[var(--text-secondary)]">
                                    {lim.label} 窗口
                                  </span>
                                  <span className="flex items-center gap-1.5">
                                    <span
                                      className={`font-mono font-medium ${levelTextClass(
                                        lim.level
                                      )}`}
                                    >
                                      剩余 {lim.percentage}%
                                    </span>
                                    {lim.reset_text && (
                                      <span className="text-[10px] text-[var(--text-muted)]">
                                        {lim.reset_text}
                                      </span>
                                    )}
                                  </span>
                                </div>
                                <div className="h-1.5 w-full overflow-hidden rounded-full bg-[var(--bg-hover)]">
                                  <div
                                    className={`h-full transition-all ${levelBarClass(
                                      lim.level
                                    )}`}
                                    style={{
                                      width: `${Math.min(100, Math.max(2, lim.percentage))}%`,
                                    }}
                                  />
                                </div>
                              </div>
                            ))}
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          )}
        </div>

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

        {availableUpdateVersion && (
          <button
            onClick={onOpenAppearance}
            title={`发现新版本 v${availableUpdateVersion}，点击前往一键升级`}
            className="flex items-center gap-1 rounded bg-emerald-500/15 px-1.5 py-0.5 text-emerald-300 transition hover:bg-emerald-500/25"
          >
            <ArrowUpCircle className="h-3 w-3" />
            <span>v{availableUpdateVersion}</span>
          </button>
        )}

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
