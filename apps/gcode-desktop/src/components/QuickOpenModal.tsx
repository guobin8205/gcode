import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  Search,
  MessageSquare,
  Folder,
  Sparkles,
  CalendarClock,
  GitBranch,
  Settings,
  SquarePen,
  Inbox,
  Minimize2,
  CornerDownLeft,
} from "lucide-react";
import type {
  AutomationTaskDto,
  ProjectThreadsDto,
  RecentThreadDto,
  SkillItemDto,
} from "../types";

export type QuickOpenAction =
  | { type: "open_session"; workspace: string; sessionId: string }
  | { type: "switch_workspace"; path: string }
  | { type: "insert_skill"; name: string }
  | { type: "open_automations" }
  | { type: "new_session" }
  | { type: "toggle_changes" }
  | { type: "open_inbox" }
  | { type: "open_settings" }
  | { type: "compact" };

interface QuickOpenItem {
  id: string;
  group: string;
  title: string;
  subtitle?: string;
  keywords: string;
  icon: React.ReactNode;
  action: QuickOpenAction;
}

interface QuickOpenModalProps {
  open: boolean;
  projects: ProjectThreadsDto[];
  recentThreads: RecentThreadDto[];
  skills: SkillItemDto[];
  automations: AutomationTaskDto[];
  onSelect: (action: QuickOpenAction) => void;
  onClose: () => void;
}

export const QuickOpenModal: React.FC<QuickOpenModalProps> = ({
  open,
  projects,
  recentThreads,
  skills,
  automations,
  onSelect,
  onClose,
}) => {
  const [query, setQuery] = useState("");
  const [activeIdx, setActiveIdx] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    setQuery("");
    setActiveIdx(0);
    requestAnimationFrame(() => inputRef.current?.focus());
  }, [open]);

  const allItems = useMemo<QuickOpenItem[]>(() => {
    const items: QuickOpenItem[] = [];

    // 1. 快捷操作
    items.push(
      {
        id: "act:new",
        group: "快捷操作",
        title: "新建对话",
        subtitle: "Ctrl+N",
        keywords: "new session 新建 对话",
        icon: <SquarePen className="h-4 w-4 text-[var(--text-secondary)]" />,
        action: { type: "new_session" },
      },
      {
        id: "act:changes",
        group: "快捷操作",
        title: "打开 / 关闭 Git 更改与 Diff 批注",
        subtitle: "Ctrl+\\",
        keywords: "git diff changes 更改 批注",
        icon: <GitBranch className="h-4 w-4 text-amber-300" />,
        action: { type: "toggle_changes" },
      },
      {
        id: "act:automations",
        group: "快捷操作",
        title: "打开定时任务面板",
        subtitle: `${automations.length} 个任务`,
        keywords: "automation schedule cron 定时任务 日报",
        icon: <CalendarClock className="h-4 w-4 text-sky-400" />,
        action: { type: "open_automations" },
      },
      {
        id: "act:inbox",
        group: "快捷操作",
        title: "打开记忆收件箱",
        keywords: "memory inbox 记忆 审查",
        icon: <Inbox className="h-4 w-4 text-[var(--text-secondary)]" />,
        action: { type: "open_inbox" },
      },
      {
        id: "act:compact",
        group: "快捷操作",
        title: "压缩当前会话上下文",
        keywords: "compact 压缩 上下文",
        icon: <Minimize2 className="h-4 w-4 text-[var(--text-secondary)]" />,
        action: { type: "compact" },
      },
      {
        id: "act:settings",
        group: "快捷操作",
        title: "打开设置",
        subtitle: "Ctrl+,",
        keywords: "settings config 设置 模型 权限",
        icon: <Settings className="h-4 w-4 text-[var(--text-secondary)]" />,
        action: { type: "open_settings" },
      }
    );

    // 2. 最近会话
    for (const thread of recentThreads.slice(0, 40)) {
      const title = (thread.title || thread.preview || thread.session_id).trim();
      items.push({
        id: `sess:${thread.workspace}:${thread.session_id}`,
        group: "会话",
        title,
        subtitle: thread.workspace_name,
        keywords: `${title} ${thread.workspace_name} ${thread.session_id}`,
        icon: <MessageSquare className="h-4 w-4 text-[var(--text-muted)]" />,
        action: {
          type: "open_session",
          workspace: thread.workspace,
          sessionId: thread.session_id,
        },
      });
    }

    // 3. 项目工作区
    for (const proj of projects) {
      items.push({
        id: `proj:${proj.path}`,
        group: "项目",
        title: proj.name,
        subtitle: proj.path,
        keywords: `${proj.name} ${proj.path}`,
        icon: <Folder className="h-4 w-4 text-amber-300/80" />,
        action: { type: "switch_workspace", path: proj.path },
      });
    }

    // 4. 技能
    for (const s of skills.filter((sk) => sk.enabled !== false)) {
      items.push({
        id: `skill:${s.name}`,
        group: "技能",
        title: `/${s.name}`,
        subtitle: s.description,
        keywords: `${s.name} ${s.description} ${(s.triggers || []).join(" ")}`,
        icon: <Sparkles className="h-4 w-4 text-sky-400" />,
        action: { type: "insert_skill", name: s.name },
      });
    }

    // 5. 定时任务
    for (const task of automations) {
      items.push({
        id: `auto:${task.id}`,
        group: "定时任务",
        title: task.name,
        subtitle: `${task.time_of_day} · ${task.enabled ? "已启用" : "已暂停"}`,
        keywords: `${task.name} ${task.workspace} ${task.prompt}`,
        icon: <CalendarClock className="h-4 w-4 text-emerald-400" />,
        action: { type: "open_automations" },
      });
    }

    return items;
  }, [projects, recentThreads, skills, automations]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return allItems.slice(0, 24);
    const tokens = q.split(/\s+/).filter(Boolean);
    const matched = allItems.filter((item) => {
      const hay = `${item.title} ${item.subtitle || ""} ${item.keywords} ${item.group}`.toLowerCase();
      return tokens.every((tok) => hay.includes(tok));
    });
    return matched.slice(0, 30);
  }, [query, allItems]);

  useEffect(() => {
    setActiveIdx(0);
  }, [query, filtered.length]);

  useEffect(() => {
    if (!open || !listRef.current) return;
    const el = listRef.current.querySelector<HTMLElement>(
      `[data-qo-idx="${activeIdx}"]`
    );
    el?.scrollIntoView({ block: "nearest" });
  }, [activeIdx, open]);

  if (!open) return null;

  const handleKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Escape") {
      e.preventDefault();
      onClose();
      return;
    }
    if (e.key === "ArrowDown") {
      e.preventDefault();
      if (filtered.length > 0) setActiveIdx((i) => (i + 1) % filtered.length);
      return;
    }
    if (e.key === "ArrowUp") {
      e.preventDefault();
      if (filtered.length > 0)
        setActiveIdx((i) => (i - 1 + filtered.length) % filtered.length);
      return;
    }
    if (e.key === "Enter") {
      e.preventDefault();
      const picked = filtered[activeIdx];
      if (picked) {
        onSelect(picked.action);
        onClose();
      }
    }
  };

  return (
    <div
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/55 pt-[12vh] backdrop-blur-[2px]"
    >
      <div className="w-full max-w-xl overflow-hidden rounded-2xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] shadow-2xl">
        <div className="flex items-center gap-2.5 border-b border-[var(--border-subtle)] px-4 py-3">
          <Search className="h-4 w-4 shrink-0 text-[var(--text-muted)]" />
          <input
            ref={inputRef}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={handleKeyDown}
            placeholder="快速跳转到会话、项目、技能、定时任务或操作…"
            className="w-full bg-transparent text-sm text-[var(--text-primary)] placeholder-[var(--text-muted)] outline-none"
          />
          <kbd className="shrink-0 rounded border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-muted)]">
            Esc
          </kbd>
        </div>

        <div ref={listRef} className="max-h-[52vh] overflow-y-auto p-1.5">
          {filtered.length === 0 ? (
            <div className="py-10 text-center text-xs text-[var(--text-muted)]">
              没有匹配的结果
            </div>
          ) : (
            filtered.map((item, idx) => {
              const active = idx === activeIdx;
              return (
                <button
                  key={item.id}
                  type="button"
                  data-qo-idx={idx}
                  onMouseEnter={() => setActiveIdx(idx)}
                  onClick={() => {
                    onSelect(item.action);
                    onClose();
                  }}
                  className={`flex w-full items-center gap-2.5 rounded-lg px-3 py-2 text-left transition ${
                    active
                      ? "bg-[var(--bg-hover)] text-[var(--text-primary)]"
                      : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)]/60"
                  }`}
                >
                  <span className="shrink-0">{item.icon}</span>
                  <span className="min-w-0 flex-1 truncate text-sm font-medium text-[var(--text-primary)]">
                    {item.title}
                  </span>
                  {item.subtitle && (
                    <span className="max-w-[200px] truncate text-xs text-[var(--text-muted)]">
                      {item.subtitle}
                    </span>
                  )}
                  <span className="shrink-0 rounded bg-[var(--bg-surface)] px-1.5 py-0.5 text-[10px] text-[var(--text-muted)]">
                    {item.group}
                  </span>
                </button>
              );
            })
          )}
        </div>

        <div className="flex items-center justify-between border-t border-[var(--border-subtle)] bg-[var(--bg-surface)]/70 px-4 py-2 text-[11px] text-[var(--text-muted)] select-none">
          <span className="flex items-center gap-2">
            <span>↑↓ 选择</span>
            <span className="inline-flex items-center gap-0.5">
              <CornerDownLeft className="h-3 w-3" /> 跳转
            </span>
          </span>
          <span>Ctrl+K 全局快速跳转</span>
        </div>
      </div>
    </div>
  );
};
