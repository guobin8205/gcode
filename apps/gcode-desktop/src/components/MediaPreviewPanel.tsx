import React, { useEffect, useRef, useState } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import {
  X,
  Copy,
  Check,
  FolderOpen,
  Film,
  Image as ImageIcon,
  FileText,
  FileCode2,
  ZoomIn,
  ZoomOut,
  Maximize2,
  Minimize2,
  Loader2,
  Code,
  Eye,
  Radio,
  Globe,
  ExternalLink,
  RefreshCw,
  Crosshair,
} from "lucide-react";
import {
  extractEmbeddedWebReader,
  fetchFilePreview,
  fetchWebPreview,
  hideEmbeddedWeb,
  isTauriEnv,
  openExternalUrl,
  pollEmbeddedWebPick,
  reloadEmbeddedWeb,
  resizeEmbeddedWeb,
  sendBrowserInput,
  setEmbeddedWebPicker,
  showEmbeddedWeb,
  type FilePreviewDto,
  type PickedElementDto,
  type WebPreviewDto,
} from "../api";
import { LivePreviewView } from "./LivePreviewView";

export interface MediaPreviewItem {
  kind: "image" | "video" | "markdown" | "code" | "live" | "web";
  /** image/video 时为 `/api/media` URL；markdown/code 时为原始文件路径；live 时为本地 MJPEG URL；web 时为 http/https 链接 */
  src: string;
  label: string;
  workspace?: string;
  startLine?: number;
  endLine?: number;
  inputUrl?: string;
}

export interface MediaPreviewTab extends MediaPreviewItem {
  id: string;
}

interface MediaPreviewPanelProps {
  tabs: MediaPreviewTab[];
  activeTabId: string;
  width: number;
  agentBrowserFrame?: { data: string; width: number; height: number } | null;
  suspended?: boolean;
  onSelectTab: (id: string) => void;
  onCloseTab: (id: string) => void;
  onOpenTab?: (item: MediaPreviewItem) => void;
  onUpdateTab?: (id: string, patch: Partial<MediaPreviewItem>) => void;
  onResizeWidth: (next: number) => void;
  onRevealPath?: (path: string) => void;
  onPickElement?: (element: PickedElementDto) => void;
  onCloseAll: () => void;
}

function tabShortName(tab: MediaPreviewTab): string {
  if (tab.kind === "live") {
    const m = tab.src.match(/:(\d+)/);
    return m ? `Live :${m[1]}` : "Live";
  }
  if (tab.kind === "web") {
    if (tab.label && tab.label !== tab.src) return tab.label;
    try {
      return new URL(tab.src).hostname.replace(/^www\./, "");
    } catch {
      return tab.src;
    }
  }
  const clean = (tab.label || tab.src).split("#")[0];
  return clean.split(/[\\/]/).pop() || clean;
}

function renderKindIcon(kind: MediaPreviewItem["kind"], sizeClass = "h-3.5 w-3.5") {
  if (kind === "live") return <Radio className={`${sizeClass} shrink-0 text-emerald-400`} />;
  if (kind === "web") return <Globe className={`${sizeClass} shrink-0 text-sky-400`} />;
  if (kind === "video") return <Film className={`${sizeClass} shrink-0 text-[var(--text-muted)]`} />;
  if (kind === "image") return <ImageIcon className={`${sizeClass} shrink-0 text-[var(--text-muted)]`} />;
  if (kind === "markdown") return <FileText className={`${sizeClass} shrink-0 text-[var(--text-muted)]`} />;
  return <FileCode2 className={`${sizeClass} shrink-0 text-[var(--text-muted)]`} />;
}

export const MediaPreviewPanel: React.FC<MediaPreviewPanelProps> = ({
  tabs,
  activeTabId,
  width,
  agentBrowserFrame = null,
  suspended = false,
  onSelectTab,
  onCloseTab,
  onOpenTab,
  onUpdateTab,
  onResizeWidth,
  onRevealPath,
  onPickElement,
  onCloseAll,
}) => {
  const item = tabs.find((t) => t.id === activeTabId) ?? tabs[0];
  const [copied, setCopied] = useState(false);
  const [zoom, setZoom] = useState<number>(1);
  const [dragging, setDragging] = useState(false);
  const [fullscreen, setFullscreen] = useState(false);

  const [fileData, setFileData] = useState<FilePreviewDto | null>(null);
  const [fileLoading, setFileLoading] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const [webData, setWebData] = useState<WebPreviewDto | null>(null);
  const [webLoading, setWebLoading] = useState(false);
  const [webError, setWebError] = useState<string | null>(null);
  const [webReloadTick, setWebReloadTick] = useState(0);
  const [webMode, setWebMode] = useState<"browser" | "reader">(() =>
    isTauriEnv() ? "browser" : "reader"
  );
  const [embeddedError, setEmbeddedError] = useState<string | null>(null);
  const [pickerActive, setPickerActive] = useState(false);
  const [mdRawMode, setMdRawMode] = useState(false);
  const targetLineRef = useRef<HTMLDivElement | null>(null);
  const webHostRef = useRef<HTMLDivElement | null>(null);

  const isTextKind = item.kind === "markdown" || item.kind === "code";
  const isWebKind = item.kind === "web";
  const isAgentScreencast = isWebKind && webMode === "browser" && item.id === "agent_browser";
  const useEmbeddedBrowser =
    isWebKind && webMode === "browser" && isTauriEnv() && !isAgentScreencast;

  // 卸载面板时确保隐藏原生 WebView2 子视图
  useEffect(() => {
    return () => {
      void hideEmbeddedWeb();
    };
  }, []);

  // 原生 WebView2 子视图挂载与几何尺寸同步
  useEffect(() => {
    if (!useEmbeddedBrowser || suspended) {
      void hideEmbeddedWeb();
      return;
    }
    const el = webHostRef.current;
    if (!el) return;

    let cancelled = false;
    setEmbeddedError(null);

    const readRect = () => {
      const r = el.getBoundingClientRect();
      return {
        x: Math.round(r.left),
        y: Math.round(r.top),
        width: Math.round(r.width),
        height: Math.round(r.height),
      };
    };

    const syncShow = () => {
      if (cancelled) return;
      const rect = readRect();
      if (rect.width < 40 || rect.height < 40) return;
      void showEmbeddedWeb(item.id, item.src, rect).catch((err) => {
        if (!cancelled) {
          setEmbeddedError(err instanceof Error ? err.message : String(err));
        }
      });
    };

    const syncResize = () => {
      if (cancelled) return;
      const rect = readRect();
      if (rect.width < 40 || rect.height < 40) return;
      void resizeEmbeddedWeb(item.id, rect);
    };

    const rafId = window.requestAnimationFrame(syncShow);
    const observer = new ResizeObserver(syncResize);
    observer.observe(el);
    window.addEventListener("resize", syncResize);

    return () => {
      cancelled = true;
      window.cancelAnimationFrame(rafId);
      observer.disconnect();
      window.removeEventListener("resize", syncResize);
    };
  }, [useEmbeddedBrowser, suspended, item.id, item.src, width]);

  // Design Mode：轮询 WebView2 元素拾取结果
  useEffect(() => {
    if (!pickerActive || !useEmbeddedBrowser || suspended) return;
    let cancelled = false;
    const formatPicked = (el: PickedElementDto) => {
      const styleEntries = Object.entries(el.styles || {})
        .filter(([, v]) => v && v !== "none" && v !== "0px" && v !== "rgba(0, 0, 0, 0)")
        .map(([k, v]) => `${k}: ${v}`)
        .join("; ");
      const lines = [
        `[页面元素 · ${el.url}]`,
        `- 选择器：\`${el.selector || el.tag}\`（${el.width}×${el.height}）`,
      ];
      if (el.text) lines.push(`- 文本：${el.text.replace(/\s+/g, " ").slice(0, 180)}`);
      if (styleEntries) lines.push(`- 样式：\`${styleEntries}\``);
      lines.push("```html", el.html, "```");
      return lines.join("\n");
    };
    const timer = window.setInterval(() => {
      void pollEmbeddedWebPick(item.id)
        .then((res) => {
          if (cancelled) return;
          if (res.status === "picked" && res.element) {
            setPickerActive(false);
            const md = formatPicked(res.element);
            void navigator.clipboard?.writeText(md).catch(() => {});
            onPickElement?.(res.element);
          } else if (res.status === "cancelled") {
            setPickerActive(false);
          }
        })
        .catch(() => {
          // 忽略页面跳转中的瞬时轮询错误
        });
    }, 250);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [pickerActive, useEmbeddedBrowser, suspended, item.id, onPickElement]);

  // 切换标签或模式时关闭拾取态
  useEffect(() => {
    if (pickerActive && (!useEmbeddedBrowser || suspended)) {
      setPickerActive(false);
      void setEmbeddedWebPicker(item.id, false).catch(() => {});
    }
  }, [pickerActive, useEmbeddedBrowser, suspended, item.id]);

  // 切换不同媒体或文件时重置状态并加载文本/阅读版网页内容
  useEffect(() => {
    setZoom(1);
    setMdRawMode(Boolean(item.startLine));
    if (isWebKind) {
      setFileData(null);
      setFileError(null);
      setFileLoading(false);
      if (useEmbeddedBrowser) {
        setWebData(null);
        setWebError(null);
        setWebLoading(false);
        return;
      }
      let cancelled = false;
      setWebLoading(true);
      setWebError(null);
      const loadReader = async () => {
        if (isTauriEnv()) {
          try {
            return await extractEmbeddedWebReader(item.id);
          } catch {
            // 若该标签尚未初始化 WebView2，回退到后端抓取
          }
        }
        return fetchWebPreview(item.src);
      };
      void loadReader()
        .then((res) => {
          if (!cancelled) {
            setWebData(res);
            setWebLoading(false);
            if (res.title && item.label === item.src) {
              onUpdateTab?.(item.id, { label: res.title });
            }
          }
        })
        .catch((err) => {
          if (!cancelled) {
            setWebData(null);
            setWebError(err instanceof Error ? err.message : String(err));
            setWebLoading(false);
          }
        });
      return () => {
        cancelled = true;
      };
    }
    setWebData(null);
    setWebError(null);
    setWebLoading(false);
    if (!isTextKind) {
      setFileData(null);
      setFileError(null);
      setFileLoading(false);
      return;
    }
    let cancelled = false;
    setFileLoading(true);
    setFileError(null);
    void fetchFilePreview(item.src, item.workspace)
      .then((res) => {
        if (!cancelled) {
          setFileData(res);
          setFileLoading(false);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setFileData(null);
          setFileError(err instanceof Error ? err.message : String(err));
          setFileLoading(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [item.id, item.kind, item.src, item.workspace, item.startLine, isTextKind, isWebKind, useEmbeddedBrowser, webReloadTick]);

  // 定位并滚动到指定起始行（如 #L120-L145）
  useEffect(() => {
    if (!fileData || !item.startLine) return;
    const id = window.setTimeout(() => {
      targetLineRef.current?.scrollIntoView({ block: "center", behavior: "smooth" });
    }, 30);
    return () => window.clearTimeout(id);
  }, [fileData, item.startLine, mdRawMode]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && item) onCloseTab(item.id);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onCloseTab, item]);

  useEffect(() => {
    if (!dragging) return;
    const onMove = (e: MouseEvent) => {
      const maxWidth = Math.max(860, Math.floor(window.innerWidth * 0.78));
      const next = Math.max(320, Math.min(maxWidth, window.innerWidth - e.clientX));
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

  const resolvedPath = fileData?.path || item.label;
  const fileName =
    fileData?.name || resolvedPath.split("#")[0].split(/[\\/]/).pop() || item.label;
  const isLocalPath = !/^(https?:|data:|blob:)/i.test(resolvedPath.trim());

  const headerIcon = renderKindIcon(item.kind, "h-4 w-4");

  const renderLines = (content: string) => {
    const lines = content.split(/\r?\n/);
    const hlStart = item.startLine ?? -1;
    const hlEnd = item.endLine ?? hlStart;
    return (
      <div className="w-full font-mono text-[12.5px] leading-5 select-text">
        {lines.map((line, idx) => {
          const lineNo = idx + 1;
          const highlighted = hlStart > 0 && lineNo >= hlStart && lineNo <= hlEnd;
          return (
            <div
              key={lineNo}
              ref={lineNo === hlStart ? targetLineRef : undefined}
              className={`flex px-3 py-0.5 ${
                highlighted ? "bg-sky-500/18 border-l-2 border-sky-400" : ""
              }`}
            >
              <span className="mr-3 w-10 shrink-0 text-right text-[11px] text-[var(--text-muted)] select-none">
                {lineNo}
              </span>
              <span className="min-w-0 flex-1 whitespace-pre-wrap break-all text-[var(--text-primary)]">
                {line || " "}
              </span>
            </div>
          );
        })}
      </div>
    );
  };

  return (
    <aside
      style={fullscreen ? undefined : { width }}
      className={
        fullscreen
          ? "fixed inset-0 z-40 flex h-full w-full flex-col bg-[var(--bg-sidebar)] select-none"
          : "relative flex h-full shrink-0 flex-col border-l border-[var(--border-subtle)] bg-[var(--bg-sidebar)] select-none"
      }
    >
      {/* 左侧拖拽调宽热区 */}
      {!fullscreen && (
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
      )}

      {/* 多选项卡 Tab 栏 */}
      {tabs.length > 0 && (
        <div className="flex h-9 shrink-0 items-stretch overflow-x-auto border-b border-[var(--border-subtle)] bg-[var(--bg-elevated)]/60">
          {tabs.map((tab) => {
            const active = tab.id === item.id;
            return (
              <div
                key={tab.id}
                onClick={() => onSelectTab(tab.id)}
                onAuxClick={(e) => {
                  if (e.button === 1) {
                    e.preventDefault();
                    onCloseTab(tab.id);
                  }
                }}
                title={tab.label || tab.src}
                className={`group flex max-w-[168px] shrink-0 cursor-pointer items-center gap-1.5 border-r border-[var(--border-subtle)] px-2.5 text-xs transition ${
                  active
                    ? "bg-[var(--bg-sidebar)] text-[var(--text-primary)] shadow-[inset_0_-2px_0_0_#38bdf8]"
                    : "text-[var(--text-muted)] hover:bg-[var(--bg-hover)]/70 hover:text-[var(--text-secondary)]"
                }`}
              >
                {renderKindIcon(tab.kind, "h-3.5 w-3.5")}
                <span className="truncate font-mono text-[11.5px]">{tabShortName(tab)}</span>
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    onCloseTab(tab.id);
                  }}
                  title="关闭标签页"
                  className="ml-0.5 rounded p-0.5 text-[var(--text-muted)] opacity-60 transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] group-hover:opacity-100"
                >
                  <X className="h-3 w-3" />
                </button>
              </div>
            );
          })}
        </div>
      )}

      {/* 顶部栏：文件名 + 模式切换/缩放/定位/复制/关闭 */}
      <div className="flex h-11 shrink-0 items-center justify-between gap-2 border-b border-[var(--border-subtle)] px-3">
        <div className="flex min-w-0 items-center gap-2" title={resolvedPath}>
          {headerIcon}
          <span className="truncate font-mono text-xs font-medium text-[var(--text-primary)]">
            {fileName}
          </span>
          {item.startLine && (
            <span className="shrink-0 rounded bg-[var(--bg-hover)] px-1.5 py-0.5 font-mono text-[10.5px] text-[var(--text-muted)]">
              L{item.startLine}
              {item.endLine && item.endLine !== item.startLine ? `-L${item.endLine}` : ""}
            </span>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-1">
          {item.kind === "markdown" && (
            <button
              type="button"
              onClick={() => setMdRawMode((v) => !v)}
              title={mdRawMode ? "切换为 Markdown 渲染视图" : "切换为源码行号视图"}
              className="flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            >
              {mdRawMode ? <Eye className="h-3.5 w-3.5" /> : <Code className="h-3.5 w-3.5" />}
              <span>{mdRawMode ? "预览" : "源码"}</span>
            </button>
          )}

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

          {isWebKind && (
            <>
              <button
                type="button"
                onClick={() => setFullscreen((v) => !v)}
                title={fullscreen ? "退出全屏预览" : "全屏展开预览"}
                className="flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
              >
                {fullscreen ? (
                  <>
                    <Minimize2 className="h-3.5 w-3.5" />
                    <span>退出全屏</span>
                  </>
                ) : (
                  <>
                    <Maximize2 className="h-3.5 w-3.5" />
                    <span>全屏</span>
                  </>
                )}
              </button>
              {useEmbeddedBrowser && onPickElement && (
                <button
                  type="button"
                  onClick={() => {
                    const next = !pickerActive;
                    setPickerActive(next);
                    void setEmbeddedWebPicker(item.id, next).catch(() => {
                      setPickerActive(false);
                    });
                  }}
                  title={
                    pickerActive
                      ? "退出元素拾取模式（或在网页内按 Esc）"
                      : "Design Mode：点击网页任意元素提取 DOM/样式并插入对话框"
                  }
                  className={`flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] transition ${
                    pickerActive
                      ? "bg-sky-500/20 text-sky-300 ring-1 ring-sky-400/50"
                      : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                  }`}
                >
                  <Crosshair className="h-3.5 w-3.5" />
                  <span>{pickerActive ? "拾取中…" : "拾取元素"}</span>
                </button>
              )}
              {isTauriEnv() && (
                <button
                  type="button"
                  onClick={() =>
                    setWebMode((m) => (m === "browser" ? "reader" : "browser"))
                  }
                  title={
                    webMode === "browser"
                      ? "切换为暗色纯净阅读版"
                      : "切换为内嵌真实 WebView2 网页"
                  }
                  className="flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                >
                  {webMode === "browser" ? (
                    <>
                      <FileText className="h-3.5 w-3.5" />
                      <span>阅读版</span>
                    </>
                  ) : (
                    <>
                      <Globe className="h-3.5 w-3.5" />
                      <span>网页版</span>
                    </>
                  )}
                </button>
              )}
              <button
                type="button"
                onClick={() => {
                  if (isAgentScreencast) {
                    void sendBrowserInput({ action: "reload" });
                  } else if (useEmbeddedBrowser) {
                    void reloadEmbeddedWeb(item.id, item.src);
                  } else {
                    setWebReloadTick((n) => n + 1);
                  }
                }}
                title="重新加载网页"
                className="rounded p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
              >
                <RefreshCw className={`h-3.5 w-3.5 ${webLoading ? "animate-spin" : ""}`} />
              </button>
              <button
                type="button"
                onClick={() => void openExternalUrl(item.src)}
                title="在系统默认浏览器中打开"
                className="flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
              >
                <ExternalLink className="h-3.5 w-3.5" />
                <span>浏览器</span>
              </button>
            </>
          )}

          {isLocalPath && onRevealPath && (
            <button
              type="button"
              onClick={() => onRevealPath(resolvedPath.split("#")[0])}
              title="在资源管理器中定位"
              className="rounded p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            >
              <FolderOpen className="h-3.5 w-3.5" />
            </button>
          )}

          <button
            type="button"
            onClick={() => {
              navigator.clipboard.writeText(resolvedPath).then(() => {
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
            onClick={onCloseAll}
            title="关闭预览栏"
            className="rounded p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* 主预览区 */}
      <div
        className={`flex flex-1 min-h-0 overflow-auto bg-[var(--code-bg)] ${
          item.kind === "live" || item.kind === "video"
            ? "flex-col overflow-hidden bg-black"
            : isTextKind || isWebKind
              ? "flex-col"
              : "items-center justify-center p-4"
        }`}
      >
        {item.kind === "live" ? (
          <LivePreviewView
            key={item.id}
            initialUrl={item.src}
            inputUrl={item.inputUrl}
            onUrlChange={(nextUrl) =>
              onUpdateTab?.(item.id, { src: nextUrl, label: nextUrl || "Live 实时预览" })
            }
            onPickElement={onPickElement}
          />
        ) : item.kind === "web" ? (
          isAgentScreencast ? (
            <div className="flex flex-1 min-h-0 w-full items-center justify-center bg-[#0f1116] overflow-hidden p-2">
              {agentBrowserFrame?.data ? (
                <img
                  src={`data:image/jpeg;base64,${agentBrowserFrame.data}`}
                  alt={item.label}
                  draggable={false}
                  onClick={(e) => {
                    const rect = e.currentTarget.getBoundingClientRect();
                    if (rect.width <= 0 || rect.height <= 0) return;
                    const nx = (e.clientX - rect.left) / rect.width;
                    const ny = (e.clientY - rect.top) / rect.height;
                    const x = Math.round(nx * agentBrowserFrame.width);
                    const y = Math.round(ny * agentBrowserFrame.height);
                    void sendBrowserInput({ action: "click", x, y });
                  }}
                  className="max-h-full max-w-full object-contain select-none cursor-pointer shadow-2xl"
                  title={`点击画面可直接交互 (${agentBrowserFrame.width}×${agentBrowserFrame.height})`}
                />
              ) : (
                <div className="flex items-center gap-2 text-xs text-[var(--text-muted)]">
                  <Loader2 className="h-4 w-4 animate-spin" />
                  <span>正在连接 H5 实时推流画面…</span>
                </div>
              )}
            </div>
          ) : useEmbeddedBrowser ? (
            <div
              ref={webHostRef}
              className="flex flex-1 min-h-0 w-full flex-col items-center justify-center bg-[var(--code-bg)]"
            >
              {embeddedError ? (
                <div className="flex flex-col items-center gap-3 p-6 text-center">
                  <div className="text-xs text-red-400">{embeddedError}</div>
                  <button
                    type="button"
                    onClick={() => setWebMode("reader")}
                    className="rounded-lg bg-[var(--bg-elevated)] px-3 py-1.5 text-xs text-[var(--text-primary)] hover:bg-[var(--bg-hover)]"
                  >
                    切换为阅读版
                  </button>
                </div>
              ) : suspended ? (
                <div className="text-xs text-[var(--text-muted)]">
                  弹窗打开中，内嵌浏览器已暂时隐藏…
                </div>
              ) : (
                <div className="flex items-center gap-2 text-xs text-[var(--text-muted)]">
                  <Loader2 className="h-4 w-4 animate-spin" />
                  <span>正在加载内嵌 WebView2 网页…</span>
                </div>
              )}
            </div>
          ) : webLoading ? (
            <div className="flex flex-1 items-center justify-center gap-2 text-xs text-[var(--text-muted)]">
              <Loader2 className="h-4 w-4 animate-spin" />
              <span>正在提取网页阅读版…</span>
            </div>
          ) : webError ? (
            <div className="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-center">
              <Globe className="h-8 w-8 text-[var(--text-muted)]" />
              <div className="max-w-md text-xs leading-relaxed text-amber-300 select-text">
                {webError}
              </div>
              <button
                type="button"
                onClick={() => void openExternalUrl(item.src)}
                className="flex items-center gap-1.5 rounded-lg bg-[var(--text-primary)] px-3.5 py-1.5 text-xs font-medium text-[var(--bg-primary)] transition hover:opacity-90"
              >
                <ExternalLink className="h-3.5 w-3.5" />
                <span>在系统浏览器打开</span>
              </button>
            </div>
          ) : webData ? (
            <div className="markdown-body p-5 select-text">
              <div className="mb-4 border-b border-[var(--border-subtle)] pb-3">
                <h1 className="!mt-0 !mb-1 text-lg font-semibold text-[var(--text-primary)]">
                  {webData.title}
                </h1>
                <div className="flex items-center justify-between gap-2 text-[11px] text-[var(--text-muted)]">
                  <span className="truncate font-mono">{webData.url}</span>
                  <button
                    type="button"
                    onClick={() => void openExternalUrl(webData.url)}
                    className="shrink-0 text-sky-400 hover:underline"
                  >
                    原网页 ↗
                  </button>
                </div>
              </div>
              {webData.truncated && (
                <div className="mb-3 rounded border border-amber-500/25 bg-amber-500/10 px-3 py-1.5 text-[11px] text-amber-300">
                  页面较长，已截断显示前 12 万字。
                </div>
              )}
              <ReactMarkdown
                remarkPlugins={[remarkGfm]}
                components={{
                  img({ src, alt }) {
                    if (!src) return null;
                    if (/\.(mp4|webm|mov)(\?.*)?$/i.test(src) || alt === "video") {
                      return (
                        <video
                          src={src}
                          controls
                          playsInline
                          className="my-3 max-h-96 w-full rounded-lg border border-[var(--border-subtle)] bg-black"
                        />
                      );
                    }
                    return (
                      <img
                        src={src}
                        alt={alt || ""}
                        loading="lazy"
                        className="my-3 max-w-full rounded-lg border border-[var(--border-subtle)] object-contain"
                      />
                    );
                  },
                  a({ href, children, ...props }) {
                    return (
                      <a
                        href={href}
                        target="_blank"
                        rel="noreferrer"
                        onClick={(e) => {
                          if (href && /^https?:\/\//i.test(href)) {
                            e.preventDefault();
                            if (e.ctrlKey || e.metaKey || !onOpenTab) {
                              void openExternalUrl(href);
                            } else {
                              onOpenTab({ kind: "web", src: href, label: String(children || href) });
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
                {webData.markdown}
              </ReactMarkdown>
            </div>
          ) : null
        ) : item.kind === "video" ? (
          <video
            key={item.src}
            src={item.src}
            controls
            autoPlay
            className="h-full w-full bg-black object-contain"
          />
        ) : item.kind === "image" ? (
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
        ) : fileLoading ? (
          <div className="flex flex-1 items-center justify-center gap-2 text-xs text-[var(--text-muted)]">
            <Loader2 className="h-4 w-4 animate-spin" />
            <span>正在加载文件…</span>
          </div>
        ) : fileError ? (
          <div className="p-4 text-xs text-red-400 select-text">{fileError}</div>
        ) : fileData ? (
          <>
            {fileData.truncated && (
              <div className="border-b border-amber-500/25 bg-amber-500/10 px-3 py-1.5 text-[11px] text-amber-300">
                文件超过 512 KB，当前仅预览前 512 KB 内容。
              </div>
            )}
            {item.kind === "markdown" && !mdRawMode ? (
              <div className="markdown-body p-4 select-text">
                <ReactMarkdown
                  remarkPlugins={[remarkGfm]}
                  components={{
                    a({ href, children, ...props }) {
                      return (
                        <a
                          href={href}
                          target="_blank"
                          rel="noreferrer"
                          onClick={(e) => {
                            if (href && /^https?:\/\//i.test(href)) {
                              e.preventDefault();
                              if (e.ctrlKey || e.metaKey || !onOpenTab) {
                                void openExternalUrl(href);
                              } else {
                                onOpenTab({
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
                  {fileData.content}
                </ReactMarkdown>
              </div>
            ) : (
              <div className="py-2">{renderLines(fileData.content)}</div>
            )}
          </>
        ) : null}
      </div>

      {/* 底部路径与行数信息（live 模式自带底部状态条） */}
      {item.kind !== "live" && (
        <div className="flex items-center justify-between gap-2 border-t border-[var(--border-subtle)] bg-[var(--bg-elevated)]/60 px-3 py-1.5 font-mono text-[11px] text-[var(--text-muted)]">
          <span className="truncate select-text">{resolvedPath}</span>
          {fileData && (
            <span className="shrink-0">{fileData.line_count} 行</span>
          )}
        </div>
      )}
    </aside>
  );
};
