import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Radio, Hand, Eye, RefreshCw, Link2, AlertCircle, Crosshair } from "lucide-react";
import type { PickedElementDto } from "../api";

const LAST_LIVE_URL_KEY = "gcode:lastLiveUrl";
const DEFAULT_LIVE_URL = "http://127.0.0.1:18765/live.mjpeg";

export function loadLastLiveUrl(): string {
  try {
    return window.localStorage.getItem(LAST_LIVE_URL_KEY) || DEFAULT_LIVE_URL;
  } catch {
    return DEFAULT_LIVE_URL;
  }
}

export function saveLastLiveUrl(url: string): void {
  try {
    window.localStorage.setItem(LAST_LIVE_URL_KEY, url);
  } catch {
    // ignore storage errors
  }
}

function normalizeLiveUrl(raw: string): string {
  const s = raw.trim();
  if (!s) return DEFAULT_LIVE_URL;
  if (/^\d{2,5}$/.test(s)) return `http://127.0.0.1:${s}/live.mjpeg`;
  if (/^(127\.0\.0\.1|localhost):\d+$/i.test(s)) return `http://${s}/live.mjpeg`;
  return s;
}

function deriveEndpoint(streamUrl: string, endpoint: string, explicitUrl?: string): string {
  if (explicitUrl && explicitUrl.trim()) return explicitUrl.trim();
  const clean = streamUrl.split("?")[0].trim();
  if (/\/(live\.mjpeg|stream)$/i.test(clean)) {
    return clean.replace(/\/(live\.mjpeg|stream)$/i, endpoint);
  }
  return `${clean.replace(/\/$/, "")}${endpoint}`;
}

function isLocalHttpUrl(url: string): boolean {
  return /^http:\/\/(127\.0\.0\.1|localhost)(:\d+)?(\/|$)/i.test(url.trim());
}

interface Ripple {
  id: number;
  x: number;
  y: number;
  kind: "tap" | "drag";
}

interface HighlightOverlay {
  left: number;
  top: number;
  width: number;
  height: number;
  label: string;
  locked?: boolean;
}

interface LiveMeta {
  ok: boolean;
  width?: number;
  height?: number;
  fps?: number;
  subscribers?: number;
  framesEncoded?: number;
}

interface LivePreviewViewProps {
  initialUrl: string;
  inputUrl?: string;
  onUrlChange?: (nextUrl: string) => void;
  onPickElement?: (element: PickedElementDto) => void;
}

/**
 * 通用本地 MJPEG 实时预览 + 人机共享操作视图：
 * - 顶部精简为单排操作按钮（仅观看/交互中、手动刷新、可选展开改地址）；
 * - 内置 1.5s `/live.meta` 心跳：CLI 重启或 MJPEG 静默断流（<img> 不触发 onError）时自动无缝重连；
 * - 组件卸载（关闭面板/切走 Tab）即断开长连接，CLI 自动归零性能消耗。
 */
export const LivePreviewView: React.FC<LivePreviewViewProps> = ({
  initialUrl,
  inputUrl,
  onUrlChange,
  onPickElement,
}) => {
  const resolvedInit = normalizeLiveUrl(initialUrl || loadLastLiveUrl());
  const [urlInput, setUrlInput] = useState<string>(resolvedInit);
  const [activeUrl, setActiveUrl] = useState<string>(resolvedInit);
  const [showUrlBar, setShowUrlBar] = useState<boolean>(false);
  const [interactive, setInteractive] = useState<boolean>(false);
  const [picking, setPicking] = useState<boolean>(false);
  const [connected, setConnected] = useState<boolean>(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [retryToken, setRetryToken] = useState<number>(1);
  const [meta, setMeta] = useState<LiveMeta | null>(null);
  const [lastAction, setLastAction] = useState<string>("");
  const [ripples, setRipples] = useState<Ripple[]>([]);
  const [highlight, setHighlight] = useState<HighlightOverlay | null>(null);

  const imgRef = useRef<HTMLImageElement | null>(null);
  const wasDownRef = useRef<boolean>(false);
  const connectedAtRef = useRef<number>(0);
  const hoverInFlightRef = useRef<boolean>(false);
  const lastHoverAtRef = useRef<number>(0);
  const hoverSeqRef = useRef<number>(0);
  const lockTimerRef = useRef<number | null>(null);
  const dragStartRef = useRef<{
    nx: number;
    ny: number;
    clientX: number;
    clientY: number;
    localX: number;
    localY: number;
    startedAt: number;
  } | null>(null);

  useEffect(() => {
    if (initialUrl) {
      const next = normalizeLiveUrl(initialUrl);
      if (next !== activeUrl) {
        setUrlInput(next);
        setActiveUrl(next);
        saveLastLiveUrl(next);
        setErrorMsg(null);
        setConnected(false);
        setRetryToken((n) => n + 1);
      }
    }
  }, [initialUrl]);

  const resolvedInputUrl = useMemo(
    () => (activeUrl ? deriveEndpoint(activeUrl, "/live.input", inputUrl) : ""),
    [activeUrl, inputUrl]
  );

  const resolvedMetaUrl = useMemo(
    () => (activeUrl ? deriveEndpoint(activeUrl, "/live.meta") : ""),
    [activeUrl]
  );

  const resolvedPickUrl = useMemo(
    () => (activeUrl ? deriveEndpoint(activeUrl, "/live.pick") : ""),
    [activeUrl]
  );

  const streamSrc = useMemo(() => {
    if (!activeUrl.trim()) return "";
    const sep = activeUrl.includes("?") ? "&" : "?";
    return `${activeUrl.trim()}${sep}_r=${retryToken}`;
  }, [activeUrl, retryToken]);

  const forceReconnect = useCallback(() => {
    setErrorMsg(null);
    setConnected(false);
    connectedAtRef.current = performance.now();
    setRetryToken((n) => n + 1);
  }, []);

  const handleConnect = useCallback(
    (e?: React.FormEvent) => {
      if (e) e.preventDefault();
      const trimmed = normalizeLiveUrl(urlInput);
      if (!isLocalHttpUrl(trimmed)) {
        setErrorMsg("仅允许连接本机 http://127.0.0.1 或 http://localhost 实时流");
        return;
      }
      saveLastLiveUrl(trimmed);
      setUrlInput(trimmed);
      setActiveUrl(trimmed);
      setShowUrlBar(false);
      setErrorMsg(null);
      setConnected(false);
      connectedAtRef.current = performance.now();
      setRetryToken((n) => n + 1);
      onUrlChange?.(trimmed);
    },
    [urlInput, onUrlChange]
  );

  // 主动心跳检测（每 1.5s 查 /live.meta）：
  // 1) CLI 退出/重启时立即感知并显示重连状态；
  // 2) CLI 重启恢复上线、或 <img> 静默断流（服务端 subscribers == 0）时自动刷新重连，彻底解决画面卡死！
  useEffect(() => {
    if (!resolvedMetaUrl || !isLocalHttpUrl(resolvedMetaUrl)) return;
    let cancelled = false;

    const checkHealth = async () => {
      try {
        const ctrl = new AbortController();
        const tid = window.setTimeout(() => ctrl.abort(), 1000);
        const resp = await fetch(resolvedMetaUrl, { cache: "no-store", signal: ctrl.signal });
        window.clearTimeout(tid);
        if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
        const data = (await resp.json()) as LiveMeta;
        if (cancelled) return;
        setMeta(data);

        // 情况 A：之前断开，现在服务恢复 → 立刻自动重连流
        if (wasDownRef.current) {
          wasDownRef.current = false;
          forceReconnect();
          return;
        }
        // 情况 B：服务在线，但 subscribers 为 0（说明 <img> 长连接已静默断开、画面卡在最后一帧）→ 自动重连
        const sinceConnect = performance.now() - connectedAtRef.current;
        if ((data.subscribers ?? 0) === 0 && sinceConnect > 2200) {
          forceReconnect();
        }
      } catch {
        if (cancelled) return;
        // 如果当前记住的是旧的随机端口且连不上，自动探测默认端口 18765；在线则自动切过去
        if (activeUrl !== DEFAULT_LIVE_URL) {
          try {
            const defMeta = deriveEndpoint(DEFAULT_LIVE_URL, "/live.meta");
            const r = await fetch(defMeta, { cache: "no-store" });
            if (r.ok && !cancelled) {
              saveLastLiveUrl(DEFAULT_LIVE_URL);
              setUrlInput(DEFAULT_LIVE_URL);
              setActiveUrl(DEFAULT_LIVE_URL);
              setErrorMsg(null);
              wasDownRef.current = false;
              connectedAtRef.current = performance.now();
              setRetryToken((n) => n + 1);
              onUrlChange?.(DEFAULT_LIVE_URL);
              return;
            }
          } catch {
            // default port also offline
          }
        }
        wasDownRef.current = true;
        setConnected(false);
        setMeta(null);
        setErrorMsg("等待 CLI 启动，自动重连中…");
      }
    };

    connectedAtRef.current = performance.now();
    void checkHealth();
    const timer = window.setInterval(() => {
      void checkHealth();
    }, 1500);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [resolvedMetaUrl, forceReconnect]);

  const getRenderBox = useCallback(() => {
    const img = imgRef.current;
    if (!img) return null;
    const rect = img.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;

    const nw = img.naturalWidth || rect.width;
    const nh = img.naturalHeight || rect.height;
    const imgRatio = nw / nh;
    const boxRatio = rect.width / rect.height;

    let renderW = rect.width;
    let renderH = rect.height;
    let offsetX = 0;
    let offsetY = 0;
    if (boxRatio > imgRatio) {
      renderH = rect.height;
      renderW = renderH * imgRatio;
      offsetX = (rect.width - renderW) / 2;
    } else {
      renderW = rect.width;
      renderH = renderW / imgRatio;
      offsetY = (rect.height - renderH) / 2;
    }
    return { rect, renderW, renderH, offsetX, offsetY };
  }, []);

  const computeNormalized = useCallback(
    (clientX: number, clientY: number) => {
      const box = getRenderBox();
      if (!box) return null;
      const { rect, renderW, renderH, offsetX, offsetY } = box;
      const relX = clientX - rect.left - offsetX;
      const relY = clientY - rect.top - offsetY;
      if (relX < 0 || relX > renderW || relY < 0 || relY > renderH) return null;

      return {
        nx: +(relX / renderW).toFixed(4),
        ny: +(relY / renderH).toFixed(4),
        localX: clientX - rect.left,
        localY: clientY - rect.top,
      };
    },
    [getRenderBox]
  );

  const buildHighlightFromElement = useCallback(
    (el: Record<string, unknown>, locked: boolean): HighlightOverlay | null => {
      const box = getRenderBox();
      if (!box) return null;
      const { renderW, renderH, offsetX, offsetY } = box;

      const fw = meta?.width || imgRef.current?.naturalWidth || 0;
      const fh = meta?.height || imgRef.current?.naturalHeight || 0;

      let nbx = typeof el.nbx === "number" ? el.nbx : NaN;
      let nby = typeof el.nby === "number" ? el.nby : NaN;
      let nbw = typeof el.nbw === "number" ? el.nbw : NaN;
      let nbh = typeof el.nbh === "number" ? el.nbh : NaN;

      if (Number.isNaN(nbx) || Number.isNaN(nbw)) {
        const bw = Number(el.bw ?? el.width ?? el.w ?? 0);
        const bh = Number(el.bh ?? el.height ?? el.h ?? 0);
        const bx =
          el.bx !== undefined
            ? Number(el.bx)
            : el.x !== undefined
              ? Number(el.x) - bw / 2
              : NaN;
        const by =
          el.by !== undefined
            ? Number(el.by)
            : el.y !== undefined
              ? Number(el.y) - bh / 2
              : NaN;
        if (fw > 0 && fh > 0 && bw > 0 && bh > 0 && !Number.isNaN(bx) && !Number.isNaN(by)) {
          nbx = bx / fw;
          nby = by / fh;
          nbw = bw / fw;
          nbh = bh / fh;
        }
      }

      if (
        Number.isNaN(nbx) ||
        Number.isNaN(nby) ||
        Number.isNaN(nbw) ||
        Number.isNaN(nbh) ||
        nbw <= 0 ||
        nbh <= 0
      ) {
        return null;
      }

      const clampedL = Math.max(0, Math.min(1, nbx));
      const clampedT = Math.max(0, Math.min(1, nby));
      const clampedR = Math.max(clampedL, Math.min(1, nbx + nbw));
      const clampedB = Math.max(clampedT, Math.min(1, nby + nbh));

      const selector = String(
        el.selector || [el.cname, el.member || el.name].filter(Boolean).join(".") || el.tag || "Node"
      );
      const wLabel = Math.round(Number(el.width ?? el.bw ?? 0));
      const hLabel = Math.round(Number(el.height ?? el.bh ?? 0));
      return {
        left: offsetX + clampedL * renderW,
        top: offsetY + clampedT * renderH,
        width: Math.max(6, (clampedR - clampedL) * renderW),
        height: Math.max(6, (clampedB - clampedT) * renderH),
        label: wLabel > 0 && hLabel > 0 ? `${selector} (${wLabel}×${hLabel})` : selector,
        locked,
      };
    },
    [getRenderBox, meta]
  );

  useEffect(() => {
    if (!picking) {
      hoverSeqRef.current++;
      setHighlight((prev) => (prev?.locked ? prev : null));
    }
  }, [picking]);

  useEffect(() => {
    return () => {
      if (lockTimerRef.current !== null) window.clearTimeout(lockTimerRef.current);
    };
  }, []);

  const pushRipple = useCallback((x: number, y: number, kind: "tap" | "drag") => {
    const id = Date.now() + Math.random();
    setRipples((prev) => [...prev.slice(-4), { id, x, y, kind }]);
    window.setTimeout(() => {
      setRipples((prev) => prev.filter((r) => r.id !== id));
    }, 450);
  }, []);

  const sendInput = useCallback(
    async (payload: Record<string, unknown>, label: string) => {
      if (!resolvedInputUrl || !isLocalHttpUrl(resolvedInputUrl)) return;
      setLastAction(label);
      try {
        await fetch(resolvedInputUrl, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(payload),
        });
      } catch (err) {
        setLastAction(`输入失败: ${err instanceof Error ? err.message : String(err)}`);
      }
    },
    [resolvedInputUrl]
  );

  const pickAtPoint = useCallback(
    async (nx: number, ny: number) => {
      const img = imgRef.current;
      const w = meta?.width || img?.naturalWidth || 0;
      const h = meta?.height || img?.naturalHeight || 0;
      const px = w > 0 ? Math.round(nx * w) : 0;
      const py = h > 0 ? Math.round(ny * h) : 0;

      const buildFallback = (): PickedElementDto => ({
        url: activeUrl,
        tag: "live-point",
        selector: w > 0 ? `@(${px}, ${py})` : `@(${(nx * 100).toFixed(1)}%, ${(ny * 100).toFixed(1)}%)`,
        text: `画面坐标 (${px}, ${py})`,
        width: w,
        height: h,
        html: JSON.stringify({ x: px, y: py, nx, ny, frameWidth: w, frameHeight: h }, null, 2),
        styles: {
          coord: `(${px}, ${py})`,
          normalized: `(${(nx * 100).toFixed(1)}%, ${(ny * 100).toFixed(1)}%)`,
        },
      });

      setLastAction(`拾取 (${px}, ${py})…`);
      if (!resolvedPickUrl || !isLocalHttpUrl(resolvedPickUrl)) {
        onPickElement?.(buildFallback());
        setPicking(false);
        return;
      }

      try {
        const ctrl = new AbortController();
        const tid = window.setTimeout(() => ctrl.abort(), 3000);
        const resp = await fetch(resolvedPickUrl, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ nx, ny, x: px, y: py, width: w, height: h }),
          signal: ctrl.signal,
        });
        window.clearTimeout(tid);
        if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
        const data = (await resp.json()) as Record<string, unknown>;
        const el = ((data.element as Record<string, unknown> | undefined) ?? data) as Record<
          string,
          unknown
        >;
        if (data.ok === false || (!el.selector && !el.name && !el.cname && !el.tag && !el.path)) {
          throw new Error("未命中节点");
        }
        const tag = String(el.tag || el.cname || el.type || "Node");
        const selector = String(
          el.selector ||
            [el.cname, el.member || el.name].filter(Boolean).join(".") ||
            el.path ||
            tag
        );
        const text = String(el.text || "");
        const ew = Number(el.width ?? el.w ?? 0) || 0;
        const eh = Number(el.height ?? el.h ?? 0) || 0;
        const styles: Record<string, string> = {};
        if (el.x !== undefined && el.y !== undefined) {
          styles.pos = `(${el.x}, ${el.y})`;
        } else {
          styles.pos = `(${px}, ${py})`;
        }
        if (el.z !== undefined || el.zOrder !== undefined) {
          styles.zOrder = String(el.z ?? el.zOrder);
        }
        if (el.member) styles.member = String(el.member);
        if (el.img) styles.img = String(el.img);
        if (el.path) styles.path = String(el.path);
        if (el.styles && typeof el.styles === "object") {
          for (const [k, v] of Object.entries(el.styles as Record<string, unknown>)) {
            if (v !== undefined && v !== null) styles[k] = String(v);
          }
        }
        if (el.meta && typeof el.meta === "object") {
          for (const [k, v] of Object.entries(el.meta as Record<string, unknown>)) {
            if (v !== undefined && v !== null) styles[k] = String(v);
          }
        }
        const picked: PickedElementDto = {
          url: activeUrl,
          tag,
          selector,
          text,
          width: Math.round(ew),
          height: Math.round(eh),
          html: typeof el.html === "string" ? el.html : JSON.stringify(el, null, 2),
          styles,
        };
        const lockedOverlay = buildHighlightFromElement(el, true);
        if (lockedOverlay) {
          setHighlight(lockedOverlay);
          if (lockTimerRef.current !== null) window.clearTimeout(lockTimerRef.current);
          lockTimerRef.current = window.setTimeout(() => {
            setHighlight((cur) => (cur?.locked ? null : cur));
          }, 1800);
        }
        setLastAction(`已拾取 ${selector}`);
        onPickElement?.(picked);
      } catch {
        setLastAction(`服务端未实现 /live.pick，已拾取坐标 (${px}, ${py})`);
        onPickElement?.(buildFallback());
      } finally {
        setPicking(false);
      }
    },
    [activeUrl, buildHighlightFromElement, meta, onPickElement, resolvedPickUrl]
  );

  const onPointerMove = (e: React.PointerEvent<HTMLImageElement>) => {
    if (!picking || !resolvedPickUrl || !isLocalHttpUrl(resolvedPickUrl)) return;
    const now = performance.now();
    if (hoverInFlightRef.current || now - lastHoverAtRef.current < 120) return;
    const pos = computeNormalized(e.clientX, e.clientY);
    if (!pos) {
      setHighlight((prev) => (prev?.locked ? prev : null));
      return;
    }
    lastHoverAtRef.current = now;
    hoverInFlightRef.current = true;
    const seq = ++hoverSeqRef.current;

    const img = imgRef.current;
    const w = meta?.width || img?.naturalWidth || 0;
    const h = meta?.height || img?.naturalHeight || 0;
    const px = w > 0 ? Math.round(pos.nx * w) : 0;
    const py = h > 0 ? Math.round(pos.ny * h) : 0;

    void fetch(resolvedPickUrl, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ nx: pos.nx, ny: pos.ny, x: px, y: py, width: w, height: h }),
    })
      .then((resp) => (resp.ok ? resp.json() : null))
      .then((data: Record<string, unknown> | null) => {
        if (!data || seq !== hoverSeqRef.current) return;
        const el = ((data.element as Record<string, unknown> | undefined) ?? data) as Record<
          string,
          unknown
        >;
        if (data.ok === false) {
          setHighlight((prev) => (prev?.locked ? prev : null));
          return;
        }
        const ov = buildHighlightFromElement(el, false);
        if (ov) setHighlight(ov);
      })
      .catch(() => {
        // 忽略悬停探测失败
      })
      .finally(() => {
        hoverInFlightRef.current = false;
      });
  };

  const onPointerLeave = () => {
    if (picking) {
      hoverSeqRef.current++;
      setHighlight((prev) => (prev?.locked ? prev : null));
    }
  };

  const onPointerDown = (e: React.PointerEvent<HTMLImageElement>) => {
    if (e.button !== 0) return;
    if (picking) {
      const pos = computeNormalized(e.clientX, e.clientY);
      if (!pos) return;
      e.preventDefault();
      pushRipple(pos.localX, pos.localY, "drag");
      void pickAtPoint(pos.nx, pos.ny);
      return;
    }
    if (!interactive) return;
    const pos = computeNormalized(e.clientX, e.clientY);
    if (!pos) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    dragStartRef.current = {
      ...pos,
      clientX: e.clientX,
      clientY: e.clientY,
      startedAt: performance.now(),
    };
  };

  const onPointerUp = (e: React.PointerEvent<HTMLImageElement>) => {
    if (!interactive || !dragStartRef.current) return;
    const start = dragStartRef.current;
    dragStartRef.current = null;
    const end = computeNormalized(e.clientX, e.clientY) ?? {
      nx: start.nx,
      ny: start.ny,
      localX: start.localX,
      localY: start.localY,
    };
    const dist = Math.hypot(e.clientX - start.clientX, e.clientY - start.clientY);
    const elapsed = Math.round(performance.now() - start.startedAt);

    if (dist < 8) {
      pushRipple(start.localX, start.localY, "tap");
      void sendInput(
        {
          kind: "tap",
          nx: start.nx,
          ny: start.ny,
          durationMs: Math.max(40, Math.min(2000, elapsed)),
        },
        `tap (${(start.nx * 100).toFixed(1)}%, ${(start.ny * 100).toFixed(1)}%)`
      );
    } else {
      pushRipple(end.localX, end.localY, "drag");
      void sendInput(
        {
          kind: "drag",
          nx: start.nx,
          ny: start.ny,
          nx2: end.nx,
          ny2: end.ny,
          durationMs: Math.max(100, Math.min(2000, elapsed)),
        },
        `drag (${(start.nx * 100).toFixed(0)}%,${(start.ny * 100).toFixed(0)}%)→(${(end.nx * 100).toFixed(0)}%,${(end.ny * 100).toFixed(0)}%)`
      );
    }
  };

  const portLabel = activeUrl.match(/:(\d+)/)?.[1] ?? "";

  return (
    <div className="flex h-full w-full flex-col">
      {/* 精简按钮栏：状态 + 仅观看/交互中 + 刷新 + 展开改地址 */}
      <div className="flex items-center justify-between gap-2 border-b border-[var(--border-subtle)] bg-[var(--bg-elevated)]/50 px-2.5 py-1.5">
        <div className="flex min-w-0 items-center gap-2 font-mono text-[11.5px] text-[var(--text-muted)]">
          <span
            className={`h-2 w-2 shrink-0 rounded-full ${
              connected ? "bg-emerald-400" : "bg-amber-400 animate-pulse"
            }`}
          />
          <span className="truncate text-[var(--text-secondary)]">
            {connected ? `:${portLabel}` : "重连中…"}
          </span>
          {meta && meta.width && meta.height ? (
            <span className="shrink-0 opacity-75">
              {meta.width}×{meta.height} · {meta.fps || 60}fps
            </span>
          ) : null}
        </div>

        <div className="flex shrink-0 items-center gap-1">
          {onPickElement && (
            <button
              type="button"
              onClick={() => {
                setPicking((v) => {
                  const next = !v;
                  if (next) setInteractive(false);
                  return next;
                });
              }}
              title={
                picking
                  ? "取消元素拾取"
                  : "拾取画面元素（调用 /live.pick 获取节点信息，未实现时自动拾取坐标）"
              }
              className={`flex items-center gap-1 rounded border px-2 py-1 text-xs font-medium transition ${
                picking
                  ? "border-sky-400/70 bg-sky-500/20 text-sky-300"
                  : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-secondary)] hover:bg-[var(--bg-hover)]"
              }`}
            >
              <Crosshair className="h-3.5 w-3.5" />
              <span>{picking ? "拾取中…" : "拾取元素"}</span>
            </button>
          )}

          <button
            type="button"
            onClick={() => {
              setInteractive((v) => {
                const next = !v;
                if (next) setPicking(false);
                return next;
              });
            }}
            title={interactive ? "点击切回仅观看模式" : "点击开启人机共享操作（可点/拖画面）"}
            className={`flex items-center gap-1 rounded border px-2 py-1 text-xs font-medium transition ${
              interactive
                ? "border-emerald-500/60 bg-emerald-500/20 text-emerald-300"
                : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-secondary)] hover:bg-[var(--bg-hover)]"
            }`}
          >
            {interactive ? <Hand className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
            <span>{interactive ? "交互中" : "仅观看"}</span>
          </button>

          <button
            type="button"
            onClick={forceReconnect}
            title="立即刷新画面流"
            className="rounded border border-[var(--border-subtle)] bg-[var(--bg-primary)] p-1 text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <RefreshCw className="h-3.5 w-3.5" />
          </button>

          <button
            type="button"
            onClick={() => setShowUrlBar((v) => !v)}
            title="修改流端口 / 地址"
            className={`rounded border p-1 transition ${
              showUrlBar
                ? "border-sky-400/60 bg-sky-500/15 text-sky-300"
                : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            }`}
          >
            <Link2 className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* 可选展开的地址栏（平时隐藏） */}
      {showUrlBar && (
        <form
          onSubmit={handleConnect}
          className="flex items-center gap-1.5 border-b border-[var(--border-subtle)] bg-[var(--bg-elevated)]/30 px-2.5 py-1.5"
        >
          <input
            type="text"
            value={urlInput}
            onChange={(e) => setUrlInput(e.target.value)}
            placeholder="端口号（如 18765）或 http://127.0.0.1:PORT/live.mjpeg"
            className="min-w-0 flex-1 rounded border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2 py-1 font-mono text-xs text-[var(--text-primary)] outline-none focus:border-sky-400"
          />
          <button
            type="submit"
            className="shrink-0 rounded border border-[var(--border-subtle)] bg-[var(--bg-hover)] px-2.5 py-1 text-xs text-[var(--text-primary)] transition hover:border-sky-400"
          >
            应用
          </button>
        </form>
      )}

      {/* 画面主容器（无内边距，横向/纵向撑满保持比例） */}
      <div
        className={`relative flex flex-1 min-h-0 items-center justify-center overflow-hidden bg-black ${
          picking
            ? "ring-2 ring-inset ring-sky-400/70"
            : interactive
              ? "ring-2 ring-inset ring-emerald-500/60"
              : ""
        }`}
      >
        {!streamSrc ? (
          <div className="flex flex-col items-center gap-2 px-4 text-center text-xs text-[var(--text-muted)]">
            <Radio className="h-6 w-6 opacity-60" />
            <span>等待实时画面流…</span>
          </div>
        ) : (
          <div className="relative flex h-full w-full items-center justify-center">
            <img
              ref={imgRef}
              key={streamSrc}
              src={streamSrc}
              alt="Live Preview"
              draggable={false}
              onLoad={() => {
                setConnected(true);
                setErrorMsg(null);
              }}
              onError={() => {
                setConnected(false);
                wasDownRef.current = true;
                setErrorMsg("画面流已断开，自动重连中…");
              }}
              onPointerDown={onPointerDown}
              onPointerMove={onPointerMove}
              onPointerLeave={onPointerLeave}
              onPointerUp={onPointerUp}
              className={`h-full w-full object-contain select-none ${
                picking || interactive ? "cursor-crosshair" : "cursor-default"
              }`}
            />

            {/* 拾取元素悬停 / 选中高亮框（对齐真实游戏节点包围盒） */}
            {highlight && (
              <div
                style={{
                  left: highlight.left,
                  top: highlight.top,
                  width: highlight.width,
                  height: highlight.height,
                }}
                className={`pointer-events-none absolute rounded-[3px] border-2 transition-[left,top,width,height] duration-75 ${
                  highlight.locked
                    ? "border-emerald-400 bg-emerald-400/20 shadow-[0_0_0_1px_rgba(16,185,129,0.5)]"
                    : "border-sky-400 bg-sky-400/15"
                }`}
              >
                <span
                  className={`absolute left-0 max-w-[260px] truncate rounded px-1.5 py-0.5 font-mono text-[10.5px] leading-tight shadow ${
                    highlight.top < 24 ? "top-1" : "-top-6"
                  } ${
                    highlight.locked
                      ? "border border-emerald-400/60 bg-slate-950/90 text-emerald-300"
                      : "border border-sky-400/60 bg-slate-950/90 text-sky-300"
                  }`}
                >
                  {highlight.label}
                </span>
              </div>
            )}

            {/* 点击/拖拽落点视觉反馈 */}
            {ripples.map((r) => (
              <span
                key={r.id}
                style={{ left: r.x, top: r.y }}
                className={`pointer-events-none absolute -translate-x-1/2 -translate-y-1/2 h-7 w-7 rounded-full border-2 animate-ping ${
                  r.kind === "tap" ? "border-emerald-400" : "border-sky-400"
                }`}
              />
            ))}

            {errorMsg && (
              <div className="absolute inset-0 flex flex-col items-center justify-center gap-2 bg-black/70 px-4 text-center text-xs text-amber-300">
                <AlertCircle className="h-5 w-5" />
                <span>{errorMsg}</span>
              </div>
            )}
          </div>
        )}
      </div>

      {/* 底部状态条 */}
      <div className="flex items-center justify-between gap-2 border-t border-[var(--border-subtle)] bg-[var(--bg-elevated)]/60 px-3 py-1 font-mono text-[11px] text-[var(--text-muted)]">
        <span className="flex items-center gap-1.5">
          <span
            className={`h-2 w-2 rounded-full ${
              connected ? "bg-emerald-400" : "bg-amber-400 animate-pulse"
            }`}
          />
          <span>
            {connected
              ? picking
                ? "LIVE · 拾取元素"
                : interactive
                  ? "LIVE · 人机共享"
                  : "LIVE · 仅观看"
              : "等待 CLI 重连…"}
          </span>
        </span>
        <span className="truncate text-[var(--text-secondary)]">
          {lastAction ||
            (picking
              ? "点击画面任意元素提取节点信息"
              : interactive
                ? "点击或拖拽画面直接操作"
                : "")}
        </span>
      </div>
    </div>
  );
};
