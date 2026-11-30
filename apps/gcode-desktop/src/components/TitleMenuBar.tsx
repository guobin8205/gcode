import React, { useEffect, useRef, useState } from "react";
import { Minus, Square, X } from "lucide-react";
import {
  isTauriEnv,
  windowClose,
  windowMinimize,
  windowToggleMaximize,
} from "../api";

interface TitleMenuBarProps {
  onNewSession: () => void;
  onOpenFolder: () => void;
  onOpenSettings: (tab?: "general" | "models" | "permissions" | "tools") => void;
  onUndo: () => void;
  onCompact: () => void;
  onToggleSidebar: () => void;
  onToggleChanges: () => void;
  onZoomIn: () => void;
  onZoomOut: () => void;
  onZoomReset: () => void;
  onCopyTranscript: () => void;
  onCopySessionId: () => void;
}

type MenuKey = "file" | "edit" | "view" | "session" | null;

interface MenuItem {
  label?: string;
  shortcut?: string;
  divider?: boolean;
  onClick?: () => void;
}

export const TitleMenuBar: React.FC<TitleMenuBarProps> = ({
  onNewSession,
  onOpenFolder,
  onOpenSettings,
  onUndo,
  onCompact,
  onToggleSidebar,
  onToggleChanges,
  onZoomIn,
  onZoomOut,
  onZoomReset,
  onCopyTranscript,
  onCopySessionId,
}) => {
  const [openMenu, setOpenMenu] = useState<MenuKey>(null);
  const barRef = useRef<HTMLDivElement | null>(null);
  const inTauri = isTauriEnv();

  useEffect(() => {
    if (!openMenu) return;
    const onDown = (e: MouseEvent) => {
      if (barRef.current && !barRef.current.contains(e.target as Node)) {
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

  const menus: { key: Exclude<MenuKey, null>; label: string; items: MenuItem[] }[] = [
    {
      key: "file",
      label: "文件",
      items: [
        { label: "新建对话", shortcut: "Ctrl+N", onClick: onNewSession },
        { label: "打开项目文件夹…", onClick: onOpenFolder },
        { divider: true },
        { label: "模型与提供商配置", onClick: () => onOpenSettings("models") },
        { label: "设置", shortcut: "Ctrl+,", onClick: () => onOpenSettings("general") },
        ...(inTauri
          ? [
              { divider: true },
              { label: "退出", onClick: () => void windowClose() },
            ]
          : []),
      ],
    },
    {
      key: "edit",
      label: "编辑",
      items: [
        { label: "撤销上一轮 (Git 快照)", onClick: onUndo },
        { label: "压缩上下文并落盘记忆", onClick: onCompact },
      ],
    },
    {
      key: "view",
      label: "视图",
      items: [
        { label: "切换左侧栏", shortcut: "Ctrl+B", onClick: onToggleSidebar },
        { label: "拆分右侧变更面板", shortcut: "Ctrl+\\", onClick: onToggleChanges },
        { divider: true },
        { label: "放大界面", shortcut: "Ctrl+=", onClick: onZoomIn },
        { label: "缩小界面", shortcut: "Ctrl+-", onClick: onZoomOut },
        { label: "重置缩放 (100%)", shortcut: "Ctrl+0", onClick: onZoomReset },
        { divider: true },
        { label: "主题与外观", onClick: () => onOpenSettings("general") },
      ],
    },
    {
      key: "session",
      label: "会话",
      items: [
        { label: "复制当前完整对话 (MD)", onClick: onCopyTranscript },
        { label: "复制当前会话 ID", onClick: onCopySessionId },
        { divider: true },
        { label: "查看已加载工具与 MCP", onClick: () => onOpenSettings("tools") },
      ],
    },
  ];

  return (
    <div
      ref={barRef}
      data-tauri-drag-region
      onDoubleClick={(e) => {
        if ((e.target as HTMLElement).closest("button")) return;
        void windowToggleMaximize();
      }}
      className="flex h-9 shrink-0 items-center justify-between border-b border-[var(--border-subtle)] bg-[var(--bg-sidebar)] pl-2.5 pr-0 select-none"
    >
      {/* 左侧：自适应主题 Logo + 全局菜单项 */}
      <div className="flex items-center gap-1">
        <div
          data-tauri-drag-region
          className="mr-1.5 flex items-center gap-1.5"
        >
          <div className="flex h-5 w-5 items-center justify-center rounded-[5px] bg-[var(--text-primary)] text-[11px] font-bold text-[var(--bg-primary)]">
            G
          </div>
          <span className="text-sm font-semibold tracking-tight text-[var(--text-primary)]">
            gcode
          </span>
        </div>

        {menus.map((menu) => {
          const isOpen = openMenu === menu.key;
          return (
            <div key={menu.key} className="relative">
              <button
                onClick={() => setOpenMenu(isOpen ? null : menu.key)}
                onMouseEnter={() => {
                  if (openMenu) setOpenMenu(menu.key);
                }}
                className={`rounded px-2.5 py-1 text-sm transition ${
                  isOpen
                    ? "bg-[var(--bg-hover)] text-[var(--text-primary)]"
                    : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                }`}
              >
                {menu.label}
              </button>

              {isOpen && (
                <div className="absolute left-0 top-full z-[70] mt-0.5 w-60 rounded-lg border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-1.5 shadow-2xl">
                  {menu.items.map((item, idx) =>
                    item.divider ? (
                      <div
                        key={`div-${idx}`}
                        className="my-1 border-t border-[var(--border-subtle)]"
                      />
                    ) : (
                      <button
                        key={item.label}
                        onClick={() => {
                          setOpenMenu(null);
                          item.onClick?.();
                        }}
                        className="flex w-full items-center justify-between rounded-md px-2.5 py-2 text-left text-sm text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
                      >
                        <span>{item.label}</span>
                        {item.shortcut && (
                          <span className="font-mono text-xs text-[var(--text-muted)]">
                            {item.shortcut}
                          </span>
                        )}
                      </button>
                    )
                  )}
                </div>
              )}
            </div>
          );
        })}
      </div>

      {/* 中间可拖拽空白区 */}
      <div data-tauri-drag-region className="flex-1 h-full" />

      {/* 右侧：Windows 原生风格最小化 / 最大化 / 关闭 */}
      {inTauri && (
        <div className="flex h-9 items-center">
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
  );
};
