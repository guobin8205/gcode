import React, { lazy, useCallback, useEffect, useRef, useState } from "react";
import {
  abortTurn,
  actOnMemoryInbox,
  cancelRunTask,
  checkAppUpdate,
  cleanupRunWorktrees,
  closeAllEmbeddedWeb,
  closeEmbeddedWeb,
  compactContext,
  connectEventSocket,
  createNewSession,
  createProject,
  deleteAutomation,
  deleteModelProfile,
  deleteSession,
  duplicateSession,
  exitCoordinatorMode,
  exportSessionMarkdown,
  fetchAppState,
  fetchAutomations,
  fetchBrowserFrame,
  fetchGitChanges,
  fetchMemoryInbox,
  fetchQuotas,
  fetchRuns,
  fetchRunTaskDiff,
  fetchRunTaskLog,
  forkTurn,
  type GitChangesResp,
  type MemoryInboxItemDto,
  mergeRunTask,
  type PickedElementDto,
  openSession,
  pickWorkspaceFolder,
  pinSession,
  removeProject,
  renameSession,
  revealInExplorer,
  runAutomationNow,
  saveAutomation,
  saveModelProfile,
  sendDesktopNotification,
  sendPrompt,
  setWorkspaceTrust,
  steerRunTask,
  submitApproval,
  submitQuestion,
  switchModel,
  switchPermissionMode,
  switchReasoningEffort,
  switchToNoProject,
  switchWorkspace,
  toggleAutomation,
  toggleExtension,
  undoLastTurn,
} from "./api";
import { TitleMenuBar } from "./components/TitleMenuBar";
import { Sidebar } from "./components/Sidebar";
import { TopBar } from "./components/TopBar";
import { OrchestrationStatusStrip, WorkerDetailView } from "./components/OrchestrationPanel";
import { MessageList } from "./components/MessageList";
import { Composer } from "./components/Composer";
import type { MediaPreviewItem, MediaPreviewTab } from "./components/MediaPreviewPanel";
import { PanelBoundary } from "./components/ErrorBoundary";
import { StatusBar } from "./components/StatusBar";
import { QuickOpenModal, type QuickOpenAction } from "./components/QuickOpenModal";
import type { SettingsTab } from "./components/SettingsModal";
import type {
  AppStateSnapshot,
  AutomationTaskDto,
  QuotaItemDto,
  RunRecordDto,
  RunTaskDto,
  ServerNotification,
  UiPreferences,
} from "./types";

const ChangesPanel = lazy(() =>
  import("./components/ChangesPanel").then((module) => ({ default: module.ChangesPanel }))
);
const AutomationsPanel = lazy(() =>
  import("./components/AutomationsPanel").then((module) => ({ default: module.AutomationsPanel }))
);
const MediaPreviewPanel = lazy(() =>
  import("./components/MediaPreviewPanel").then((module) => ({ default: module.MediaPreviewPanel }))
);
const MemoryInboxPanel = lazy(() =>
  import("./components/MemoryInboxPanel").then((module) => ({ default: module.MemoryInboxPanel }))
);
const SettingsModal = lazy(() =>
  import("./components/SettingsModal").then((module) => ({ default: module.SettingsModal }))
);

function detectRecommendedScale(): number {
  if (typeof window === "undefined") return 100;
  // 高分屏（如 2K/4K 逻辑像素宽 >= 2000）默认自动放大至 110%，提升舒适度
  if (window.screen.width >= 2200) return 110;
  return 100;
}

const DEFAULT_PREFS: UiPreferences = {
  theme: "obsidian",
  uiScale: detectRecommendedScale(),
  fontSize: 15,
  codeFontSize: 14,
  contentWidth: "standard",
  sendOnEnter: true,
  defaultExpandTools: false,
  defaultExpandThinking: false,
};

const ALL_THEME_CLASSES = [
  "dark",
  "light",
  "theme-obsidian",
  "theme-midnight",
  "theme-graphite",
  "theme-forest",
  "theme-light",
  "theme-warm",
];

const PREFS_STORAGE_KEY = "gcode_desktop_prefs_v2";
const PREVIEW_WIDTH_STORAGE_KEY = "gcode_preview_width_v1";

function loadPreviewWidth(): number {
  try {
    const raw = localStorage.getItem(PREVIEW_WIDTH_STORAGE_KEY);
    if (raw) {
      const n = Number(raw);
      if (Number.isFinite(n) && n >= 320 && n <= 2400) return Math.round(n);
    }
  } catch {
    // ignore
  }
  if (typeof window !== "undefined") {
    return Math.max(560, Math.min(760, Math.round(window.innerWidth * 0.48)));
  }
  return 640;
}

function loadPrefs(): UiPreferences {
  try {
    const raw = localStorage.getItem(PREFS_STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw);
      if (parsed.theme === "dark") parsed.theme = "obsidian";
      return { ...DEFAULT_PREFS, ...parsed };
    }
  } catch {
    // ignore
  }
  return DEFAULT_PREFS;
}

export default function App() {
  const [state, setState] = useState<AppStateSnapshot | null>(null);
  const [connected, setConnected] = useState(false);
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [sidebarWidth, setSidebarWidth] = useState(248);
  const [changesOpen, setChangesOpen] = useState(false);
  const [previewBySession, setPreviewBySession] = useState<
    Record<string, { tabs: MediaPreviewTab[]; activeId: string | null }>
  >({});
  const [agentBrowserFrame, setAgentBrowserFrame] = useState<{
    data: string;
    width: number;
    height: number;
  } | null>(null);
  const [mediaPreviewWidth, setMediaPreviewWidth] = useState<number>(loadPreviewWidth);

  const handleResizePreviewWidth = useCallback((next: number) => {
    const rounded = Math.round(next);
    setMediaPreviewWidth(rounded);
    try {
      localStorage.setItem(PREVIEW_WIDTH_STORAGE_KEY, String(rounded));
    } catch {
      // ignore
    }
  }, []);
  const [inboxOpen, setInboxOpen] = useState(false);
  const [inboxItems, setInboxItems] = useState<MemoryInboxItemDto[]>([]);
  const [inboxLoading, setInboxLoading] = useState(false);
  const [inboxBusyId, setInboxBusyId] = useState<string | null>(null);
  const [gitChanges, setGitChanges] = useState<GitChangesResp | null>(null);
  const [changesLoading, setChangesLoading] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsVisited, setSettingsVisited] = useState(false);
  const [settingsTab, setSettingsTab] = useState<SettingsTab>("general");
  const [automationsOpen, setAutomationsOpen] = useState(false);
  const [quickOpen, setQuickOpen] = useState(false);
  const [composerDraft, setComposerDraft] = useState<{
    id: number;
    text: string;
    mode?: "append" | "replace";
  } | null>(null);
  const [pickedElements, setPickedElements] = useState<PickedElementDto[]>([]);
  const [automations, setAutomations] = useState<AutomationTaskDto[]>([]);
  const [runs, setRuns] = useState<RunRecordDto[]>([]);
  const [activeWorker, setActiveWorker] = useState<{
    runId: string;
    taskId: string;
  } | null>(null);
  const [taskLog, setTaskLog] = useState("");
  const [taskLogLoading, setTaskLogLoading] = useState(false);
  const [diffTaskTarget, setDiffTaskTarget] = useState<{
    runId: string;
    taskId: string;
    label: string;
  } | null>(null);
  const selectedOrchRef = useRef<{ runId: string | null; taskId: string | null }>({
    runId: null,
    taskId: null,
  });
  const [quotas, setQuotas] = useState<QuotaItemDto[]>([]);
  const [quotasLoading, setQuotasLoading] = useState(false);
  const [quotaPopoverOpen, setQuotaPopoverOpen] = useState(false);
  const [availableUpdateVersion, setAvailableUpdateVersion] = useState<string | null>(null);
  const [prefs, setPrefs] = useState<UiPreferences>(loadPrefs);
  const [toast, setToast] = useState<string | null>(null);
  const [trustUpdating, setTrustUpdating] = useState(false);

  const [streamingText, setStreamingText] = useState("");
  const [streamingReasoning, setStreamingReasoning] = useState("");
  const [activeTool, setActiveTool] = useState<{ toolName: string; action: string } | null>(
    null
  );
  const [pendingMessages, setPendingMessages] = useState<
    Array<{ id: number; text: string; images?: import("./types").ImageAttachment[] }>
  >([]);
  const draggingRef = useRef(false);
  const currentSessionIdRef = useRef<string>("");
  const currentPreviewKeyRef = useRef<string>("__default__");
  const snapshotRequest = useRef(0);
  const appliedSnapshot = useRef(0);
  const streamRevision = useRef(0);
  const streamBatch = useRef({ text: "", reasoning: "", frame: null as number | null });

  const clearStreamBatch = useCallback(() => {
    const batch = streamBatch.current;
    if (batch.frame !== null) window.cancelAnimationFrame(batch.frame);
    streamBatch.current = { text: "", reasoning: "", frame: null };
  }, []);

  useEffect(() => {
    if (settingsOpen) setSettingsVisited(true);
  }, [settingsOpen]);

  // 启动 8 秒后后台静默检查一次 GitHub Releases 更新（失败静默不打扰）
  useEffect(() => {
    const timer = window.setTimeout(() => {
      void checkAppUpdate()
        .then((res) => {
          if (res.has_update && res.latest_version) {
            setAvailableUpdateVersion(res.latest_version);
          }
        })
        .catch(() => {});
    }, 8000);
    return () => window.clearTimeout(timer);
  }, []);

  const showToast = useCallback((msg: string) => {
    setToast(msg);
    window.setTimeout(() => {
      setToast((cur) => (cur === msg ? null : cur));
    }, 3000);
  }, []);

  // 主题、全局等比 rem 缩放与字号 CSS 变量实时同步（Tauri 与浏览器完全同一套逻辑，确保标题栏/侧边栏/图标全部同步缩放）
  useEffect(() => {
    const html = document.documentElement;
    html.classList.remove(...ALL_THEME_CLASSES);
    html.classList.add(`theme-${prefs.theme}`);
    if (prefs.theme === "light" || prefs.theme === "warm") {
      html.classList.add("light");
    } else {
      html.classList.add("dark");
    }

    const scaleFactor = prefs.uiScale / 100;
    html.style.setProperty("--root-font-size", `${(16 * scaleFactor).toFixed(2)}px`);
    html.style.setProperty(
      "--chat-font-size",
      `${(prefs.fontSize * scaleFactor).toFixed(2)}px`
    );
    html.style.setProperty(
      "--code-font-size",
      `${(prefs.codeFontSize * scaleFactor).toFixed(2)}px`
    );
    try {
      localStorage.setItem(PREFS_STORAGE_KEY, JSON.stringify(prefs));
    } catch {
      // ignore
    }
  }, [prefs]);

  // 桌面级原生交互：禁用浏览器默认右键菜单（保留输入框内右键），并绑定全局快捷键
  useEffect(() => {
    const onContextMenu = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (target && (target.tagName === "TEXTAREA" || target.tagName === "INPUT")) {
        return;
      }
      e.preventDefault();
    };
    const onKeyDown = (e: KeyboardEvent) => {
      const mod = e.ctrlKey || e.metaKey;
      if (mod && e.key.toLowerCase() === "b") {
        e.preventDefault();
        setSidebarOpen((v) => !v);
      } else if (mod && e.key === "\\") {
        e.preventDefault();
        setChangesOpen((v) => !v);
      } else if (mod && e.key === ",") {
        e.preventDefault();
        setSettingsTab("general");
        setSettingsOpen((v) => !v);
      } else if (mod && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setQuickOpen((v) => !v);
      } else if (mod && e.key.toLowerCase() === "n") {
        e.preventDefault();
        void createNewSession().then(refreshState);
      } else if (mod && (e.key === "=" || e.key === "+")) {
        e.preventDefault();
        setPrefs((prev) => {
          const next = Math.min(175, prev.uiScale + 10);
          showToast(`界面缩放: ${next}%`);
          return { ...prev, uiScale: next };
        });
      } else if (mod && e.key === "-") {
        e.preventDefault();
        setPrefs((prev) => {
          const next = Math.max(80, prev.uiScale - 10);
          showToast(`界面缩放: ${next}%`);
          return { ...prev, uiScale: next };
        });
      } else if (mod && e.key === "0") {
        e.preventDefault();
        setPrefs((prev) => {
          showToast("界面缩放已重置为 100%");
          return { ...prev, uiScale: 100 };
        });
      } else if (e.key === "Escape" && quickOpen) {
        setQuickOpen(false);
      } else if (e.key === "Escape" && settingsOpen) {
        setSettingsOpen(false);
      }
    };
    window.addEventListener("contextmenu", onContextMenu);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("contextmenu", onContextMenu);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [settingsOpen, quickOpen]);

  // 侧边栏拖拽调宽
  useEffect(() => {
    const onMove = (e: MouseEvent) => {
      if (!draggingRef.current) return;
      setSidebarWidth(Math.min(380, Math.max(200, e.clientX)));
    };
    const onUp = () => {
      draggingRef.current = false;
      document.body.style.cursor = "";
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
    return () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
  }, []);

  const refreshGitChanges = useCallback(async () => {
    setChangesLoading(true);
    try {
      const res = await fetchGitChanges();
      setGitChanges(res);
    } catch {
      // ignore
    } finally {
      setChangesLoading(false);
    }
  }, []);

  const refreshRuns = useCallback(async () => {
    try {
      const list = await fetchRuns();
      setRuns(list);
    } catch {
      // ignore
    }
  }, []);

  useEffect(() => {
    if (state?.workspace) {
      setActiveWorker(null);
      selectedOrchRef.current = { runId: null, taskId: null };
      setTaskLog("");
      setDiffTaskTarget(null);
      void refreshRuns();
    }
  }, [state?.workspace, refreshRuns]);

  const refreshTaskLog = useCallback(async (runId: string, taskId: string) => {
    setTaskLogLoading(true);
    try {
      const log = await fetchRunTaskLog(runId, taskId);
      setTaskLog(log);
    } catch {
      // ignore
    } finally {
      setTaskLogLoading(false);
    }
  }, []);

  const handleSelectOrchTask = useCallback(
    (runId: string, taskId: string) => {
      setAutomationsOpen(false);
      setActiveWorker({ runId, taskId });
      selectedOrchRef.current = { runId, taskId };
      void refreshTaskLog(runId, taskId);
    },
    [refreshTaskLog]
  );

  const handleBackToCoordinator = useCallback(() => {
    setActiveWorker(null);
    selectedOrchRef.current = { runId: null, taskId: null };
  }, []);

  const handleOpenTaskDiff = useCallback(
    async (runId: string, task: RunTaskDto) => {
      setInboxOpen(false);
      setChangesOpen(true);
      setDiffTaskTarget({
        runId,
        taskId: task.id,
        label: `Worker ${task.id} (${task.backend})`,
      });
      setChangesLoading(true);
      try {
        const res = await fetchRunTaskDiff(runId, task.id);
        setGitChanges(res);
      } catch (e) {
        showToast(`加载 Worker Diff 失败：${e instanceof Error ? e.message : String(e)}`);
      } finally {
        setChangesLoading(false);
      }
    },
    [showToast]
  );

  const prevAutomationStatusRef = useRef<Map<string, string | null>>(new Map());

  const refreshAutomations = useCallback(async () => {
    try {
      const list = await fetchAutomations();
      const prevMap = prevAutomationStatusRef.current;
      if (prevMap.size > 0) {
        for (const task of list) {
          const prevStatus = prevMap.get(task.id);
          if (prevStatus === "running" && task.last_status === "success") {
            void sendDesktopNotification(
              `gcode 定时任务已完成 · ${task.name}`,
              task.recent_runs?.[0]?.summary?.slice(0, 100) || "点击回到 gcode 查看结果"
            );
          } else if (prevStatus === "running" && task.last_status === "failed") {
            void sendDesktopNotification(
              `gcode 定时任务失败 · ${task.name}`,
              task.recent_runs?.[0]?.error?.slice(0, 100) || "请打开定时任务面板查看详情"
            );
          }
        }
      }
      const nextMap = new Map<string, string | null>();
      for (const task of list) {
        nextMap.set(task.id, task.last_status ?? null);
      }
      prevAutomationStatusRef.current = nextMap;
      setAutomations(list);
    } catch {
      // ignore
    }
  }, []);

  const refreshQuotas = useCallback(async (force = false) => {
    setQuotasLoading(true);
    try {
      const items = await fetchQuotas(force);
      setQuotas(items);
    } catch {
      // ignore
    } finally {
      setQuotasLoading(false);
    }
  }, []);

  const refreshSnapshot = useCallback(async (known?: { workspace: string; sessionId: string }) => {
    const request = ++snapshotRequest.current;
    const revision = streamRevision.current;
    try {
      const snap = await fetchAppState(known);
      if (request <= appliedSnapshot.current) return;
      appliedSnapshot.current = request;
      const switched = currentSessionIdRef.current !== snap.current_session_id;
      currentSessionIdRef.current = snap.current_session_id;
      setState((prev) => {
        if (snap.events_included !== false) return snap;
        if (prev?.workspace === snap.workspace && prev.current_session_id === snap.current_session_id) {
          return { ...snap, events: prev.events };
        }
        return prev;
      });
      if (switched || revision === streamRevision.current) {
        clearStreamBatch();
        setStreamingText(snap.streaming_text || "");
        setStreamingReasoning(snap.streaming_reasoning || "");
      }
      setActiveTool(
        snap.active_tool
          ? { toolName: snap.active_tool.tool_name, action: snap.active_tool.action }
          : null
      );
      if (switched) {
        setPendingMessages([]);
      }
      void refreshGitChanges();
    } catch {
      // 等待 WebSocket 重连后刷新
    }
  }, [clearStreamBatch, refreshGitChanges]);

  const refreshState = useCallback(() => refreshSnapshot(), [refreshSnapshot]);

  const updateWorkspaceTrust = async (workspace: string, trusted: boolean, automationId?: string) => {
    if (trustUpdating) return;
    if (trusted && !window.confirm(
      `信任此项目？授权后可加载项目配置的钩子、MCP、验证命令和模型提供商，定时任务可免审批执行命令和写入文件。\n\n${workspace}`
    )) return;

    setTrustUpdating(true);
    try {
      const result = await setWorkspaceTrust(workspace, trusted, automationId);
      if (!result.ok) throw new Error("服务器未确认保存");
      appliedSnapshot.current = snapshotRequest.current;
      setState((prev) =>
        prev?.workspace === workspace ? { ...prev, project_trusted: trusted } : prev
      );
      showToast(trusted
        ? "已信任项目，会在当前任务结束后加载项目配置。"
        : "已撤销项目的信任，会在当前任务结束后重新加载项目配置。");
      void refreshState();
      void refreshAutomations();
    } catch (error) {
      showToast(`保存项目的信任状态失败：${String(error)}`);
    } finally {
      setTrustUpdating(false);
    }
  };

  useEffect(() => {
    const resetStream = () => {
      streamRevision.current++;
      clearStreamBatch();
      setStreamingText("");
      setStreamingReasoning("");
    };
    void refreshState();
    void refreshRuns();
    const quotaTimer = window.setInterval(() => {
      void refreshQuotas(false);
    }, 120_000);
    const disconnect = connectEventSocket(
      (notif: ServerNotification) => {
        if (notif.type === "automations_updated") {
          void refreshAutomations();
          void refreshState();
          return;
        }
        if (notif.type === "runs_updated") {
          void refreshRuns();
          return;
        }
        if (notif.type === "worker_output") {
          const cur = selectedOrchRef.current;
          if (cur.runId === notif.run_id && cur.taskId === notif.task_id) {
            setTaskLog((prev) => (prev ? `${prev}\n${notif.line}` : notif.line));
          }
          return;
        }
        if (notif.type === "worker_alert") {
          showToast(`${notif.title}: ${notif.message.slice(0, 80)}`);
          void sendDesktopNotification(
            `gcode · ${notif.title}`,
            notif.message.slice(0, 120)
          );
          void refreshRuns();
          return;
        }
        if (notif.type === "browser_open") {
          setChangesOpen(false);
          setInboxOpen(false);
          const pkey = currentPreviewKeyRef.current;
          setPreviewBySession((prev) => {
            const cur = prev[pkey] ?? { tabs: [], activeId: null };
            const existing = cur.tabs.find((t) => t.id === notif.tab_id);
            const nextTab: MediaPreviewTab = {
              id: notif.tab_id,
              kind: "web",
              src: notif.url,
              label: notif.label || "H5 预览调试",
            };
            const tabs = existing
              ? cur.tabs.map((t) => (t.id === notif.tab_id ? nextTab : t))
              : [...cur.tabs, nextTab];
            return {
              ...prev,
              [pkey]: { tabs, activeId: notif.tab_id },
            };
          });
          void fetchBrowserFrame().then((f) => {
            if (f.data && f.width && f.height) {
              setAgentBrowserFrame({ data: f.data, width: f.width, height: f.height });
            }
          });
          return;
        }
        if (notif.type === "browser_frame") {
          setAgentBrowserFrame({
            data: notif.data,
            width: notif.width,
            height: notif.height,
          });
          return;
        }
        const notifSid = "session_id" in notif ? notif.session_id : undefined;
        const isOtherSession =
          Boolean(notifSid) &&
          Boolean(currentSessionIdRef.current) &&
          notifSid !== currentSessionIdRef.current;

        if (isOtherSession) {
          if (notif.type === "approval_required") {
            showToast("有后台会话等待工具权限确认");
            void sendDesktopNotification(
              "gcode · 需要权限确认",
              `后台会话请求执行 ${notif.tool_name}`
            );
            void refreshState();
          } else if (notif.type === "question_required") {
            showToast("有后台会话等待你回答问题");
            void sendDesktopNotification(
              "gcode · 等待你的回复",
              notif.question.slice(0, 100)
            );
            void refreshState();
          } else if (
            notif.type === "task_finished" ||
            (notif.type === "event_appended" && notif.event.kind.type === "turn_started")
          ) {
            if (notif.type === "task_finished") {
              void sendDesktopNotification(
                "gcode · 后台任务已完成",
                "点击回到 gcode 查看执行结果"
              );
            }
            void refreshState();
          } else if (notif.type === "status_message") {
            showToast(notif.message);
          }
          return;
        }

        switch (notif.type) {
          case "task_finished":
            resetStream();
            setActiveTool(null);
            if (!document.hasFocus()) {
              void sendDesktopNotification("gcode · 任务已完成", "回到 gcode 查看最新回复");
            }
            if (notif.workspace && notif.session_id && currentSessionIdRef.current === notif.session_id) {
              void refreshSnapshot({ workspace: notif.workspace, sessionId: notif.session_id });
            } else {
              void refreshState();
            }
            void refreshQuotas(false);
            break;
          case "stream_delta": {
            if (!notif.reasoning_delta && !notif.text_delta) break;
            streamRevision.current++;
            const batch = streamBatch.current;
            batch.reasoning += notif.reasoning_delta ?? "";
            batch.text += notif.text_delta ?? "";
            batch.frame ??= window.requestAnimationFrame(() => {
              streamBatch.current = { text: "", reasoning: "", frame: null };
              if (batch.reasoning) setStreamingReasoning((prev) => prev + batch.reasoning);
              if (batch.text) setStreamingText((prev) => prev + batch.text);
            });
            break;
          }
          case "tool_started":
            setActiveTool({ toolName: notif.tool_name, action: notif.action });
            break;
          case "approval_required":
            if (!document.hasFocus()) {
              void sendDesktopNotification(
                "gcode · 需要权限确认",
                `当前会话请求执行 ${notif.tool_name}`
              );
            }
            setState((prev) =>
              prev
                ? {
                    ...prev,
                    pending_approval: {
                      call_id: notif.call_id,
                      tool_name: notif.tool_name,
                      summary: notif.summary,
                    },
                  }
                : prev
            );
            break;
          case "question_required":
            if (!document.hasFocus()) {
              void sendDesktopNotification(
                "gcode · 等待你的回复",
                notif.question.slice(0, 100)
              );
            }
            setState((prev) =>
              prev
                ? {
                    ...prev,
                    pending_question: {
                      call_id: notif.call_id,
                      question: notif.question,
                      options: notif.options,
                    },
                  }
                : prev
            );
            break;
          case "status_message":
            showToast(notif.message);
            if (
              notif.message.includes("/memory review") ||
              notif.message.includes("/reflect")
            ) {
              void refreshState();
            }
            break;
          case "model_switched":
            setState((prev) => (prev ? { ...prev, model_id: notif.model_id } : prev));
            void refreshState();
            void refreshQuotas(false);
            break;
          case "session_rebuilt":
            resetStream();
            setActiveTool(null);
            setPendingMessages([]);
            setState((prev) => (prev ? { ...prev, events: notif.events } : prev));
            void refreshState();
            break;
          case "event_appended": {
            const ev = notif.event;
            if (ev.kind.type === "turn_started") {
              setPendingMessages((prev) => (prev.length > 0 ? prev.slice(1) : prev));
            } else if (ev.kind.type === "assistant_message") {
              resetStream();
            } else if (ev.kind.type === "tool_result") {
              setActiveTool(null);
            } else if (ev.kind.type === "turn_finished") {
              resetStream();
              setActiveTool(null);
            }
            setState((prev) =>
              prev && (prev.events.at(-1)?.seq ?? -1) < ev.seq
                ? {
                    ...prev,
                    events: [...prev.events, ev],
                    last_usage:
                      ev.kind.type === "assistant_message" &&
                      (ev.kind.usage.prompt_tokens > 0 ||
                        ev.kind.usage.completion_tokens > 0)
                        ? ev.kind.usage
                        : prev.last_usage,
                  }
                : prev
            );
            break;
          }
        }
      },
      (isConn) => {
        setConnected(isConn);
        if (isConn) {
          void refreshState();
          void refreshAutomations();
          void refreshQuotas(false);
        }
      }
    );
    return () => {
      appliedSnapshot.current = snapshotRequest.current;
      clearStreamBatch();
      window.clearInterval(quotaTimer);
      disconnect();
    };
  }, [clearStreamBatch, refreshSnapshot, refreshState, refreshAutomations, refreshQuotas, showToast]);

  const currentPreviewKey = state?.current_session_id || "__default__";
  currentPreviewKeyRef.current = currentPreviewKey;
  const currentPreviewState = previewBySession[currentPreviewKey] ?? {
    tabs: [],
    activeId: null,
  };
  const activePreviewTab =
    currentPreviewState.tabs.find((t) => t.id === currentPreviewState.activeId) ??
    currentPreviewState.tabs[0] ??
    null;

  const openPreviewTab = useCallback(
    (item: MediaPreviewItem) => {
      setChangesOpen(false);
      setInboxOpen(false);
      setPreviewBySession((prev) => {
        const cur = prev[currentPreviewKey] ?? { tabs: [], activeId: null };
        const existing = cur.tabs.find((t) => {
          if (t.kind !== item.kind) return false;
          if (item.kind === "live" && !item.src) return true;
          return t.src === item.src;
        });
        if (existing) {
          const updatedTabs = cur.tabs.map((t) =>
            t.id === existing.id
              ? {
                  ...t,
                  startLine: item.startLine ?? t.startLine,
                  endLine: item.endLine ?? t.endLine,
                  label: item.label || t.label,
                }
              : t
          );
          return {
            ...prev,
            [currentPreviewKey]: { tabs: updatedTabs, activeId: existing.id },
          };
        }
        const id = `tab_${Date.now()}_${Math.random().toString(36).slice(2, 7)}`;
        const nextTab: MediaPreviewTab = { ...item, id };
        return {
          ...prev,
          [currentPreviewKey]: {
            tabs: [...cur.tabs, nextTab],
            activeId: id,
          },
        };
      });
    },
    [currentPreviewKey]
  );

  const selectPreviewTab = useCallback(
    (id: string) => {
      setPreviewBySession((prev) => {
        const cur = prev[currentPreviewKey];
        if (!cur) return prev;
        return { ...prev, [currentPreviewKey]: { ...cur, activeId: id } };
      });
    },
    [currentPreviewKey]
  );

  const closePreviewTab = useCallback(
    (id: string) => {
      void closeEmbeddedWeb(id);
      setPreviewBySession((prev) => {
        const cur = prev[currentPreviewKey];
        if (!cur) return prev;
        const idx = cur.tabs.findIndex((t) => t.id === id);
        if (idx < 0) return prev;
        const nextTabs = cur.tabs.filter((t) => t.id !== id);
        let nextActive = cur.activeId;
        if (cur.activeId === id) {
          nextActive = nextTabs[Math.min(idx, nextTabs.length - 1)]?.id ?? null;
        }
        return {
          ...prev,
          [currentPreviewKey]: { tabs: nextTabs, activeId: nextActive },
        };
      });
    },
    [currentPreviewKey]
  );

  const updatePreviewTab = useCallback(
    (id: string, patch: Partial<MediaPreviewItem>) => {
      setPreviewBySession((prev) => {
        const cur = prev[currentPreviewKey];
        if (!cur) return prev;
        return {
          ...prev,
          [currentPreviewKey]: {
            ...cur,
            tabs: cur.tabs.map((t) => (t.id === id ? { ...t, ...patch } : t)),
          },
        };
      });
    },
    [currentPreviewKey]
  );

  const closeAllPreviewTabs = useCallback(() => {
    void closeAllEmbeddedWeb();
    setPreviewBySession((prev) => ({
      ...prev,
      [currentPreviewKey]: { tabs: [], activeId: null },
    }));
  }, [currentPreviewKey]);

  const openMemoryInboxPanel = useCallback(async () => {
    setChangesOpen(false);
    setInboxOpen(true);
    setInboxLoading(true);
    try {
      const items = await fetchMemoryInbox();
      setInboxItems(items);
    } catch (e) {
      showToast(`加载待审记忆失败: ${String(e)}`);
    } finally {
      setInboxLoading(false);
    }
  }, [showToast]);

  const handleInboxAction = useCallback(
    async (action: "accept" | "drop", target: string) => {
      setInboxBusyId(target);
      try {
        const res = await actOnMemoryInbox(action, target);
        setInboxItems(res.items);
        setState((prev) => (prev ? { ...prev, inbox_count: res.items.length } : prev));
        showToast(
          action === "accept"
            ? `已采纳 ${res.affected} 条记忆`
            : `已丢弃 ${res.affected} 条待审记忆`
        );
      } catch (e) {
        showToast(`处理待审记忆失败: ${String(e)}`);
      } finally {
        setInboxBusyId(null);
      }
    },
    [showToast]
  );

  const handleSend = async (
    prompt: string,
    interrupt = false,
    images?: import("./types").ImageAttachment[]
  ) => {
    const trimmed = prompt.trim();
    const display = trimmed || (images && images.length > 0 ? "请查看附带的图片。" : "");
    const optimisticId = Date.now() + Math.random();
    if (display && !trimmed.startsWith("/handoff")) {
      setPendingMessages((prev) => [...prev, { id: optimisticId, text: display, images }]);
    }
    try {
      setState((prev) => (prev ? { ...prev, is_running: true } : prev));
      await sendPrompt(prompt, interrupt, images);
    } catch (e) {
      setPendingMessages((prev) => prev.filter((m) => m.id !== optimisticId));
      setState((prev) => (prev ? { ...prev, is_running: false } : prev));
      showToast(`发送失败: ${String(e)}`);
    }
  };

  if (!state) {
    return (
      <div className="flex h-screen w-screen flex-col items-center justify-center bg-[var(--bg-primary)] text-[var(--text-secondary)] select-none">
        <div className="flex h-9 w-9 items-center justify-center rounded-lg bg-[var(--text-primary)] text-sm font-bold text-[var(--bg-primary)]">
          G
        </div>
        <div className="mt-3 text-xs font-medium text-[var(--text-primary)]">
          正在启动 gcode 引擎…
        </div>
      </div>
    );
  }

  const currentSessionMeta = state.sessions.find(
    (s) => s.session_id === state.current_session_id
  );
  const currentSessionTitle =
    currentSessionMeta?.title || currentSessionMeta?.preview || "新对话";

  return (
    <div className="flex h-screen w-screen flex-col overflow-hidden border border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-primary)]">
      {/* 顶部全局菜单栏（文件/编辑/视图/会话 + 最小化/最大化/关闭） */}
      <TitleMenuBar
        onNewSession={() => {
          void createNewSession(state.workspace).then(refreshState);
        }}
        onOpenFolder={() => {
          void pickWorkspaceFolder().then((picked) => {
            if (picked) void switchWorkspace(picked).then(refreshState);
          });
        }}
        onOpenSettings={(tab = "general") => {
          setSettingsTab(tab);
          setSettingsOpen(true);
        }}
        onUndo={() => {
          void undoLastTurn();
        }}
        onCompact={() => {
          void compactContext();
        }}
        onToggleSidebar={() => setSidebarOpen((v) => !v)}
        onToggleChanges={() => {
          setChangesOpen((v) => {
            const next = !v;
            if (next) void refreshGitChanges();
            return next;
          });
        }}
        onZoomIn={() => {
          setPrefs((prev) => {
            const next = Math.min(175, prev.uiScale + 10);
            showToast(`界面缩放: ${next}%`);
            return { ...prev, uiScale: next };
          });
        }}
        onZoomOut={() => {
          setPrefs((prev) => {
            const next = Math.max(80, prev.uiScale - 10);
            showToast(`界面缩放: ${next}%`);
            return { ...prev, uiScale: next };
          });
        }}
        onZoomReset={() => {
          setPrefs((prev) => {
            showToast("界面缩放已重置为 100%");
            return { ...prev, uiScale: 100 };
          });
        }}
        onCopyTranscript={() => {
          void exportSessionMarkdown(state.workspace, state.current_session_id).then(
            ({ markdown }) => {
              if (markdown) {
                void navigator.clipboard.writeText(markdown);
                showToast("已复制完整对话 (Markdown) 到剪贴板");
              } else {
                showToast("当前会话暂无对话内容");
              }
            }
          );
        }}
        onCopySessionId={() => {
          void navigator.clipboard.writeText(state.current_session_id);
          showToast(`已复制会话 ID: ${state.current_session_id}`);
        }}
      />

      {/* 下方主工作区：左侧栏 + 右侧内容页 */}
      <div className="flex flex-1 min-h-0 overflow-hidden">
      {sidebarOpen && (
        <>
          <Sidebar
            width={sidebarWidth}
            workspace={state.workspace}
            workspaceName={state.workspace_name}
            sessions={state.sessions}
            projects={state.projects || []}
            recentThreads={state.recent_threads || []}
            runningSessions={state.running_sessions || []}
            currentSessionId={state.current_session_id}
            toolCount={
              (state.skills?.length || 0) +
              state.tools.filter((t) => !t.is_builtin).length
            }
            automationsCount={automations.length}
            automationsRunningCount={
              automations.filter((t) => t.last_status === "running").length
            }
            automationsOpen={automationsOpen}
            automations={automations}
            runs={runs}
            activeWorker={activeWorker}
            onSelectWorker={handleSelectOrchTask}
            onOpenAutomations={() => {
              setActiveWorker(null);
              setAutomationsOpen(true);
              void refreshAutomations();
            }}
            onNewSession={(ws) => {
              setActiveWorker(null);
              setAutomationsOpen(false);
              setPendingMessages([]);
              void createNewSession(ws).then(refreshState);
            }}
            onOpenSession={(ws, sid) => {
              setActiveWorker(null);
              setAutomationsOpen(false);
              setPendingMessages([]);
              void openSession(ws, sid).then(refreshState);
            }}
            onSwitchWorkspace={(path) => {
              setActiveWorker(null);
              setAutomationsOpen(false);
              setPendingMessages([]);
              void switchWorkspace(path).then(refreshState);
            }}
            onRemoveProject={(path) => {
              void removeProject(path).then(refreshState);
            }}
            onRenameSession={(ws, sid, title) => {
              void renameSession(ws, sid, title).then(() => {
                void refreshState();
                showToast(title ? `已重命名为：${title}` : "已恢复默认标题");
              });
            }}
            onPinSession={(ws, sid, pinned) => {
              void pinSession(ws, sid, pinned).then(() => {
                void refreshState();
                showToast(pinned ? "已置顶会话" : "已取消置顶");
              });
            }}
            onDuplicateSession={(ws, sid) => {
              void duplicateSession(ws, sid).then(refreshState);
            }}
            onCopySessionMarkdown={(ws, sid) => {
              void exportSessionMarkdown(ws, sid).then(({ markdown }) => {
                if (markdown) {
                  void navigator.clipboard.writeText(markdown);
                  showToast("已复制完整对话 (Markdown) 到剪贴板");
                } else {
                  showToast("当前会话暂无对话内容");
                }
              });
            }}
            onCopySessionId={(sid) => {
              void navigator.clipboard.writeText(sid);
              showToast(`已复制会话 ID: ${sid}`);
            }}
            onRevealPath={(path, selectFile) => {
              void revealInExplorer(path, selectFile);
            }}
            onDeleteSession={(ws, sid) => {
              void deleteSession(ws, sid).then(() => {
                void refreshState();
                showToast("已删除会话");
              });
            }}
            onOpenSettings={(tab = "general") => {
              setSettingsTab(tab);
              setSettingsOpen(true);
            }}
          />
          {/* 可拖拽侧边栏宽度分隔条 */}
          <div
            onMouseDown={() => {
              draggingRef.current = true;
              document.body.style.cursor = "col-resize";
            }}
            onDoubleClick={() => setSidebarWidth(248)}
            title="拖拽调整侧边栏宽度，双击复位"
            className="w-[3px] -ml-[1px] cursor-col-resize bg-transparent transition hover:bg-[var(--border-strong)]"
          />
        </>
      )}

      {automationsOpen ? (
        <PanelBoundary onClose={() => setAutomationsOpen(false)}>
          <AutomationsPanel
            tasks={automations}
            currentWorkspace={state.workspace}
            projects={state.projects || []}
            trustUpdating={trustUpdating}
            onReviewTrust={(task) => void updateWorkspaceTrust(task.workspace, true, task.id)}
            onSave={async (payload) => {
              try {
                await saveAutomation(payload);
                await refreshAutomations();
                showToast(payload.id ? "已更新定时任务" : "已创建定时任务");
              } catch (e) {
                showToast(`保存失败: ${String(e)}`);
              }
            }}
            onToggle={async (id, enabled) => {
              try {
                await toggleAutomation(id, enabled);
                await refreshAutomations();
                showToast(enabled ? "已启用定时任务" : "已暂停定时任务");
              } catch (e) {
                showToast(`操作失败: ${String(e)}`);
              }
            }}
            onDelete={async (id) => {
              try {
                await deleteAutomation(id);
                await refreshAutomations();
                showToast("已删除定时任务");
              } catch (e) {
                showToast(`删除失败: ${String(e)}`);
              }
            }}
            onRunNow={async (id) => {
              try {
                await runAutomationNow(id);
                await refreshAutomations();
                await refreshState();
                showToast("任务已在后台启动");
              } catch (e) {
                showToast(`启动失败: ${String(e)}`);
              }
            }}
            onOpenSession={(ws, sid) => {
              setAutomationsOpen(false);
              setPendingMessages([]);
              void openSession(ws, sid).then(refreshState);
            }}
            onClose={() => setAutomationsOpen(false)}
          />
        </PanelBoundary>
      ) : (
      <div className="flex flex-1 flex-col min-w-0">
        <TopBar
          sidebarOpen={sidebarOpen}
          onToggleSidebar={() => setSidebarOpen((v) => !v)}
          changesOpen={changesOpen}
          changedCount={gitChanges?.files.length || 0}
          liveOpen={!changesOpen && !inboxOpen && activePreviewTab?.kind === "live"}
          onToggleLive={() => {
            if (!changesOpen && !inboxOpen && activePreviewTab?.kind === "live") {
              closePreviewTab(activePreviewTab.id);
            } else {
              openPreviewTab({
                kind: "live",
                src: "",
                label: "Live 实时预览",
              });
            }
          }}
          onToggleChanges={() => {
            setChangesOpen((v) => {
              const next = !v;
              if (next) {
                setInboxOpen(false);
                setDiffTaskTarget(null);
                void refreshGitChanges();
              }
              return next;
            });
          }}
          onRevealWorkspace={() => {
            void revealInExplorer(state.workspace, false);
          }}
          workspaceName={state.workspace_name}
          projectTrusted={state.is_no_project ? undefined : state.project_trusted}
          trustUpdating={trustUpdating}
          onToggleWorkspaceTrust={() => void updateWorkspaceTrust(state.workspace, !state.project_trusted)}
          sessionTitle={currentSessionTitle}
        />

        {(() => {
          const activeRun = activeWorker
            ? runs.find((r) => r.run_id === activeWorker.runId) || null
            : null;
          const activeTask =
            activeRun && activeWorker
              ? activeRun.tasks.find((t) => t.id === activeWorker.taskId) || null
              : null;

          if (activeRun && activeTask) {
            return (
              <WorkerDetailView
                run={activeRun}
                task={activeTask}
                log={taskLog}
                logLoading={taskLogLoading}
                onBackToCoordinator={handleBackToCoordinator}
                onSelectTask={handleSelectOrchTask}
                onRefreshLog={(runId, taskId) => void refreshTaskLog(runId, taskId)}
                onSteerTask={async (runId, taskId, message) => {
                  try {
                    await steerRunTask(runId, taskId, message);
                    showToast(`已向 Worker ${taskId} 发送指令`);
                    void refreshRuns();
                  } catch (e) {
                    showToast(`发送失败：${e instanceof Error ? e.message : String(e)}`);
                  }
                }}
                onCancelTask={async (runId, taskId) => {
                  try {
                    await cancelRunTask(runId, taskId);
                    showToast(`已中止 Worker ${taskId}`);
                    void refreshRuns();
                  } catch (e) {
                    showToast(`中止失败：${e instanceof Error ? e.message : String(e)}`);
                  }
                }}
                onMergeTask={async (runId, taskId) => {
                  try {
                    const res = await mergeRunTask(runId, taskId);
                    showToast(res.message || `已合并 Worker ${taskId} 分支`);
                    void refreshRuns();
                    void refreshGitChanges();
                  } catch (e) {
                    showToast(`合并失败：${e instanceof Error ? e.message : String(e)}`);
                  }
                }}
                onOpenTaskDiff={(runId, task) => void handleOpenTaskDiff(runId, task)}
                onCleanupRun={async (runId) => {
                  try {
                    const res = await cleanupRunWorktrees(runId);
                    showToast(`已清理 ${res.cleaned} 个临时 worktree`);
                    void refreshRuns();
                  } catch (e) {
                    showToast(`清理失败：${e instanceof Error ? e.message : String(e)}`);
                  }
                }}
              />
            );
          }

          const currentSessionRuns = runs.filter(
            (r) => r.coordinator_session_id === state.current_session_id
          );
          return (
            <>
              {state.coordinator_backend && (
                <div className="flex items-center justify-between gap-2 border-b border-indigo-500/30 bg-indigo-500/10 px-3.5 py-1.5 text-xs text-indigo-200">
                  <span className="flex items-center gap-2 min-w-0">
                    <span className="rounded bg-indigo-500/25 px-1.5 py-0.5 font-mono text-[11px] font-semibold text-indigo-200">
                      主控 · {state.coordinator_backend}
                    </span>
                    <span className="truncate opacity-90">
                      当前由强模型主控直接接管主对话并指挥所有子 Worker（子任务决策自动内部消化）
                    </span>
                  </span>
                  <div className="flex shrink-0 items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => {
                        setSettingsTab("orchestration");
                        setSettingsOpen(true);
                      }}
                      className="rounded border border-indigo-400/30 px-2 py-0.5 text-[11px] hover:bg-indigo-500/20"
                    >
                      编排设置
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        void exitCoordinatorMode().then(() => {
                          showToast("已退出外置主控模式");
                          void refreshState();
                        });
                      }}
                      className="rounded border border-indigo-400/30 px-2 py-0.5 text-[11px] hover:bg-indigo-500/20"
                    >
                      退出主控
                    </button>
                  </div>
                </div>
              )}
              {currentSessionRuns.length > 0 && (
                <OrchestrationStatusStrip
                  runs={currentSessionRuns}
                  onOpenWorker={handleSelectOrchTask}
                />
              )}

              <MessageList
                events={state.events}
                streamingText={streamingText}
                streamingReasoning={streamingReasoning}
                activeTool={activeTool}
                isRunning={state.is_running}
                prefs={prefs}
                workspace={state.workspace}
                workspaceName={state.workspace_name}
                pendingMessages={pendingMessages}
                isNoProject={Boolean(state.is_no_project)}
                projects={state.projects || []}
                onSwitchWorkspace={(path) => {
                  void switchWorkspace(path).then(refreshState);
                }}
                onSwitchToNoProject={() => {
                  void switchToNoProject().then(refreshState);
                }}
                onCreateProject={(parentDir, name) => {
                  void createProject(parentDir, name).then(refreshState);
                }}
                onPickWorkspaceFolder={() => {
                  void pickWorkspaceFolder().then((picked) => {
                    if (picked) void switchWorkspace(picked).then(refreshState);
                  });
                }}
                onForkTurn={(turnId) => {
                  void forkTurn(turnId);
                }}
                onOpenMediaPreview={(item) => {
                  openPreviewTab(item);
                }}
              />

              <Composer
                isRunning={state.is_running}
                queuedCount={state.queued_count}
                pendingApproval={state.pending_approval}
                pendingQuestion={state.pending_question}
                contentWidth={prefs.contentWidth}
                sendOnEnter={prefs.sendOnEnter}
                modelId={state.model_id}
                currentProfile={state.current_profile}
                profileItems={
                  state.profile_items && state.profile_items.length > 0
                    ? state.profile_items
                    : state.available_profiles.map((name) => ({ name, model_id: "" }))
                }
                permissionMode={state.permission_mode}
                reasoningEffort={state.reasoning_effort || "auto"}
                skills={state.skills || []}
                externalDraft={composerDraft}
                pickedElements={pickedElements}
                onRemovePickedElement={(idx) =>
                  setPickedElements((prev) => prev.filter((_, i) => i !== idx))
                }
                onClearPickedElements={() => setPickedElements([])}
                onSwitchModel={(p, m) => {
                  void switchModel(p, m).then(refreshState);
                }}
                onSwitchMode={(m) => {
                  void switchPermissionMode(m).then(refreshState);
                }}
                onSwitchReasoning={(effort) => {
                  void switchReasoningEffort(effort).then(refreshState);
                }}
                onSend={(p, interrupt, images) => {
                  void handleSend(p, interrupt, images);
                }}
                onAbort={() => {
                  void abortTurn();
                }}
                onApprove={(callId, decision) => {
                  setState((prev) => (prev ? { ...prev, pending_approval: null } : prev));
                  void submitApproval(callId, decision);
                }}
                onAnswerQuestion={(callId, choice) => {
                  setState((prev) => (prev ? { ...prev, pending_question: null } : prev));
                  void submitQuestion(callId, choice);
                }}
              />
            </>
          );
        })()}
      </div>
      )}

      {inboxOpen && (
        <PanelBoundary onClose={() => setInboxOpen(false)}>
          <MemoryInboxPanel
            items={inboxItems}
            loading={inboxLoading}
            busyId={inboxBusyId}
            onAccept={(target) => void handleInboxAction("accept", target)}
            onDrop={(target) => void handleInboxAction("drop", target)}
            onClose={() => setInboxOpen(false)}
          />
        </PanelBoundary>
      )}

      {activePreviewTab && !changesOpen && !inboxOpen && (
        <PanelBoundary onClose={closeAllPreviewTabs}>
          <MediaPreviewPanel
            tabs={currentPreviewState.tabs}
            activeTabId={activePreviewTab.id}
            width={mediaPreviewWidth}
            agentBrowserFrame={agentBrowserFrame}
            suspended={settingsOpen || automationsOpen || quotaPopoverOpen || quickOpen}
            onSelectTab={selectPreviewTab}
            onCloseTab={closePreviewTab}
            onOpenTab={openPreviewTab}
            onUpdateTab={updatePreviewTab}
            onResizeWidth={handleResizePreviewWidth}
            onRevealPath={(p) => {
              void revealInExplorer(p, true);
            }}
            onPickElement={(el) => {
              setPickedElements((prev) => [...prev, el]);
              showToast(`已拾取 <${el.tag}> 元素卡片（同时已复制）`);
            }}
            onCloseAll={closeAllPreviewTabs}
          />
        </PanelBoundary>
      )}

      {changesOpen && !inboxOpen && (
        <PanelBoundary onClose={() => setChangesOpen(false)}>
          <ChangesPanel
            changes={gitChanges}
            loading={changesLoading}
            targetLabel={diffTaskTarget?.label || null}
            onResetTarget={
              diffTaskTarget
                ? () => {
                    setDiffTaskTarget(null);
                    void refreshGitChanges();
                  }
                : undefined
            }
            onRefresh={() => {
              if (diffTaskTarget) {
                setChangesLoading(true);
                void fetchRunTaskDiff(diffTaskTarget.runId, diffTaskTarget.taskId)
                  .then(setGitChanges)
                  .finally(() => setChangesLoading(false));
              } else {
                void refreshGitChanges();
              }
            }}
            onClose={() => {
              setDiffTaskTarget(null);
              setChangesOpen(false);
            }}
            onSendFeedback={(feedback) => {
              if (diffTaskTarget) {
                void steerRunTask(diffTaskTarget.runId, diffTaskTarget.taskId, feedback)
                  .then(() => {
                    showToast(`已将 Diff 批注直接打回给 ${diffTaskTarget.label}`);
                    void refreshRuns();
                  })
                  .catch((e) => {
                    showToast(`打回失败：${e instanceof Error ? e.message : String(e)}`);
                  });
              } else {
                void handleSend(feedback, false);
                showToast("已将 Diff 批注发送给当前会话");
              }
            }}
          />
        </PanelBoundary>
      )}
      </div>

      {/* 底部全局状态栏（承载上下文 200k 用量、分支/变更数、缩放比例） */}
      <StatusBar
        connected={connected}
        workspace={state.workspace}
        branch={gitChanges?.is_git_repo ? gitChanges.branch : undefined}
        changedCount={gitChanges?.files.length || 0}
        contextWindow={state.context_window}
        lastUsage={state.last_usage}
        currentProfile={state.current_profile}
        quotas={quotas}
        quotasLoading={quotasLoading}
        uiScale={prefs.uiScale}
        isRunning={state.is_running}
        inboxCount={state.inbox_count || 0}
        reflectDueCount={state.reflect_due_count || 0}
        availableUpdateVersion={availableUpdateVersion}
        onRefreshQuotas={(force) => void refreshQuotas(Boolean(force))}
        onQuotaOpenChange={setQuotaPopoverOpen}
        onToggleChanges={() => {
          setChangesOpen((v) => {
            const next = !v;
            if (next) void refreshGitChanges();
            return next;
          });
        }}
        onCompact={() => {
          void compactContext();
        }}
        onReviewInbox={() => {
          void openMemoryInboxPanel();
        }}
        onRunReflect={() => {
          void sendPrompt("/reflect");
        }}
        onOpenAppearance={() => {
          setSettingsTab("general");
          setSettingsOpen(true);
        }}
      />

      <QuickOpenModal
        open={quickOpen}
        projects={state.projects || []}
        recentThreads={state.recent_threads || []}
        skills={state.skills || []}
        automations={automations}
        onClose={() => setQuickOpen(false)}
        onSelect={(action: QuickOpenAction) => {
          switch (action.type) {
            case "open_session":
              setAutomationsOpen(false);
              setPendingMessages([]);
              void openSession(action.workspace, action.sessionId).then(refreshState);
              break;
            case "switch_workspace":
              setAutomationsOpen(false);
              setPendingMessages([]);
              void switchWorkspace(action.path).then(refreshState);
              break;
            case "insert_skill":
              setAutomationsOpen(false);
              setComposerDraft({
                id: Date.now(),
                text: `/${action.name} `,
                mode: "replace",
              });
              break;
            case "open_automations":
              setAutomationsOpen(true);
              void refreshAutomations();
              break;
            case "new_session":
              setAutomationsOpen(false);
              setPendingMessages([]);
              void createNewSession().then(refreshState);
              break;
            case "toggle_changes":
              setChangesOpen((v) => !v);
              void refreshGitChanges();
              break;
            case "open_inbox":
              void openMemoryInboxPanel();
              break;
            case "open_settings":
              setSettingsTab("general");
              setSettingsOpen(true);
              break;
            case "compact":
              void compactContext().then(refreshState);
              break;
          }
        }}
      />

      {toast && (
        <div className="fixed right-5 bottom-20 z-40 max-w-md rounded-lg border border-[var(--border-strong)] bg-[var(--bg-elevated)] px-3.5 py-2 text-xs text-[var(--text-primary)] shadow-2xl">
          {toast}
        </div>
      )}

      {(settingsOpen || settingsVisited) && (
        <PanelBoundary onClose={() => {
          setSettingsOpen(false);
          setSettingsVisited(false);
        }}>
          <SettingsModal
            open={settingsOpen}
            initialTab={settingsTab}
            state={state}
            prefs={prefs}
            onClose={() => setSettingsOpen(false)}
            onUpdatePrefs={(patch) => setPrefs((prev) => ({ ...prev, ...patch }))}
            onSwitchModel={(p, m) => {
              void switchModel(p, m).then(refreshState);
            }}
            onSwitchMode={(m) => {
              void switchPermissionMode(m).then(refreshState);
            }}
            onSaveProfile={async (payload) => {
              await saveModelProfile(payload);
              await refreshState();
              showToast(`已保存模型配置：${payload.name}`);
            }}
            onDeleteProfile={async (name) => {
              await deleteModelProfile(name);
              await refreshState();
              showToast(`已删除模型配置：${name}`);
            }}
            onToggleExtension={async (kind, name, enabled) => {
              await toggleExtension(kind, name, enabled);
              await refreshState();
              showToast(
                `${enabled ? "已启用" : "已禁用"}${kind === "skill" ? "技能" : "扩展工具"}：${name}`
              );
            }}
          />
        </PanelBoundary>
      )}
    </div>
  );
}
