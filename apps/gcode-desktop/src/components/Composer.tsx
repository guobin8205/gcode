import React, { useRef, useState } from "react";
import {
  Send,
  Square,
  ShieldAlert,
  HelpCircle,
  Zap,
} from "lucide-react";
import type { PendingApprovalDto, PendingQuestionDto } from "../types";

interface ComposerProps {
  isRunning: boolean;
  queuedCount: number;
  pendingApproval: PendingApprovalDto | null;
  pendingQuestion: PendingQuestionDto | null;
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
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      handleSubmit(e.ctrlKey || e.metaKey);
    }
  };

  const handleInput = (e: React.ChangeEvent<HTMLTextAreaElement>) => {
    setText(e.target.value);
    const el = e.target;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 200)}px`;
  };

  return (
    <div className="shrink-0 border-t border-[var(--border-subtle)] bg-[var(--bg-primary)] px-4 pt-3 pb-4">
      <div className="mx-auto max-w-4xl space-y-3">
        {/* 权限审批卡片（支持红绿 Diff 预览） */}
        {pendingApproval && (
          <div className="rounded-xl border border-amber-500/40 bg-amber-500/5 p-3.5 shadow-lg">
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-2 text-xs font-semibold text-amber-300">
                <ShieldAlert className="h-4 w-4" />
                <span>请求执行权限：{pendingApproval.tool_name}</span>
              </div>
              <div className="flex items-center gap-1.5">
                <button
                  onClick={() => onApprove(pendingApproval.call_id, "allow_once")}
                  className="rounded-md bg-emerald-600 px-3 py-1 text-xs font-medium text-white transition hover:bg-emerald-500"
                >
                  允许一次
                </button>
                <button
                  onClick={() => onApprove(pendingApproval.call_id, "allow_session")}
                  className="rounded-md bg-blue-600 px-3 py-1 text-xs font-medium text-white transition hover:bg-blue-500"
                >
                  本会话允许
                </button>
                <button
                  onClick={() => onApprove(pendingApproval.call_id, "deny")}
                  className="rounded-md border border-red-500/40 bg-red-500/10 px-3 py-1 text-xs font-medium text-red-300 transition hover:bg-red-500/20"
                >
                  拒绝
                </button>
              </div>
            </div>
            <pre className="mt-2.5 max-h-48 overflow-auto rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-primary)] p-2.5 font-mono text-xs leading-relaxed">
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

        {/* ask_user 结构化选择题卡片 */}
        {pendingQuestion && (
          <div className="rounded-xl border border-blue-500/40 bg-blue-500/5 p-3.5 shadow-lg">
            <div className="flex items-center gap-2 text-xs font-semibold text-blue-300">
              <HelpCircle className="h-4 w-4" />
              <span>需要你拍板：{pendingQuestion.question}</span>
            </div>
            <div className="mt-2.5 flex flex-wrap gap-2">
              {pendingQuestion.options.map((opt, idx) => (
                <button
                  key={idx}
                  onClick={() => onAnswerQuestion(pendingQuestion.call_id, opt)}
                  className="rounded-lg border border-[var(--border-strong)] bg-[var(--bg-elevated)] px-3 py-1.5 text-xs font-medium text-[var(--text-primary)] transition hover:border-blue-500 hover:bg-blue-500/15"
                >
                  <span className="mr-1.5 text-blue-400">{idx + 1}.</span>
                  {opt}
                </button>
              ))}
              <button
                onClick={() => onAnswerQuestion(pendingQuestion.call_id, null)}
                className="rounded-lg border border-transparent px-2.5 py-1.5 text-xs text-[var(--text-muted)] hover:text-[var(--text-primary)]"
              >
                跳过
              </button>
            </div>
          </div>
        )}

        {/* Codex 风格输入容器 */}
        <div className="rounded-2xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-2.5 shadow-sm transition focus-within:border-blue-500/70">
          <textarea
            ref={textareaRef}
            rows={1}
            value={text}
            onChange={handleInput}
            onKeyDown={handleKeyDown}
            placeholder={
              isRunning
                ? "执行中… Enter 加入队列，Ctrl+Enter 立即打断当前任务"
                : "向 gcode 描述你的开发任务… (Enter 发送，Shift+Enter 换行)"
            }
            className="max-h-48 w-full resize-none bg-transparent px-2 py-1 text-sm text-[var(--text-primary)] placeholder-[var(--text-muted)] outline-none"
          />

          <div className="mt-1.5 flex items-center justify-between px-1">
            <div className="text-[11px] text-[var(--text-muted)]">
              {isRunning ? (
                <span>
                  运行中{queuedCount > 0 ? ` · 队列待执行 ${queuedCount} 条` : ""}
                </span>
              ) : (
                <span>原生划选复制 · 点击任意思考/工具卡片即可原地展开收起</span>
              )}
            </div>

            <div className="flex items-center gap-1.5">
              {isRunning && (
                <>
                  {text.trim() && (
                    <button
                      onClick={() => handleSubmit(true)}
                      title="打断当前执行并立即运行此指令"
                      className="flex items-center gap-1 rounded-lg border border-amber-500/40 bg-amber-500/15 px-2.5 py-1 text-xs font-medium text-amber-300 transition hover:bg-amber-500/25"
                    >
                      <Zap className="h-3.5 w-3.5" />
                      打断
                    </button>
                  )}
                  <button
                    onClick={onAbort}
                    title="停止当前执行"
                    className="flex items-center gap-1 rounded-lg bg-red-500/15 px-2.5 py-1 text-xs font-medium text-red-400 transition hover:bg-red-500/25"
                  >
                    <Square className="h-3 w-3 fill-current" />
                    停止
                  </button>
                </>
              )}

              <button
                onClick={() => handleSubmit(false)}
                disabled={!text.trim()}
                className="flex h-8 w-8 items-center justify-center rounded-lg bg-blue-600 text-white transition hover:bg-blue-500 disabled:bg-[var(--bg-hover)] disabled:text-[var(--text-muted)]"
                title="发送 (Enter)"
              >
                <Send className="h-3.5 w-3.5" />
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};
