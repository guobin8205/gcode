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
} from "lucide-react";
import type { SaveProfilePayload } from "../api";
import type { AppStateSnapshot, ProfileItemDto, ThemeId, UiPreferences } from "../types";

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

export type SettingsTab = "general" | "models" | "permissions" | "tools";

interface SettingsModalProps {
  open: boolean;
  initialTab: SettingsTab;
  state: AppStateSnapshot;
  prefs: UiPreferences;
  onClose: () => void;
  onUpdatePrefs: (patch: Partial<UiPreferences>) => void;
  onSwitchModel: (profile: string) => void;
  onSwitchMode: (mode: string) => void;
  onSaveProfile: (payload: SaveProfilePayload) => Promise<void>;
  onDeleteProfile: (name: string) => Promise<void>;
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
}) => {
  const [tab, setTab] = useState<SettingsTab>(initialTab);
  const [toolQuery, setToolQuery] = useState("");
  const [expandedTool, setExpandedTool] = useState<string | null>(null);

  // 自定义模型新增/编辑表单状态
  const [formOpen, setFormOpen] = useState(false);
  const [editingExisting, setEditingExisting] = useState(false);
  const [fName, setFName] = useState("");
  const [fModel, setFModel] = useState("");
  const [fBaseUrl, setFBaseUrl] = useState("");
  const [fApiKey, setFApiKey] = useState("");
  const [fProtocol, setFProtocol] = useState<"openai" | "anthropic">("openai");
  const [fSetDefault, setFSetDefault] = useState(true);
  const [fSaving, setFSaving] = useState(false);
  const [fError, setFError] = useState<string | null>(null);

  const openAddForm = () => {
    setEditingExisting(false);
    setFName("");
    setFModel("");
    setFBaseUrl("https://api.deepseek.com/v1");
    setFApiKey("");
    setFProtocol("openai");
    setFSetDefault(true);
    setFError(null);
    setFormOpen(true);
  };

  const openEditForm = (item: ProfileItemDto) => {
    setEditingExisting(true);
    setFName(item.name);
    setFModel(item.model_id || "");
    setFBaseUrl(item.base_url || "");
    setFApiKey("");
    setFProtocol(item.protocol === "anthropic" ? "anthropic" : "openai");
    setFSetDefault(false);
    setFError(null);
    setFormOpen(true);
  };

  const submitProfileForm = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!fName.trim() || !fModel.trim() || !fBaseUrl.trim()) {
      setFError("配置名称、模型 ID 和 API Base URL 均为必填项");
      return;
    }
    setFSaving(true);
    setFError(null);
    try {
      await onSaveProfile({
        name: fName.trim(),
        model_id: fModel.trim(),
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

  React.useEffect(() => {
    setTab(initialTab);
  }, [initialTab, open]);

  if (!open) return null;

  const filteredTools = state.tools.filter(
    (t) =>
      t.name.toLowerCase().includes(toolQuery.toLowerCase()) ||
      t.description.toLowerCase().includes(toolQuery.toLowerCase())
  );

  const tabs: { id: SettingsTab; label: string; icon: React.ReactNode }[] = [
    { id: "general", label: "通用与外观", icon: <Sliders className="h-4 w-4" /> },
    { id: "models", label: "模型配置", icon: <Cpu className="h-4 w-4" /> },
    { id: "permissions", label: "权限与安全", icon: <Shield className="h-4 w-4" /> },
    { id: "tools", label: `工具与 MCP (${state.tools.length})`, icon: <Wrench className="h-4 w-4" /> },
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
              </div>
            )}

            {tab === "models" && (
              <div className="space-y-4">
                <div className="flex items-center justify-between rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] p-3.5 text-xs">
                  <div>
                    <div className="text-[var(--text-muted)]">当前活跃模型</div>
                    <div className="mt-1 font-mono text-sm font-semibold text-[var(--text-primary)]">
                      {state.model_id}
                    </div>
                    <div className="mt-1 text-[11px] text-[var(--text-muted)]">
                      自定义模型持久化保存在{" "}
                      <code className="font-mono">~/.gcode/config.toml</code>
                    </div>
                  </div>
                  <button
                    onClick={openAddForm}
                    className="flex items-center gap-1.5 rounded-lg bg-[var(--text-primary)] px-3 py-1.5 text-xs font-medium text-[var(--bg-primary)] transition hover:opacity-90"
                  >
                    <Plus className="h-3.5 w-3.5" />
                    添加模型
                  </button>
                </div>

                {/* 新增 / 编辑模型表单 */}
                {formOpen && (
                  <form
                    onSubmit={(e) => void submitProfileForm(e)}
                    className="space-y-3 rounded-xl border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-4"
                  >
                    <div className="flex items-center justify-between">
                      <span className="text-xs font-semibold text-[var(--text-primary)]">
                        {editingExisting ? `编辑模型配置 · ${fName}` : "添加自定义模型"}
                      </span>
                      <button
                        type="button"
                        onClick={() => setFormOpen(false)}
                        className="text-xs text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                      >
                        取消
                      </button>
                    </div>

                    <div className="grid grid-cols-2 gap-3">
                      <div>
                        <label className="block text-[11px] text-[var(--text-muted)]">
                          配置名称 (Profile)
                        </label>
                        <input
                          value={fName}
                          disabled={editingExisting}
                          onChange={(e) => setFName(e.target.value)}
                          placeholder="如 my-deepseek"
                          className="mt-1 w-full rounded-md border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2.5 py-1.5 text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)] disabled:opacity-60"
                        />
                      </div>
                      <div>
                        <label className="block text-[11px] text-[var(--text-muted)]">
                          模型标识 (Model ID)
                        </label>
                        <input
                          value={fModel}
                          onChange={(e) => setFModel(e.target.value)}
                          placeholder="如 deepseek-reasoner / glm-5.4"
                          className="mt-1 w-full rounded-md border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2.5 py-1.5 text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                        />
                      </div>
                    </div>

                    <div>
                      <label className="block text-[11px] text-[var(--text-muted)]">
                        API Base URL
                      </label>
                      <input
                        value={fBaseUrl}
                        onChange={(e) => setFBaseUrl(e.target.value)}
                        placeholder="https://api.deepseek.com/v1"
                        className="mt-1 w-full rounded-md border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2.5 py-1.5 font-mono text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                      />
                    </div>

                    <div className="grid grid-cols-2 gap-3">
                      <div>
                        <label className="block text-[11px] text-[var(--text-muted)]">
                          API Key {editingExisting ? "（留空保留原 Key）" : ""}
                        </label>
                        <input
                          type="password"
                          value={fApiKey}
                          onChange={(e) => setFApiKey(e.target.value)}
                          placeholder={editingExisting ? "••••••••" : "sk-..."}
                          className="mt-1 w-full rounded-md border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2.5 py-1.5 font-mono text-xs text-[var(--text-primary)] outline-none focus:border-[var(--border-strong)]"
                        />
                      </div>
                      <div>
                        <label className="block text-[11px] text-[var(--text-muted)]">
                          接口协议
                        </label>
                        <div className="mt-1 flex gap-1.5">
                          <button
                            type="button"
                            onClick={() => setFProtocol("openai")}
                            className={`flex-1 rounded-md border py-1.5 text-xs transition ${
                              fProtocol === "openai"
                                ? "border-[var(--text-primary)] bg-[var(--bg-hover)] text-[var(--text-primary)]"
                                : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-muted)]"
                            }`}
                          >
                            OpenAI 兼容
                          </button>
                          <button
                            type="button"
                            onClick={() => setFProtocol("anthropic")}
                            className={`flex-1 rounded-md border py-1.5 text-xs transition ${
                              fProtocol === "anthropic"
                                ? "border-[var(--text-primary)] bg-[var(--bg-hover)] text-[var(--text-primary)]"
                                : "border-[var(--border-subtle)] bg-[var(--bg-primary)] text-[var(--text-muted)]"
                            }`}
                          >
                            Anthropic
                          </button>
                        </div>
                      </div>
                    </div>

                    <div className="flex items-center justify-between pt-1">
                      <label className="flex cursor-pointer items-center gap-2 text-xs text-[var(--text-secondary)]">
                        <input
                          type="checkbox"
                          checked={fSetDefault}
                          onChange={(e) => setFSetDefault(e.target.checked)}
                          className="h-3.5 w-3.5 accent-neutral-200"
                        />
                        <span>设为默认启动模型</span>
                      </label>

                      <button
                        type="submit"
                        disabled={fSaving}
                        className="rounded-md bg-[var(--text-primary)] px-3.5 py-1.5 text-xs font-medium text-[var(--bg-primary)] transition hover:opacity-90 disabled:opacity-50"
                      >
                        {fSaving ? "保存中…" : "保存并切换"}
                      </button>
                    </div>

                    {fError && (
                      <div className="text-xs text-red-400">{fError}</div>
                    )}
                  </form>
                )}

                <div className="text-xs font-medium text-[var(--text-secondary)]">
                  模型列表（点击卡片热切换，自定义模型支持编辑与删除）
                </div>
                <div className="space-y-2">
                  {(state.profile_items && state.profile_items.length > 0
                    ? state.profile_items
                    : state.available_profiles.map(
                        (name): ProfileItemDto => ({ name, model_id: "" })
                      )
                  ).map((item) => {
                    const active = state.current_profile === item.name;
                    const sourceLabel =
                      item.source === "config.toml"
                        ? "自定义"
                        : item.source === "claude_settings"
                          ? "Claude 导入"
                          : "内置";
                    return (
                      <div
                        key={item.name}
                        onClick={() => onSwitchModel(item.name)}
                        className={`group flex cursor-pointer items-center justify-between gap-3 rounded-lg border px-3.5 py-2.5 transition ${
                          active
                            ? "border-[var(--text-primary)] bg-[var(--bg-hover)]"
                            : "border-[var(--border-subtle)] bg-[var(--bg-elevated)] hover:border-[var(--border-strong)]"
                        }`}
                      >
                        <div className="min-w-0 flex-1">
                          <div className="flex items-center gap-2">
                            <span className="truncate text-sm font-semibold text-[var(--text-primary)]">
                              {item.model_id || item.name}
                            </span>
                            <span className="rounded bg-[var(--bg-primary)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--text-muted)]">
                              {item.name}
                            </span>
                            <span className="rounded bg-[var(--bg-primary)] px-1.5 py-0.5 text-[10.5px] text-[var(--text-muted)]">
                              {sourceLabel}
                            </span>
                            {active && (
                              <span className="rounded bg-[var(--text-primary)] px-1.5 py-0.5 text-[10.5px] font-medium text-[var(--bg-primary)]">
                                当前
                              </span>
                            )}
                          </div>
                          {item.base_url && (
                            <div className="mt-1 truncate font-mono text-[11px] text-[var(--text-muted)]">
                              {item.protocol || "openai"} · {item.base_url}
                            </div>
                          )}
                        </div>

                        <div
                          className="flex shrink-0 items-center gap-1"
                          onClick={(e) => e.stopPropagation()}
                        >
                          <button
                            onClick={() => openEditForm(item)}
                            title={
                              item.editable
                                ? "编辑此模型配置"
                                : "基于此配置复制并自定义保存到 config.toml"
                            }
                            className="rounded-md p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface)] hover:text-[var(--text-primary)]"
                          >
                            <Pencil className="h-3.5 w-3.5" />
                          </button>
                          {item.editable && (
                            <button
                              onClick={() => void onDeleteProfile(item.name)}
                              title="从 ~/.gcode/config.toml 删除此模型"
                              className="rounded-md p-1.5 text-[var(--text-muted)] transition hover:bg-red-500/15 hover:text-red-400"
                            >
                              <Trash2 className="h-3.5 w-3.5" />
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
                    placeholder="搜索已加载工具名称或说明..."
                    className="w-full rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] py-2 pl-9 pr-3 text-xs text-[var(--text-primary)] outline-none focus:border-blue-500"
                  />
                </div>

                <div className="divide-y divide-[var(--border-subtle)] rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-elevated)] overflow-hidden">
                  {filteredTools.map((t) => {
                    const isOpen = expandedTool === t.name;
                    return (
                      <div key={t.name}>
                        <button
                          onClick={() => setExpandedTool(isOpen ? null : t.name)}
                          className="flex w-full items-center justify-between px-3 py-2 text-left text-xs hover:bg-[var(--bg-hover)]/50"
                        >
                          <span className="flex items-center gap-2 min-w-0">
                            {isOpen ? (
                              <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                            ) : (
                              <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                            )}
                            <span className="font-mono font-semibold text-[var(--text-primary)]">
                              {t.name}
                            </span>
                            <span className="truncate text-[var(--text-secondary)]">
                              {t.description.split("\n")[0]}
                            </span>
                          </span>
                        </button>
                        {isOpen && (
                          <div className="border-t border-[var(--border-subtle)] bg-[var(--bg-primary)] px-4 py-2.5 text-[11px] leading-relaxed text-[var(--text-secondary)] whitespace-pre-wrap">
                            {t.description}
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
