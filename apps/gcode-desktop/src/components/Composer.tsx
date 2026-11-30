import React, { useRef, useState } from "react";
import { ArrowUp, Square, ShieldAlert, HelpCircle, Zap } from "lucide-react";
import type { PendingApprovalDto, PendingQuestionDto } from "../types";

interface ComposerProps {
  isRunning: boolean;
  queuedCount: number;
  pendingApproval: PendingApprovalDto | null;
  pendingQuestion: PendingQuestionDto | null;
  contentWidth: "standard" | "wide" | "full";
  sendOnEnter: boolean;
  onSend: (prompt: string, interrupt?: boolean) => void;
  onAbort: () => void;
  onApprove: (callId: string, decision: "allow_once" | "allow_session" | "deny") => void;
  onAnswerQuestion: (callId: string, choice: string | null) => void;
}

export const Composer: React.FC<ComposerProps> = ({
  isRunning,
  queuedCount,
  pendingApproval,
  pendingQuestion,
  contentWidth,
  sendOnEnter,
  onSend,
  onAbort,
  onApprove,
  onAnswerQuestion,
}) => {
  const [text, setText] = useState("");
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);

  const handleSubmit = (interrupt = false) => {
    const trimmed = text.trim();
    if (!trimmed) return;
    onSend(trimmed, interrupt);
    setText("");
    if (textareaRef.current) {
      textareaRef.current.style.height = "auto";
    }
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    const mod = e.ctrlKey || e.metaKey;
    if (sendOnEnter) {
      if (e.key === "Enter" && !e.shiftKey) {
        e.preventDefault();
        handleSubmit(mod);
      }
    } else if (e.key === "Enter" && mod) {
      e.preventDefault();
      handleSubmit(e.shiftKey);
    }
  };

  const handleInput = (e: React.ChangeEvent<HTMLTextAreaElement>) => {
    setText(e.target.value);
    const el = e.target;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 180)}px`;
  };

  const widthClass =
    contentWidth === "full"
      ? "max-w-none"
      : contentWidth === "wide"
        ? "max-w-5xl"
        : "max-w-3xl";

  return (
    <div className="shrink-0 px-6 pt-2 pb-4">
      <div className={`mx-auto ${widthClass} space-y-2.5`}>
        {/* 红绿 Diff 权限审批面板 */}
        {pendingApproval && (
          <div className="rounded-xl border border-amber-500/35 bg-[var(--bg-elevated)] p-3 shadow-lg">
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-2 text-xs font-medium text-amber-300">
                <ShieldAlert className="h-3.5 w-3.5" />
                <span>权限确认 · {pendingApproval.tool_name}</span>
              </div>
              <div className="flex items-center gap-1.5">
                <button
                  onClick={() => onApprove(pendingApproval.call_id, "allow_once")}
                  className="rounded-md bg-[var(--text-primary)] px-2.5 py-1 text-[11px] font-medium text-[var(--bg-primary)] transition hover:opacity-90"
                >
                  允许一次
                </button>
                <button
                  onClick={() => onApprove(pendingApproval.call_id, "allow_session")}
                  className="rounded-md border border-[var(--border-strong)] bg-[var(--bg-surface)] px-2.5 py-1 text-[11px] font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
                >
                  本会话允许
                </button>
                <button
                  onClick={() => onApprove(pendingApproval.call_id, "deny")}
                  className="rounded-md px-2.5 py-1 text-[11px] font-medium text-red-400 transition hover:bg-red-500/15"
                >
                  拒绝
                </button>
              </div>
            </div>
            <pre className="mt-2 max-h-44 overflow-auto rounded-lg border border-[var(--border-subtle)] bg-[var(--code-bg)] p-2.5 font-mono text-[11.5px] leading-relaxed select-text">
              {pendingApproval.summary.split("\n").map((line, idx) => {
                const cls = line.startsWith("+")
                  ? "text-emerald-400 bg-emerald-500/10 block"
                  : line.startsWith("-")
                    ? "text-red-400 bg-red-500/10 block"
                    : "text-[var(--text-secondary)] block";
                return (
                  <span key={idx} className={cls}>
                    {line}
                  </span>
                );
              })}
            </pre>
          </div>
        )}

        {/* ask_user 选择题卡片 */}
        {pendingQuestion && (
          <div className="rounded-xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-3 shadow-lg">
            <div className="flex items-center gap-2 text-xs font-medium text-[var(--text-primary)]">
              <HelpCircle className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
              <span>{pendingQuestion.question}</span>
            </div>
            <div className="mt-2.5 flex flex-wrap gap-1.5">
              {pendingQuestion.options.map((opt, idx) => (
                <button
                  key={idx}
                  onClick={() => onAnswerQuestion(pendingQuestion.call_id, opt)}
                  className="rounded-md border border-[var(--border-strong)] bg-[var(--bg-surface)] px-2.5 py-1 text-xs text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
                >
                  <span className="mr-1.5 text-[var(--text-muted)]">{idx + 1}.</span>
                  {opt}
                </button>
              ))}
              <button
                onClick={() => onAnswerQuestion(pendingQuestion.call_id, null)}
                className="rounded-md px-2 py-1 text-xs text-[var(--text-muted)] hover:text-[var(--text-primary)]"
              >
                跳过
              </button>
            </div>
          </div>
        )}

        {/* Codex 风格纯中性输入框 */}
        <div className="rounded-xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] px-3 py-2 transition focus-within:border-[var(--text-muted)]">
          <textarea
            ref={textareaRef}
            rows={1}
            value={text}
            onChange={handleInput}
            onKeyDown={handleKeyDown}
            placeholder={
              isRunning
                ? "执行中… Enter 加入队列，Ctrl+Enter 立即打断"
                : sendOnEnter
                  ? "输入任务指令… (Enter 发送，Shift+Enter 换行)"
                  : "输入任务指令… (Ctrl+Enter 发送，Enter 换行)"
            }
            className="chat-user-text max-h-44 w-full resize-none bg-transparent py-1 text-[var(--text-primary)] placeholder-[var(--text-muted)] outline-none select-text"
          />

          <div className="mt-1 flex items-center justify-between select-none">
            <div className="text-[11px] text-[var(--text-muted)]">
              {isRunning
                ? `运行中${queuedCount > 0 ? ` · 队列 ${queuedCount}` : ""}`
                : "Ctrl+N 新线程 · Ctrl+B 侧边栏 · Ctrl+/- 缩放 · Ctrl+, 设置"}
            </div>

            <div className="flex items-center gap-1.5">
              {isRunning && (
                <>
                  {text.trim() && (
                    <button
                      onClick={() => handleSubmit(true)}
                      title="打断当前任务并立即执行"
                      className="flex h-7 items-center gap-1 rounded-md border border-amber-500/35 bg-amber-500/10 px-2 text-[11px] font-medium text-amber-300 transition hover:bg-amber-500/20"
                    >
                      <Zap className="h-3 w-3" />
                      打断
                    </button>
                  )}
                  <button
                    onClick={onAbort}
                    title="停止当前执行"
                    className="flex h-7 items-center gap-1 rounded-md border border-[var(--border-strong)] bg-[var(--bg-surface)] px-2 text-[11px] font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
                  >
                    <Square className="h-2.5 w-2.5 fill-current" />
                    停止
                  </button>
                </>
              )}

              <button
                onClick={() => handleSubmit(false)}
                disabled={!text.trim()}
                className="flex h-7 w-7 items-center justify-center rounded-md bg-[var(--text-primary)] text-[var(--bg-primary)] transition hover:opacity-90 disabled:bg-[var(--bg-hover)] disabled:text-[var(--text-muted)]"
                title="发送 (Enter)"
              >
                <ArrowUp className="h-3.5 w-3.5" />
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};
