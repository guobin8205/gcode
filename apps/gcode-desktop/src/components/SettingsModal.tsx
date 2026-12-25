import React, { useState } from "react";
import {
  X,
  Sliders,
  Cpu,
  Shield,
  Wrench,
  Search,
  ChevronDown,
  ChevronRight,
  Sun,
  Moon,
  Plus,
  Pencil,
  Trash2,
  Send,
  RefreshCw,
  Layers,
  Download,
  ExternalLink,
} from "lucide-react";
import {
  applyAppUpdate,
  checkAppUpdate,
  fetchFeishuStatus,
  fetchOrchestrationConfig,
  openExternalUrl,
  saveFeishuConfig,
  saveOrchestrationConfig,
  testFeishuConnection,
  type FeishuStatusDto,
  type SaveProfilePayload,
  type UpdateCheckDto,
} from "../api";
import type {
  AppStateSnapshot,
  OrchestrationConfigDto,
  ProfileItemDto,
  ThemeId,
  UiPreferences,
} from "../types";

const THEME_PRESETS: {
  id: ThemeId;
  name: string;
  desc: string;
  swatches: [string, string, string];
}[] = [
  { id: "obsidian", name: "Codex 曜石黑", desc: "纯中性深炭黑", swatches: ["#0b0b0d", "#16161a", "#ededef"] },
  { id: "midnight", name: "Midnight 深蓝", desc: "冷峻深邃蓝灰", swatches: ["#0b1018", "#151d2b", "#e6edf5"] },
  { id: "graphite", name: "Graphite 暖石墨", desc: "柔和微暖暗灰", swatches: ["#141312", "#211f1d", "#f0ede8"] },
  { id: "forest", name: "Forest 墨绿", desc: "护眼暗翡翠绿", swatches: ["#0c1210", "#16221d", "#e5efe9"] },
  { id: "light", name: "Paper 纯净白", desc: "极简清爽浅色", swatches: ["#ffffff", "#f1f1f3", "#141416"] },
  { id: "warm", name: "Warm 暖纸宣", desc: "米白护眼阅读", swatches: ["#faf8f4", "#ebe6de", "#26221c"] },
];

export type SettingsTab =
  | "general"
  | "models"
  | "permissions"
  | "tools"
  | "orchestration"
  | "feishu";

interface SettingsModalProps {
  open: boolean;
  initialTab: SettingsTab;
  state: AppStateSnapshot;
  prefs: UiPreferences;
  onClose: () => void;
  onUpdatePrefs: (patch: Partial<UiPreferences>) => void;
  onSwitchModel: (profile: string, modelId?: string) => void;
  onSwitchMode: (mode: string) => void;
  onSaveProfile: (payload: SaveProfilePayload) => Promise<void>;
  onDeleteProfile: (name: string) => Promise<void>;
  onToggleExtension: (
    kind: "skill" | "tool",
    name: string,
    enabled: boolean
  ) => Promise<void>;
}

const PERMISSION_OPTIONS = [
  {
    id: "auto",
    title: "Auto（推荐）",
    desc: "只读工具（read_file / grep / glob / list_dir）自动放行；写文件与执行 shell 命令前弹出 Diff 审批。",
  },
  {
    id: "yolo",
    title: "YOLO（全自动）",
    desc: "所有文件修改与终端命令免确认直接执行，适合受信任的隔离工程或自动批量重构。",
  },
  {
    id: "plan",
    title: "Plan（只读规划）",
    desc: "严格禁止修改任何文件与执行变更类命令，仅允许调研代码与输出实施方案。",
  },
  {
    id: "ask",
    title: "Ask（全确认）",
    desc: "每次工具调用均弹出人工确认，最高安全级别。",
  },
];

export const SettingsModal: React.FC<SettingsModalProps> = ({
  open,
  initialTab,
  state,
  prefs,
  onClose,
  onUpdatePrefs,
  onSwitchModel,
  onSwitchMode,
  onSaveProfile,
  onDeleteProfile,
  onToggleExtension,
}) => {
  const [tab, setTab] = useState<SettingsTab>(initialTab);
  const [toolQuery, setToolQuery] = useState("");
  const [expandedTool, setExpandedTool] = useState<string | null>(null);

  // 自定义提供商新增/编辑表单状态（支持改名、单提供商下多模型、三种消息协议）
  const [formOpen, setFormOpen] = useState(false);
  const [editingOldName, setEditingOldName] = useState<string | null>(null);
  const [fName, setFName] = useState("");
  const [fModelsText, setFModelsText] = useState("");
  const [fBaseUrl, setFBaseUrl] = useState("");
  const [fApiKey, setFApiKey] = useState("");
  const [fProtocol, setFProtocol] = useState<
    "openai" | "responses" | "anthropic" | "gemini"
  >("openai");
  const [fSetDefault, setFSetDefault] = useState(true);
  const [fSaving, setFSaving] = useState(false);
  const [fError, setFError] = useState<string | null>(null);
  const [addingModelFor, setAddingModelFor] = useState<string | null>(null);
  const [newModelDraft, setNewModelDraft] = useState("");

  // 飞书双向管道配置与状态
  const [feishuStatus, setFeishuStatus] = useState<FeishuStatusDto | null>(null);
  const [orchCfg, setOrchCfg] = useState<OrchestrationConfigDto>({
    coordinator_backend: "agy",
    default_worker_backend: "auto",
    reviewer_backend: "codex",
    max_concurrent_workers: 3,
    escalation_policy: "coordinator_first",
    default_worktree: true,
    low_quota_threshold: 15,
  });
  const [orchSaving, setOrchSaving] = useState(false);
  const [orchNotice, setOrchNotice] = useState<string | null>(null);
  const [updateInfo, setUpdateInfo] = useState<UpdateCheckDto | null>(null);
  const [updateChecking, setUpdateChecking] = useState(false);
  const [updateApplying, setUpdateApplying] = useState(false);
  const [updateMessage, setUpdateMessage] = useState<string | null>(null);
  const [fsEnabled, setFsEnabled] = useState(false);
  const [fsDomain, setFsDomain] = useState<"feishu" | "lark">("feishu");
  const [fsAppId, setFsAppId] = useState("");
  const [fsAppSecret, setFsAppSecret] = useState("");
  const [fsWorkspace, setFsWorkspace] = useState("");
  const [fsNotifyChatId, setFsNotifyChatId] = useState("");
  const [fsNotifyAuto, setFsNotifyAuto] = useState(true);
  const [fsAllowedOpenIds, setFsAllowedOpenIds] = useState("");
  const [fsLoading, setFsLoading] = useState(false);
  const [fsSaving, setFsSaving] = useState(false);
  const [fsTesting, setFsTesting] = useState(false);
  const [fsFeedback, setFsFeedback] = useState<{ ok: boolean; text: string } | null>(null);
  const [fsGuideOpen, setFsGuideOpen] = useState(false);

  const loadFeishu = React.useCallback(async () => {
    setFsLoading(true);
    try {
      const dto = await fetchFeishuStatus();
      setFeishuStatus(dto);
      setFsEnabled(dto.enabled);
      setFsDomain(dto.domain === "lark" ? "lark" : "feishu");
      setFsAppId(dto.app_id || "");
      setFsAppSecret("");
      setFsWorkspace(dto.default_workspace || state.workspace || "");
      setFsNotifyChatId(dto.notify_chat_id || "");
      setFsNotifyAuto(dto.notify_automations);
      setFsAllowedOpenIds((dto.allowed_open_ids || []).join(", "));
    } catch (err) {
      setFsFeedback({
        ok: false,
        text: `读取飞书配置失败: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setFsLoading(false);
    }
  }, [state.workspace]);

  React.useEffect(() => {
    if (open && tab === "feishu") {
      void loadFeishu();
    }
    if (open && tab === "orchestration") {
      setOrchNotice(null);
      void fetchOrchestrationConfig()
        .then(setOrchCfg)
        .catch(() => {});
    }
  }, [open, tab, loadFeishu]);

  const handleSaveOrch = async () => {
    setOrchSaving(true);
    setOrchNotice(null);
    try {
      const saved = await saveOrchestrationConfig(orchCfg);
      setOrchCfg(saved);
      setOrchNotice("已保存编排配置（立即生效）");
    } catch (e) {
      setOrchNotice(`保存失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setOrchSaving(false);
    }
  };

  const handleCheckUpdate = async () => {
    setUpdateChecking(true);
    setUpdateMessage(null);
    try {
      const info = await checkAppUpdate();
      setUpdateInfo(info);
      if (info.error) {
        setUpdateMessage(info.error);
      } else if (info.has_update) {
        setUpdateMessage(`发现新版本 v${info.latest_version}`);
      } else {
        setUpdateMessage(`当前已是最新版本 (v${info.current_version})`);
      }
    } catch (e) {
      setUpdateMessage(`检查更新失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setUpdateChecking(false);
    }
  };

  const handleApplyUpdate = async () => {
    setUpdateApplying(true);
    setUpdateMessage("正在下载新版本并校验，请稍候…");
    try {
      const res = await applyAppUpdate(updateInfo?.download_url);
      setUpdateMessage(res.message || "更新完成，正在自动重启 gcode…");
    } catch (e) {
      setUpdateMessage(`升级失败：${e instanceof Error ? e.message : String(e)}`);
      setUpdateApplying(false);
    }
  };

  const handleSaveFeishu = async () => {
    setFsSaving(true);
    setFsFeedback(null);
    try {
      const allowed = fsAllowedOpenIds
        .split(/[,\n\r]+/)
        .map((s) => s.trim())
        .filter(Boolean);
      const dto = await saveFeishuConfig({
        enabled: fsEnabled,
        domain: fsDomain,
        app_id: fsAppId.trim(),
        app_secret: fsAppSecret.trim() || undefined,
        default_workspace: fsWorkspace.trim(),
        notify_chat_id: fsNotifyChatId.trim(),
        notify_automations: fsNotifyAuto,
        allowed_open_ids: allowed,
      });
      setFeishuStatus(dto);
      setFsAppSecret("");
      setFsFeedback({
        ok: true,
        text: dto.enabled
          ? "已保存并启动飞书长连接，可点右上角刷新查看实时在线状态。"
          : "已保存（飞书管道已关闭）。",
      });
      window.setTimeout(() => void loadFeishu(), 1800);
    } catch (err) {
      setFsFeedback({
        ok: false,
        text: `保存失败: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setFsSaving(false);
    }
  };

  const handleTestFeishu = async () => {
    setFsTesting(true);
    setFsFeedback(null);
    try {
      const res = await testFeishuConnection();
      setFsFeedback({
        ok: Boolean(res.ok),
        text: res.message || res.error || (res.ok ? "测试成功" : "测试失败"),
      });
    } catch (err) {
      setFsFeedback({
        ok: false,
        text: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setFsTesting(false);
    }
  };

  const openAddForm = () => {
    setEditingOldName(null);
    setFName("");
    setFModelsText("deepseek-reasoner, deepseek-chat");
    setFBaseUrl("https://api.deepseek.com/v1");
    setFApiKey("");
    setFProtocol("openai");
    setFSetDefault(true);
    setFError(null);
    setFormOpen(true);
  };

  const openEditForm = (item: ProfileItemDto) => {
    setEditingOldName(item.name);
    setFName(item.name);
    const list =
      item.models && item.models.length > 0
        ? item.models
        : item.model_id
          ? [item.model_id]
          : [];
    setFModelsText(list.join(", "));
    setFBaseUrl(item.base_url || "");
    setFApiKey("");
    setFProtocol(
      item.protocol === "anthropic"
        ? "anthropic"
        : item.protocol === "responses"
          ? "responses"
          : item.protocol === "gemini"
            ? "gemini"
            : "openai"
    );
    setFSetDefault(false);
    setFError(null);
    setFormOpen(true);
  };

  const parseModelsInput = (raw: string): string[] =>
    raw
      .split(/[\n,，]+/)
      .map((s) => s.trim())
      .filter(Boolean);

  const submitProfileForm = async (e: React.FormEvent) => {
    e.preventDefault();
    const models = parseModelsInput(fModelsText);
    if (!fName.trim() || models.length === 0 || !fBaseUrl.trim()) {
      setFError("提供商名称、至少一个模型 ID 和 API Base URL 均为必填项");
      return;
    }
    setFSaving(true);
    setFError(null);
    try {
      await onSaveProfile({
        name: fName.trim(),
        old_name: editingOldName || undefined,
        model_id: models[0],
        models,
        base_url: fBaseUrl.trim(),
        api_key: fApiKey.trim() || undefined,
        protocol: fProtocol,
        set_default: fSetDefault,
        switch_now: true,
      });
      setFormOpen(false);
    } catch (err) {
      setFError(String(err));
    } finally {
      setFSaving(false);
    }
  };

  const handleQuickAddModel = async (item: ProfileItemDto) => {
    const m = newModelDraft.trim();
    if (!m) {
      setAddingModelFor(null);
      return;
    }
    const existing =
      item.models && item.models.length > 0
        ? item.models
        : item.model_id
          ? [item.model_id]
          : [];
    const nextModels = existing.includes(m) ? existing : [...existing, m];
    await onSaveProfile({
      name: item.name,
      model_id: nextModels[0],
      models: nextModels,
      base_url: item.base_url || "",
      protocol: item.protocol || "openai",
      set_default: false,
      switch_now: false,
    });
    setNewModelDraft("");
    setAddingModelFor(null);
  };

  const handleQuickRemoveModel = async (item: ProfileItemDto, targetModel: string) => {
    const existing =
      item.models && item.models.length > 0
        ? item.models
        : item.model_id
          ? [item.model_id]
          : [];
    const nextModels = existing.filter((m) => m !== targetModel);
    if (nextModels.length === 0) {
      await onDeleteProfile(item.name);
      return;
    }
    await onSaveProfile({
      name: item.name,
      model_id: nextModels[0],
      models: nextModels,
      base_url: item.base_url || "",
      protocol: item.protocol || "openai",
      set_default: false,
      switch_now: false,
    });
  };

  React.useEffect(() => {
    setTab(initialTab);
  }, [initialTab, open]);

  React.useEffect(() => {
    if (!formOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        setFormOpen(false);
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [formOpen]);

  if (!open) return null;

  const q = toolQuery.trim().toLowerCase();
  const externalTools = state.tools.filter((t) => !t.is_builtin);
  const allSkills = state.skills || [];

  const filteredTools = externalTools.filter(
    (t) =>
      !q ||
      t.name.toLowerCase().includes(q) ||
      t.description.toLowerCase().includes(q)
  );
  const filteredSkills = allSkills.filter(
    (s) =>
      !q ||
      s.name.toLowerCase().includes(q) ||
      s.description.toLowerCase().includes(q) ||
      s.triggers.some((tr) => tr.toLowerCase().includes(q))
  );

  const tabs: { id: SettingsTab; label: string; icon: React.ReactNode }[] = [
    { id: "general", label: "通用与外观", icon: <Sliders className="h-4 w-4" /> },
    { id: "models", label: "模型配置", icon: <Cpu className="h-4 w-4" /> },
    { id: "permissions", label: "权限与安全", icon: <Shield className="h-4 w-4" /> },
    {
      id: "tools",
      label: `技能与扩展 (${allSkills.length + externalTools.length})`,
      icon: <Wrench className="h-4 w-4" />,
    },
    {
      id: "orchestration",
      label: "编排模式",
      icon: <Layers className="h-4 w-4" />,
    },
    {
      id: "feishu",
      label: "飞书管道",
      icon: <Send className="h-4 w-4" />,
    },
  ];

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-xs p-4"
      onClick={onClose}
    >
      <div
        className="flex h-[560px] w-full max-w-3xl overflow-hidden rounded-2xl border border-[var(--border-strong)] bg-[var(--bg-primary)] shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        {/* 左侧导航 */}
        <div className="w-48 shrink-0 border-r border-[var(--border-subtle)] bg-[var(--bg-sidebar)] p-3">
          <div className="px-2 pb-3 text-sm font-semibold text-[var(--text-primary)]">
            设置
          </div>
          <nav className="space-y-1">
            {tabs.map((t) => (
              <button
                key={t.id}
                onClick={() => setTab(t.id)}
                className={`flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-xs font-medium transition ${
                  tab === t.id
                    ? "bg-[var(--bg-hover)] text-[var(--text-primary)]"
                    : "text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
                }`}
              >
                {t.icon}
                <span>{t.label}</span>
              </button>
            ))}
          </nav>
        </div>

        {/* 右侧内容区 */}
        <div className="flex flex-1 flex-col min-w-0">
          <div className="flex items-center justify-between border-b border-[var(--border-subtle)] px-5 py-3.5">
            <h3 className="text-sm font-semibold text-[var(--text-primary)]">
              {tabs.find((t) => t.id === tab)?.label}
            </h3>
            <button
              onClick={onClose}
              className="rounded-md p-1 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
            >
              <X className="h-4 w-4" />
            </button>
          </div>

          <div className="flex-1 overflow-y-auto p-5 space-y-5">
            {tab === "general" && (
              <div className="space-y-3">
                {/* 主题外观（6 套 Codex 精选配色） */}
                <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3.5">
                  <div className="text-xs font-semibold text-[var(--text-primary)]">
                    主题外观
                  </div>
                  <div className="mt-0.5 text-[11px] text-[var(--text-muted)]">
                    选择适合当前光线与编码习惯的桌面配色
                  </div>
                  <div className="mt-3 grid grid-cols-3 gap-2">
                    {THEME_PRESETS.map((t) => {
                      const active = prefs.theme === t.id;
                      return (
                        <button
                          key={t.id}
                          onClick={() => onUpdatePrefs({ theme: t.id })}
                          className={`flex flex-col rounded-lg border p-2.5 text-left transition ${
                            active
                              ? "border-[var(--text-primary)] bg-[var(--bg-hover)]"
                              : "border-[var(--border-subtle)] bg-[var(--bg-primary)] hover:border-[var(--border-strong)]"
                          }`}
                        >
                          <div className="flex items-center gap-1.5">
                            {t.swatches.map((color, idx) => (
                              <span
                                key={idx}
                                className="h-3.5 w-3.5 rounded-full border border-white/15"
                                style={{ backgroundColor: color }}
                              />
                            ))}
                          </div>
                          <div className="mt-2 text-xs font-semibold text-[var(--text-primary)]">
                            {t.name}
                          </div>
                          <div className="mt-0.5 text-[10.5px] text-[var(--text-muted)]">
                            {t.desc}
                          </div>
                        </button>
                      );
                    })}
                  </div>
                </div>

                {/* 全局界面缩放（高分屏适配 + 快捷键 Ctrl +/-/0） */}
                <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3.5">
                  <div className="flex items-center justify-between">
                    <div>
                      <div className="text-xs font-semibold text-[var(--text-primary)]">
                        界面缩放比例 (UI Scale)
                      </div>
                      <div className="mt-0.5 text-[11px] text-[var(--text-muted)]">
                        适配 2K / 4K 高分屏，随时可用 Ctrl + / Ctrl - / Ctrl 0 快捷缩放
                      </div>
                    </div>
                    <span className="font-mono text-xs font-semibold text-[var(--text-primary)] tabular-nums">
                      {prefs.uiScale}%
                    </span>
                  </div>
                  <div className="mt-2.5 flex items-center gap-2">
                    {[100, 110, 125, 140, 150].map((val) => (
                      <button
                        key={val}
                        onClick={() => onUpdatePrefs({ uiScale: val })}
                        className={`flex-1 rounded-md border py-1 text-xs font-medium tabular-nums transition ${
                          prefs.uiScale === val
                            ? "border-[var(--text-primary)] bg-[var(--bg-hover)] text-[var(--text-primary)]"
                            : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-secondary)] hover:border-[var(--border-strong)]"
                        }`}
                      >
                        {val}%
                      </button>
                    ))}
                  </div>
                </div>

                {/* 对话正文字号 & 代码字号 */}
                <div className="grid grid-cols-2 gap-3">
                  <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3.5">
                    <div className="flex items-center justify-between text-xs">
                      <span className="font-semibold text-[var(--text-primary)]">对话正文字号</span>
                      <span className="font-mono text-[var(--text-secondary)] tabular-nums">
                        {prefs.fontSize}px
                      </span>
                    </div>
                    <div className="mt-2 flex gap-1">
                      {[14, 15, 16, 18, 20].map((sz) => (
                        <button
                          key={sz}
                          onClick={() => onUpdatePrefs({ fontSize: sz })}
                          className={`flex-1 rounded border py-1 text-[11px] tabular-nums transition ${
                            prefs.fontSize === sz
                              ? "border-[var(--text-primary)] bg-[var(--bg-hover)] text-[var(--text-primary)]"
                              : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                          }`}
                        >
                          {sz}
                        </button>
                      ))}
                    </div>
                  </div>

                  <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3.5">
                    <div className="flex items-center justify-between text-xs">
                      <span className="font-semibold text-[var(--text-primary)]">代码与工具字号</span>
                      <span className="font-mono text-[var(--text-secondary)] tabular-nums">
                        {prefs.codeFontSize}px
                      </span>
                    </div>
                    <div className="mt-2 flex gap-1">
                      {[13, 14, 15, 16].map((sz) => (
                        <button
                          key={sz}
                          onClick={() => onUpdatePrefs({ codeFontSize: sz })}
                          className={`flex-1 rounded border py-1 text-[11px] tabular-nums transition ${
                            prefs.codeFontSize === sz
                              ? "border-[var(--text-primary)] bg-[var(--bg-hover)] text-[var(--text-primary)]"
                              : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                          }`}
                        >
                          {sz}
                        </button>
                      ))}
                    </div>
                  </div>
                </div>

                {/* 内容区宽度 & 发送快捷键 */}
                <div className="grid grid-cols-2 gap-3">
                  <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3.5">
                    <div className="text-xs font-semibold text-[var(--text-primary)]">
                      对话区宽度
                    </div>
                    <div className="mt-2 flex gap-1">
                      {(
                        [
                          { id: "standard", label: "标准" },
                          { id: "wide", label: "宽屏" },
                          { id: "full", label: "全宽" },
                        ] as const
                      ).map((opt) => (
                        <button
                          key={opt.id}
                          onClick={() => onUpdatePrefs({ contentWidth: opt.id })}
                          className={`flex-1 rounded border py-1 text-[11px] transition ${
                            prefs.contentWidth === opt.id
                              ? "border-[var(--text-primary)] bg-[var(--bg-hover)] text-[var(--text-primary)]"
                              : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                          }`}
                        >
                          {opt.label}
                        </button>
                      ))}
                    </div>
                  </div>

                  <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3.5">
                    <div className="text-xs font-semibold text-[var(--text-primary)]">
                      发送快捷键
                    </div>
                    <div className="mt-2 flex gap-1">
                      <button
                        onClick={() => onUpdatePrefs({ sendOnEnter: true })}
                        className={`flex-1 rounded border py-1 text-[11px] transition ${
                          prefs.sendOnEnter
                            ? "border-[var(--text-primary)] bg-[var(--bg-hover)] text-[var(--text-primary)]"
                            : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-muted)]"
                        }`}
                      >
                        Enter
                      </button>
                      <button
                        onClick={() => onUpdatePrefs({ sendOnEnter: false })}
                        className={`flex-1 rounded border py-1 text-[11px] transition ${
                          !prefs.sendOnEnter
                            ? "border-[var(--text-primary)] bg-[var(--bg-hover)] text-[var(--text-primary)]"
                            : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-muted)]"
                        }`}
                      >
                        Ctrl+Enter
                      </button>
                    </div>
                  </div>
                </div>

                {/* 默认展开偏好 */}
                <label className="flex cursor-pointer items-center justify-between rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3.5">
                  <div>
                    <div className="text-xs font-semibold text-[var(--text-primary)]">
                      默认展开所有工具调用输出
                    </div>
                    <div className="mt-0.5 text-[11px] text-[var(--text-muted)]">
                      关闭时仅展示最近 3 项并支持单击随时展开查看输出正文
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    checked={prefs.defaultExpandTools}
                    onChange={(e) =>
                      onUpdatePrefs({ defaultExpandTools: e.target.checked })
                    }
                    className="h-4 w-4 accent-neutral-200"
                  />
                </label>

                <label className="flex cursor-pointer items-center justify-between rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3.5">
                  <div>
                    <div className="text-xs font-semibold text-[var(--text-primary)]">
                      默认展开思考过程 (Reasoning)
                    </div>
                    <div className="mt-0.5 text-[11px] text-[var(--text-muted)]">
                      关闭时思考链以折叠条显示，单击即可原地展开
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    checked={prefs.defaultExpandThinking}
                    onChange={(e) =>
                      onUpdatePrefs({ defaultExpandThinking: e.target.checked })
                    }
                    className="h-4 w-4 accent-neutral-200"
                  />
                </label>

                {/* 版本与在线升级 */}
                <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3.5 space-y-2.5">
                  <div className="flex items-center justify-between gap-2">
                    <div>
                      <div className="text-xs font-semibold text-[var(--text-primary)]">
                        版本与在线升级
                      </div>
                      <div className="mt-0.5 text-[11px] text-[var(--text-muted)]">
                        当前版本：v{updateInfo?.current_version || "0.1.0"}
                        {updateInfo?.latest_version && (
                          <span className="ml-2">
                            · 最新版本：v{updateInfo.latest_version}
                          </span>
                        )}
                      </div>
                    </div>
                    <div className="flex items-center gap-1.5">
                      <button
                        type="button"
                        disabled={updateChecking || updateApplying}
                        onClick={() => void handleCheckUpdate()}
                        className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-subtle)] px-2.5 py-1 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] disabled:opacity-50"
                      >
                        <RefreshCw
                          className={`h-3 w-3 ${updateChecking ? "animate-spin" : ""}`}
                        />
                        <span>检查更新</span>
                      </button>
                      <button
                        type="button"
                        onClick={() =>
                          void openExternalUrl(
                            updateInfo?.release_url ||
                              "https://github.com/guobin8205/gcode/releases"
                          )
                        }
                        className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-subtle)] px-2.5 py-1 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                      >
                        <ExternalLink className="h-3 w-3" />
                        <span>Releases</span>
                      </button>
                    </div>
                  </div>

                  {updateMessage && (
                    <div className="text-xs text-[var(--text-secondary)]">
                      {updateMessage}
                    </div>
                  )}

                  {updateInfo?.has_update && (
                    <div className="space-y-2 border-t border-[var(--border-subtle)] pt-2">
                      {updateInfo.release_notes && (
                        <pre className="max-h-28 overflow-y-auto whitespace-pre-wrap rounded-lg bg-[var(--bg-primary)]/70 p-2 font-mono text-[11px] text-[var(--text-secondary)]">
                          {updateInfo.release_notes.slice(0, 800)}
                        </pre>
                      )}
                      {updateInfo.can_self_update ? (
                        <button
                          type="button"
                          disabled={updateApplying}
                          onClick={() => void handleApplyUpdate()}
                          className="inline-flex items-center gap-1.5 rounded-lg bg-emerald-600 px-3 py-1.5 text-xs font-medium text-white transition hover:bg-emerald-500 disabled:opacity-50"
                        >
                          <Download className="h-3.5 w-3.5" />
                          <span>
                            {updateApplying
                              ? "正在下载并升级…"
                              : `一键升级到 v${updateInfo.latest_version} 并重启`}
                          </span>
                        </button>
                      ) : (
                        <div className="text-[11px] text-[var(--text-muted)]">
                          请点击上方 Releases 按钮下载最新安装包。
                        </div>
                      )}
                    </div>
                  )}
                </div>
              </div>
            )}

            {tab === "models" && (
              <div className="space-y-4">
                <div className="flex items-center justify-between rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3.5 text-xs">
                  <div>
                    <div className="text-[var(--text-muted)]">当前活跃模型</div>
                    <div className="mt-1 flex items-center gap-2">
                      {state.current_profile && (
                        <span className="rounded bg-[var(--bg-primary)] px-1.5 py-0.5 font-mono text-xs text-[var(--text-secondary)]">
                          {state.current_profile}
                        </span>
                      )}
                      <span className="font-mono text-sm font-semibold text-[var(--text-primary)]">
                        {state.model_id}
                      </span>
                    </div>
                    <div className="mt-1 text-[11px] text-[var(--text-muted)]">
                      两层机制：先配置提供商（URL / Key），再在其下维护多个模型 · 持久化于{" "}
                      <code className="font-mono">~/.gcode/config.toml</code>
                    </div>
                  </div>
                  <button
                    onClick={openAddForm}
                    className="flex shrink-0 items-center gap-1.5 rounded-lg bg-[var(--text-primary)] px-3 py-1.5 text-xs font-medium text-[var(--bg-primary)] transition hover:opacity-90"
                  >
                    <Plus className="h-3.5 w-3.5" />
                    添加提供商
                  </button>
                </div>

                {/* 两层列表：提供商卡片 -> 旗下模型胶囊 */}
                <div className="space-y-2.5">
                  {(state.profile_items && state.profile_items.length > 0
                    ? state.profile_items
                    : state.available_profiles.map(
                        (name): ProfileItemDto => ({ name, model_id: "" })
                      )
                  ).map((item) => {
                    const models =
                      item.models && item.models.length > 0
                        ? item.models
                        : item.model_id
                          ? [item.model_id]
                          : [];
                    const sourceLabel =
                      item.source === "config.toml"
                        ? "自定义"
                        : item.source === "claude_settings"
                          ? "Claude 导入"
                          : "内置";
                    const isCurrentProvider = state.current_profile === item.name;
                    return (
                      <div
                        key={item.name}
                        className={`rounded-xl border p-3.5 transition ${
                          isCurrentProvider
                            ? "border-[var(--border-strong)] bg-[var(--bg-elevated)]"
                            : "border-[var(--border-subtle)] bg-[var(--bg-elevated)]/70"
                        }`}
                      >
                        {/* 提供商头部 */}
                        <div className="flex items-start justify-between gap-2">
                          <div className="min-w-0">
                            <div className="flex items-center gap-2">
                              <span className="font-mono text-sm font-semibold text-[var(--text-primary)]">
                                {item.name}
                              </span>
                              <span className="rounded bg-[var(--bg-primary)] px-1.5 py-0.5 text-[11px] text-[var(--text-muted)]">
                                {sourceLabel}
                              </span>
                              <span className="rounded bg-[var(--bg-primary)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--text-muted)]">
                                {item.protocol === "anthropic"
                                  ? "Anthropic Messages"
                                  : item.protocol === "responses"
                                    ? "Responses API"
                                    : item.protocol === "gemini"
                                      ? "Google Gemini"
                                      : "Chat Completions"}
                              </span>
                            </div>
                            {item.base_url && (
                              <div className="mt-1 truncate font-mono text-[11px] text-[var(--text-muted)]">
                                {item.base_url}
                              </div>
                            )}
                          </div>

                          <div className="flex shrink-0 items-center gap-1">
                            <button
                              onClick={() => openEditForm(item)}
                              title="编辑提供商与模型列表"
                              className="rounded-md p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                            >
                              <Pencil className="h-3.5 w-3.5" />
                            </button>
                            <button
                              onClick={() => void onDeleteProfile(item.name)}
                              title="删除/隐藏此提供商"
                              className="rounded-md p-1.5 text-[var(--text-muted)] transition hover:bg-red-500/15 hover:text-red-400"
                            >
                              <Trash2 className="h-3.5 w-3.5" />
                            </button>
                          </div>
                        </div>

                        {/* 第二层：该提供商下的模型列表 */}
                        <div className="mt-3 flex flex-wrap items-center gap-1.5">
                          {models.map((m) => {
                            const active =
                              isCurrentProvider && state.model_id === m;
                            return (
                              <div
                                key={`${item.name}::${m}`}
                                className={`group inline-flex items-center rounded-md border text-xs transition ${
                                  active
                                    ? "border-[var(--text-primary)] bg-[var(--text-primary)] text-[var(--bg-primary)] font-medium"
                                    : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--text-primary)]"
                                }`}
                              >
                                <button
                                  onClick={() => onSwitchModel(item.name, m)}
                                  className="px-2.5 py-1 font-mono"
                                  title={`切换到 ${item.name} / ${m}`}
                                >
                                  {m}
                                </button>
                                <button
                                  onClick={() =>
                                    void handleQuickRemoveModel(item, m)
                                  }
                                  title="移除此模型"
                                  className={`pr-1.5 opacity-60 hover:opacity-100 ${
                                    active
                                      ? "text-[var(--bg-primary)]"
                                      : "text-[var(--text-muted)] hover:text-red-400"
                                  }`}
                                >
                                  <X className="h-3 w-3" />
                                </button>
                              </div>
                            );
                          })}

                          {/* 快捷给该提供商添加新模型 */}
                          {addingModelFor === item.name ? (
                            <input
                              value={newModelDraft}
                              onChange={(e) => setNewModelDraft(e.target.value)}
                              onKeyDown={(e) => {
                                if (e.key === "Enter") {
                                  e.preventDefault();
                                  void handleQuickAddModel(item);
                                }
                                if (e.key === "Escape") {
                                  setAddingModelFor(null);
                                  setNewModelDraft("");
                                }
                              }}
                              onBlur={() => void handleQuickAddModel(item)}
                              autoFocus
                              placeholder="输入模型 ID 回车"
                              className="w-40 rounded-md border border-[var(--border-strong)] bg-[var(--bg-primary)] px-2 py-1 font-mono text-xs text-[var(--text-primary)] outline-none"
                            />
                          ) : (
                            <button
                              onClick={() => {
                                setAddingModelFor(item.name);
                                setNewModelDraft("");
                              }}
                              title={`给 ${item.name} 添加一个新模型`}
                              className="inline-flex items-center gap-1 rounded-md border border-dashed border-[var(--border-strong)] px-2 py-1 text-xs text-[var(--text-muted)] transition hover:border-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                            >
                              <Plus className="h-3 w-3" />
                              <span>添加模型</span>
                            </button>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            )}

            {tab === "permissions" && (
              <div className="space-y-2.5">
                {PERMISSION_OPTIONS.map((opt) => {
                  const active = state.permission_mode.toLowerCase() === opt.id;
                  return (
                    <button
                      key={opt.id}
                      onClick={() => onSwitchMode(opt.id)}
                      className={`block w-full rounded-lg border p-3 text-left transition ${
                        active
                          ? "border-[var(--text-primary)] bg-[var(--bg-hover)]"
                          : "border-[var(--border-subtle)] bg-[var(--bg-elevated)] hover:border-[var(--border-strong)]"
                      }`}
                    >
                      <div className="flex items-center justify-between">
                        <span className="text-xs font-semibold text-[var(--text-primary)]">
                          {opt.title}
                        </span>
                        {active && (
                          <span className="rounded bg-[var(--text-primary)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--bg-primary)]">
                            已启用
                          </span>
                        )}
                      </div>
                      <p className="mt-1 text-[11px] leading-relaxed text-[var(--text-secondary)]">
                        {opt.desc}
                      </p>
                    </button>
                  );
                })}
              </div>
            )}

            {tab === "tools" && (
              <div className="space-y-4">
                <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3 text-xs">
                  <div className="font-semibold text-[var(--text-primary)]">MCP Servers</div>
                  <div className="mt-1 whitespace-pre-wrap text-[11px] text-[var(--text-secondary)]">
                    {state.mcp_status}
                  </div>
                </div>

                <div className="relative">
                  <Search className="absolute left-3 top-2.5 h-3.5 w-3.5 text-[var(--text-muted)]" />
                  <input
                    value={toolQuery}
                    onChange={(e) => setToolQuery(e.target.value)}
                    placeholder="搜索已集成的技能、触发词或外部扩展工具..."
                    className="w-full rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] py-2 pl-9 pr-3 text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                  />
                </div>

                {/* 区块 1：已集成/自沉淀的技能 (Skills) */}
                <div className="space-y-2">
                  <div className="flex items-center justify-between text-xs">
                    <span className="font-semibold text-[var(--text-primary)]">
                      技能 (Skills · {filteredSkills.length})
                    </span>
                    <span className="text-[11px] text-[var(--text-muted)]">
                      来源：.agent/skills &gt; .gcode/skills &gt; .claude/skills · 支持 /learn 沉淀
                    </span>
                  </div>

                  {filteredSkills.length === 0 ? (
                    <div className="rounded-xl border border-dashed border-[var(--border-subtle)] bg-[var(--bg-elevated)]/40 px-4 py-4 text-center text-xs text-[var(--text-muted)]">
                      暂无已集成的技能。完成复杂任务后可输入 <code className="font-mono">/learn &lt;技能名&gt;</code> 自动沉淀，或将 <code className="font-mono">SKILL.md</code> 放入 <code className="font-mono">.gcode/skills/</code>。
                    </div>
                  ) : (
                    <div className="divide-y divide-[var(--border-subtle)] rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] overflow-hidden">
                      {filteredSkills.map((s) => {
                        const key = `skill:${s.name}`;
                        const isOpen = expandedTool === key;
                        return (
                          <div key={key} className={s.enabled ? "" : "opacity-60"}>
                            <div className="flex items-center justify-between gap-2 px-3 py-2 text-xs hover:bg-[var(--bg-hover)]/50">
                              <button
                                onClick={() => setExpandedTool(isOpen ? null : key)}
                                className="flex flex-1 items-center gap-2 min-w-0 text-left"
                              >
                                {isOpen ? (
                                  <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                                ) : (
                                  <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                                )}
                                <span className="font-mono font-semibold text-[var(--text-primary)] shrink-0">
                                  {s.name}
                                </span>
                                <span className="rounded bg-[var(--bg-primary)] px-1.5 py-0.5 text-[10px] text-[var(--text-muted)] shrink-0">
                                  {s.source}
                                </span>
                                <span className="truncate text-[var(--text-secondary)]">
                                  {s.description}
                                </span>
                              </button>
                              <button
                                type="button"
                                role="switch"
                                aria-checked={s.enabled}
                                title={s.enabled ? "点击禁用此技能" : "点击启用此技能"}
                                onClick={() => void onToggleExtension("skill", s.name, !s.enabled)}
                                className={`relative inline-flex h-5 w-9 shrink-0 cursor-pointer items-center rounded-full transition-colors ${
                                  s.enabled ? "bg-emerald-500/80" : "bg-[var(--bg-hover)]"
                                }`}
                              >
                                <span
                                  className={`inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow transition-transform ${
                                    s.enabled ? "translate-x-4" : "translate-x-1"
                                  }`}
                                />
                              </button>
                            </div>
                            {isOpen && (
                              <div className="border-t border-[var(--border-subtle)] bg-[var(--bg-primary)] px-4 py-2.5 space-y-1.5 text-[11px] leading-relaxed text-[var(--text-secondary)]">
                                <div>{s.description}</div>
                                {s.triggers.length > 0 && (
                                  <div className="flex flex-wrap items-center gap-1">
                                    <span className="text-[var(--text-muted)]">触发词：</span>
                                    {s.triggers.map((tr) => (
                                      <span
                                        key={tr}
                                        className="rounded bg-[var(--bg-elevated)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-primary)]"
                                      >
                                        {tr}
                                      </span>
                                    ))}
                                  </div>
                                )}
                                <div className="font-mono text-[10.5px] text-[var(--text-muted)] break-all">
                                  {s.path}
                                </div>
                              </div>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>

                {/* 区块 2：外部 / MCP / 自定义扩展工具（已自动隐藏内置基础核心工具） */}
                <div className="space-y-2">
                  <div className="flex items-center justify-between text-xs">
                    <span className="font-semibold text-[var(--text-primary)]">
                      外部与自定义工具 ({filteredTools.length})
                    </span>
                    <span className="text-[11px] text-[var(--text-muted)]">
                      基础内置工具已隐藏 · 仅展示 MCP 与扩展工具
                    </span>
                  </div>

                  {filteredTools.length === 0 ? (
                    <div className="rounded-xl border border-dashed border-[var(--border-subtle)] bg-[var(--bg-elevated)]/40 px-4 py-4 text-center text-xs text-[var(--text-muted)]">
                      当前未接入外部 MCP 或自定义工具。可在 <code className="font-mono">.gcode/mcp.json</code> 中配置 MCP Server。
                    </div>
                  ) : (
                    <div className="divide-y divide-[var(--border-subtle)] rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] overflow-hidden">
                      {filteredTools.map((t) => {
                        const key = `tool:${t.name}`;
                        const isOpen = expandedTool === key;
                        const enabled = t.enabled !== false;
                        return (
                          <div key={key} className={enabled ? "" : "opacity-60"}>
                            <div className="flex items-center justify-between gap-2 px-3 py-2 text-xs hover:bg-[var(--bg-hover)]/50">
                              <button
                                onClick={() => setExpandedTool(isOpen ? null : key)}
                                className="flex flex-1 items-center gap-2 min-w-0 text-left"
                              >
                                {isOpen ? (
                                  <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                                ) : (
                                  <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                                )}
                                <span className="font-mono font-semibold text-[var(--text-primary)] shrink-0">
                                  {t.name}
                                </span>
                                <span className="truncate text-[var(--text-secondary)]">
                                  {t.description.split("\n")[0]}
                                </span>
                              </button>
                              <button
                                type="button"
                                role="switch"
                                aria-checked={enabled}
                                title={enabled ? "点击禁用此工具" : "点击启用此工具"}
                                onClick={() => void onToggleExtension("tool", t.name, !enabled)}
                                className={`relative inline-flex h-5 w-9 shrink-0 cursor-pointer items-center rounded-full transition-colors ${
                                  enabled ? "bg-emerald-500/80" : "bg-[var(--bg-hover)]"
                                }`}
                              >
                                <span
                                  className={`inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow transition-transform ${
                                    enabled ? "translate-x-4" : "translate-x-1"
                                  }`}
                                />
                              </button>
                            </div>
                            {isOpen && (
                              <div className="border-t border-[var(--border-subtle)] bg-[var(--bg-primary)] px-4 py-2.5 text-[11px] leading-relaxed text-[var(--text-secondary)] whitespace-pre-wrap">
                                {t.description}
                              </div>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>
              </div>
            )}

            {tab === "feishu" && (
              <div className="space-y-4">
                {/* 实时状态卡片 */}
                <div className="flex items-center justify-between gap-3 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-4 py-3">
                  <div className="flex items-center gap-2.5 min-w-0">
                    <span
                      className={`h-2.5 w-2.5 shrink-0 rounded-full ${
                        feishuStatus?.connected
                          ? "bg-emerald-400 shadow-[0_0_8px_rgba(52,211,153,0.7)]"
                          : fsEnabled
                            ? "bg-amber-400 animate-pulse"
                            : "bg-neutral-500"
                      }`}
                    />
                    <div className="min-w-0">
                      <div className="text-xs font-medium text-[var(--text-primary)]">
                        {feishuStatus?.status_text || (fsLoading ? "正在读取状态…" : "未启用")}
                      </div>
                      {feishuStatus?.last_error && (
                        <div className="mt-0.5 truncate text-[11px] text-red-400">
                          {feishuStatus.last_error}
                        </div>
                      )}
                    </div>
                  </div>
                  <button
                    type="button"
                    onClick={() => void loadFeishu()}
                    disabled={fsLoading}
                    className="flex shrink-0 items-center gap-1 rounded-md border border-[var(--border-subtle)] px-2.5 py-1 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
                  >
                    <RefreshCw className={`h-3.5 w-3.5 ${fsLoading ? "animate-spin" : ""}`} />
                    <span>刷新状态</span>
                  </button>
                </div>

                {/* 开关与平台 */}
                <div className="grid grid-cols-2 gap-3">
                  <label className="flex cursor-pointer items-center justify-between rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3.5 py-2.5">
                    <div>
                      <div className="text-xs font-medium text-[var(--text-primary)]">
                        启用飞书长连接管道
                      </div>
                      <div className="text-[11px] text-[var(--text-muted)]">
                        无需公网 IP，双向收发任务
                      </div>
                    </div>
                    <input
                      type="checkbox"
                      checked={fsEnabled}
                      onChange={(e) => setFsEnabled(e.target.checked)}
                      className="h-4 w-4 accent-sky-400"
                    />
                  </label>

                  <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3.5 py-2">
                    <div className="text-[11px] text-[var(--text-muted)]">开放平台区域</div>
                    <select
                      value={fsDomain}
                      onChange={(e) => setFsDomain(e.target.value === "lark" ? "lark" : "feishu")}
                      className="mt-1 w-full bg-transparent text-xs font-medium text-[var(--text-primary)] outline-none"
                    >
                      <option value="feishu" className="bg-[var(--bg-elevated)]">
                        飞书中国版 (open.feishu.cn)
                      </option>
                      <option value="lark" className="bg-[var(--bg-elevated)]">
                        Lark 国际版 (open.larksuite.com)
                      </option>
                    </select>
                  </div>
                </div>

                {/* App ID / App Secret */}
                <div className="grid grid-cols-2 gap-3">
                  <div>
                    <label className="text-xs font-medium text-[var(--text-secondary)]">
                      App ID
                    </label>
                    <input
                      type="text"
                      value={fsAppId}
                      onChange={(e) => setFsAppId(e.target.value)}
                      placeholder="cli_a1b2c3d4e5..."
                      className="mt-1 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 font-mono text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                    />
                  </div>
                  <div>
                    <label className="text-xs font-medium text-[var(--text-secondary)]">
                      App Secret
                    </label>
                    <input
                      type="password"
                      value={fsAppSecret}
                      onChange={(e) => setFsAppSecret(e.target.value)}
                      placeholder={
                        feishuStatus?.has_secret
                          ? "已保存（留空则保持不变）"
                          : "填写自建应用 App Secret"
                      }
                      className="mt-1 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 font-mono text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                    />
                  </div>
                </div>

                {/* 默认工作区 & 推送目标 chat_id */}
                <div className="space-y-3">
                  <div>
                    <label className="text-xs font-medium text-[var(--text-secondary)]">
                      飞书任务默认工作区（可在飞书内用 <code className="font-mono">/ws 路径</code> 随时切换）
                    </label>
                    <input
                      type="text"
                      value={fsWorkspace}
                      onChange={(e) => setFsWorkspace(e.target.value)}
                      placeholder={state.workspace}
                      className="mt-1 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 font-mono text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                    />
                  </div>

                  <div className="grid grid-cols-2 gap-3">
                    <div>
                      <label className="text-xs font-medium text-[var(--text-secondary)]">
                        定时任务推送目标 chat_id（可选）
                      </label>
                      <input
                        type="text"
                        value={fsNotifyChatId}
                        onChange={(e) => setFsNotifyChatId(e.target.value)}
                        placeholder="留空：首条私聊消息后自动记住"
                        className="mt-1 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 font-mono text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                      />
                    </div>
                    <div>
                      <label className="text-xs font-medium text-[var(--text-secondary)]">
                        允许的飞书用户 open_id 白名单（逗号分隔，留空不限）
                      </label>
                      <input
                        type="text"
                        value={fsAllowedOpenIds}
                        onChange={(e) => setFsAllowedOpenIds(e.target.value)}
                        placeholder="ou_xxx, ou_yyy"
                        className="mt-1 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 font-mono text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                      />
                    </div>
                  </div>

                  <label className="flex cursor-pointer items-center gap-2 text-xs text-[var(--text-secondary)]">
                    <input
                      type="checkbox"
                      checked={fsNotifyAuto}
                      onChange={(e) => setFsNotifyAuto(e.target.checked)}
                      className="h-4 w-4 accent-sky-400"
                    />
                    <span>定时任务（如每日信息日报）完成或失败时自动推送摘要到飞书</span>
                  </label>
                </div>

                {fsFeedback && (
                  <div
                    className={`rounded-lg border px-3 py-2 text-xs ${
                      fsFeedback.ok
                        ? "border-emerald-500/35 bg-emerald-500/10 text-emerald-300"
                        : "border-red-500/35 bg-red-500/10 text-red-300"
                    }`}
                  >
                    {fsFeedback.text}
                  </div>
                )}

                <div className="flex items-center justify-between pt-1">
                  <button
                    type="button"
                    onClick={() => setFsGuideOpen((v) => !v)}
                    className="flex items-center gap-1 text-xs text-sky-400 hover:underline"
                  >
                    {fsGuideOpen ? (
                      <ChevronDown className="h-3.5 w-3.5" />
                    ) : (
                      <ChevronRight className="h-3.5 w-3.5" />
                    )}
                    <span>3 分钟飞书开放平台配置步骤</span>
                  </button>

                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      onClick={() => void handleTestFeishu()}
                      disabled={fsTesting}
                      className="rounded-lg border border-[var(--border-subtle)] px-3.5 py-1.5 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] disabled:opacity-50"
                    >
                      {fsTesting ? "测试中…" : "测试连接"}
                    </button>
                    <button
                      type="button"
                      onClick={() => void handleSaveFeishu()}
                      disabled={fsSaving}
                      className="rounded-lg bg-[var(--text-primary)] px-4 py-1.5 text-xs font-medium text-[var(--bg-primary)] transition hover:opacity-90 disabled:opacity-50"
                    >
                      {fsSaving ? "保存中…" : "保存并应用"}
                    </button>
                  </div>
                </div>

                {fsGuideOpen && (
                  <ol className="list-decimal space-y-1.5 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)]/70 p-3.5 pl-7 text-[11.5px] leading-relaxed text-[var(--text-secondary)]">
                    <li>
                      登录 <span className="font-mono text-[var(--text-primary)]">open.feishu.cn</span> 创建「企业自建应用」，在「应用能力」中开启「机器人」。
                    </li>
                    <li>
                      在「权限管理」中开通 <code className="font-mono">im:message</code>、<code className="font-mono">im:message.p2p_msg:readonly</code>、<code className="font-mono">im:message.group_at_msg:readonly</code>、<code className="font-mono">im:message:send_as_bot</code>。
                    </li>
                    <li>
                      在「凭证与基础信息」复制 <b>App ID</b> 和 <b>App Secret</b> 填到上方，点击「保存并应用」先建立长连接。
                    </li>
                    <li>
                      在飞书后台「事件与回调 → 事件配置」选择 <b>使用长连接接收事件</b>，添加事件 <code className="font-mono">im.message.receive_v1</code>，最后创建版本并发布生效。
                    </li>
                    <li>
                      在飞书私聊机器人发一条 <code className="font-mono">/status</code> 即可自动记住推送 <code className="font-mono">chat_id</code> 并查看你的 <code className="font-mono">open_id</code>。
                    </li>
                  </ol>
                )}
              </div>
            )}

            {tab === "orchestration" && (
              <div className="space-y-4">
                <div>
                  <div className="text-sm font-semibold text-[var(--text-primary)]">
                    多 Agent 编排配置
                  </div>
                  <p className="mt-0.5 text-xs text-[var(--text-muted)]">
                    配置 <code className="font-mono">/orchestrate</code> 的默认主控引擎、子 Worker 分配、并发上限与决策升级规则（保存于 <code className="font-mono">~/.gcode/orchestration.json</code>）。
                  </p>
                </div>

                <div className="grid grid-cols-1 gap-3.5 sm:grid-cols-2">
                  <div>
                    <label className="block text-xs font-medium text-[var(--text-secondary)]">
                      默认主控引擎（直接与你沟通）
                    </label>
                    <select
                      value={orchCfg.coordinator_backend}
                      onChange={(e) =>
                        setOrchCfg((p) => ({ ...p, coordinator_backend: e.target.value }))
                      }
                      className="mt-1.5 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                    >
                      <option value="agy">Antigravity (agy · 推荐，绕过弱模型)</option>
                      <option value="codex">Codex (gpt-6-luna · 绕过弱模型)</option>
                      <option value="session">跟随当前会话模型</option>
                    </select>
                  </div>

                  <div>
                    <label className="block text-xs font-medium text-[var(--text-secondary)]">
                      默认子 Worker 后端
                    </label>
                    <select
                      value={orchCfg.default_worker_backend}
                      onChange={(e) =>
                        setOrchCfg((p) => ({ ...p, default_worker_backend: e.target.value }))
                      }
                      className="mt-1.5 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                    >
                      <option value="auto">自动（agy → codex → gcode）</option>
                      <option value="agy">固定 Antigravity (agy)</option>
                      <option value="codex">固定 Codex (codex)</option>
                      <option value="gcode">固定内部 gcode</option>
                    </select>
                  </div>

                  <div>
                    <label className="block text-xs font-medium text-[var(--text-secondary)]">
                      默认终审审查者
                    </label>
                    <select
                      value={orchCfg.reviewer_backend}
                      onChange={(e) =>
                        setOrchCfg((p) => ({ ...p, reviewer_backend: e.target.value }))
                      }
                      className="mt-1.5 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                    >
                      <option value="codex">Codex（推荐，交叉审查）</option>
                      <option value="agy">Antigravity (agy)</option>
                      <option value="none">关闭自动终审</option>
                    </select>
                  </div>

                  <div>
                    <label className="block text-xs font-medium text-[var(--text-secondary)]">
                      子 Worker 决策升级策略
                    </label>
                    <select
                      value={orchCfg.escalation_policy}
                      onChange={(e) =>
                        setOrchCfg((p) => ({ ...p, escalation_policy: e.target.value }))
                      }
                      className="mt-1.5 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                    >
                      <option value="coordinator_first">
                        先由主控内部拍板（推荐，不打扰你）
                      </option>
                      <option value="always_ask_user">子 Worker 遇到歧义即弹窗提醒</option>
                    </select>
                  </div>

                  <div>
                    <label className="block text-xs font-medium text-[var(--text-secondary)]">
                      最大并发 Worker 数（1~6）
                    </label>
                    <input
                      type="number"
                      min={1}
                      max={6}
                      value={orchCfg.max_concurrent_workers}
                      onChange={(e) =>
                        setOrchCfg((p) => ({
                          ...p,
                          max_concurrent_workers: Math.max(
                            1,
                            Math.min(6, Number(e.target.value) || 3)
                          ),
                        }))
                      }
                      className="mt-1.5 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                    />
                  </div>

                  <div>
                    <label className="block text-xs font-medium text-[var(--text-secondary)]">
                      低额度预警阈值（剩余 %）
                    </label>
                    <input
                      type="number"
                      min={0}
                      max={90}
                      value={orchCfg.low_quota_threshold}
                      onChange={(e) =>
                        setOrchCfg((p) => ({
                          ...p,
                          low_quota_threshold: Math.max(
                            0,
                            Math.min(90, Number(e.target.value) || 0)
                          ),
                        }))
                      }
                      className="mt-1.5 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                    />
                  </div>
                </div>

                <label className="flex cursor-pointer items-center gap-2.5 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)]/60 px-3.5 py-2.5 text-xs text-[var(--text-primary)]">
                  <input
                    type="checkbox"
                    checked={orchCfg.default_worktree}
                    onChange={(e) =>
                      setOrchCfg((p) => ({ ...p, default_worktree: e.target.checked }))
                    }
                    className="h-4 w-4 accent-sky-500"
                  />
                  <span>写代码类子任务默认开启独立 Git Worktree 隔离（防并行改乱文件）</span>
                </label>

                <div className="flex items-center justify-between border-t border-[var(--border-subtle)] pt-3">
                  <span className="text-xs text-[var(--text-muted)]">
                    {orchNotice || "临时覆盖：聊天框输入 /orchestrate:agy 或 /orchestrate:codex"}
                  </span>
                  <button
                    type="button"
                    disabled={orchSaving}
                    onClick={() => void handleSaveOrch()}
                    className="rounded-lg bg-[var(--text-primary)] px-4 py-1.5 text-xs font-medium text-[var(--bg-primary)] transition hover:opacity-90 disabled:opacity-50"
                  >
                    {orchSaving ? "保存中…" : "保存编排配置"}
                  </button>
                </div>
              </div>
            )}
          </div>
        </div>
      </div>
      {/* 独立的居中弹窗：添加 / 编辑提供商（无需向上滚动） */}
      {formOpen && (
        <div
          className="fixed inset-0 z-[60] flex items-center justify-center bg-black/55 backdrop-blur-xs p-4"
          onClick={() => setFormOpen(false)}
        >
          <form
            onSubmit={(e) => void submitProfileForm(e)}
            onClick={(e) => e.stopPropagation()}
            className="w-full max-w-lg space-y-4 rounded-2xl border border-[var(--border-strong)] bg-[var(--bg-primary)] p-5 shadow-2xl"
          >
            <div className="flex items-center justify-between border-b border-[var(--border-subtle)] pb-3">
              <span className="text-sm font-semibold text-[var(--text-primary)]">
                {editingOldName ? `编辑提供商 · ${editingOldName}` : "添加模型提供商"}
              </span>
              <button
                type="button"
                onClick={() => setFormOpen(false)}
                className="rounded-md p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div>
              <label className="block text-xs text-[var(--text-secondary)]">
                提供商标识 (Provider ID)
              </label>
              <input
                value={fName}
                onChange={(e) => setFName(e.target.value)}
                placeholder="如 deepseek / ark / openrouter"
                className="mt-1.5 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 text-sm text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
              />
            </div>

            <div>
              <label className="block text-xs text-[var(--text-secondary)]">
                接口消息协议
              </label>
              <div className="mt-1.5 grid grid-cols-3 gap-1.5">
                {(
                  [
                    { id: "openai", label: "Chat Completions" },
                    { id: "responses", label: "Responses API" },
                    { id: "anthropic", label: "Anthropic Messages" },
                    { id: "gemini", label: "Google Gemini" },
                  ] as const
                ).map((p) => (
                  <button
                    key={p.id}
                    type="button"
                    onClick={() => setFProtocol(p.id)}
                    className={`rounded-lg border py-2 px-1 text-xs font-medium transition ${
                      fProtocol === p.id
                        ? "border-[var(--text-primary)] bg-[var(--bg-hover)] text-[var(--text-primary)]"
                        : "border-[var(--border-subtle)] bg-[var(--bg-elevated)] text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                    }`}
                  >
                    {p.label}
                  </button>
                ))}
              </div>
            </div>

            <div>
              <label className="block text-xs text-[var(--text-secondary)]">
                API Base URL
              </label>
              <input
                value={fBaseUrl}
                onChange={(e) => setFBaseUrl(e.target.value)}
                placeholder="https://api.deepseek.com/v1"
                className="mt-1.5 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 font-mono text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
              />
            </div>

            <div>
              <label className="block text-xs text-[var(--text-secondary)]">
                旗下模型列表（多个模型用逗号或换行分隔）
              </label>
              <textarea
                rows={3}
                value={fModelsText}
                onChange={(e) => setFModelsText(e.target.value)}
                placeholder="deepseek-reasoner, deepseek-chat"
                className="mt-1.5 w-full resize-none rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 font-mono text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
              />
            </div>

            <div>
              <label className="block text-xs text-[var(--text-secondary)]">
                API Key {editingOldName ? "（留空保留原 Key）" : ""}
              </label>
              <input
                type="password"
                value={fApiKey}
                onChange={(e) => setFApiKey(e.target.value)}
                placeholder={editingOldName ? "••••••••" : "sk-..."}
                className="mt-1.5 w-full rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 font-mono text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
              />
            </div>

            {fError && <div className="text-xs text-red-400">{fError}</div>}

            <div className="flex items-center justify-between border-t border-[var(--border-subtle)] pt-3">
              <label className="flex cursor-pointer items-center gap-2 text-xs text-[var(--text-secondary)]">
                <input
                  type="checkbox"
                  checked={fSetDefault}
                  onChange={(e) => setFSetDefault(e.target.checked)}
                  className="h-4 w-4 accent-neutral-200"
                />
                <span>设为默认提供商</span>
              </label>

              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={() => setFormOpen(false)}
                  className="rounded-lg border border-[var(--border-subtle)] px-3.5 py-1.5 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)]"
                >
                  取消
                </button>
                <button
                  type="submit"
                  disabled={fSaving}
                  className="rounded-lg bg-[var(--text-primary)] px-4 py-1.5 text-xs font-medium text-[var(--bg-primary)] transition hover:opacity-90 disabled:opacity-50"
                >
                  {fSaving ? "保存中…" : "保存提供商"}
                </button>
              </div>
            </div>
          </form>
        </div>
      )}
    </div>
  );
};
