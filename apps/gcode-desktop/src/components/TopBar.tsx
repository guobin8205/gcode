import React, { useEffect, useRef, useState } from "react";
import {
  PanelLeft,
  Undo2,
  Minimize2,
  ChevronDown,
  Check,
  Minus,
  Square,
  X,
} from "lucide-react";
import {
  isTauriEnv,
  windowClose,
  windowMinimize,
  windowToggleMaximize,
} from "../api";
import type { TokenUsage } from "../types";

interface TopBarProps {
  sidebarOpen: boolean;
  onToggleSidebar: () => void;
  connected: boolean;
  modelId: string;
  currentProfile: string | null;
  availableProfiles: string[];
  permissionMode: string;
  contextWindow: number;
  lastUsage: TokenUsage;
  isRunning: boolean;
  onSwitchModel: (profile: string) => void;
  onSwitchMode: (mode: string) => void;
  onCompact: () => void;
  onUndo: () => void;
}

const MODES = [
  { id: "auto", label: "Auto", desc: "读免审 / 写与命令确认" },
  { id: "yolo", label: "YOLO", desc: "全自动免确认" },
  { id: "plan", label: "Plan", desc: "只读规划模式" },
  { id: "ask", label: "Ask", desc: "所有操作均确认" },
];

function formatTokens(n: number): string {
  if (n >= 1000) return `${(n / 1000).toFixed(1)}k`;
  return String(n);
}

export const TopBar: React.FC<TopBarProps> = ({
  sidebarOpen,
  onToggleSidebar,
  connected,
  modelId,
  currentProfile,
  availableProfiles,
  permissionMode,
  contextWindow,
  lastUsage,
  isRunning,
  onSwitchModel,
  onSwitchMode,
  onCompact,
  onUndo,
}) => {
  const [modelMenuOpen, setModelMenuOpen] = useState(false);
  const menuRef = useRef<HTMLDivElement | null>(null);
  const inTauri = isTauriEnv();

  useEffect(() => {
    if (!modelMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        setModelMenuOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setModelMenuOpen(false);
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [modelMenuOpen]);

  const ctxPct = Math.min(
    100,
    Math.round(((lastUsage.prompt_tokens || 0) * 100) / Math.max(1, contextWindow))
  );
  const cachePct =
    lastUsage.prompt_tokens > 0
      ? Math.round((lastUsage.cache_hit_tokens * 100) / lastUsage.prompt_tokens)
      : 0;

  return (
    <header
      data-tauri-drag-region
      onDoubleClick={(e) => {
        if ((e.target as HTMLElement).closest("button")) return;
        void windowToggleMaximize();
      }}
      className="flex h-[38px] shrink-0 items-center justify-between border-b border-[var(--border-subtle)] bg-[var(--bg-primary)] pl-2 pr-0 select-none"
    >
      {/* 左侧：侧边栏开关 + 自定义模型 Popover + 极简权限分段 */}
      <div className="flex items-center gap-1.5">
        <button
          onClick={onToggleSidebar}
          title={sidebarOpen ? "收起侧边栏 (Ctrl+B)" : "展开侧边栏 (Ctrl+B)"}
          className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        >
          <PanelLeft className="h-3.5 w-3.5" />
        </button>

        {/* 自定义模型浮层下拉（取代原生 select） */}
        <div ref={menuRef} className="relative">
          <button
            onClick={() => setModelMenuOpen((v) => !v)}
            className="flex h-7 items-center gap-1.5 rounded-md px-2 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
          >
            <span
              className={`h-1.5 w-1.5 rounded-full ${
                connected ? "bg-emerald-400" : "bg-amber-400"
              }`}
            />
            <span className="max-w-[180px] truncate">
              {currentProfile ? `${currentProfile} · ${modelId}` : modelId}
            </span>
            <ChevronDown className="h-3 w-3 text-[var(--text-muted)]" />
          </button>

          {modelMenuOpen && (
            <div className="absolute left-0 top-full z-50 mt-1 w-56 rounded-lg border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-1 shadow-2xl">
              <div className="px-2 py-1 text-[10px] font-medium uppercase tracking-wider text-[var(--text-muted)]">
                切换模型 Profile
              </div>
              {availableProfiles.map((p) => {
                const active = p === currentProfile;
                return (
                  <button
                    key={p}
                    onClick={() => {
                      onSwitchModel(p);
                      setModelMenuOpen(false);
                    }}
                    className={`flex w-full items-center justify-between rounded-md px-2 py-1.5 text-left text-xs transition ${
                      active
                        ? "bg-[var(--bg-hover)] text-[var(--text-primary)] font-medium"
                        : "text-[var(--text-secondary)] hover:bg-[var(--bg-surface)] hover:text-[var(--text-primary)]"
                    }`}
                  >
                    <span className="truncate">{p}</span>
                    {active && <Check className="h-3.5 w-3.5 shrink-0 text-[var(--text-primary)]" />}
                  </button>
                );
              })}
            </div>
          )}
        </div>

        <div className="mx-1 h-3.5 w-[1px] bg-[var(--border-subtle)] hidden md:block" />

        {/* 极简中性权限模式分段 */}
        <div className="hidden md:flex items-center rounded-md bg-[var(--bg-elevated)] p-0.5">
          {MODES.map((m) => {
            const active = permissionMode.toLowerCase() === m.id;
            return (
              <button
                key={m.id}
                onClick={() => onSwitchMode(m.id)}
                title={m.desc}
                className={`rounded-[5px] px-2 py-0.5 text-[11px] font-medium transition ${
                  active
                    ? m.id === "yolo"
                      ? "bg-amber-500/20 text-amber-300"
                      : "bg-[var(--bg-hover)] text-[var(--text-primary)] shadow-xs"
                    : "text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
                }`}
              >
                {m.label}
              </button>
            );
          })}
        </div>
      </div>

      {/* 中间可拖拽留白区 */}
      <div data-tauri-drag-region className="flex-1 h-full" />

      {/* 右侧：上下文遥测 + 快捷操作 + 原生窗口控制按钮 */}
      <div className="flex items-center gap-1">
        <div
          className="hidden sm:flex items-center gap-2 px-2 text-[11px] text-[var(--text-muted)] tabular-nums"
          title={`上下文占用 ${ctxPct}% · 缓存命中率 ${cachePct}%`}
        >
          <div className="h-1 w-14 overflow-hidden rounded-full bg-[var(--bg-hover)]">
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
        </div>

        <button
          onClick={onCompact}
          disabled={isRunning}
          title="压缩上下文并写入长期记忆"
          className="flex h-7 items-center gap-1 rounded-md px-2 text-[11px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] disabled:opacity-35"
        >
          <Minimize2 className="h-3 w-3" />
          <span className="hidden lg:inline">压缩</span>
        </button>

        <button
          onClick={onUndo}
          disabled={isRunning}
          title="撤销上一轮并还原 Git 快照"
          className="flex h-7 items-center gap-1 rounded-md px-2 text-[11px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] disabled:opacity-35"
        >
          <Undo2 className="h-3 w-3" />
          <span className="hidden lg:inline">撤销</span>
        </button>

        {/* Windows 原生风格窗口控制按钮（Tauri 桌面环境显示，浏览器预览自动隐藏） */}
        {inTauri && (
          <div className="ml-1 flex h-[38px] items-center border-l border-[var(--border-subtle)]">
            <button
              onClick={() => void windowMinimize()}
              title="最小化"
              className="flex h-full w-11 items-center justify-center text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            >
              <Minus className="h-3.5 w-3.5" />
            </button>
            <button
              onClick={() => void windowToggleMaximize()}
              title="最大化 / 还原"
              className="flex h-full w-11 items-center justify-center text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            >
              <Square className="h-3 w-3" />
            </button>
            <button
              onClick={() => void windowClose()}
              title="关闭"
              className="flex h-full w-11 items-center justify-center text-[var(--text-secondary)] transition hover:bg-[#c42b1c] hover:text-white"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        )}
      </div>
    </header>
  );
};
