import React, { useEffect } from "react";
import { Check, CheckCheck, Inbox, Loader2, Trash2, X } from "lucide-react";
import type { MemoryInboxItemDto } from "../api";

interface MemoryInboxPanelProps {
  items: MemoryInboxItemDto[];
  loading: boolean;
  busyId: string | null;
  onAccept: (target: string) => void;
  onDrop: (target: string) => void;
  onClose: () => void;
}

const SCOPE_LABELS: Record<string, { label: string; cls: string }> = {
  project: {
    label: "项目记忆",
    cls: "bg-sky-500/15 text-sky-300 border-sky-500/30",
  },
  user: {
    label: "个人偏好",
    cls: "bg-violet-500/15 text-violet-300 border-violet-500/30",
  },
  model: {
    label: "模型经验",
    cls: "bg-amber-500/15 text-amber-300 border-amber-500/30",
  },
};

export const MemoryInboxPanel: React.FC<MemoryInboxPanelProps> = ({
  items,
  loading,
  busyId,
  onAccept,
  onDrop,
  onClose,
}) => {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  return (
    <aside className="flex h-full w-[420px] shrink-0 flex-col border-l border-[var(--border-subtle)] bg-[var(--bg-sidebar)] select-none">
      {/* 顶部栏 */}
      <div className="flex h-11 shrink-0 items-center justify-between gap-2 border-b border-[var(--border-subtle)] px-3.5">
        <div className="flex items-center gap-2 text-sm font-medium text-[var(--text-primary)]">
          <Inbox className="h-4 w-4 text-amber-300" />
          <span>待审记忆</span>
          <span className="rounded bg-[var(--bg-hover)] px-1.5 py-0.5 font-mono text-xs text-[var(--text-muted)]">
            {items.length}
          </span>
        </div>

        <div className="flex items-center gap-1">
          {items.length > 0 && (
            <>
              <button
                type="button"
                disabled={busyId !== null}
                onClick={() => onAccept("all")}
                title="全部采纳写入对应记忆文件"
                className="flex items-center gap-1 rounded-md border border-emerald-500/35 bg-emerald-500/12 px-2 py-1 text-xs font-medium text-emerald-300 transition hover:bg-emerald-500/20 disabled:opacity-50"
              >
                <CheckCheck className="h-3.5 w-3.5" />
                <span>全部采纳</span>
              </button>
              <button
                type="button"
                disabled={busyId !== null}
                onClick={() => onDrop("all")}
                title="全部丢弃清空待审队列"
                className="flex items-center gap-1 rounded-md px-2 py-1 text-xs text-[var(--text-muted)] transition hover:bg-red-500/15 hover:text-red-300 disabled:opacity-50"
              >
                <Trash2 className="h-3.5 w-3.5" />
                <span>清空</span>
              </button>
            </>
          )}
          <button
            type="button"
            onClick={onClose}
            title="关闭 (Esc)"
            className="rounded p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* 说明 */}
      <div className="border-b border-[var(--border-subtle)] bg-[var(--bg-elevated)]/40 px-3.5 py-2 text-xs text-[var(--text-muted)]">
        采纳后将按归属自动写入 <span className="font-mono">.gcode/MEMORY.md</span>、
        <span className="font-mono">USER.md</span> 或模型经验文件；丢弃则永久移除。
      </div>

      {/* 列表 */}
      <div className="flex-1 overflow-y-auto p-3 space-y-2.5">
        {loading ? (
          <div className="flex items-center justify-center gap-2 py-10 text-xs text-[var(--text-muted)]">
            <Loader2 className="h-4 w-4 animate-spin" />
            <span>正在加载待审记忆…</span>
          </div>
        ) : items.length === 0 ? (
          <div className="flex flex-col items-center justify-center gap-2 py-12 text-center text-sm text-[var(--text-muted)]">
            <Check className="h-6 w-6 text-emerald-400" />
            <span>所有待审记忆已处理完毕</span>
          </div>
        ) : (
          items.map((item) => {
            const scopeInfo = SCOPE_LABELS[item.scope] || {
              label: item.scope,
              cls: "bg-[var(--bg-hover)] text-[var(--text-secondary)] border-[var(--border-subtle)]",
            };
            const isBusy = busyId === item.id || busyId === "all";
            return (
              <div
                key={item.id}
                className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3 space-y-2.5"
              >
                <div className="flex items-center justify-between gap-2 text-xs">
                  <div className="flex items-center gap-1.5">
                    <span
                      className={`rounded border px-1.5 py-0.5 text-[11px] font-medium ${scopeInfo.cls}`}
                    >
                      {scopeInfo.label}
                    </span>
                    <span className="font-mono text-[11px] text-[var(--text-muted)]">
                      {item.id}
                    </span>
                  </div>
                  <span className="text-[11px] text-[var(--text-muted)]">
                    命中 {item.hits} 次
                  </span>
                </div>

                <div className="text-sm leading-relaxed text-[var(--text-primary)] whitespace-pre-wrap break-words select-text">
                  {item.text}
                </div>

                <div className="flex items-center justify-end gap-2 pt-0.5">
                  <button
                    type="button"
                    disabled={isBusy}
                    onClick={() => onDrop(item.id)}
                    className="flex items-center gap-1 rounded-md px-2.5 py-1 text-xs text-[var(--text-muted)] transition hover:bg-red-500/15 hover:text-red-300 disabled:opacity-50"
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                    <span>丢弃</span>
                  </button>
                  <button
                    type="button"
                    disabled={isBusy}
                    onClick={() => onAccept(item.id)}
                    className="flex items-center gap-1 rounded-md border border-emerald-500/35 bg-emerald-500/15 px-3 py-1 text-xs font-medium text-emerald-300 transition hover:bg-emerald-500/25 disabled:opacity-50"
                  >
                    <Check className="h-3.5 w-3.5" />
                    <span>采纳</span>
                  </button>
                </div>
              </div>
            );
          })
        )}
      </div>
    </aside>
  );
};
