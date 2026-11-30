import React from "react";
import {
  PanelLeft,
  Undo2,
  Minimize2,
  Cpu,
  Shield,
  Wifi,
  WifiOff,
} from "lucide-react";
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
  const ctxPct = Math.min(
    100,
    Math.round(((lastUsage.prompt_tokens || 0) * 100) / Math.max(1, contextWindow))
  );
  const cachePct =
    lastUsage.prompt_tokens > 0
      ? Math.round((lastUsage.cache_hit_tokens * 100) / lastUsage.prompt_tokens)
      : 0;

  return (
    <header className="flex h-12 shrink-0 items-center justify-between border-b border-[var(--border-subtle)] bg-[var(--bg-primary)] px-3 select-none">
      {/* 左侧：侧边栏开关 + 模型选择 */}
      <div className="flex items-center gap-2.5">
        <button
          onClick={onToggleSidebar}
          title={sidebarOpen ? "收起侧边栏" : "展开侧边栏"}
          className="rounded-md p-1.5 text-[var(--text-secondary)] transition hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
        >
          <PanelLeft className="h-4 w-4" />
        </button>

        <div className="flex items-center gap-1.5 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-2.5 py-1">
          <Cpu className="h-3.5 w-3.5 text-blue-400" />
          <select
            value={currentProfile || ""}
            onChange={(e) => {
              if (e.target.value) onSwitchModel(e.target.value);
            }}
            className="bg-transparent text-xs font-medium text-[var(--text-primary)] outline-none cursor-pointer"
          >
            {!currentProfile && <option value="">{modelId}</option>}
            {availableProfiles.map((p) => (
              <option
                key={p}
                value={p}
                className="bg-[var(--bg-elevated)] text-[var(--text-primary)]"
              >
                {p} {p === currentProfile ? `(${modelId})` : ""}
              </option>
            ))}
          </select>
        </div>

        {/* 权限模式分段切换 */}
        <div className="hidden md:flex items-center gap-0.5 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-0.5">
          <Shield className="mx-1.5 h-3.5 w-3.5 text-[var(--text-muted)]" />
          {MODES.map((m) => {
            const active = permissionMode.toLowerCase() === m.id;
            const activeColor =
              m.id === "yolo"
                ? "bg-amber-500/20 text-amber-300 border-amber-500/40"
                : m.id === "plan"
                  ? "bg-purple-500/20 text-purple-300 border-purple-500/40"
                  : "bg-[var(--bg-hover)] text-[var(--text-primary)] border-[var(--border-strong)]";
            return (
              <button
                key={m.id}
                onClick={() => onSwitchMode(m.id)}
                title={m.desc}
                className={`rounded-md border px-2 py-0.5 text-[11px] font-medium transition ${
                  active
                    ? activeColor
                    : "border-transparent text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                }`}
              >
                {m.label}
              </button>
            );
          })}
        </div>
      </div>

      {/* 右侧：上下文遥测 + 快捷操作 */}
      <div className="flex items-center gap-2.5">
        <div
          className="hidden sm:flex items-center gap-2 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-2.5 py-1 text-[11px]"
          title={`缓存命中率 ${cachePct}%`}
        >
          <span className="text-[var(--text-muted)]">上下文</span>
          <div className="h-1.5 w-16 overflow-hidden rounded-full bg-[var(--bg-primary)]">
            <div
              className={`h-full transition-all ${
                ctxPct >= 80
                  ? "bg-red-500"
                  : ctxPct >= 60
                    ? "bg-amber-400"
                    : "bg-emerald-400"
              }`}
              style={{ width: `${Math.max(2, ctxPct)}%` }}
            />
          </div>
          <span className="font-mono text-[var(--text-secondary)]">
            {formatTokens(lastUsage.prompt_tokens)}/{formatTokens(contextWindow)}
          </span>
        </div>

        <button
          onClick={onCompact}
          disabled={isRunning}
          title="压缩上下文并写入长期记忆"
          className="flex items-center gap-1 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-2 py-1 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
        >
          <Minimize2 className="h-3.5 w-3.5" />
          <span className="hidden lg:inline">压缩</span>
        </button>

        <button
          onClick={onUndo}
          disabled={isRunning}
          title="撤销上一轮并还原 Git 快照"
          className="flex items-center gap-1 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-2 py-1 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
        >
          <Undo2 className="h-3.5 w-3.5" />
          <span className="hidden lg:inline">撤销</span>
        </button>

        <div
          title={connected ? "已连接 gcode-server" : "正在重连 gcode-server..."}
          className={`flex items-center gap-1 text-[11px] ${
            connected ? "text-emerald-400" : "text-amber-400"
          }`}
        >
          {connected ? <Wifi className="h-3.5 w-3.5" /> : <WifiOff className="h-3.5 w-3.5" />}
        </div>
      </div>
    </header>
  );
};
