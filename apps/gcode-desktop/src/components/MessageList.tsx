import React, { useEffect, useMemo, useRef, useState } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import {
  ChevronRight,
  ChevronDown,
  Check,
  X,
  Copy,
  RotateCcw,
  Loader2,
  Folder,
  FolderPlus,
  Search,
  MessageSquare,
  Plus,
  ArrowDown,
  Play,
  Film,
} from "lucide-react";
import { buildMediaUrl, openExternalUrl, pickWorkspaceFolder } from "../api";
import type {
  ImageAttachment,
  ProjectThreadsDto,
  SessionEvent,
  ToolCall,
  UiPreferences,
} from "../types";

const VIDEO_EXT_RE = /\.(mp4|webm|mov)(\?.*)?$/i;
const IMAGE_EXT_RE = /\.(png|jpe?g|webp|gif|bmp|svg)(\?.*)?$/i;
const MARKDOWN_EXT_RE = /\.(md|markdown|mdx)$/i;

function isVideoSrc(src?: string): boolean {
  return Boolean(src && VIDEO_EXT_RE.test(src.trim()));
}

function isImageSrc(src?: string): boolean {
  return Boolean(src && IMAGE_EXT_RE.test(src.trim()));
}

function markdownUrlTransform(url: string): string {
  const trimmed = url.trim();
  // 保留 file:/// 协议与 Windows 盘符绝对路径（如 C:/...），避免被 react-markdown 默认 urlTransform 过滤成空串
  if (/^file:/i.test(trimmed) || /^[a-zA-Z]:[\\/]/.test(trimmed)) {
    return trimmed;
  }
  if (/^(javascript|vbscript|data):/i.test(trimmed)) {
    return "";
  }
  return trimmed;
}

function parseFileLink(rawHref: string): {
  path: string;
  startLine?: number;
  endLine?: number;
} {
  let clean = rawHref.trim();
  try {
    clean = decodeURIComponent(clean);
  } catch {
    // ignore malformed percent-encoding
  }
  let startLine: number | undefined;
  let endLine: number | undefined;
  const hashIdx = clean.indexOf("#");
  if (hashIdx >= 0) {
    const frag = clean.slice(hashIdx + 1);
    clean = clean.slice(0, hashIdx);
    const m = /^L?(\d+)(?:-L?(\d+))?$/i.exec(frag);
    if (m) {
      startLine = Number(m[1]);
      endLine = m[2] ? Number(m[2]) : startLine;
    }
  } else {
    // 兼容 path/to/file.rs:42 或 :42-50（避开 Windows 盘符 C:\）
    const m = /^(.+?):(\d+)(?:-(\d+))?$/.exec(clean);
    if (m && m[1].length > 1) {
      clean = m[1];
      startLine = Number(m[2]);
      endLine = m[3] ? Number(m[3]) : startLine;
    }
  }
  return { path: clean, startLine, endLine };
}

function resolveMediaSrc(raw: string, workspace: string): string {
  const s = raw.trim();
  if (/^(https?:|data:|blob:)/i.test(s)) return s;
  return buildMediaUrl(s, workspace);
}

import type { MediaPreviewItem } from "./MediaPreviewPanel";

interface PendingUserMessage {
  id: number;
  text: string;
  images?: ImageAttachment[];
}

interface MessageListProps {
  events: SessionEvent[];
  pendingMessages?: PendingUserMessage[];
  streamingText: string;
  streamingReasoning: string;
  activeTool: { toolName: string; action: string } | null;
  isRunning: boolean;
  prefs: UiPreferences;
  workspace: string;
  workspaceName: string;
  isNoProject: boolean;
  projects: ProjectThreadsDto[];
  onSwitchWorkspace: (path: string) => void;
  onSwitchToNoProject: () => void;
  onCreateProject: (parentDir: string, name: string) => void;
  onPickWorkspaceFolder: () => void;
  onForkTurn: (turnId: number) => void;
  onOpenMediaPreview: (item: MediaPreviewItem) => void;
}

interface ToolRunItem {
  callId: string;
  name: string;
  action: string;
  output: string;
  isError: boolean;
  images?: ImageAttachment[];
}

type TimelineBlock =
  | {
      kind: "user";
      key: string;
      turnId: number;
      text: string;
      hasSnapshot: boolean;
      images?: ImageAttachment[];
      isPending?: boolean;
    }
  | { kind: "thinking"; key: string; text: string }
  | { kind: "tools"; key: string; items: ToolRunItem[] }
  | { kind: "assistant"; key: string; text: string }
  | { kind: "notice"; key: string; text: string; isError?: boolean };

function summarizeToolArgs(tc: ToolCall): string {
  const args = tc.arguments || {};
  if (tc.name === "shell" && typeof args.command === "string") {
    return args.command.split("\n")[0].slice(0, 90);
  }
  if (typeof args.path === "string") return args.path;
  if (typeof args.pattern === "string") return args.pattern;
  if (typeof args.url === "string") return args.url.slice(0, 80);
  if (typeof args.query === "string") return args.query;
  return "";
}

function buildTimeline(events: SessionEvent[]): TimelineBlock[] {
  const blocks: TimelineBlock[] = [];
  const callActions = new Map<string, string>();

  const pushTool = (item: ToolRunItem, key: string) => {
    const last = blocks[blocks.length - 1];
    if (last && last.kind === "tools") {
      last.items.push(item);
    } else {
      blocks.push({ kind: "tools", key, items: [item] });
    }
  };

  for (let i = 0; i < events.length; i++) {
    const ev = events[i];
    const k = ev.kind;
    if (k.type === "turn_started") {
      blocks.push({
        kind: "user",
        key: `u-${ev.seq}-${i}`,
        turnId: ev.turn_id,
        text: k.user_input,
        hasSnapshot: Boolean(k.git_tree_hash),
        images: k.images && k.images.length > 0 ? k.images : undefined,
      });
    } else if (k.type === "assistant_message") {
      for (const tc of k.tool_calls || []) {
        callActions.set(tc.id, summarizeToolArgs(tc));
      }
      if (k.reasoning_content && k.reasoning_content.trim()) {
        blocks.push({
          kind: "thinking",
          key: `th-${ev.seq}-${i}`,
          text: k.reasoning_content,
        });
      }
      if (k.content && k.content.trim()) {
        blocks.push({
          kind: "assistant",
          key: `as-${ev.seq}-${i}`,
          text: k.content,
        });
      }
    } else if (k.type === "tool_result") {
      pushTool(
        {
          callId: k.call_id,
          name: k.tool_name,
          action: callActions.get(k.call_id) || "",
          output: k.output,
          isError: k.is_error,
          images: k.images && k.images.length > 0 ? k.images : undefined,
        },
        `tl-${ev.seq}-${i}`
      );
    } else if (k.type === "compaction_performed") {
      blocks.push({
        kind: "notice",
        key: `cp-${ev.seq}-${i}`,
        text: "已执行上下文压缩并写入 .gcode/MEMORY.md",
      });
    } else if (k.type === "turn_finished" && k.aborted) {
      blocks.push({
        kind: "notice",
        key: `ab-${ev.seq}-${i}`,
        text: "该轮次已中止",
      });
    } else if (k.type === "error") {
      blocks.push({
        kind: "notice",
        key: `err-${ev.seq}-${i}`,
        text: k.message,
        isError: true,
      });
    }
  }

  return blocks;
}

const CopyButton: React.FC<{ text: string; className?: string }> = ({
  text,
  className = "",
}) => {
  const [copied, setCopied] = useState(false);
  return (
    <button
      onClick={(e) => {
        e.stopPropagation();
        navigator.clipboard.writeText(text).then(() => {
          setCopied(true);
          setTimeout(() => setCopied(false), 1400);
        });
      }}
      title="复制"
      className={`rounded p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] ${className}`}
    >
      {copied ? (
        <Check className="h-3 w-3 text-emerald-400" />
      ) : (
        <Copy className="h-3 w-3" />
      )}
    </button>
  );
};

const ThinkingRow: React.FC<{ text: string; defaultOpen: boolean }> = ({
  text,
  defaultOpen,
}) => {
  const [open, setOpen] = useState(defaultOpen);
  return (
    <div className="select-text">
      <button
        onClick={() => setOpen((v) => !v)}
        className="group flex items-center gap-1.5 rounded-md py-1.5 pr-2 text-sm text-[var(--text-muted)] transition hover:text-[var(--text-secondary)] select-none"
      >
        {open ? (
          <ChevronDown className="h-4 w-4" />
        ) : (
          <ChevronRight className="h-4 w-4" />
        )}
        <span>已思考 · {text.length} 字</span>
      </button>
      {open && (
        <div className="mt-1 ml-2 border-l border-[var(--border-strong)] pl-3.5 py-1 text-sm leading-relaxed text-[var(--text-secondary)] whitespace-pre-wrap break-words [overflow-wrap:anywhere] max-h-80 overflow-auto">
          {text}
        </div>
      )}
    </div>
  );
};

const ToolGroupRow: React.FC<{
  items: ToolRunItem[];
  defaultOpen: boolean;
  workspace: string;
  onPreviewMedia: (kind: "image" | "video", src: string, label: string) => void;
}> = ({ items, defaultOpen, workspace, onPreviewMedia }) => {
  const [expandedAll, setExpandedAll] = useState(defaultOpen);
  const [openItems, setOpenItems] = useState<Record<number, boolean>>({});

  const errorCount = items.filter((i) => i.isError).length;
  const hiddenCount = !expandedAll && items.length > 3 ? items.length - 3 : 0;
  const visibleItems = hiddenCount > 0 ? items.slice(hiddenCount) : items;

  const toggleItem = (idx: number) => {
    setOpenItems((prev) => ({ ...prev, [idx]: !prev[idx] }));
  };

  return (
    <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)]/65 overflow-hidden">
      <button
        onClick={() => setExpandedAll((v) => !v)}
        className="flex w-full items-center justify-between px-3.5 py-2 text-left text-sm transition hover:bg-[var(--bg-hover)]/50 select-none"
      >
        <span className="flex items-center gap-2 text-[var(--text-secondary)]">
          {expandedAll ? (
            <ChevronDown className="h-4 w-4 text-[var(--text-muted)]" />
          ) : (
            <ChevronRight className="h-4 w-4 text-[var(--text-muted)]" />
          )}
          <span className="font-medium text-[var(--text-primary)]">
            执行了 {items.length} 项工具
          </span>
          {errorCount > 0 && (
            <span className="text-red-400">· {errorCount} 失败</span>
          )}
          {hiddenCount > 0 && (
            <span className="text-[var(--text-muted)]">
              · 已折叠前 {hiddenCount} 项
            </span>
          )}
        </span>
        <span className="text-xs text-[var(--text-muted)]">
          {expandedAll ? "收起" : "展开全部"}
        </span>
      </button>

      <div className="divide-y divide-[var(--border-subtle)] border-t border-[var(--border-subtle)]">
        {visibleItems.map((item, localIdx) => {
          const realIdx = hiddenCount + localIdx;
          const showBody = expandedAll || Boolean(openItems[realIdx]);
          return (
            <div key={`${item.callId}-${realIdx}`} className="text-sm">
              <button
                onClick={() => toggleItem(realIdx)}
                className="flex w-full items-center justify-between gap-3 px-3.5 py-2 text-left transition hover:bg-[var(--bg-hover)]/40 select-none"
              >
                <span className="flex items-center gap-2 min-w-0">
                  {item.isError ? (
                    <X className="h-3.5 w-3.5 shrink-0 text-red-400" />
                  ) : (
                    <Check className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                  )}
                  <span className="font-mono text-sm font-medium text-[var(--text-primary)] shrink-0">
                    {item.name}
                  </span>
                  <span className="truncate font-mono text-sm text-[var(--text-muted)]">
                    {item.action || item.output.split("\n")[0]}
                  </span>
                </span>
                <span className="shrink-0 text-xs text-[var(--text-muted)]">
                  {showBody ? "隐藏" : "详情"}
                </span>
              </button>
              {item.images && item.images.length > 0 && (
                <div className="flex flex-wrap gap-2 border-t border-[var(--border-subtle)] bg-[var(--bg-surface)]/50 px-3.5 py-2.5">
                  {item.images.map((img, imgIdx) => {
                    const src = resolveMediaSrc(img.path, workspace);
                    const isVid =
                      img.mime_type.startsWith("video/") || isVideoSrc(img.path);
                    const fileName =
                      img.path.split(/[\\/]/).pop() || img.path;
                    if (isVid) {
                      return (
                        <button
                          key={`${img.path}-${imgIdx}`}
                          type="button"
                          onClick={() => onPreviewMedia("video", src, img.path)}
                          title={`点击预览播放视频：${img.path}`}
                          className="group relative flex flex-col overflow-hidden rounded-lg border border-[var(--border-strong)] bg-black text-left transition hover:border-[var(--text-muted)]"
                        >
                          <div className="relative h-40 w-64 bg-black">
                            <video
                              src={src}
                              preload="metadata"
                              muted
                              playsInline
                              className="h-full w-full object-cover opacity-85 transition group-hover:opacity-100"
                            />
                            <div className="absolute inset-0 flex items-center justify-center bg-black/25 transition group-hover:bg-black/15">
                              <span className="flex h-11 w-11 items-center justify-center rounded-full bg-black/70 text-white shadow-lg ring-1 ring-white/25 transition group-hover:scale-105">
                                <Play className="ml-0.5 h-5 w-5 fill-current" />
                              </span>
                            </div>
                          </div>
                          <div className="flex w-64 items-center gap-1.5 border-t border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-2.5 py-1.5 text-xs text-[var(--text-secondary)]">
                            <Film className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                            <span className="truncate font-mono">{fileName}</span>
                          </div>
                        </button>
                      );
                    }
                    return (
                      <button
                        key={`${img.path}-${imgIdx}`}
                        type="button"
                        onClick={() => onPreviewMedia("image", src, img.path)}
                        title={`点击放大预览：${img.path}`}
                        className="group relative overflow-hidden rounded-lg border border-[var(--border-strong)] bg-[var(--code-bg)] transition hover:border-[var(--text-muted)]"
                      >
                        <img
                          src={src}
                          alt={img.path}
                          loading="lazy"
                          className="max-h-48 max-w-xs object-contain"
                        />
                      </button>
                    );
                  })}
                </div>
              )}
              {showBody && (
                <div className="relative border-t border-[var(--border-subtle)] bg-[var(--code-bg)] px-3 py-2 select-text">
                  <div className="absolute right-2 top-1.5">
                    <CopyButton text={item.output} />
                  </div>
                  <pre
                    className={`code-text max-h-60 overflow-auto pr-7 font-mono whitespace-pre-wrap break-all ${
                      item.isError ? "text-red-300" : "text-[var(--text-secondary)]"
                    }`}
                  >
                    {item.output || "(空输出)"}
                  </pre>
                </div>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
};

export const MessageList: React.FC<MessageListProps> = ({
  events,
  pendingMessages = [],
  streamingText,
  streamingReasoning,
  activeTool,
  isRunning,
  prefs,
  workspace,
  workspaceName,
  isNoProject,
  projects,
  onSwitchWorkspace,
  onSwitchToNoProject,
  onCreateProject,
  onPickWorkspaceFolder,
  onForkTurn,
  onOpenMediaPreview,
}) => {
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const bottomRef = useRef<HTMLDivElement | null>(null);
  const autoFollowRef = useRef(true);
  const prevUserBlockCountRef = useRef(0);
  const [showScrollBottom, setShowScrollBottom] = useState(false);
  const [projPickerOpen, setProjPickerOpen] = useState(false);
  const [projQuery, setProjQuery] = useState("");
  const [creatingNew, setCreatingNew] = useState(false);
  const [newProjName, setNewProjName] = useState("");
  const [newProjParent, setNewProjParent] = useState("");
  const pickerRef = useRef<HTMLDivElement | null>(null);
  const blocks = useMemo(() => {
    const base = buildTimeline(events);
    if (pendingMessages.length === 0) return base;
    return [
      ...base,
      ...pendingMessages.map((pm) => ({
        kind: "user" as const,
        key: `pending-${pm.id}`,
        turnId: -1,
        text: pm.text,
        hasSnapshot: false,
        images: pm.images,
        isPending: true,
      })),
    ];
  }, [events, pendingMessages]);

  const handleScroll = () => {
    const el = scrollContainerRef.current;
    if (!el) return;
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    const nearBottom = distFromBottom < 64;
    autoFollowRef.current = nearBottom;
    setShowScrollBottom(!nearBottom);
  };

  const scrollToBottomNow = (smooth = false) => {
    const el = scrollContainerRef.current;
    if (!el) return;
    autoFollowRef.current = true;
    setShowScrollBottom(false);
    if (smooth) {
      el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
    } else {
      el.scrollTop = el.scrollHeight;
    }
  };

  // 用户发送新消息时恢复自动贴底跟随
  useEffect(() => {
    const userCount = blocks.filter((b) => b.kind === "user").length;
    if (userCount > prevUserBlockCountRef.current) {
      autoFollowRef.current = true;
      setShowScrollBottom(false);
    }
    prevUserBlockCountRef.current = userCount;
  }, [blocks]);

  // 用户主动发出新消息时，强制恢复底部跟随并立刻滚动到底部
  useEffect(() => {
    if (pendingMessages.length > 0) {
      autoFollowRef.current = true;
      setShowScrollBottom(false);
      const el = scrollContainerRef.current;
      if (el) el.scrollTop = el.scrollHeight;
    }
  }, [pendingMessages.length]);

  // 仅当用户本来就处于底部附近时才跟随流式输出滚动，绝不打断用户上翻查看历史消息
  useEffect(() => {
    if (!autoFollowRef.current) return;
    const el = scrollContainerRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
    }
  }, [blocks.length, streamingText, streamingReasoning, activeTool?.toolName, isRunning]);

  useEffect(() => {
    if (!projPickerOpen) return;
    const onDown = (e: MouseEvent) => {
      if (pickerRef.current && !pickerRef.current.contains(e.target as Node)) {
        setProjPickerOpen(false);
        setCreatingNew(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setProjPickerOpen(false);
        setCreatingNew(false);
      }
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [projPickerOpen]);

  const isEmpty = blocks.length === 0 && !streamingText && !streamingReasoning && !isRunning;

  if (isEmpty) {
    const realProjects = projects.filter((p) => p.name !== "无项目");
    const q = projQuery.trim().toLowerCase();
    const filteredProjects = realProjects.filter(
      (p) =>
        !q ||
        p.name.toLowerCase().includes(q) ||
        p.path.toLowerCase().includes(q)
    );

    const openCreatePanel = () => {
      // 默认以当前项目的上一级目录作为新项目的父目录，省去手动输入
      const baseDir = !isNoProject
        ? workspace.replace(/[\\/][^\\/]+[\\/]?$/, "")
        : realProjects[0]?.path.replace(/[\\/][^\\/]+[\\/]?$/, "") || "";
      setNewProjParent(baseDir);
      setNewProjName("");
      setCreatingNew(true);
    };

    const submitCreateProject = (e: React.FormEvent) => {
      e.preventDefault();
      if (!newProjParent.trim() || !newProjName.trim()) return;
      onCreateProject(newProjParent.trim(), newProjName.trim());
      setCreatingNew(false);
      setProjPickerOpen(false);
    };

    return (
      <div className="flex flex-1 flex-col items-center justify-center px-6 select-none">
        {/* Codex 风格极简空状态：一个图标 + 一句话 + 可搜索/新建/无项目选择器 */}
        <div className="flex h-12 w-12 items-center justify-center rounded-2xl bg-[var(--text-primary)] text-xl font-bold text-[var(--bg-primary)] shadow-sm">
          G
        </div>
        <h2 className="mt-4 text-xl font-semibold tracking-tight text-[var(--text-primary)]">
          今天想构建什么？
        </h2>

        <div ref={pickerRef} className="relative mt-3.5">
          <button
            onClick={() => {
              setProjQuery("");
              setCreatingNew(false);
              setProjPickerOpen((v) => !v);
            }}
            className="flex items-center gap-2 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3.5 py-2 text-sm text-[var(--text-secondary)] transition hover:border-[var(--border-strong)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            {isNoProject ? (
              <MessageSquare className="h-4 w-4 text-[var(--text-muted)]" />
            ) : (
              <Folder className="h-4 w-4 text-[var(--text-muted)]" />
            )}
            <span className="font-medium text-[var(--text-primary)]">
              {isNoProject ? "不在项目中工作（通用对话）" : workspaceName}
            </span>
            <ChevronDown className="h-3.5 w-3.5 text-[var(--text-muted)]" />
          </button>

          {projPickerOpen && (
            <div className="absolute left-1/2 top-full z-50 mt-2 w-80 -translate-x-1/2 rounded-xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-2 shadow-2xl">
              {creatingNew ? (
                <form onSubmit={submitCreateProject} className="space-y-2.5 p-1">
                  <div className="flex items-center justify-between text-xs font-semibold text-[var(--text-primary)]">
                    <span>新建项目文件夹</span>
                    <button
                      type="button"
                      onClick={() => setCreatingNew(false)}
                      className="text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                    >
                      返回
                    </button>
                  </div>
                  <div>
                    <label className="block text-xs text-[var(--text-muted)]">
                      项目名称
                    </label>
                    <input
                      value={newProjName}
                      onChange={(e) => setNewProjName(e.target.value)}
                      autoFocus
                      placeholder="如 my-new-app"
                      className="mt-1 w-full rounded-md border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2.5 py-1.5 text-sm text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                    />
                  </div>
                  <div>
                    <label className="block text-xs text-[var(--text-muted)]">
                      所在父目录
                    </label>
                    <div className="mt-1 flex gap-1">
                      <input
                        value={newProjParent}
                        onChange={(e) => setNewProjParent(e.target.value)}
                        placeholder="如 E:\repos"
                        className="w-full rounded-md border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2.5 py-1.5 font-mono text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                      />
                      <button
                        type="button"
                        onClick={() => {
                          void pickWorkspaceFolder().then((picked) => {
                            if (picked) setNewProjParent(picked);
                          });
                        }}
                        className="shrink-0 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-2 text-xs text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                      >
                        浏览
                      </button>
                    </div>
                  </div>
                  <button
                    type="submit"
                    disabled={!newProjName.trim() || !newProjParent.trim()}
                    className="w-full rounded-lg bg-[var(--text-primary)] py-1.5 text-xs font-medium text-[var(--bg-primary)] transition hover:opacity-90 disabled:opacity-40"
                  >
                    创建并进入项目
                  </button>
                </form>
              ) : (
                <>
                  {/* 搜索框 */}
                  <div className="relative mb-1.5">
                    <Search className="absolute left-2.5 top-2.5 h-3.5 w-3.5 text-[var(--text-muted)]" />
                    <input
                      value={projQuery}
                      onChange={(e) => setProjQuery(e.target.value)}
                      autoFocus
                      placeholder="搜索项目名称或路径…"
                      className="w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-primary)] py-1.5 pl-8 pr-2.5 text-sm text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                    />
                  </div>

                  {/* 不在项目中工作（通用自由对话） */}
                  <button
                    onClick={() => {
                      setProjPickerOpen(false);
                      onSwitchToNoProject();
                    }}
                    className={`flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left text-sm transition ${
                      isNoProject
                        ? "bg-[var(--bg-hover)] font-medium text-[var(--text-primary)]"
                        : "text-[var(--text-secondary)] hover:bg-[var(--bg-surface)] hover:text-[var(--text-primary)]"
                    }`}
                  >
                    <span className="flex items-center gap-2 min-w-0">
                      <MessageSquare className="h-4 w-4 shrink-0 text-[var(--text-muted)]" />
                      <span className="truncate">不在项目中工作（通用对话）</span>
                    </span>
                    {isNoProject && <Check className="h-3.5 w-3.5 shrink-0" />}
                  </button>

                  <div className="my-1.5 border-t border-[var(--border-subtle)]" />

                  {/* 已有项目列表 */}
                  <div className="max-h-52 overflow-y-auto space-y-0.5">
                    {filteredProjects.length === 0 ? (
                      <div className="px-2.5 py-3 text-center text-xs text-[var(--text-muted)]">
                        未匹配到项目
                      </div>
                    ) : (
                      filteredProjects.map((p) => {
                        const active = !isNoProject && p.path === workspace;
                        return (
                          <button
                            key={p.path}
                            onClick={() => {
                              setProjPickerOpen(false);
                              if (p.path !== workspace) onSwitchWorkspace(p.path);
                            }}
                            title={p.path}
                            className={`flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-left transition ${
                              active
                                ? "bg-[var(--bg-hover)] font-medium text-[var(--text-primary)]"
                                : "text-[var(--text-secondary)] hover:bg-[var(--bg-surface)] hover:text-[var(--text-primary)]"
                            }`}
                          >
                            <div className="min-w-0">
                              <div className="truncate text-sm">{p.name}</div>
                              <div className="truncate font-mono text-[11px] text-[var(--text-muted)]">
                                {p.path}
                              </div>
                            </div>
                            {active && <Check className="h-3.5 w-3.5 shrink-0" />}
                          </button>
                        );
                      })
                    )}
                  </div>

                  <div className="my-1.5 border-t border-[var(--border-subtle)]" />

                  {/* 底部操作：打开已有文件夹 + 新建项目 */}
                  <div className="space-y-0.5">
                    <button
                      onClick={() => {
                        setProjPickerOpen(false);
                        onPickWorkspaceFolder();
                      }}
                      className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                    >
                      <FolderPlus className="h-4 w-4" />
                      <span>打开已有文件夹…</span>
                    </button>
                    <button
                      onClick={openCreatePanel}
                      className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                    >
                      <Plus className="h-4 w-4" />
                      <span>新建项目文件夹…</span>
                    </button>
                  </div>
                </>
              )}
            </div>
          )}
        </div>
      </div>
    );
  }

  const containerWidthClass =
    prefs.contentWidth === "full"
      ? "max-w-none"
      : prefs.contentWidth === "wide"
        ? "max-w-5xl"
        : "max-w-3xl";

  return (
    <div className="relative flex-1 min-h-0 flex flex-col">
      <div
        ref={scrollContainerRef}
        onScroll={handleScroll}
        className="flex-1 overflow-y-auto overflow-x-hidden px-6 py-5 select-text"
      >
        <div className={`mx-auto ${containerWidthClass} min-w-0 space-y-4`}>
        {blocks.map((block) => {
          // 用户消息靠右气泡显示，AI 回复靠左显示
          if (block.kind === "user") {
            return (
              <div key={block.key} className="flex justify-end">
                <div className="group max-w-[82%] min-w-0 rounded-2xl rounded-br-sm border border-[var(--border-subtle)] bg-[var(--user-bubble)] px-4 py-2.5 shadow-xs">
                  <div className="flex min-w-0 items-start justify-between gap-3">
                    <div className="chat-user-text flex-1 min-w-0 whitespace-pre-wrap break-words [overflow-wrap:anywhere] text-[var(--text-primary)]">
                      {block.text}
                    </div>
                    {!block.isPending && (
                      <div className="flex shrink-0 items-center gap-1 opacity-0 transition group-hover:opacity-100 select-none">
                        {block.hasSnapshot && (
                          <button
                            onClick={() => onForkTurn(block.turnId)}
                            className="flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                            title={`回滚对话与工作区文件至 Turn #${block.turnId} 执行前`}
                          >
                            <RotateCcw className="h-3 w-3" />
                            回滚
                          </button>
                        )}
                        <CopyButton text={block.text} />
                      </div>
                    )}
                  </div>
                  {block.images && block.images.length > 0 && (
                    <div className="mt-2 flex flex-wrap justify-end gap-2">
                      {block.images.map((img, idx) => {
                        const src = resolveMediaSrc(img.path, workspace);
                        return (
                          <button
                            key={`${img.path}-${idx}`}
                            type="button"
                            onClick={() => onOpenMediaPreview({ kind: "image", src, label: img.path })}
                            title={`点击放大预览：${img.path}`}
                            className="overflow-hidden rounded-lg border border-[var(--border-strong)] bg-[var(--bg-surface)] transition hover:border-[var(--text-muted)]"
                          >
                            <img
                              src={src}
                              alt={img.path}
                              loading="lazy"
                              className="max-h-36 max-w-[220px] object-contain"
                            />
                          </button>
                        );
                      })}
                    </div>
                  )}
                  {block.isPending && (
                    <div className="mt-1 flex items-center justify-end gap-1 text-[10.5px] text-[var(--text-muted)] select-none">
                      <Loader2 className="h-2.5 w-2.5 animate-spin" />
                      <span>已发送，正在准备上下文…</span>
                    </div>
                  )}
                </div>
              </div>
            );
          }

          if (block.kind === "thinking") {
            return (
              <ThinkingRow
                key={block.key}
                text={block.text}
                defaultOpen={prefs.defaultExpandThinking}
              />
            );
          }

          if (block.kind === "tools") {
            return (
              <ToolGroupRow
                key={block.key}
                items={block.items}
                defaultOpen={prefs.defaultExpandTools}
                workspace={workspace}
                onPreviewMedia={(kind, src, label) => onOpenMediaPreview({ kind, src, label })}
              />
            );
          }

          if (block.kind === "notice") {
            return (
              <div
                key={block.key}
                className={`rounded-md border px-3 py-1.5 text-xs break-words [overflow-wrap:anywhere] ${
                  block.isError
                    ? "border-red-500/25 bg-red-500/8 text-red-300"
                    : "border-[var(--border-subtle)] bg-[var(--bg-elevated)]/50 text-[var(--text-muted)]"
                }`}
              >
                {block.text}
              </div>
            );
          }

          return (
            <div key={block.key} className="markdown-body">
              <ReactMarkdown
                remarkPlugins={[remarkGfm]}
                urlTransform={markdownUrlTransform}
                components={{
                  code({ className, children, ...props }) {
                    const codeText = String(children).replace(/\n$/, "");
                    const isBlock = Boolean(className) || codeText.includes("\n");
                    if (!isBlock) {
                      return (
                        <code
                          className="rounded bg-[var(--bg-elevated)] px-1.5 py-0.5 font-mono text-[12px] text-[var(--text-primary)] break-all"
                          {...props}
                        >
                          {children}
                        </code>
                      );
                    }
                    const lang = (className || "").replace("language-", "");
                    return (
                      <div className="my-2.5 overflow-hidden rounded-lg border border-[var(--border-subtle)] bg-[var(--code-bg)]">
                        <div className="flex items-center justify-between border-b border-[var(--border-subtle)] px-3 py-1 text-[11px] text-[var(--text-muted)] select-none">
                          <span className="font-mono">{lang || "text"}</span>
                          <CopyButton text={codeText} />
                        </div>
                        <pre className="code-text overflow-x-auto p-3 font-mono">
                          <code>{codeText}</code>
                        </pre>
                      </div>
                    );
                  },
                  img({ src, alt }) {
                    if (!src) return null;
                    const resolved = resolveMediaSrc(src, workspace);
                    if (isVideoSrc(src)) {
                      const fileName = (alt || src).split(/[\\/]/).pop() || src;
                      return (
                        <button
                          type="button"
                          onClick={() =>
                            onOpenMediaPreview({ kind: "video", src: resolved, label: alt || src })
                          }
                          title={`在右侧预览播放：${src}`}
                          className="group my-2.5 flex flex-col overflow-hidden rounded-lg border border-[var(--border-strong)] bg-black text-left transition hover:border-[var(--text-muted)]"
                        >
                          <div className="relative h-44 w-72 bg-black">
                            <video
                              src={resolved}
                              preload="metadata"
                              muted
                              playsInline
                              className="h-full w-full object-cover opacity-85 transition group-hover:opacity-100"
                            />
                            <div className="absolute inset-0 flex items-center justify-center bg-black/25 transition group-hover:bg-black/15">
                              <span className="flex h-11 w-11 items-center justify-center rounded-full bg-black/70 text-white shadow-lg ring-1 ring-white/25 transition group-hover:scale-105">
                                <Play className="ml-0.5 h-5 w-5 fill-current" />
                              </span>
                            </div>
                          </div>
                          <div className="flex w-72 items-center gap-1.5 border-t border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-2.5 py-1.5 text-xs text-[var(--text-secondary)]">
                            <Film className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                            <span className="truncate font-mono">{fileName}</span>
                          </div>
                        </button>
                      );
                    }
                    return (
                      <span className="my-2 inline-block">
                        <img
                          src={resolved}
                          alt={alt || src}
                          loading="lazy"
                          onClick={() =>
                            onOpenMediaPreview({ kind: "image", src: resolved, label: alt || src })
                          }
                          title="点击在右侧预览"
                          className="max-h-80 max-w-full cursor-zoom-in rounded-lg border border-[var(--border-strong)] bg-[var(--code-bg)] object-contain transition hover:opacity-95"
                        />
                      </span>
                    );
                  },
                  a({ href, children, ...props }) {
                    const liveMatch = href
                      ? href
                          .trim()
                          .match(
                            /^(http:\/\/(?:127\.0\.0\.1|localhost)(?::\d+)?\/(?:live\.mjpeg|stream)(?:\?[A-Za-z0-9_=&%.-]+)?)([\s\S]*)$/i
                          )
                      : null;
                    if (liveMatch) {
                      const cleanUrl = liveMatch[1];
                      let trailing = "";
                      if (liveMatch[2]) {
                        try {
                          trailing = decodeURIComponent(liveMatch[2]).replace(/^\*+/, "");
                        } catch {
                          trailing = liveMatch[2].replace(/^\*+/, "");
                        }
                      }
                      return (
                        <>
                          <button
                            type="button"
                            onClick={() =>
                              onOpenMediaPreview({ kind: "live", src: cleanUrl, label: cleanUrl })
                            }
                            title={`在右侧打开实时画面预览：${cleanUrl}`}
                            className="inline-flex items-center gap-1 rounded border border-emerald-500/40 bg-emerald-500/15 px-1.5 py-0.5 font-mono text-xs text-emerald-300 transition hover:bg-emerald-500/25"
                          >
                            <span>● Live</span>
                            <span className="underline">{cleanUrl}</span>
                          </button>
                          {trailing}
                        </>
                      );
                    }
                    if (href && isVideoSrc(href)) {
                      const resolved = resolveMediaSrc(href, workspace);
                      const fileName = href.split(/[\\/]/).pop() || href;
                      return (
                        <button
                          type="button"
                          onClick={() =>
                            onOpenMediaPreview({ kind: "video", src: resolved, label: href })
                          }
                          title={`在右侧预览播放：${href}`}
                          className="group my-2.5 flex flex-col overflow-hidden rounded-lg border border-[var(--border-strong)] bg-black text-left transition hover:border-[var(--text-muted)]"
                        >
                          <div className="relative h-44 w-72 bg-black">
                            <video
                              src={resolved}
                              preload="metadata"
                              muted
                              playsInline
                              className="h-full w-full object-cover opacity-85 transition group-hover:opacity-100"
                            />
                            <div className="absolute inset-0 flex items-center justify-center bg-black/25 transition group-hover:bg-black/15">
                              <span className="flex h-11 w-11 items-center justify-center rounded-full bg-black/70 text-white shadow-lg ring-1 ring-white/25 transition group-hover:scale-105">
                                <Play className="ml-0.5 h-5 w-5 fill-current" />
                              </span>
                            </div>
                          </div>
                          <div className="flex w-72 items-center gap-1.5 border-t border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-2.5 py-1.5 text-xs text-[var(--text-secondary)]">
                            <Film className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                            <span className="truncate font-mono">{fileName}</span>
                          </div>
                        </button>
                      );
                    }
                    if (href && isImageSrc(href) && !/^https?:/i.test(href)) {
                      const resolved = resolveMediaSrc(href, workspace);
                      return (
                        <button
                          type="button"
                          onClick={() =>
                            onOpenMediaPreview({ kind: "image", src: resolved, label: href })
                          }
                          className="inline text-sky-400 underline decoration-sky-400/50 underline-offset-2 hover:text-sky-300"
                          title={`在右侧预览图片：${href}`}
                        >
                          {children}
                        </button>
                      );
                    }
                    // 其他本地/相对文件与文档链接（含 file:/// 与 #L10-L25）：在右侧预览页打开
                    if (href && !/^(https?:|mailto:|tel:|#)/i.test(href)) {
                      const parsed = parseFileLink(href);
                      const kind = MARKDOWN_EXT_RE.test(parsed.path) ? "markdown" : "code";
                      return (
                        <button
                          type="button"
                          onClick={() =>
                            onOpenMediaPreview({
                              kind,
                              src: parsed.path,
                              label: href,
                              workspace,
                              startLine: parsed.startLine,
                              endLine: parsed.endLine,
                            })
                          }
                          className="inline text-sky-400 underline decoration-sky-400/50 underline-offset-2 hover:text-sky-300"
                          title={`在右侧预览文件：${href}`}
                        >
                          {children}
                        </button>
                      );
                    }
                    return (
                      <a
                        href={href}
                        target="_blank"
                        rel="noreferrer"
                        title={href ? `在右侧预览网页（Ctrl+点击用系统浏览器打开）：${href}` : undefined}
                        onClick={(e) => {
                          if (href && /^https?:\/\//i.test(href)) {
                            e.preventDefault();
                            if (e.ctrlKey || e.metaKey) {
                              void openExternalUrl(href);
                            } else {
                              onOpenMediaPreview({
                                kind: "web",
                                src: href,
                                label: String(children || href),
                              });
                            }
                          }
                        }}
                        className="text-sky-400 underline decoration-sky-400/50 underline-offset-2 hover:text-sky-300"
                        {...props}
                      >
                        {children}
                      </a>
                    );
                  },
                }}
              >
                {block.text}
              </ReactMarkdown>
            </div>
          );
        })}

        {streamingReasoning && (
          <ThinkingRow text={streamingReasoning} defaultOpen={true} />
        )}
        {streamingText && (
          <div className="markdown-body">
            <ReactMarkdown
              remarkPlugins={[remarkGfm]}
              urlTransform={markdownUrlTransform}
            >
              {streamingText}
            </ReactMarkdown>
          </div>
        )}

        {isRunning && (
          <div className="flex items-center gap-2 py-1 text-xs text-[var(--text-muted)] select-none">
            <Loader2 className="h-3.5 w-3.5 animate-spin text-[var(--text-secondary)]" />
            <span className="font-mono text-[11.5px]">
              {activeTool
                ? `${activeTool.toolName}${activeTool.action ? ` · ${activeTool.action}` : ""}`
                : "思考与生成中…"}
            </span>
          </div>
        )}

        <div ref={bottomRef} />
        </div>
      </div>

      {showScrollBottom && (
        <button
          onClick={() => scrollToBottomNow(true)}
          title="回到底部并恢复自动跟随"
          className="absolute bottom-4 right-6 z-20 flex items-center gap-1.5 rounded-full border border-[var(--border-strong)] bg-[var(--bg-elevated)] px-3 py-1.5 text-xs text-[var(--text-primary)] shadow-lg transition hover:bg-[var(--bg-hover)] select-none"
        >
          <ArrowDown className="h-3.5 w-3.5" />
          <span>回到底部</span>
        </button>
      )}
    </div>
  );
};
