import React from "react";
import { GitBranch, RefreshCw, X, FileCode2 } from "lucide-react";
import type { GitChangesResp } from "../api";

interface ChangesPanelProps {
  changes: GitChangesResp | null;
  loading: boolean;
  onRefresh: () => void;
  onClose: () => void;
}

export const ChangesPanel: React.FC<ChangesPanelProps> = ({
  changes,
  loading,
  onRefresh,
  onClose,
}) => {
  return (
    <aside className="flex h-full w-96 shrink-0 flex-col border-l border-[var(--border-subtle)] bg-[var(--bg-sidebar)]">
      {/* 面板头部 */}
      <div className="flex h-11 shrink-0 items-center justify-between border-b border-[var(--border-subtle)] px-3 select-none">
        <div className="flex items-center gap-2 text-sm font-medium text-[var(--text-primary)]">
          <GitBranch className="h-4 w-4 text-[var(--text-secondary)]" />
          <span>更改</span>
          {changes?.branch && (
            <span className="rounded bg-[var(--bg-elevated)] px-1.5 py-0.5 font-mono text-xs text-[var(--text-muted)]">
              {changes.branch}
            </span>
          )}
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={onRefresh}
            title="刷新更改"
            className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
          <button
            onClick={onClose}
            title="关闭拆分面板 (Ctrl+\)"
            className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* 内容区 */}
      <div className="flex-1 overflow-y-auto p-3 space-y-3">
        {!changes || !changes.is_git_repo ? (
          <div className="py-10 text-center text-xs text-[var(--text-muted)]">
            当前工作区不是 Git 仓库
          </div>
        ) : changes.files.length === 0 ? (
          <div className="py-10 text-center text-xs text-[var(--text-muted)]">
            工作区干净，暂无未提交更改
          </div>
        ) : (
          <>
            <div className="space-y-1">
              <div className="px-1 text-xs font-medium text-[var(--text-muted)]">
                变更文件 ({changes.files.length})
              </div>
              <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] divide-y divide-[var(--border-subtle)]">
                {changes.files.map((f) => {
                  const badgeColor =
                    f.status.includes("D")
                      ? "text-red-400"
                      : f.status.includes("A") || f.status.includes("?")
                        ? "text-emerald-400"
                        : "text-amber-300";
                  return (
                    <div
                      key={`${f.status}-${f.path}`}
                      className="flex items-center justify-between gap-2 px-2.5 py-1.5 text-xs"
                    >
                      <span className="flex items-center gap-1.5 min-w-0">
                        <FileCode2 className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                        <span className="truncate font-mono text-[var(--text-primary)]">
                          {f.path}
                        </span>
                      </span>
                      <span className={`shrink-0 font-mono font-semibold ${badgeColor}`}>
                        {f.status || "M"}
                      </span>
                    </div>
                  );
                })}
              </div>
            </div>

            {changes.diff && (
              <div className="space-y-1">
                <div className="px-1 text-xs font-medium text-[var(--text-muted)]">
                  Diff 预览
                </div>
                <pre className="code-text overflow-x-auto rounded-lg border border-[var(--border-subtle)] bg-[var(--code-bg)] p-2.5 font-mono select-text">
                  {changes.diff.split("\n").map((line, idx) => {
                    const cls = line.startsWith("+") && !line.startsWith("+++")
                      ? "block bg-emerald-500/12 text-emerald-400"
                      : line.startsWith("-") && !line.startsWith("---")
                        ? "block bg-red-500/12 text-red-400"
                        : line.startsWith("@@") || line.startsWith("diff ")
                          ? "block text-blue-400"
                          : "block text-[var(--text-secondary)]";
                    return (
                      <span key={idx} className={cls}>
                        {line}
                      </span>
                    );
                  })}
                </pre>
              </div>
            )}
          </>
        )}
      </div>
    </aside>
  );
};
