import type {
  AppStateSnapshot,
  AutomationTaskDto,
  ImageAttachment,
  OrchestrationConfigDto,
  QuotaItemDto,
  RunRecordDto,
  ServerNotification,
} from "./types";

let resolvedBaseUrl: string | null = null;
let accessToken: string | undefined;

function authHeaders(): Record<string, string> {
  return accessToken ? { Authorization: `Bearer ${accessToken}` } : {};
}

export function isTauriEnv(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/**
 * 解析 gcode-server 地址：
 * - 在 Tauri 桌面容器内通过 IPC 获取内嵌服务地址和访问令牌；
 * - 在浏览器开发模式下默认直连 http://127.0.0.1:18420。
 */
export async function getApiBaseUrl(): Promise<string> {
  if (resolvedBaseUrl) return resolvedBaseUrl;

  if (isTauriEnv()) {
    const { invoke } = await import("@tauri-apps/api/core");
    const { url, token } = await invoke<{ url: string; token: string }>("get_server_connection");
    accessToken = token;
    resolvedBaseUrl = url;
    return url;
  }

  accessToken = import.meta.env.DEV
    ? import.meta.env.VITE_GCODE_SERVER_TOKEN as string | undefined
    : undefined;
  resolvedBaseUrl =
    (import.meta.env.VITE_GCODE_SERVER as string | undefined) ||
    "http://127.0.0.1:18420";
  return resolvedBaseUrl;
}

/** 弹出系统原生文件夹选择对话框（仅在 Tauri 桌面环境中生效）。 */
export async function pickWorkspaceFolder(): Promise<string | null> {
  if (!isTauriEnv()) return null;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    return await invoke<string | null>("pick_workspace_folder");
  } catch {
    return null;
  }
}

/** 发送系统原生桌面通知（Windows Toast / 浏览器 Notification 回退）。 */
export async function sendDesktopNotification(title: string, body: string): Promise<void> {
  if (!title.trim() && !body.trim()) return;
  if (isTauriEnv()) {
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      await invoke("send_desktop_notification", { title, body });
    } catch {
      // 忽略通知发送失败，不影响主流程
    }
    return;
  }
  if (typeof Notification !== "undefined" && Notification.permission === "granted") {
    try {
      new Notification(title, { body });
    } catch {
      // ignore
    }
  }
}

export async function windowMinimize(): Promise<void> {
  if (!isTauriEnv()) return;
  const { getCurrentWindow } = await import("@tauri-apps/api/window");
  await getCurrentWindow().minimize();
}

export async function windowToggleMaximize(): Promise<void> {
  if (!isTauriEnv()) return;
  const { getCurrentWindow } = await import("@tauri-apps/api/window");
  await getCurrentWindow().toggleMaximize();
}

export async function windowClose(): Promise<void> {
  if (!isTauriEnv()) return;
  const { getCurrentWindow } = await import("@tauri-apps/api/window");
  await getCurrentWindow().close();
}

/** 调用 Tauri WebView2 原生硬件级缩放（等同 Chrome/VS Code 真缩放，所有 px/rem/图标一并清晰放大）。 */
export async function setWebviewZoom(scaleFactor: number): Promise<void> {
  if (!isTauriEnv()) return;
  try {
    const { getCurrentWebview } = await import("@tauri-apps/api/webview");
    await getCurrentWebview().setZoom(scaleFactor);
  } catch {
    // 忽略低版本或权限不支持情况
  }
}

async function postJson<T = unknown>(path: string, body?: unknown): Promise<T> {
  const base = await getApiBaseUrl();
  const res = await fetch(`${base}${path}`, {
    method: "POST",
    headers: { ...authHeaders(), "Content-Type": "application/json" },
    body: body ? JSON.stringify(body) : "{}",
  });
  if (!res.ok) {
    const text = await res.text();
    throw new Error(text || `HTTP ${res.status}`);
  }
  return res.json();
}

export async function fetchAppState(known?: { workspace: string; sessionId: string }): Promise<AppStateSnapshot> {
  const base = await getApiBaseUrl();
  const url = new URL("/api/state", base);
  if (known) {
    url.searchParams.set("known_workspace", known.workspace);
    url.searchParams.set("known_session", known.sessionId);
  }
  const res = await fetch(url, { headers: authHeaders() });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.json();
}

export async function fetchQuotas(force = false): Promise<QuotaItemDto[]> {
  const base = await getApiBaseUrl();
  const url = force ? `${base}/api/quota?force=true` : `${base}/api/quota`;
  const res = await fetch(url, { headers: authHeaders() });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  const data = (await res.json()) as { items?: QuotaItemDto[] };
  return data.items || [];
}

export function getCachedApiBaseUrl(): string {
  return (
    resolvedBaseUrl ||
    (import.meta.env.VITE_GCODE_SERVER as string | undefined) ||
    "http://127.0.0.1:18420"
  );
}

/** 将本地或工作区相对媒体路径转为 gcode-server `/api/media` URL（支持图片预览与视频 Range 拖动）。 */
export function buildMediaUrl(path: string, workspace?: string): string {
  const base = getCachedApiBaseUrl();
  const params = new URLSearchParams({ path });
  if (accessToken) params.set("access_token", accessToken);
  if (workspace) params.set("workspace", workspace);
  return `${base}/api/media?${params.toString()}`;
}

export interface FilePreviewDto {
  path: string;
  name: string;
  ext: string;
  content: string;
  truncated: boolean;
  line_count: number;
}

export async function fetchFilePreview(
  path: string,
  workspace?: string
): Promise<FilePreviewDto> {
  const base = await getApiBaseUrl();
  const params = new URLSearchParams({ path });
  if (workspace) params.set("workspace", workspace);
  const res = await fetch(`${base}/api/file?${params.toString()}`, { headers: authHeaders() });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error(data.error || `HTTP ${res.status}`);
  }
  return data as FilePreviewDto;
}

export interface MemoryInboxItemDto {
  id: string;
  scope: string;
  text: string;
  hits: number;
}

export async function fetchMemoryInbox(): Promise<MemoryInboxItemDto[]> {
  const base = await getApiBaseUrl();
  const res = await fetch(`${base}/api/memory/inbox`, { headers: authHeaders() });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  const data = (await res.json()) as { items?: MemoryInboxItemDto[] };
  return data.items || [];
}

export const actOnMemoryInbox = (
  action: "accept" | "drop",
  target: string
) =>
  postJson<{ ok: boolean; affected: number; items: MemoryInboxItemDto[] }>(
    "/api/memory/inbox/action",
    { action, target }
  );

export const uploadImageAttachment = (
  data_base64: string,
  mime_type: string
) => postJson<ImageAttachment>("/api/attachments", { data_base64, mime_type });

export const sendPrompt = (
  prompt: string,
  interrupt = false,
  images?: ImageAttachment[]
) =>
  postJson<{ turn_id: number }>("/api/prompt", {
    prompt,
    interrupt,
    ...(images && images.length > 0 ? { images } : {}),
  });

export const abortTurn = () => postJson("/api/abort");

export const submitApproval = (
  call_id: string,
  decision: "allow_once" | "allow_session" | "deny"
) => postJson("/api/approval", { call_id, decision });

export const submitQuestion = (call_id: string, choice: string | null) =>
  postJson("/api/question", { call_id, choice });

export const switchModel = (profile: string, model_id?: string) =>
  postJson("/api/settings/model", model_id ? { profile, model_id } : { profile });

export const switchPermissionMode = (mode: string) =>
  postJson("/api/settings/mode", { mode });

export const switchReasoningEffort = (effort: string) =>
  postJson("/api/settings/reasoning", { effort });

export interface SaveProfilePayload {
  name: string;
  old_name?: string;
  model_id?: string;
  models?: string[];
  base_url: string;
  api_key?: string;
  api_key_env?: string;
  protocol?: string;
  set_default?: boolean;
  switch_now?: boolean;
}

export const saveModelProfile = (payload: SaveProfilePayload) =>
  postJson("/api/settings/profiles", payload);

export const deleteModelProfile = (name: string) =>
  postJson("/api/settings/profiles/delete", { name });

export const switchWorkspace = (path: string) =>
  postJson("/api/workspace", { path });

export const setWorkspaceTrust = (workspace: string, trusted: boolean, automationId?: string) =>
  postJson<{ ok: true }>("/api/workspace/trust", { workspace, trusted, automation_id: automationId });

export const switchToNoProject = () => postJson("/api/workspace/no_project");

export const createProject = (parent_dir: string, name: string) =>
  postJson("/api/projects/create", { parent_dir, name });

export const removeProject = (path: string) =>
  postJson("/api/projects/remove", { path });

export const createNewSession = (workspace?: string, no_project = false) =>
  postJson("/api/sessions/new", {
    ...(workspace ? { workspace } : {}),
    ...(no_project ? { no_project: true } : {}),
  });

export const switchSession = (session_id: string) =>
  postJson("/api/sessions/switch", { session_id });

export const openSession = (workspace: string, session_id: string) =>
  postJson("/api/sessions/open", { workspace, session_id });

export const renameSession = (workspace: string, session_id: string, title: string) =>
  postJson("/api/sessions/rename", { workspace, session_id, title });

export const pinSession = (workspace: string, session_id: string, pinned: boolean) =>
  postJson("/api/sessions/pin", { workspace, session_id, pinned });

export const duplicateSession = (workspace: string, session_id: string) =>
  postJson("/api/sessions/duplicate", { workspace, session_id });

export const deleteSession = (workspace: string, session_id: string) =>
  postJson("/api/sessions/delete", { workspace, session_id });

export const exportSessionMarkdown = (workspace: string, session_id: string) =>
  postJson<{ markdown: string }>("/api/sessions/export", { workspace, session_id });

export const revealInExplorer = (path: string, select_file = false) =>
  postJson("/api/reveal", { path, select_file });

export const openExternalUrl = (url: string) =>
  postJson("/api/open_url", { url });

export interface EmbeddedWebRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export async function showEmbeddedWeb(
  tabId: string,
  url: string,
  rect: EmbeddedWebRect
): Promise<void> {
  if (!isTauriEnv()) return;
  const { invoke } = await import("@tauri-apps/api/core");
  await invoke("show_embedded_web", {
    tabId,
    url,
    x: rect.x,
    y: rect.y,
    width: rect.width,
    height: rect.height,
  });
}

export async function resizeEmbeddedWeb(
  tabId: string,
  rect: EmbeddedWebRect
): Promise<void> {
  if (!isTauriEnv()) return;
  const { invoke } = await import("@tauri-apps/api/core");
  await invoke("resize_embedded_web", {
    tabId,
    x: rect.x,
    y: rect.y,
    width: rect.width,
    height: rect.height,
  });
}

export async function reloadEmbeddedWeb(
  tabId: string,
  url: string
): Promise<void> {
  if (!isTauriEnv()) return;
  const { invoke } = await import("@tauri-apps/api/core");
  await invoke("reload_embedded_web", { tabId, url });
}

export async function hideEmbeddedWeb(): Promise<void> {
  if (!isTauriEnv()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("hide_embedded_web");
  } catch {
    // ignore
  }
}

export async function closeEmbeddedWeb(tabId: string): Promise<void> {
  if (!isTauriEnv()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("close_embedded_web", { tabId });
  } catch {
    // ignore
  }
}

export async function closeAllEmbeddedWeb(): Promise<void> {
  if (!isTauriEnv()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("close_all_embedded_web");
  } catch {
    // ignore
  }
}

export async function extractEmbeddedWebReader(
  tabId: string
): Promise<WebPreviewDto> {
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<WebPreviewDto>("extract_embedded_web_reader", { tabId });
}

export interface WebPreviewDto {
  url: string;
  title: string;
  markdown: string;
  truncated: boolean;
}

export interface PickedElementDto {
  url: string;
  tag: string;
  selector: string;
  text: string;
  html: string;
  width: number;
  height: number;
  styles: Record<string, string>;
}

export interface PollWebPickResp {
  status: "waiting" | "picked" | "cancelled";
  element?: PickedElementDto;
}

export async function setEmbeddedWebPicker(tabId: string, enabled: boolean): Promise<void> {
  if (!isTauriEnv()) return;
  const { invoke } = await import("@tauri-apps/api/core");
  await invoke("set_embedded_web_picker", { tabId, enabled });
}

export async function pollEmbeddedWebPick(tabId: string): Promise<PollWebPickResp> {
  if (!isTauriEnv()) return { status: "waiting" };
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<PollWebPickResp>("poll_embedded_web_pick", { tabId });
}

export async function fetchWebPreview(url: string): Promise<WebPreviewDto> {
  const base = await getApiBaseUrl();
  const params = new URLSearchParams({ url });
  const res = await fetch(`${base}/api/web_preview?${params.toString()}`, { headers: authHeaders() });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error(data.error || `HTTP ${res.status}`);
  }
  return data as WebPreviewDto;
}

export interface GitChangeItem {
  status: string;
  path: string;
}

export interface GitChangesResp {
  is_git_repo: boolean;
  branch: string;
  files: GitChangeItem[];
  diff: string;
}

export async function fetchGitChanges(): Promise<GitChangesResp> {
  const base = await getApiBaseUrl();
  const res = await fetch(`${base}/api/git/changes`, { headers: authHeaders() });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.json();
}

export const undoLastTurn = () => postJson("/api/turns/undo");

export const forkTurn = (target_turn_id: number) =>
  postJson("/api/turns/fork", { target_turn_id });

export const compactContext = () => postJson("/api/compact");

export const toggleExtension = (
  kind: "skill" | "tool",
  name: string,
  enabled: boolean
) => postJson("/api/extensions/toggle", { kind, name, enabled });

export interface UpsertAutomationPayload {
  id?: string;
  name: string;
  workspace: string;
  prompt: string;
  schedule_kind: "daily" | "weekly" | "interval" | "manual";
  time_of_day?: string;
  weekdays?: number[];
  interval_minutes?: number;
  enabled: boolean;
  profile?: string;
}

export async function fetchAutomations(): Promise<AutomationTaskDto[]> {
  const base = await getApiBaseUrl();
  const res = await fetch(`${base}/api/automations`, { headers: authHeaders() });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  const data = (await res.json()) as { tasks?: AutomationTaskDto[] };
  return data.tasks || [];
}

export const saveAutomation = (payload: UpsertAutomationPayload) =>
  postJson<{ ok: boolean; task: AutomationTaskDto }>("/api/automations", payload);

export const toggleAutomation = (id: string, enabled: boolean) =>
  postJson<{ ok: boolean; task: AutomationTaskDto }>("/api/automations/toggle", {
    id,
    enabled,
  });

export interface FeishuStatusDto {
  enabled: boolean;
  domain: string;
  app_id: string;
  has_secret: boolean;
  default_workspace: string;
  notify_chat_id: string;
  notify_automations: boolean;
  allowed_open_ids: string[];
  connected: boolean;
  status_text: string;
  last_error?: string | null;
  last_event_at_ms?: number | null;
}

export interface UpdateFeishuPayload {
  enabled: boolean;
  domain: string;
  app_id: string;
  app_secret?: string;
  default_workspace: string;
  notify_chat_id: string;
  notify_automations: boolean;
  allowed_open_ids: string[];
}

export async function fetchFeishuStatus(): Promise<FeishuStatusDto> {
  const base = await getApiBaseUrl();
  const res = await fetch(`${base}/api/feishu`, { headers: authHeaders() });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.json();
}

export const saveFeishuConfig = (payload: UpdateFeishuPayload) =>
  postJson<FeishuStatusDto>("/api/feishu", payload);

export const testFeishuConnection = () =>
  postJson<{ ok: boolean; message?: string; error?: string }>("/api/feishu/test");

export const deleteAutomation = (id: string) =>
  postJson<{ ok: boolean; removed: boolean }>("/api/automations/delete", { id });

export const runAutomationNow = (id: string) =>
  postJson<{ ok: boolean; session_id: string }>("/api/automations/run", { id });

export async function fetchRuns(): Promise<RunRecordDto[]> {
  const base = await getApiBaseUrl();
  const res = await fetch(`${base}/api/runs`, { headers: authHeaders() });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  const data = (await res.json()) as { runs?: RunRecordDto[] };
  return data.runs || [];
}

export async function fetchRunTaskLog(runId: string, taskId: string): Promise<string> {
  const base = await getApiBaseUrl();
  const res = await fetch(
    `${base}/api/runs/${encodeURIComponent(runId)}/tasks/${encodeURIComponent(taskId)}/log`,
    { headers: authHeaders() }
  );
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
  return data.log || "";
}

export async function fetchRunTaskDiff(runId: string, taskId: string): Promise<GitChangesResp> {
  const base = await getApiBaseUrl();
  const res = await fetch(
    `${base}/api/runs/${encodeURIComponent(runId)}/tasks/${encodeURIComponent(taskId)}/diff`,
    { headers: authHeaders() }
  );
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
  return data as GitChangesResp;
}

export const steerRunTask = (runId: string, taskId: string, message: string) =>
  postJson<{ ok: boolean }>(
    `/api/runs/${encodeURIComponent(runId)}/tasks/${encodeURIComponent(taskId)}/steer`,
    { message }
  );

export const cancelRunTask = (runId: string, taskId: string) =>
  postJson<{ ok: boolean; stopped: boolean }>(
    `/api/runs/${encodeURIComponent(runId)}/tasks/${encodeURIComponent(taskId)}/cancel`
  );

export const mergeRunTask = (runId: string, taskId: string) =>
  postJson<{ ok: boolean; message?: string; merged_branch?: string }>(
    `/api/runs/${encodeURIComponent(runId)}/tasks/${encodeURIComponent(taskId)}/merge`
  );

export const cleanupRunWorktrees = (runId: string) =>
  postJson<{ ok: boolean; cleaned: number }>(
    `/api/runs/${encodeURIComponent(runId)}/cleanup`
  );

export async function fetchOrchestrationConfig(): Promise<OrchestrationConfigDto> {
  const base = await getApiBaseUrl();
  const res = await fetch(`${base}/api/orchestration/config`, { headers: authHeaders() });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.json();
}

export const saveOrchestrationConfig = (cfg: OrchestrationConfigDto) =>
  postJson<OrchestrationConfigDto>("/api/orchestration/config", cfg);

export const exitCoordinatorMode = () =>
  postJson<{ ok: boolean }>("/api/orchestration/coordinator/exit");

export interface UpdateCheckDto {
  current_version: string;
  latest_version?: string | null;
  has_update: boolean;
  release_url: string;
  release_name?: string | null;
  release_notes?: string | null;
  published_at?: string | null;
  download_url?: string | null;
  asset_name?: string | null;
  asset_size?: number | null;
  can_self_update: boolean;
  error?: string | null;
}

export async function checkAppUpdate(): Promise<UpdateCheckDto> {
  const base = await getApiBaseUrl();
  const res = await fetch(`${base}/api/update/check`, { headers: authHeaders() });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.json();
}

export const applyAppUpdate = (download_url?: string | null) =>
  postJson<{ ok: boolean; restarting?: boolean; message?: string }>(
    "/api/update/apply",
    download_url ? { download_url } : {}
  );

export interface BrowserFrameDto {
  data: string | null;
  width?: number;
  height?: number;
}

export async function fetchBrowserFrame(): Promise<BrowserFrameDto> {
  const base = await getApiBaseUrl();
  const res = await fetch(`${base}/api/browser/frame`, { headers: authHeaders() });
  if (!res.ok) return { data: null };
  return res.json();
}

export const sendBrowserInput = (payload: {
  action: "click" | "key" | "reload" | "close";
  x?: number;
  y?: number;
  key?: string;
}) => postJson<{ ok?: boolean }>("/api/browser/input", payload);

export function connectEventSocket(
  onNotification: (notif: ServerNotification) => void,
  onStatusChange: (connected: boolean) => void
): () => void {
  let ws: WebSocket | null = null;
  let closed = false;
  let retryTimer: number | null = null;
  let retryAttempt = 0;

  const retry = () => {
    if (closed) return;
    const ceiling = Math.min(30_000, 1_500 * 2 ** retryAttempt);
    retryAttempt = Math.min(retryAttempt + 1, 5);
    retryTimer = window.setTimeout(() => {
      retryTimer = null;
      void connect();
    }, ceiling * (0.5 + Math.random() * 0.5));
    onStatusChange(false);
  };

  const connect = async () => {
    if (closed) return;
    try {
      const base = await getApiBaseUrl();
      if (closed) return;
      const wsUrl = new URL(base.replace(/^http/, "ws") + "/ws");
      if (accessToken) wsUrl.searchParams.set("access_token", accessToken);
      const socket = new WebSocket(wsUrl);
      ws = socket;
      let openedAt = 0;
      socket.onopen = () => {
        if (closed) return;
        openedAt = performance.now();
        onStatusChange(true);
      };
      socket.onmessage = (ev) => {
        if (closed) return;
        let parsed: ServerNotification;
        try {
          parsed = JSON.parse(ev.data) as ServerNotification;
        } catch {
          // 忽略无法解析的帧
          return;
        }
        if (parsed && typeof parsed.type === "string") onNotification(parsed);
      };
      socket.onclose = () => {
        if (closed) return;
        ws = null;
        if (openedAt && performance.now() - openedAt >= 10_000) retryAttempt = 0;
        retry();
      };
      socket.onerror = () => {
        if (!closed) socket.close();
      };
    } catch {
      retry();
    }
  };

  void connect();

  return () => {
    closed = true;
    if (retryTimer !== null) window.clearTimeout(retryTimer);
    ws?.close();
  };
}
