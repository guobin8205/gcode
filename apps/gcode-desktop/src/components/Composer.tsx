import React, { useEffect, useRef, useState } from "react";
import {
  ArrowUp,
  Square,
  ShieldAlert,
  HelpCircle,
  Zap,
  ChevronDown,
  Check,
  Cpu,
  Brain,
  Shield,
  ImagePlus,
  X,
  Loader2,
} from "lucide-react";
import { buildMediaUrl, uploadImageAttachment } from "../api";
import type {
  ImageAttachment,
  PendingApprovalDto,
  PendingQuestionDto,
  ProfileItemDto,
} from "../types";

interface ComposerProps {
  isRunning: boolean;
  queuedCount: number;
  pendingApproval: PendingApprovalDto | null;
  pendingQuestion: PendingQuestionDto | null;
  contentWidth: "standard" | "wide" | "full";
  sendOnEnter: boolean;
  modelId: string;
  currentProfile: string | null;
  profileItems: ProfileItemDto[];
  permissionMode: string;
  reasoningEffort: string;
  onSwitchModel: (profile: string, modelId?: string) => void;
  onSwitchMode: (mode: string) => void;
  onSwitchReasoning: (effort: string) => void;
  onSend: (prompt: string, interrupt?: boolean, images?: ImageAttachment[]) => void;
  onAbort: () => void;
  onApprove: (callId: string, decision: "allow_once" | "allow_session" | "deny") => void;
  onAnswerQuestion: (callId: string, choice: string | null) => void;
}

const REASONING_OPTIONS = [
  { id: "auto", label: "自动", short: "自动", desc: "使用模型默认推理设置（最佳兼容）" },
  { id: "off", label: "关闭", short: "关", desc: "不附加深度思考参数" },
  { id: "low", label: "低", short: "低", desc: "轻量思考，响应更快" },
  { id: "medium", label: "中", short: "中", desc: "均衡推理深度与速度" },
  { id: "high", label: "高", short: "高", desc: "深度推理，适合复杂架构与排错" },
];

const PERMISSION_OPTIONS = [
  { id: "auto", label: "Auto", desc: "只读放行，写文件与命令需确认" },
  { id: "yolo", label: "YOLO", desc: "全自动免确认执行" },
  { id: "plan", label: "Plan", desc: "只读规划，禁止修改文件与执行命令" },
  { id: "ask", label: "Ask", desc: "每次工具调用均需确认" },
];

type OpenPopover = "model" | "reasoning" | "mode" | null;

export const Composer: React.FC<ComposerProps> = ({
  isRunning,
  queuedCount,
  pendingApproval,
  pendingQuestion,
  contentWidth,
  sendOnEnter,
  modelId,
  currentProfile,
  profileItems,
  permissionMode,
  reasoningEffort,
  onSwitchModel,
  onSwitchMode,
  onSwitchReasoning,
  onSend,
  onAbort,
  onApprove,
  onAnswerQuestion,
}) => {
  const [text, setText] = useState("");
  const [attachedImages, setAttachedImages] = useState<ImageAttachment[]>([]);
  const [uploadingImage, setUploadingImage] = useState(false);
  const [dragOver, setDragOver] = useState(false);
  const [openMenu, setOpenMenu] = useState<OpenPopover>(null);
  const [customAnswer, setCustomAnswer] = useState("");
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const toolbarRef = useRef<HTMLDivElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    setCustomAnswer("");
  }, [pendingQuestion?.call_id]);

  const readAndUploadImages = async (files: File[]) => {
    const imgs = files.filter((f) => f.type.startsWith("image/"));
    if (imgs.length === 0) return;
    setUploadingImage(true);
    try {
      const uploaded: ImageAttachment[] = [];
      for (const file of imgs) {
        const dataUrl = await new Promise<string>((resolve, reject) => {
          const reader = new FileReader();
          reader.onload = () => resolve(String(reader.result || ""));
          reader.onerror = () => reject(new Error("读取图片失败"));
          reader.readAsDataURL(file);
        });
        const mime = file.type || "image/png";
        const att = await uploadImageAttachment(dataUrl, mime);
        uploaded.push(att);
      }
      if (uploaded.length > 0) {
        setAttachedImages((prev) => [...prev, ...uploaded]);
      }
    } catch (err) {
      console.error("uploadImageAttachment failed:", err);
    } finally {
      setUploadingImage(false);
    }
  };

  const handlePaste = (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const items = e.clipboardData?.items;
    if (!items) return;
    const files: File[] = [];
    for (let i = 0; i < items.length; i++) {
      const item = items[i];
      if (item.kind === "file" && item.type.startsWith("image/")) {
        const f = item.getAsFile();
        if (f) files.push(f);
      }
    }
    if (files.length > 0) {
      e.preventDefault();
      void readAndUploadImages(files);
    }
  };

  const handleDrop = (e: React.DragEvent<HTMLDivElement>) => {
    e.preventDefault();
    setDragOver(false);
    const files = Array.from(e.dataTransfer?.files || []);
    if (files.length > 0) {
      void readAndUploadImages(files);
    }
  };

  useEffect(() => {
    if (!openMenu) return;
    const onDown = (e: MouseEvent) => {
      if (toolbarRef.current && !toolbarRef.current.contains(e.target as Node)) {
        setOpenMenu(null);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpenMenu(null);
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [openMenu]);

  const handleSubmit = (interrupt = false) => {
    const trimmed = text.trim();
    if (!trimmed && attachedImages.length === 0) return;
    onSend(trimmed, interrupt, attachedImages.length > 0 ? attachedImages : undefined);
    setText("");
    setAttachedImages([]);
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

  const curReasoning =
    REASONING_OPTIONS.find((r) => r.id === reasoningEffort.toLowerCase()) ||
    REASONING_OPTIONS[0];
  const curMode =
    PERMISSION_OPTIONS.find((m) => m.id === permissionMode.toLowerCase()) ||
    PERMISSION_OPTIONS[0];

  return (
    <div className="shrink-0 px-6 pt-2 pb-4">
      <div className={`mx-auto ${widthClass} space-y-2.5`}>
        {/* 红绿 Diff 权限审批面板 */}
        {pendingApproval && (
          <div className="rounded-xl border border-amber-500/35 bg-[var(--bg-elevated)] p-3.5 shadow-lg">
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-2 text-sm font-medium text-amber-300">
                <ShieldAlert className="h-4 w-4" />
                <span>权限确认 · {pendingApproval.tool_name}</span>
              </div>
              <div className="flex items-center gap-1.5">
                <button
                  onClick={() => onApprove(pendingApproval.call_id, "allow_once")}
                  className="rounded-md bg-[var(--text-primary)] px-3 py-1 text-xs font-medium text-[var(--bg-primary)] transition hover:opacity-90"
                >
                  允许一次
                </button>
                <button
                  onClick={() => onApprove(pendingApproval.call_id, "allow_session")}
                  className="rounded-md border border-[var(--border-strong)] bg-[var(--bg-surface)] px-3 py-1 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
                >
                  本会话允许
                </button>
                <button
                  onClick={() => onApprove(pendingApproval.call_id, "deny")}
                  className="rounded-md px-3 py-1 text-xs font-medium text-red-400 transition hover:bg-red-500/15"
                >
                  拒绝
                </button>
              </div>
            </div>
            <pre className="code-text mt-2.5 max-h-48 overflow-auto rounded-lg border border-[var(--border-subtle)] bg-[var(--code-bg)] p-2.5 font-mono select-text">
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
          <div className="rounded-xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-3.5 shadow-lg">
            <div className="flex items-center gap-2 text-sm font-medium text-[var(--text-primary)]">
              <HelpCircle className="h-4 w-4 text-[var(--text-secondary)]" />
              <span>{pendingQuestion.question}</span>
            </div>
            <div className="mt-2.5 flex flex-wrap gap-2">
              {pendingQuestion.options.map((opt, idx) => (
                <button
                  key={idx}
                  onClick={() => onAnswerQuestion(pendingQuestion.call_id, opt)}
                  className="rounded-md border border-[var(--border-strong)] bg-[var(--bg-surface)] px-3 py-1.5 text-sm text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
                >
                  <span className="mr-1.5 text-[var(--text-muted)]">{idx + 1}.</span>
                  {opt}
                </button>
              ))}
              <button
                onClick={() => onAnswerQuestion(pendingQuestion.call_id, null)}
                className="rounded-md px-2.5 py-1.5 text-sm text-[var(--text-muted)] hover:text-[var(--text-primary)]"
              >
                跳过
              </button>
            </div>
            <form
              onSubmit={(e) => {
                e.preventDefault();
                const val = customAnswer.trim();
                if (!val) return;
                onAnswerQuestion(pendingQuestion.call_id, val);
                setCustomAnswer("");
              }}
              className="mt-2.5 flex items-center gap-2"
            >
              <input
                type="text"
                value={customAnswer}
                onChange={(e) => setCustomAnswer(e.target.value)}
                placeholder="其他 / 自由输入补充说明（回车提交）…"
                className="min-w-0 flex-1 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2.5 py-1.5 text-sm text-[var(--text-primary)] placeholder:text-[var(--text-muted)] outline-none focus:border-sky-400"
              />
              <button
                type="submit"
                disabled={!customAnswer.trim()}
                className="shrink-0 rounded-md border border-[var(--border-strong)] bg-[var(--bg-surface)] px-3 py-1.5 text-sm font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)] disabled:cursor-not-allowed disabled:opacity-40"
              >
                提交
              </button>
            </form>
          </div>
        )}

        {/* Codex 风格输入框 + 底部集成模型/思考深度/权限选择器 */}
        <div
          onDragOver={(e) => {
            e.preventDefault();
            if (!dragOver) setDragOver(true);
          }}
          onDragLeave={() => setDragOver(false)}
          onDrop={handleDrop}
          className={`rounded-xl border bg-[var(--bg-elevated)] px-3.5 py-2.5 transition focus-within:border-[var(--text-muted)] ${
            dragOver
              ? "border-sky-400/70 ring-1 ring-sky-400/40"
              : "border-[var(--border-strong)]"
          }`}
        >
          {/* 已附带的截图缩略图（支持 Ctrl+V 贴图、拖拽或选图） */}
          {(attachedImages.length > 0 || uploadingImage) && (
            <div className="mb-2 flex flex-wrap items-center gap-2">
              {attachedImages.map((img, idx) => (
                <div
                  key={`${img.path}-${idx}`}
                  className="group relative h-14 w-14 overflow-hidden rounded-lg border border-[var(--border-strong)] bg-[var(--bg-surface)]"
                  title={img.path}
                >
                  <img
                    src={buildMediaUrl(img.path)}
                    alt="attached"
                    className="h-full w-full object-cover"
                  />
                  <button
                    type="button"
                    onClick={() =>
                      setAttachedImages((prev) => prev.filter((_, i) => i !== idx))
                    }
                    className="absolute right-0.5 top-0.5 flex h-4 w-4 items-center justify-center rounded-full bg-black/75 text-white opacity-80 transition hover:opacity-100"
                    title="移除图片"
                  >
                    <X className="h-2.5 w-2.5" />
                  </button>
                </div>
              ))}
              {uploadingImage && (
                <div className="flex h-14 w-14 items-center justify-center rounded-lg border border-dashed border-[var(--border-strong)] text-[var(--text-muted)]">
                  <Loader2 className="h-4 w-4 animate-spin" />
                </div>
              )}
            </div>
          )}

          <input
            ref={fileInputRef}
            type="file"
            accept="image/png,image/jpeg,image/webp,image/gif"
            multiple
            className="hidden"
            onChange={(e) => {
              const files = Array.from(e.target.files || []);
              if (files.length > 0) void readAndUploadImages(files);
              e.target.value = "";
            }}
          />

          <textarea
            ref={textareaRef}
            rows={1}
            value={text}
            onChange={handleInput}
            onKeyDown={handleKeyDown}
            onPaste={handlePaste}
            placeholder={
              isRunning
                ? "执行中… Enter 加入队列，Ctrl+Enter 立即打断"
                : sendOnEnter
                  ? "输入任务指令… (Enter 发送，Shift+Enter 换行，Ctrl+V 可粘贴截图)"
                  : "输入任务指令… (Ctrl+Enter 发送，Enter 换行，Ctrl+V 可粘贴截图)"
            }
            className="chat-user-text max-h-44 w-full resize-none bg-transparent py-1 text-[var(--text-primary)] placeholder-[var(--text-muted)] outline-none select-text"
          />

          <div
            ref={toolbarRef}
            className="mt-2 flex items-center justify-between gap-2 select-none"
          >
            {/* 左侧：模型 / 思考深度 / 权限模式（与 Codex / Cursor / Claude 保持一致） */}
            <div className="flex flex-wrap items-center gap-1">
              {/* 1. 模型选择器（两层分组：提供商 -> 具体模型） */}
              <div className="relative">
                <button
                  onClick={() =>
                    setOpenMenu((v) => (v === "model" ? null : "model"))
                  }
                  className="flex h-9 items-center gap-1.5 rounded-md px-2.5 text-base text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                  title={`当前模型: ${currentProfile ? `${currentProfile} / ` : ""}${modelId}`}
                >
                  <Cpu className="h-4 w-4 text-[var(--text-muted)]" />
                  {currentProfile && (
                    <span className="rounded bg-[var(--bg-surface)] px-1.5 py-0.5 text-sm font-mono text-[var(--text-muted)]">
                      {currentProfile}
                    </span>
                  )}
                  <span className="max-w-[220px] truncate font-medium text-[var(--text-primary)]">
                    {modelId}
                  </span>
                  <ChevronDown className="h-4 w-4 text-[var(--text-muted)]" />
                </button>

                {openMenu === "model" && (
                  <div className="absolute left-0 bottom-full z-50 mb-1.5 w-80 max-h-96 overflow-y-auto rounded-xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-1.5 shadow-2xl space-y-1.5">
                    {profileItems.map((provider) => {
                      const models =
                        provider.models && provider.models.length > 0
                          ? provider.models
                          : [provider.model_id || provider.name];
                      return (
                        <div
                          key={provider.name}
                          className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-primary)]/40 p-1"
                        >
                          <div className="flex items-center justify-between px-2 py-1 text-sm text-[var(--text-muted)]">
                            <span className="font-mono font-semibold text-[var(--text-secondary)]">
                              {provider.name}
                            </span>
                            <span className="text-xs">
                              {provider.protocol === "anthropic"
                                ? "Anthropic"
                                : provider.protocol === "responses"
                                  ? "Responses"
                                  : "Chat"}
                            </span>
                          </div>
                          <div className="space-y-0.5">
                            {models.map((m) => {
                              const active =
                                provider.name === currentProfile && m === modelId;
                              return (
                                <button
                                  key={`${provider.name}::${m}`}
                                  onClick={() => {
                                    onSwitchModel(provider.name, m);
                                    setOpenMenu(null);
                                  }}
                                  className={`flex w-full items-center justify-between gap-2 rounded-md px-2.5 py-1.5 text-left text-base transition ${
                                    active
                                      ? "bg-[var(--bg-hover)] font-medium text-[var(--text-primary)]"
                                      : "text-[var(--text-secondary)] hover:bg-[var(--bg-surface)] hover:text-[var(--text-primary)]"
                                  }`}
                                >
                                  <span className="truncate">{m}</span>
                                  {active && (
                                    <Check className="h-4 w-4 shrink-0 text-[var(--text-primary)]" />
                                  )}
                                </button>
                              );
                            })}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>

              {/* 2. 思考深度选择器 */}
              <div className="relative">
                <button
                  onClick={() =>
                    setOpenMenu((v) => (v === "reasoning" ? null : "reasoning"))
                  }
                  className="flex h-9 items-center gap-1.5 rounded-md px-2.5 text-base text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                  title={`思考深度: ${curReasoning.label} — ${curReasoning.desc}`}
                >
                  <Brain className="h-4 w-4 text-[var(--text-muted)]" />
                  <span>思考: {curReasoning.short}</span>
                  <ChevronDown className="h-4 w-4 text-[var(--text-muted)]" />
                </button>

                {openMenu === "reasoning" && (
                  <div className="absolute left-0 bottom-full z-50 mb-1.5 w-72 rounded-xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-1.5 shadow-2xl">
                    <div className="px-2.5 py-1 text-sm font-medium text-[var(--text-muted)]">
                      思考深度 (Reasoning)
                    </div>
                    {REASONING_OPTIONS.map((opt) => {
                      const active = opt.id === curReasoning.id;
                      return (
                        <button
                          key={opt.id}
                          onClick={() => {
                            onSwitchReasoning(opt.id);
                            setOpenMenu(null);
                          }}
                          className={`flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left transition ${
                            active
                              ? "bg-[var(--bg-hover)] text-[var(--text-primary)]"
                              : "text-[var(--text-secondary)] hover:bg-[var(--bg-surface)] hover:text-[var(--text-primary)]"
                          }`}
                        >
                          <div className="min-w-0">
                            <div className="text-base font-medium text-[var(--text-primary)]">
                              {opt.label}
                            </div>
                            <div className="text-sm text-[var(--text-muted)]">
                              {opt.desc}
                            </div>
                          </div>
                          {active && (
                            <Check className="h-4 w-4 shrink-0 text-[var(--text-primary)]" />
                          )}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>

              {/* 3. 权限模式选择器 */}
              <div className="relative">
                <button
                  onClick={() =>
                    setOpenMenu((v) => (v === "mode" ? null : "mode"))
                  }
                  className={`flex h-9 items-center gap-1.5 rounded-md px-2.5 text-base transition hover:bg-[var(--bg-hover)] ${
                    curMode.id === "yolo"
                      ? "text-amber-300"
                      : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                  }`}
                  title={`权限模式: ${curMode.label} — ${curMode.desc}`}
                >
                  <Shield className="h-4 w-4" />
                  <span>{curMode.label}</span>
                  <ChevronDown className="h-4 w-4 text-[var(--text-muted)]" />
                </button>

                {openMenu === "mode" && (
                  <div className="absolute left-0 bottom-full z-50 mb-1.5 w-72 rounded-xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-1.5 shadow-2xl">
                    <div className="px-2.5 py-1 text-sm font-medium text-[var(--text-muted)]">
                      权限模式
                    </div>
                    {PERMISSION_OPTIONS.map((opt) => {
                      const active = opt.id === curMode.id;
                      return (
                        <button
                          key={opt.id}
                          onClick={() => {
                            onSwitchMode(opt.id);
                            setOpenMenu(null);
                          }}
                          className={`flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left transition ${
                            active
                              ? "bg-[var(--bg-hover)] text-[var(--text-primary)]"
                              : "text-[var(--text-secondary)] hover:bg-[var(--bg-surface)] hover:text-[var(--text-primary)]"
                          }`}
                        >
                          <div className="min-w-0">
                            <div className="text-base font-medium text-[var(--text-primary)]">
                              {opt.label}
                            </div>
                            <div className="text-sm text-[var(--text-muted)]">
                              {opt.desc}
                            </div>
                          </div>
                          {active && (
                            <Check className="h-4 w-4 shrink-0 text-[var(--text-primary)]" />
                          )}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>

              {isRunning && queuedCount > 0 && (
                <span className="ml-1 text-sm text-[var(--text-muted)]">
                  · 队列 {queuedCount}
                </span>
              )}
            </div>

            {/* 右侧：附带图片 / 打断 / 停止 / 发送按钮 */}
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                onClick={() => fileInputRef.current?.click()}
                disabled={uploadingImage}
                title="附带图片（也支持 Ctrl+V 粘贴截图或拖拽）"
                className="flex h-9 w-9 items-center justify-center rounded-lg border border-transparent text-[var(--text-muted)] transition hover:border-[var(--border-subtle)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] disabled:opacity-50"
              >
                <ImagePlus className="h-4 w-4" />
              </button>

              {isRunning && (
                <>
                  {(text.trim() || attachedImages.length > 0) && (
                    <button
                      onClick={() => handleSubmit(true)}
                      title="打断当前任务并立即执行"
                      className="flex h-9 items-center gap-1 rounded-md border border-amber-500/35 bg-amber-500/10 px-3 text-sm font-medium text-amber-300 transition hover:bg-amber-500/20"
                    >
                      <Zap className="h-4 w-4" />
                      打断
                    </button>
                  )}
                  <button
                    onClick={onAbort}
                    title="停止当前执行"
                    className="flex h-9 items-center gap-1 rounded-md border border-[var(--border-strong)] bg-[var(--bg-surface)] px-3 text-sm font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
                  >
                    <Square className="h-3.5 w-3.5 fill-current" />
                    停止
                  </button>
                </>
              )}

              <button
                onClick={() => handleSubmit(false)}
                disabled={!text.trim() && attachedImages.length === 0}
                className="flex h-9 w-9 items-center justify-center rounded-lg bg-[var(--text-primary)] text-[var(--bg-primary)] transition hover:opacity-90 disabled:bg-[var(--bg-hover)] disabled:text-[var(--text-muted)]"
                title="发送"
              >
                <ArrowUp className="h-4 w-4" />
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};
