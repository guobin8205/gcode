import React, { useEffect, useState } from "react";
import {
  X,
  Copy,
  Check,
  FolderOpen,
  Film,
  Image as ImageIcon,
  ZoomIn,
  ZoomOut,
  Maximize2,
} from "lucide-react";

export interface MediaPreviewItem {
  kind: "image" | "video";
  src: string;
  label: string;
}

interface MediaPreviewPanelProps {
  item: MediaPreviewItem;
  width: number;
  onResizeWidth: (next: number) => void;
  onRevealPath?: (path: string) => void;
  onClose: () => void;
}

export const MediaPreviewPanel: React.FC<MediaPreviewPanelProps> = ({
  item,
  width,
  onResizeWidth,
  onRevealPath,
  onClose,
}) => {
  const [copied, setCopied] = useState(false);
  const [zoom, setZoom] = useState<number>(1);
  const [dragging, setDragging] = useState(false);

  // 切换不同图片/视频时重置缩放比例
  useEffect(() => {
    setZoom(1);
  }, [item.src]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  useEffect(() => {
    if (!dragging) return;
    const onMove = (e: MouseEvent) => {
      const next = Math.max(320, Math.min(820, window.innerWidth - e.clientX));
      onResizeWidth(next);
    };
    const onUp = () => setDragging(false);
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
    return () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
  }, [dragging, onResizeWidth]);

  const fileName = item.label.split(/[\\/]/).pop() || item.label;
  const isLocalPath = !/^(https?:|data:|blob:)/i.test(item.label.trim());

  return (
    <aside
      style={{ width }}
      className="relative flex h-full shrink-0 flex-col border-l border-[var(--border-subtle)] bg-[var(--bg-sidebar)] select-none"
    >
      {/* 左侧拖拽调宽热区 */}
      <div
        onMouseDown={(e) => {
          e.preventDefault();
          setDragging(true);
        }}
        title="左右拖拽调整预览栏宽度"
        className={`absolute bottom-0 left-0 top-0 z-10 w-1 cursor-col-resize transition hover:bg-sky-400/50 ${
          dragging ? "bg-sky-400/70" : ""
        }`}
      />

      {/* 顶部栏：文件名 + 缩放/定位/复制/关闭 */}
      <div className="flex h-11 shrink-0 items-center justify-between gap-2 border-b border-[var(--border-subtle)] px-3">
        <div className="flex min-w-0 items-center gap-2" title={item.label}>
          {item.kind === "video" ? (
            <Film className="h-4 w-4 shrink-0 text-[var(--text-muted)]" />
          ) : (
            <ImageIcon className="h-4 w-4 shrink-0 text-[var(--text-muted)]" />
          )}
          <span className="truncate font-mono text-xs font-medium text-[var(--text-primary)]">
            {fileName}
          </span>
        </div>

        <div className="flex shrink-0 items-center gap-1">
          {item.kind === "image" && (
            <>
              <button
                type="button"
                onClick={() => setZoom((z) => Math.max(0.25, +(z - 0.25).toFixed(2)))}
                title="缩小"
                className="rounded p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
              >
                <ZoomOut className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onClick={() => setZoom(1)}
                title="适应窗口"
                className="rounded px-1.5 py-0.5 font-mono text-[11px] text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
              >
                {Math.round(zoom * 100)}%
              </button>
              <button
                type="button"
                onClick={() => setZoom((z) => Math.min(4, +(z + 0.25).toFixed(2)))}
                title="放大"
                className="rounded p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
              >
                <ZoomIn className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onClick={() => setZoom((z) => (z === 1 ? 2 : 1))}
                title="切换适应 / 200%"
                className="rounded p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
              >
                <Maximize2 className="h-3.5 w-3.5" />
              </button>
            </>
          )}

          {isLocalPath && onRevealPath && (
            <button
              type="button"
              onClick={() => onRevealPath(item.label)}
              title="在资源管理器中定位"
              className="rounded p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            >
              <FolderOpen className="h-3.5 w-3.5" />
            </button>
          )}

          <button
            type="button"
            onClick={() => {
              navigator.clipboard.writeText(item.label).then(() => {
                setCopied(true);
                setTimeout(() => setCopied(false), 1500);
              });
            }}
            title="复制路径"
            className="rounded p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            {copied ? (
              <Check className="h-3.5 w-3.5 text-emerald-400" />
            ) : (
              <Copy className="h-3.5 w-3.5" />
            )}
          </button>

          <button
            type="button"
            onClick={onClose}
            title="关闭预览 (Esc)"
            className="rounded p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* 主预览区 */}
      <div className="flex flex-1 min-h-0 items-center justify-center overflow-auto bg-[var(--code-bg)] p-4">
        {item.kind === "video" ? (
          <video
            key={item.src}
            src={item.src}
            controls
            autoPlay
            className="max-h-full max-w-full rounded-lg border border-[var(--border-subtle)] bg-black shadow-lg"
          />
        ) : (
          <div className="flex min-h-full min-w-full items-center justify-center">
            <img
              src={item.src}
              alt={item.label}
              style={
                zoom === 1
                  ? undefined
                  : {
                      transform: `scale(${zoom})`,
                      transformOrigin: "center center",
                    }
              }
              className="max-h-full max-w-full rounded-md object-contain transition-transform duration-150"
            />
          </div>
        )}
      </div>

      {/* 底部路径条 */}
      <div className="border-t border-[var(--border-subtle)] bg-[var(--bg-elevated)]/60 px-3 py-1.5 font-mono text-[11px] text-[var(--text-muted)] truncate select-text">
        {item.label}
      </div>
    </aside>
  );
};
