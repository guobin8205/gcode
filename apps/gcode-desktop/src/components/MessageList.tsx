import React, { useEffect, useMemo, useRef, useState } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import {
  ChevronRight,
  ChevronDown,
  CheckCircle2,
  XCircle,
  Brain,
  Wrench,
  Copy,
  Check,
  RotateCcw,
  Loader2,
  Sparkles,
} from "lucide-react";
import type { SessionEvent, ToolCall, UiPreferences } from "../types";

interface MessageListProps {
  events: SessionEvent[];
  streamingText: string;
  streamingReasoning: string;
  activeTool: { toolName: string; action: string } | null;
  isRunning: boolean;
  prefs: UiPreferences;
  onForkTurn: (turnId: number) => void;
  onQuickPrompt: (prompt: string) => void;
}

interface ToolRunItem {
  callId: string;
  name: string;
  action: string;
  output: string;
  isError: boolean;
}

type TimelineBlock =
  | { kind: "user"; key: string; turnId: number; text: string; hasSnapshot: boolean }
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
        },
        `tl-${ev.seq}-${i}`
      );
    } else if (k.type === "compaction_performed") {
      blocks.push({
        kind: "notice",
        key: `cp-${ev.seq}-${i}`,
        text: "已执行上下文压缩与长期记忆落盘 (.gcode/MEMORY.md)",
      });
    } else if (k.type === "turn_finished" && k.aborted) {
      blocks.push({
        kind: "notice",
        key: `ab-${ev.seq}-${i}`,
        text: "该轮次已被手动中断",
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
          setTimeout(() => setCopied(false), 1500);
        });
      }}
      title="复制"
      className={`rounded p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] ${className}`}
    >
      {copied ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
    </button>
  );
};

const ThinkingCard: React.FC<{ text: string; defaultOpen: boolean }> = ({
  text,
  defaultOpen,
}) => {
  const [open, setOpen] = useState(defaultOpen);
  return (
    <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)]/60 overflow-hidden">
      <button
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center justify-between px-3 py-2 text-left text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)]/60"
      >
        <span className="flex items-center gap-2">
          {open ? <ChevronDown className="h-3.5 w-3.5" /> : <ChevronRight className="h-3.5 w-3.5" />}
          <Brain className="h-3.5 w-3.5 text-purple-400" />
          <span className="font-medium">思考过程</span>
          <span className="text-[var(--text-muted)]">({text.length} 字)</span>
        </span>
        <span className="text-[11px] text-[var(--text-muted)]">
          {open ? "单击折叠" : "单击展开"}
        </span>
      </button>
      {open && (
        <div className="border-t border-[var(--border-subtle)] px-3.5 py-2.5 text-xs leading-relaxed text-[var(--text-secondary)] whitespace-pre-wrap font-mono max-h-80 overflow-auto">
          {text}
        </div>
      )}
    </div>
  );
};

const ToolGroupCard: React.FC<{ items: ToolRunItem[]; defaultOpen: boolean }> = ({
  items,
  defaultOpen,
}) => {
  const [expandedAll, setExpandedAll] = useState(defaultOpen);
  const [openItems, setOpenItems] = useState<Record<number, boolean>>({});

  const errorCount = items.filter((i) => i.isError).length;
  const hiddenCount = !expandedAll && items.length > 3 ? items.length - 3 : 0;
  const visibleItems = hiddenCount > 0 ? items.slice(hiddenCount) : items;

  const toggleItem = (idx: number) => {
    setOpenItems((prev) => ({ ...prev, [idx]: !prev[idx] }));
  };

  return (
    <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] overflow-hidden">
      {/* 卡片头部：一键展开/折叠整组 */}
      <button
        onClick={() => setExpandedAll((v) => !v)}
        className="flex w-full items-center justify-between px-3 py-2 text-left text-xs transition hover:bg-[var(--bg-hover)]/60"
      >
        <span className="flex items-center gap-2">
          {expandedAll ? (
            <ChevronDown className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
          ) : (
            <ChevronRight className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
          )}
          <Wrench className="h-3.5 w-3.5 text-blue-400" />
          <span className="font-medium text-[var(--text-primary)]">
            工具调用 ({items.length} 项)
          </span>
          {errorCount > 0 && (
            <span className="rounded bg-red-500/15 px-1.5 py-0.5 text-[10px] font-medium text-red-400">
              {errorCount} 失败
            </span>
          )}
          {hiddenCount > 0 && (
            <span className="text-[11px] text-[var(--text-muted)]">
              · 已折叠前 {hiddenCount} 项
            </span>
          )}
        </span>
        <span className="text-[11px] text-[var(--text-muted)]">
          {expandedAll ? "收起详情" : "展开全部与输出"}
        </span>
      </button>

      {/* 工具明细列表 */}
      <div className="divide-y divide-[var(--border-subtle)] border-t border-[var(--border-subtle)]">
        {visibleItems.map((item, localIdx) => {
          const realIdx = hiddenCount + localIdx;
          const showBody = expandedAll || Boolean(openItems[realIdx]);
          return (
            <div key={`${item.callId}-${realIdx}`} className="text-xs">
              <button
                onClick={() => toggleItem(realIdx)}
                className="flex w-full items-center justify-between gap-2 px-3 py-1.5 text-left transition hover:bg-[var(--bg-hover)]/40"
              >
                <span className="flex items-center gap-2 min-w-0">
                  {item.isError ? (
                    <XCircle className="h-3.5 w-3.5 shrink-0 text-red-400" />
                  ) : (
                    <CheckCircle2 className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                  )}
                  <span className="font-mono font-semibold text-[var(--text-primary)] shrink-0">
                    {item.name}
                  </span>
                  <span className="truncate font-mono text-[var(--text-secondary)]">
                    {item.action || item.output.split("\n")[0]}
                  </span>
                </span>
                <span className="shrink-0 text-[10px] text-[var(--text-muted)]">
                  {showBody ? "隐藏输出" : "查看输出"}
                </span>
              </button>
              {showBody && (
                <div className="relative bg-[var(--bg-primary)] px-3 py-2 border-t border-[var(--border-subtle)]">
                  <div className="absolute right-2 top-2">
                    <CopyButton text={item.output} />
                  </div>
                  <pre
                    className={`max-h-64 overflow-auto pr-7 font-mono text-[11px] leading-relaxed whitespace-pre-wrap break-all ${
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
  streamingText,
  streamingReasoning,
  activeTool,
  isRunning,
  prefs,
  onForkTurn,
  onQuickPrompt,
}) => {
  const bottomRef = useRef<HTMLDivElement | null>(null);
  const blocks = useMemo(() => buildTimeline(events), [events]);

  useEffect(() => {
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [blocks.length, streamingText, streamingReasoning, activeTool?.toolName]);

  const isEmpty = blocks.length === 0 && !streamingText && !streamingReasoning;

  if (isEmpty) {
    const suggestions = [
      "帮我概览当前项目的目录结构与核心模块",
      "检查最近一次 git 改动并做一次代码审查",
      "运行项目测试并定位所有失败用例",
    ];
    return (
      <div className="flex flex-1 flex-col items-center justify-center px-6 text-center">
        <div className="flex h-12 w-12 items-center justify-center rounded-2xl bg-blue-600/15 text-blue-400 border border-blue-500/20">
          <Sparkles className="h-6 w-6" />
        </div>
        <h2 className="mt-4 text-lg font-semibold text-[var(--text-primary)]">
          准备好开始编码了吗？
        </h2>
        <p className="mt-1.5 max-w-md text-xs text-[var(--text-secondary)] leading-relaxed">
          所有代码读写、终端执行、Git 快照与 MCP 工具均在本地 Rust 引擎中运行，支持随时点击展开工具明细或回滚到任意轮次。
        </p>
        <div className="mt-6 grid w-full max-w-xl gap-2">
          {suggestions.map((s) => (
            <button
              key={s}
              onClick={() => onQuickPrompt(s)}
              className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-4 py-2.5 text-left text-xs text-[var(--text-secondary)] transition hover:border-[var(--border-strong)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            >
              {s}
            </button>
          ))}
        </div>
      </div>
    );
  }

  return (
    <div className="flex-1 overflow-y-auto px-4 py-5">
      <div className="mx-auto max-w-4xl space-y-4">
        {blocks.map((block) => {
          if (block.kind === "user") {
            return (
              <div key={block.key} className="group flex justify-end">
                <div className="relative max-w-[85%] rounded-2xl border border-blue-500/25 bg-[var(--accent-soft)] px-4 py-2.5 text-sm text-[var(--text-primary)]">
                  <div className="whitespace-pre-wrap leading-relaxed">{block.text}</div>
                  <div className="mt-1.5 flex items-center justify-end gap-2 text-[10px] text-[var(--text-muted)] opacity-0 transition group-hover:opacity-100">
                    <span>Turn #{block.turnId}</span>
                    {block.hasSnapshot && (
                      <button
                        onClick={() => onForkTurn(block.turnId)}
                        className="flex items-center gap-0.5 text-amber-400 hover:underline"
                        title="回滚对话与工作区文件至此轮次执行前"
                      >
                        <RotateCcw className="h-3 w-3" />
                        回滚至此轮前
                      </button>
                    )}
                    <CopyButton text={block.text} />
                  </div>
                </div>
              </div>
            );
          }

          if (block.kind === "thinking") {
            return (
              <ThinkingCard
                key={block.key}
                text={block.text}
                defaultOpen={prefs.defaultExpandThinking}
              />
            );
          }

          if (block.kind === "tools") {
            return (
              <ToolGroupCard
                key={block.key}
                items={block.items}
                defaultOpen={prefs.defaultExpandTools}
              />
            );
          }

          if (block.kind === "notice") {
            return (
              <div
                key={block.key}
                className={`rounded-lg border px-3 py-1.5 text-xs ${
                  block.isError
                    ? "border-red-500/30 bg-red-500/10 text-red-300"
                    : "border-[var(--border-subtle)] bg-[var(--bg-elevated)] text-[var(--text-muted)]"
                }`}
              >
                {block.text}
              </div>
            );
          }

          return (
            <div key={block.key} className="group relative text-sm text-[var(--text-primary)]">
              <div className="markdown-body">
                <ReactMarkdown
                  remarkPlugins={[remarkGfm]}
                  components={{
                    code({ className, children, ...props }) {
                      const codeText = String(children).replace(/\n$/, "");
                      const isBlock = Boolean(className) || codeText.includes("\n");
                      if (!isBlock) {
                        return (
                          <code
                            className="rounded bg-[var(--bg-elevated)] px-1.5 py-0.5 font-mono text-[12px] text-blue-300"
                            {...props}
                          >
                            {children}
                          </code>
                        );
                      }
                      const lang = (className || "").replace("language-", "");
                      return (
                        <div className="my-2.5 overflow-hidden rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-sidebar)]">
                          <div className="flex items-center justify-between border-b border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-1 text-[11px] text-[var(--text-muted)]">
                            <span className="font-mono">{lang || "code"}</span>
                            <CopyButton text={codeText} />
                          </div>
                          <pre className="overflow-x-auto p-3 font-mono text-xs leading-relaxed">
                            <code>{codeText}</code>
                          </pre>
                        </div>
                      );
                    },
                  }}
                >
                  {block.text}
                </ReactMarkdown>
              </div>
            </div>
          );
        })}

        {/* 实时流式思考与正文 */}
        {streamingReasoning && (
          <ThinkingCard text={streamingReasoning} defaultOpen={true} />
        )}
        {streamingText && (
          <div className="text-sm text-[var(--text-primary)] markdown-body">
            <ReactMarkdown remarkPlugins={[remarkGfm]}>{streamingText}</ReactMarkdown>
          </div>
        )}

        {/* 实时活动状态条 */}
        {isRunning && (
          <div className="flex items-center gap-2 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3.5 py-2 text-xs text-[var(--text-secondary)]">
            <Loader2 className="h-3.5 w-3.5 animate-spin text-blue-400" />
            <span>
              {activeTool
                ? `正在执行 ${activeTool.toolName}${activeTool.action ? `: ${activeTool.action}` : ""}…`
                : "模型正在推理生成…"}
            </span>
          </div>
        )}

        <div ref={bottomRef} />
      </div>
    </div>
  );
};
