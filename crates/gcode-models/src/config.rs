use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::adapter::ModelFamily;
use crate::anthropic::AnthropicProvider;
use crate::gemini::GeminiProvider;
use crate::openai::OpenAiCompatibleProvider;
use crate::provider::ModelProvider;
use crate::responses::OpenAiResponsesProvider;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiProtocol {
    /// OpenAI Chat Completions (`/chat/completions`)
    OpenAiCompatible,
    /// OpenAI Responses API (`/responses`，Codex / GPT-5 原生协议)
    OpenAiResponses,
    /// Anthropic Messages (`/v1/messages`)
    Anthropic,
    /// Google Gemini 原生协议 (`/v1beta/models/{model}:streamGenerateContent?alt=sse`)
    Gemini,
}

#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub base_url: String,
    pub api_key: String,
    pub model_id: String,
    pub family: ModelFamily,
    pub protocol: ApiProtocol,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("无法读取配置文件 {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("配置文件 JSON 解析失败: {0}")]
    Json(#[from] serde_json::Error),
    #[error("配置缺少必要字段: {0}")]
    MissingField(&'static str),
    #[error("未知 profile: {0}")]
    UnknownProfile(String),
}

#[derive(Debug, Deserialize)]
struct ClaudeSettingsFile {
    #[serde(default)]
    env: HashMap<String, String>,
}

/// 将 Anthropic 风格的接口地址映射为对应的 OpenAI 兼容地址。
/// 如果不认识该地址，则原样返回（通常已是 OpenAI 兼容端点）。
pub fn map_anthropic_url_to_openai(base_url: &str) -> String {
    let u = base_url.to_lowercase();
    if u.contains("api.deepseek.com") {
        // https://api.deepseek.com/anthropic → https://api.deepseek.com/v1
        "https://api.deepseek.com/v1".to_string()
    } else if u.contains("api.moonshot.cn") {
        // https://api.moonshot.cn/anthropic → https://api.moonshot.cn/v1
        "https://api.moonshot.cn/v1".to_string()
    } else if u.contains("open.bigmodel.cn") {
        // 智谱 Coding 套餐 OpenAI 兼容端点：https://open.bigmodel.cn/api/coding/paas/v4
        "https://open.bigmodel.cn/api/coding/paas/v4".to_string()
    } else if u.contains("aicoding.dobest.com") {
        // 公司内网转发端点：OpenAI 协议需走 /v1
        let trimmed = base_url.trim_end_matches('/');
        if trimmed.ends_with("/v1/anthropic") {
            trimmed.trim_end_matches("/anthropic").to_string()
        } else if trimmed.ends_with("/v1") {
            trimmed.to_string()
        } else {
            format!("{trimmed}/v1")
        }
    } else {
        base_url.to_string()
    }
}

/// 根据模型名与接口地址自动推断模型家族。
pub fn infer_model_family(model_id: &str, base_url: &str) -> ModelFamily {
    let m = model_id.to_lowercase();
    let u = base_url.to_lowercase();
    if m.contains("deepseek") || u.contains("deepseek") {
        ModelFamily::DeepSeek
    } else if m.contains("glm")
        || u.contains("bigmodel")
        || u.contains("zhipu")
        || u.contains("dobest")
    {
        ModelFamily::Glm
    } else if m.contains("kimi") || u.contains("moonshot") {
        ModelFamily::Kimi
    } else if m.contains("claude") {
        ModelFamily::Anthropic
    } else if m.contains("gemini") || u.contains("generativelanguage.googleapis.com") {
        ModelFamily::Gemini
    } else if m.contains("gpt") || m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4")
    {
        ModelFamily::OpenAi
    } else {
        ModelFamily::Generic
    }
}

/// 内置 profile 配置——无需 `.claude/settings_*.json` 文件即可使用，API Key 从环境变量读取。
pub fn builtin_profile(profile: &str) -> Option<ProviderConfig> {
    let env_key = |names: &[&str]| -> String {
        for name in names {
            if let Ok(v) = std::env::var(name)
                && !v.trim().is_empty()
            {
                return v;
            }
        }
        String::new()
    };

    match profile {
        "deepseek" => Some(ProviderConfig {
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: env_key(&["DEEPSEEK_API_KEY", "GCODE_API_KEY"]),
            model_id: "deepseek-chat".to_string(),
            family: ModelFamily::DeepSeek,
            protocol: ApiProtocol::OpenAiCompatible,
        }),
        "kimi" => Some(ProviderConfig {
            base_url: "https://api.moonshot.cn/v1".to_string(),
            api_key: env_key(&["MOONSHOT_API_KEY", "KIMI_API_KEY", "GCODE_API_KEY"]),
            model_id: "kimi-k2.5".to_string(),
            family: ModelFamily::Kimi,
            protocol: ApiProtocol::OpenAiCompatible,
        }),
        // zhipu / glm 指向智谱 Coding 套餐 OpenAI 兼容端点
        "zhipu" | "glm" => Some(ProviderConfig {
            base_url: "https://open.bigmodel.cn/api/coding/paas/v4".to_string(),
            api_key: env_key(&["ZHIPU_API_KEY", "GLM_API_KEY", "GCODE_API_KEY"]),
            model_id: "glm-5".to_string(),
            family: ModelFamily::Glm,
            protocol: ApiProtocol::OpenAiCompatible,
        }),
        "gemini" => Some(ProviderConfig {
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            api_key: env_key(&["GEMINI_API_KEY", "GOOGLE_API_KEY", "GCODE_API_KEY"]),
            model_id: "gemini-2.5-pro".to_string(),
            family: ModelFamily::Gemini,
            protocol: ApiProtocol::Gemini,
        }),
        _ => None,
    }
}

/// 从指定路径的 Claude Code `settings_*.json` 加载模型配置。
/// 加载后自动将 Anthropic URL 映射为 OpenAI 兼容 URL，协议默认为 OpenAI 兼容。
pub fn load_from_claude_settings_path(
    path: impl AsRef<Path>,
) -> Result<ProviderConfig, ConfigError> {
    let path_ref = path.as_ref();
    let raw = std::fs::read_to_string(path_ref).map_err(|source| ConfigError::Io {
        path: path_ref.to_path_buf(),
        source,
    })?;
    let parsed: ClaudeSettingsFile = serde_json::from_str(&raw)?;

    let raw_base_url = parsed
        .env
        .get("ANTHROPIC_BASE_URL")
        .cloned()
        .ok_or(ConfigError::MissingField("env.ANTHROPIC_BASE_URL"))?;
    let api_key = parsed
        .env
        .get("ANTHROPIC_AUTH_TOKEN")
        .or_else(|| parsed.env.get("ANTHROPIC_API_KEY"))
        .cloned()
        .ok_or(ConfigError::MissingField("env.ANTHROPIC_AUTH_TOKEN"))?;
    let model_id = parsed
        .env
        .get("ANTHROPIC_MODEL")
        .or_else(|| parsed.env.get("ANTHROPIC_DEFAULT_SONNET_MODEL"))
        .cloned()
        .ok_or(ConfigError::MissingField("env.ANTHROPIC_MODEL"))?;

    // 将 Anthropic 风格 URL 自动转换为 OpenAI 兼容 URL
    let base_url = map_anthropic_url_to_openai(&raw_base_url);
    let family = infer_model_family(&model_id, &base_url);

    Ok(ProviderConfig {
        base_url,
        api_key,
        model_id,
        family,
        // 统一使用 OpenAI 兼容协议——国产模型均已支持
        protocol: ApiProtocol::OpenAiCompatible,
    })
}

/// 按 profile 名称加载配置。
/// 查找顺序：
///   1. `~/.claude/settings_<profile>.json`（profile == "default" 时为 `settings.json`）
///   2. 内置 profile（deepseek / kimi / zhipu / glm）
///   3. 返回 `ConfigError::UnknownProfile`
pub fn load_claude_profile(profile: &str) -> Result<ProviderConfig, ConfigError> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);

    // 先尝试从磁盘文件加载
    if let Some(home) = &home {
        let file_name = if profile == "default" {
            "settings.json".to_string()
        } else {
            format!("settings_{profile}.json")
        };
        let settings_path = home.join(".claude").join(file_name);
        if settings_path.exists() {
            return load_from_claude_settings_path(settings_path);
        }
    }

    // 降级到内置 profile
    if let Some(cfg) = builtin_profile(profile) {
        return Ok(cfg);
    }

    Err(ConfigError::UnknownProfile(profile.to_string()))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TomlProfile {
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub model: String,
    /// 该提供商下可用的模型列表（两层架构：Provider -> Models）；若为空则自动回退到 `model`。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
}

impl TomlProfile {
    /// 返回该提供商去重后的全部可用模型列表。
    pub fn all_models(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.model.trim().is_empty() {
            out.push(self.model.trim().to_string());
        }
        for m in &self.models {
            let trimmed = m.trim();
            if !trimmed.is_empty() && !out.iter().any(|x| x == trimmed) {
                out.push(trimmed.to_string());
            }
        }
        out
    }
}

/// 多模型角色路由配置（`[roles]`）：让主执行、规划/复盘、轻量压缩反思与子代理调研各用最合适的模型。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelRolesConfig {
    /// 日常主执行（工具调用）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main: Option<String>,
    /// 复杂规划、`/reflect`、`/memory tidy`、`/learn`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planner: Option<String>,
    /// 上下文压缩、Turn 结束轻反思、摘要生成
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cheap: Option<String>,
    /// 子代理调研、超长文件/日志分析
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<String>,
}

impl ModelRolesConfig {
    pub fn is_empty(&self) -> bool {
        self.main.is_none()
            && self.planner.is_none()
            && self.cheap.is_none()
            && self.reader.is_none()
    }

    pub fn merge_from(&mut self, other: ModelRolesConfig) {
        if other.main.is_some() {
            self.main = other.main;
        }
        if other.planner.is_some() {
            self.planner = other.planner;
        }
        if other.cheap.is_some() {
            self.cheap = other.cheap;
        }
        if other.reader.is_some() {
            self.reader = other.reader;
        }
    }

    pub fn get(&self, role: &str) -> Option<&str> {
        match role {
            "main" => self.main.as_deref(),
            "planner" => self.planner.as_deref(),
            "cheap" => self.cheap.as_deref(),
            "reader" => self.reader.as_deref(),
            _ => None,
        }
    }
}

/// `gcode` 独立配置文件结构（支持 `~/.gcode/config.toml` 全局 + `<workspace>/.gcode/config.toml` 项目级覆盖）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GcodeConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_profile: Option<String>,
    /// 记住上次在默认提供商下选择的具体模型 ID（如 `deepseek-reasoner`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<String>,
    /// 记住上次使用的思考深度（`auto` / `off` / `low` / `medium` / `high`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<usize>,
    /// 单个 Turn 最大推理步数上限（默认 40，大任务可在 config.toml 中调高）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps_per_turn: Option<usize>,
    /// 可选：代码修改完成后的自动验证命令（如 `cargo check` / `npm run typecheck`），失败时自动回喂模型修复。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_command: Option<String>,
    /// 可选：多模型角色路由配置（`[roles]`）。
    #[serde(default, skip_serializing_if = "ModelRolesConfig::is_empty")]
    pub roles: ModelRolesConfig,
    #[serde(default)]
    pub profiles: BTreeMap<String, TomlProfile>,
    /// 用户主动在界面中删除/隐藏的内置或 Claude 导入提供商（不破坏外部原文件）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_profiles: Vec<String>,
    /// 用户在界面中关闭的技能名称列表（关闭后不注入前缀、不触发自动路由）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_skills: Vec<String>,
    /// 用户在界面中关闭的外部/扩展工具名称列表（关闭后不暴露给模型）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_tools: Vec<String>,
}

impl GcodeConfig {
    fn merge_from(&mut self, other: GcodeConfig) {
        if other.default_profile.is_some() {
            self.default_profile = other.default_profile;
        }
        if other.default_model.is_some() {
            self.default_model = other.default_model;
        }
        if other.default_mode.is_some() {
            self.default_mode = other.default_mode;
        }
        if other.default_reasoning_effort.is_some() {
            self.default_reasoning_effort = other.default_reasoning_effort;
        }
        if other.context_window.is_some() {
            self.context_window = other.context_window;
        }
        if other.max_steps_per_turn.is_some() {
            self.max_steps_per_turn = other.max_steps_per_turn;
        }
        if other.verify_command.is_some() {
            self.verify_command = other.verify_command;
        }
        self.roles.merge_from(other.roles);
        for (k, v) in other.profiles {
            self.profiles.insert(k, v);
        }
        for h in other.hidden_profiles {
            if !self.hidden_profiles.contains(&h) {
                self.hidden_profiles.push(h);
            }
        }
        for s in other.disabled_skills {
            if !self.disabled_skills.contains(&s) {
                self.disabled_skills.push(s);
            }
        }
        for t in other.disabled_tools {
            if !self.disabled_tools.contains(&t) {
                self.disabled_tools.push(t);
            }
        }
    }

    pub fn get_profile(&self, name: &str) -> Option<ProviderConfig> {
        let p = self.profiles.get(name)?;
        let api_key = p
            .api_key
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                p.api_key_env
                    .as_deref()
                    .and_then(|env_name| std::env::var(env_name).ok())
            })
            .or_else(|| std::env::var("GCODE_API_KEY").ok())
            .unwrap_or_default();
        let protocol = match p.protocol.as_deref().map(|s| s.to_lowercase()).as_deref() {
            Some("anthropic") | Some("anthropic_messages") => ApiProtocol::Anthropic,
            Some("responses") | Some("openai_responses") => ApiProtocol::OpenAiResponses,
            Some("gemini") | Some("google") | Some("google_gemini") => ApiProtocol::Gemini,
            _ => ApiProtocol::OpenAiCompatible,
        };
        let base_url = if protocol == ApiProtocol::OpenAiCompatible {
            map_anthropic_url_to_openai(&p.base_url)
        } else {
            p.base_url.clone()
        };
        let family = infer_model_family(&p.model, &base_url);
        Some(ProviderConfig {
            base_url,
            api_key,
            model_id: p.model.clone(),
            family,
            protocol,
        })
    }
}

/// 返回全局配置文件路径 `~/.gcode/config.toml`。
pub fn global_config_path() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| PathBuf::from(h).join(".gcode").join("config.toml"))
}

/// 仅读取全局 `~/.gcode/config.toml`（用于可视化编辑保存，不混入项目级覆盖）。
pub fn load_global_gcode_config() -> GcodeConfig {
    let Some(path) = global_config_path() else {
        return GcodeConfig::default();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return GcodeConfig::default();
    };
    toml::from_str::<GcodeConfig>(&raw).unwrap_or_default()
}

/// 持久化写入全局 `~/.gcode/config.toml`。
pub fn save_global_gcode_config(cfg: &GcodeConfig) -> Result<PathBuf, ConfigError> {
    let path = global_config_path().ok_or(ConfigError::MissingField("HOME/USERPROFILE"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let text =
        toml::to_string_pretty(cfg).map_err(|_| ConfigError::MissingField("toml serialize"))?;
    std::fs::write(&path, text).map_err(|source| ConfigError::Io {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

/// 新增或更新 `~/.gcode/config.toml` 中的提供商配置：
/// - 支持 `old_name` 改名（自动迁移原 Key 并隐藏旧名）；
/// - 若 `api_key` 为空，自动从旧配置或 `~/.claude/settings_*.json` 继承原 Key，防止编辑时丢失密钥。
pub fn upsert_global_profile(
    name: &str,
    old_name: Option<&str>,
    mut profile: TomlProfile,
    set_default: bool,
) -> Result<PathBuf, ConfigError> {
    let key = name.trim();
    if key.is_empty() {
        return Err(ConfigError::MissingField("profile name"));
    }
    let mut cfg = load_global_gcode_config();
    let lookup_name = old_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(key);

    if profile
        .api_key
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        if let Some(existing) = cfg.profiles.get(lookup_name) {
            profile.api_key = existing.api_key.clone();
        } else if let Ok(claude_cfg) = load_claude_profile(lookup_name)
            && !claude_cfg.api_key.trim().is_empty()
        {
            profile.api_key = Some(claude_cfg.api_key);
        }
    }

    if let Some(old) = old_name
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != key)
    {
        cfg.profiles.remove(old);
        if !cfg.hidden_profiles.iter().any(|h| h == old) {
            cfg.hidden_profiles.push(old.to_string());
        }
        if cfg.default_profile.as_deref() == Some(old) {
            cfg.default_profile = Some(key.to_string());
        }
    }

    cfg.hidden_profiles.retain(|h| h != key);
    cfg.profiles.insert(key.to_string(), profile);
    if set_default {
        cfg.default_profile = Some(key.to_string());
    }
    save_global_gcode_config(&cfg)
}

/// 删除或隐藏指定的提供商配置：
/// - 自定义配置直接从 `~/.gcode/config.toml` 移除；
/// - 内置或 `~/.claude/settings_*.json` 导入的提供商则记录到 `hidden_profiles`，使其在界面中立即消失且不破坏原文件。
pub fn delete_global_profile(name: &str) -> Result<bool, ConfigError> {
    let mut cfg = load_global_gcode_config();
    let removed = cfg.profiles.remove(name).is_some();
    if cfg.default_profile.as_deref() == Some(name) {
        cfg.default_profile = None;
    }
    let is_external =
        matches!(name, "deepseek" | "kimi" | "zhipu" | "glm") || load_claude_profile(name).is_ok();
    if is_external && !cfg.hidden_profiles.iter().any(|h| h == name) {
        cfg.hidden_profiles.push(name.to_string());
    }
    save_global_gcode_config(&cfg)?;
    Ok(removed || is_external)
}

/// 解析指定提供商配置，并可选覆写该提供商下的具体模型 ID（支持两层 Provider -> Model 机制）。
pub fn resolve_provider_model(
    workspace_root: &Path,
    provider_name: &str,
    model_override: Option<&str>,
) -> Result<ProviderConfig, ConfigError> {
    let mut cfg = resolve_profile(workspace_root, provider_name)?;
    if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
        cfg.model_id = m.to_string();
        cfg.family = infer_model_family(&cfg.model_id, &cfg.base_url);
    }
    Ok(cfg)
}

/// 按 `[roles]` 角色名（`main` / `planner` / `cheap` / `reader`）解析对应的模型配置。
/// 支持 `"profile"` 或 `"profile/model_id"` 两种写法；未配置或解析失败时返回 `None`（由调用方回退主模型）。
pub fn resolve_role_profile(workspace_root: &Path, role: &str) -> Option<ProviderConfig> {
    let cfg = load_provider_settings(workspace_root);
    let raw = cfg.roles.get(role)?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some((provider, model)) = raw.split_once('/') {
        resolve_provider_model(workspace_root, provider.trim(), Some(model.trim())).ok()
    } else {
        resolve_profile(workspace_root, raw).ok()
    }
}

/// Project-controlled provider URLs and credential references require the same
/// explicit trust as project commands.
pub fn load_provider_settings(workspace_root: &Path) -> GcodeConfig {
    if gcode_protocol::paths::is_project_trusted(workspace_root) {
        load_gcode_config(workspace_root)
    } else {
        load_global_gcode_config()
    }
}

/// 加载并合并 `~/.gcode/config.toml`（全局）与 `<workspace>/.gcode/config.toml`（项目级覆盖）。
pub fn load_gcode_config(workspace_root: &Path) -> GcodeConfig {
    let mut merged = GcodeConfig::default();
    if let Some(home) = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
    {
        let global_path = home.join(".gcode").join("config.toml");
        if let Ok(raw) = std::fs::read_to_string(&global_path)
            && let Ok(parsed) = toml::from_str::<GcodeConfig>(&raw)
        {
            merged.merge_from(parsed);
        }
    }
    let project_path = workspace_root.join(".gcode").join("config.toml");
    if let Ok(raw) = std::fs::read_to_string(&project_path)
        && let Ok(parsed) = toml::from_str::<GcodeConfig>(&raw)
    {
        merged.merge_from(parsed);
    }
    merged
}

/// 按优先级解析指定 profile：`config.toml` → `~/.claude/settings_<profile>.json` → 内置 profile。
pub fn resolve_profile(
    workspace_root: &Path,
    profile: &str,
) -> Result<ProviderConfig, ConfigError> {
    let cfg = load_provider_settings(workspace_root);
    if let Some(p) = cfg.get_profile(profile) {
        return Ok(p);
    }
    load_claude_profile(profile)
}

/// 列出当前工作区下所有可用的 profile 名称（汇总 `config.toml`、`~/.claude/settings_*.json` 与内置 profile）。
pub fn list_available_profiles(workspace_root: &Path) -> Vec<String> {
    let mut names: BTreeSet<String> = BTreeSet::new();
    for builtin in ["deepseek", "kimi", "zhipu", "glm"] {
        names.insert(builtin.to_string());
    }
    let cfg = load_provider_settings(workspace_root);
    for k in cfg.profiles.keys() {
        names.insert(k.clone());
    }
    if let Some(home) = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        && let Ok(entries) = std::fs::read_dir(home.join(".claude"))
    {
        for entry in entries.flatten() {
            if let Some(fname) = entry.file_name().to_str()
                && let Some(stem) = fname
                    .strip_prefix("settings_")
                    .and_then(|s| s.strip_suffix(".json"))
                && !stem.is_empty()
            {
                names.insert(stem.to_string());
            }
        }
    }
    for hidden in &cfg.hidden_profiles {
        names.remove(hidden);
    }
    names.into_iter().collect()
}

/// 根据协议类型构建对应的 `ModelProvider` 实例。
pub fn build_provider(config: &ProviderConfig) -> Arc<dyn ModelProvider> {
    match config.protocol {
        ApiProtocol::OpenAiCompatible => Arc::new(OpenAiCompatibleProvider::new(config.clone())),
        ApiProtocol::OpenAiResponses => Arc::new(OpenAiResponsesProvider::new(
            &config.base_url,
            &config.api_key,
        )),
        ApiProtocol::Anthropic => Arc::new(AnthropicProvider::new(config.clone())),
        ApiProtocol::Gemini => Arc::new(GeminiProvider::new(&config.base_url, &config.api_key)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_settings_json_and_infers_family() {
        let dir = std::env::temp_dir();
        let file = dir.join(format!("gcode_test_settings_{}.json", std::process::id()));
        let json = r#"{
          "env": {
            "ANTHROPIC_AUTH_TOKEN": "sk-test-token",
            "ANTHROPIC_BASE_URL": "https://api.deepseek.com/anthropic",
            "ANTHROPIC_MODEL": "deepseek-flash"
          }
        }"#;
        std::fs::write(&file, json).unwrap();

        let cfg = load_from_claude_settings_path(&file).unwrap();
        let _ = std::fs::remove_file(&file);

        assert_eq!(cfg.family, ModelFamily::DeepSeek);
        // URL 应已被映射为 OpenAI 兼容端点
        assert_eq!(cfg.base_url, "https://api.deepseek.com/v1");
        // 协议应为 OpenAI 兼容
        assert_eq!(cfg.protocol, ApiProtocol::OpenAiCompatible);
        assert_eq!(cfg.model_id, "deepseek-flash");
    }

    #[test]
    fn map_anthropic_url_to_openai_deepseek() {
        assert_eq!(
            map_anthropic_url_to_openai("https://api.deepseek.com/anthropic"),
            "https://api.deepseek.com/v1"
        );
    }

    #[test]
    fn map_anthropic_url_to_openai_kimi() {
        assert_eq!(
            map_anthropic_url_to_openai("https://api.moonshot.cn/anthropic"),
            "https://api.moonshot.cn/v1"
        );
    }

    #[test]
    fn map_anthropic_url_to_openai_bigmodel() {
        assert_eq!(
            map_anthropic_url_to_openai("https://open.bigmodel.cn/api/anthropic"),
            "https://open.bigmodel.cn/api/coding/paas/v4"
        );
    }

    #[test]
    fn map_anthropic_url_passthrough_dobest() {
        // 内网端点自动规范为 /v1
        assert_eq!(
            map_anthropic_url_to_openai("https://aicoding.dobest.com"),
            "https://aicoding.dobest.com/v1"
        );
    }

    #[test]
    fn builtin_profile_zhipu() {
        let cfg = builtin_profile("zhipu").unwrap();
        assert_eq!(cfg.family, ModelFamily::Glm);
        assert_eq!(cfg.protocol, ApiProtocol::OpenAiCompatible);
        assert!(cfg.base_url.contains("open.bigmodel.cn/api/coding/paas/v4"));
    }

    #[test]
    fn builtin_profile_deepseek() {
        let cfg = builtin_profile("deepseek").unwrap();
        assert_eq!(cfg.family, ModelFamily::DeepSeek);
        assert_eq!(cfg.protocol, ApiProtocol::OpenAiCompatible);
    }

    #[test]
    fn builtin_profile_kimi() {
        let cfg = builtin_profile("kimi").unwrap();
        assert_eq!(cfg.family, ModelFamily::Kimi);
        assert_eq!(cfg.protocol, ApiProtocol::OpenAiCompatible);
        assert_eq!(cfg.model_id, "kimi-k2.5");
    }

    #[test]
    fn builtin_profile_unknown() {
        assert!(builtin_profile("unknown_xyz").is_none());
    }

    #[test]
    fn infer_model_family_dobest_is_glm() {
        // aicoding.dobest.com 应识别为 GLM 家族
        let f = infer_model_family("glm-5.2-local", "https://aicoding.dobest.com");
        assert_eq!(f, ModelFamily::Glm);
    }

    #[test]
    fn parses_project_gcode_config_toml_profile() {
        let dir = std::env::temp_dir().join(format!("gcode_toml_cfg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".gcode")).unwrap();
        std::fs::write(
            dir.join(".gcode").join("config.toml"),
            r#"
default_profile = "my-custom"
default_mode = "yolo"
context_window = 256000

[profiles.my-custom]
base_url = "https://api.deepseek.com/v1"
api_key = "sk-test-local"
model = "deepseek-reasoner"
"#,
        )
        .unwrap();

        let cfg = load_gcode_config(&dir);
        assert_eq!(cfg.default_profile.as_deref(), Some("my-custom"));
        assert_eq!(cfg.default_mode.as_deref(), Some("yolo"));
        assert_eq!(cfg.context_window, Some(256_000));

        let resolved = cfg.get_profile("my-custom").unwrap();
        assert_eq!(resolved.model_id, "deepseek-reasoner");
        assert_eq!(resolved.family, ModelFamily::DeepSeek);
        assert_eq!(resolved.protocol, ApiProtocol::OpenAiCompatible);
        assert!(
            !list_available_profiles(&dir)
                .iter()
                .any(|name| name == "my-custom")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
