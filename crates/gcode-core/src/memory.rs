use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::Utc;
use gcode_models::ModelFamily;
use gcode_protocol::{EventKind, FeedbackSignal, SessionEvent};

/// 记忆写入作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryScope {
    /// 全局个人画像 `~/.gcode/USER.md`
    User,
    /// 当前项目记忆 `<workspace>/.gcode/MEMORY.md`
    Project,
    /// 当前模型家族经验 `~/.gcode/models/<family>.md`
    Model(ModelFamily),
}

/// 快捷记忆与自迭代指令解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickMemoryAction {
    Remember { scope: MemoryScope, content: String },
    Forget { query: String },
    ShowMemory,
    ReviewInbox,
    AcceptInbox { target: String },
    DropInbox { target: String },
    TidyMemory,
    LearnSkill { name: String },
    Reflect,
    ReflectReject { reason: String },
    ShowModelStats,
}

/// 后台轻反思 / `/reflect` 产出的待确认候选记忆条目（落盘于 `.gcode/memory_inbox.md`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryInboxItem {
    pub id: String,
    pub scope: String,
    pub text: String,
    pub hits: usize,
    pub date: String,
}

/// 分模型运行表现统计（供 `/stats models` 展示）。
#[derive(Debug, Clone, Default)]
pub struct ModelPerformanceStats {
    pub model_id: String,
    pub steps: usize,
    pub turns: usize,
    pub edit_calls: usize,
    pub edit_errors: usize,
    pub undo_count: usize,
    pub doom_loops: usize,
    pub truncations: usize,
    pub verify_failures: usize,
    pub prompt_tokens: u64,
    pub cache_hit_tokens: u64,
}

/// 返回用户全局 `~/.gcode` 目录。
pub fn global_gcode_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| PathBuf::from(h).join(".gcode"))
}

/// 返回全局个人画像路径 `~/.gcode/USER.md`。
pub fn global_user_memory_path() -> Option<PathBuf> {
    global_gcode_dir().map(|d| d.join("USER.md"))
}

/// 返回分模型家族经验文件路径 `~/.gcode/models/<family>.md`。
pub fn global_model_memory_path(family: ModelFamily) -> Option<PathBuf> {
    let slug = match family {
        ModelFamily::DeepSeek => "deepseek",
        ModelFamily::Glm => "glm",
        ModelFamily::Kimi => "kimi",
        ModelFamily::OpenAi => "openai",
        ModelFamily::Anthropic => "anthropic",
        ModelFamily::Gemini => "gemini",
        ModelFamily::Generic => "generic",
    };
    global_gcode_dir().map(|d| d.join("models").join(format!("{slug}.md")))
}

/// 返回当前项目长期记忆路径 `<workspace>/.gcode/MEMORY.md`。
pub fn workspace_memory_path(workspace_root: &Path) -> PathBuf {
    gcode_protocol::workspace_state_dir(workspace_root).join("MEMORY.md")
}

/// 读取全局个人画像（上限 ~4000 字符，防止异常膨胀破坏前缀预算）。
pub fn load_user_memory() -> Option<String> {
    let path = global_user_memory_path()?;
    read_capped_markdown(&path, 4_000)
}

/// 读取当前模型家族的专属避坑经验（上限 ~1500 字符）。
pub fn load_model_memory(family: ModelFamily) -> Option<String> {
    let path = global_model_memory_path(family)?;
    read_capped_markdown(&path, 1_500)
}

/// 情境触发型项目记忆条目（SMR 原则：不进入常驻系统提示词，仅在当前轮次命中触发词/路径时尾部注入）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SituationalMemory {
    pub triggers: Vec<String>,
    pub entry: String,
}

/// 读取当前项目长期记忆（上限 ~8000 字符，完整原文，供 `/memory` 与 `/memory tidy` 使用）。
pub fn load_workspace_memory(workspace_root: &Path) -> Option<String> {
    let path = workspace_memory_path(workspace_root);
    read_capped_markdown(&path, 8_000)
}

/// 将 `MEMORY.md` 拆分为「常驻基础记忆」与「情境触发记忆（含 `[when: ...]` 标签）」。
pub fn split_workspace_memory(raw: &str) -> (String, Vec<SituationalMemory>) {
    let mut base_lines = Vec::new();
    let mut situational = Vec::new();
    for line in raw.lines() {
        if let Some(triggers) = extract_when_triggers(line) {
            situational.push(SituationalMemory {
                triggers,
                entry: line.trim().to_string(),
            });
        } else {
            base_lines.push(line);
        }
    }
    (base_lines.join("\n").trim().to_string(), situational)
}

/// 提取行内 `[when: kw1, kw2]`（大小写不敏感）中的触发词列表；无有效触发词时返回 `None`。
fn extract_when_triggers(line: &str) -> Option<Vec<String>> {
    let lower = line.to_ascii_lowercase();
    let start = lower.find("[when:")?;
    let rest = &line[start + 6..];
    let end = rest.find(']')?;
    let inside = &rest[..end];
    let triggers: Vec<String> = inside
        .split([',', '，', '|', ';', '；'])
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if triggers.is_empty() {
        None
    } else {
        Some(triggers)
    }
}

/// 仅读取常驻基础记忆（排除 `[when: ...]` 情境条目，保持系统提示词前缀干净稳定、高缓存命中）。
pub fn load_base_workspace_memory(workspace_root: &Path) -> Option<String> {
    let path = workspace_memory_path(workspace_root);
    let raw = fs::read_to_string(&path).ok()?;
    let (base, _) = split_workspace_memory(&raw);
    let trimmed = base.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= 8_000 {
        Some(trimmed.to_string())
    } else {
        let mut s: String = trimmed.chars().take(8_000).collect();
        s.push_str("\n…（已按前缀预算截断）");
        Some(s)
    }
}

/// SMR 情境记忆按需匹配：仅返回命中当前用户输入或 `@file` 引用路径的 `[when: ...]` 条目（最多 8 条）。
pub fn match_situational_memories(
    workspace_root: &Path,
    user_input: &str,
    referenced_paths: &[String],
) -> Vec<String> {
    let path = workspace_memory_path(workspace_root);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let (_, situational) = split_workspace_memory(&raw);
    if situational.is_empty() {
        return Vec::new();
    }
    let input_lower = user_input.to_ascii_lowercase();
    let paths_lower: Vec<String> = referenced_paths
        .iter()
        .map(|p| p.replace('\\', "/").to_ascii_lowercase())
        .collect();

    let mut matched = Vec::new();
    for item in situational {
        let hit = item.triggers.iter().any(|t| {
            input_lower.contains(t.as_str()) || paths_lower.iter().any(|p| p.contains(t.as_str()))
        });
        if hit {
            matched.push(item.entry);
            if matched.len() >= 8 {
                break;
            }
        }
    }
    matched
}

fn read_capped_markdown(path: &Path, max_chars: usize) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= max_chars {
        Some(trimmed.to_string())
    } else {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push_str("\n…（已按前缀预算截断）");
        Some(s)
    }
}

/// 为记忆条目生成 4 位十六进制短 ID（`m-xxxx`）。
fn make_entry_id(text: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for b in text.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let ts = (Utc::now().timestamp_millis() & 0xffff) as u32;
    let mixed = (hash ^ ts) & 0xffff;
    format!("m-{mixed:04x}")
}

/// 追加一条带短 ID 的结构化记忆条目到全局 `USER.md` 或项目 `MEMORY.md`。
pub fn add_memory_entry(
    scope: MemoryScope,
    workspace_root: &Path,
    content: &str,
) -> Result<(String, PathBuf)> {
    let cleaned = content.trim();
    if cleaned.is_empty() {
        anyhow::bail!("记忆内容不能为空");
    }

    let path = match scope {
        MemoryScope::User => global_user_memory_path()
            .ok_or_else(|| anyhow::anyhow!("无法定位用户主目录，写入 USER.md 失败"))?,
        MemoryScope::Project => workspace_memory_path(workspace_root),
        MemoryScope::Model(family) => global_model_memory_path(family)
            .ok_or_else(|| anyhow::anyhow!("无法定位用户主目录，写入模型经验失败"))?,
    };

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let is_new = !path.exists() || fs::metadata(&path).map_or(true, |m| m.len() == 0);
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    if is_new {
        let title = match scope {
            MemoryScope::User => "# gcode 个人画像与偏好 (USER.md)\n",
            MemoryScope::Project => "# gcode 项目长期记忆 (MEMORY.md)\n",
            MemoryScope::Model(_) => "# gcode 分模型经验提示\n",
        };
        writeln!(file, "{title}")?;
    }

    let id = make_entry_id(cleaned);
    let date = Utc::now().format("%Y-%m-%d");
    writeln!(file, "- [{id}] {cleaned}（{date}）")?;
    Ok((id, path))
}

/// 按条目 ID 或关键词从 `USER.md` 和 `<workspace>/.gcode/MEMORY.md` 中删除匹配行，返回删除条数。
pub fn forget_memory_entries(workspace_root: &Path, query: &str) -> Result<usize> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Ok(0);
    }
    let mut removed = 0usize;
    let mut targets = vec![workspace_memory_path(workspace_root)];
    if let Some(user_path) = global_user_memory_path() {
        targets.push(user_path);
    }

    for path in targets {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let mut kept = Vec::new();
        let mut file_changed = false;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("- ") && trimmed.to_lowercase().contains(&q) {
                removed += 1;
                file_changed = true;
            } else {
                kept.push(line);
            }
        }
        if file_changed {
            let mut next = kept.join("\n");
            if !next.is_empty() {
                next.push('\n');
            }
            fs::write(&path, next)?;
        }
    }

    Ok(removed)
}

/// 解析零摩擦快捷指令（`# <内容>`、`#p <内容>`、`/remember`、`/forget`、`/memory`、`/stats models`）。
pub fn parse_quick_memory_command(input: &str) -> Option<QuickMemoryAction> {
    let trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix("#p ") {
        let c = rest.trim();
        if !c.is_empty() {
            return Some(QuickMemoryAction::Remember {
                scope: MemoryScope::Project,
                content: c.to_string(),
            });
        }
    }
    if let Some(rest) = trimmed.strip_prefix("# ") {
        let c = rest.trim();
        if !c.is_empty() {
            return Some(QuickMemoryAction::Remember {
                scope: MemoryScope::User,
                content: c.to_string(),
            });
        }
    }
    if let Some(rest) = trimmed.strip_prefix("/remember") {
        let rest = rest.trim();
        if let Some(proj) = rest
            .strip_prefix("-p ")
            .or_else(|| rest.strip_prefix("--project "))
        {
            let c = proj.trim();
            if !c.is_empty() {
                return Some(QuickMemoryAction::Remember {
                    scope: MemoryScope::Project,
                    content: c.to_string(),
                });
            }
        } else if !rest.is_empty() {
            return Some(QuickMemoryAction::Remember {
                scope: MemoryScope::User,
                content: rest.to_string(),
            });
        }
    }
    if let Some(rest) = trimmed.strip_prefix("/forget") {
        let q = rest.trim();
        if !q.is_empty() {
            return Some(QuickMemoryAction::Forget {
                query: q.to_string(),
            });
        }
    }
    if trimmed == "/memory" {
        return Some(QuickMemoryAction::ShowMemory);
    }
    if trimmed == "/memory review" {
        return Some(QuickMemoryAction::ReviewInbox);
    }
    if let Some(rest) = trimmed.strip_prefix("/memory accept") {
        let target = rest.trim();
        let target = if target.is_empty() { "all" } else { target };
        return Some(QuickMemoryAction::AcceptInbox {
            target: target.to_string(),
        });
    }
    if let Some(rest) = trimmed.strip_prefix("/memory drop") {
        let target = rest.trim();
        if !target.is_empty() {
            return Some(QuickMemoryAction::DropInbox {
                target: target.to_string(),
            });
        }
    }
    if trimmed == "/memory tidy" {
        return Some(QuickMemoryAction::TidyMemory);
    }
    if let Some(rest) = trimmed.strip_prefix("/learn") {
        let name = rest.trim();
        let name = if name.is_empty() {
            "learned-workflow"
        } else {
            name
        };
        return Some(QuickMemoryAction::LearnSkill {
            name: name.to_string(),
        });
    }
    if trimmed == "/reflect" {
        return Some(QuickMemoryAction::Reflect);
    }
    if let Some(rest) = trimmed.strip_prefix("/reflect reject") {
        let reason = rest.trim();
        if !reason.is_empty() {
            return Some(QuickMemoryAction::ReflectReject {
                reason: reason.to_string(),
            });
        }
    }
    if trimmed == "/stats models" {
        return Some(QuickMemoryAction::ShowModelStats);
    }
    None
}

/// 返回候选记忆收件箱路径 `<workspace>/.gcode/memory_inbox.md`。
pub fn memory_inbox_path(workspace_root: &Path) -> PathBuf {
    gcode_protocol::workspace_state_dir(workspace_root).join("memory_inbox.md")
}

/// 返回 `/reflect` 拒绝记录路径 `<workspace>/.gcode/reflect_rejected.md`（防止重复提议）。
pub fn reflect_rejected_path(workspace_root: &Path) -> PathBuf {
    gcode_protocol::workspace_state_dir(workspace_root).join("reflect_rejected.md")
}

/// 读取候选记忆收件箱中的全部待审核条目。
pub fn load_memory_inbox(workspace_root: &Path) -> Vec<MemoryInboxItem> {
    let path = memory_inbox_path(workspace_root);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        // 格式：- [in-xxxx] [scope] 内容 (hits: 1, 2026-12-02)
        let Some(rest) = trimmed.strip_prefix("- [") else {
            continue;
        };
        let Some((id, after_id)) = rest.split_once("] [") else {
            continue;
        };
        let Some((scope, after_scope)) = after_id.split_once("] ") else {
            continue;
        };
        let (text, hits, date) = if let Some((body, meta)) = after_scope.rsplit_once(" (hits: ") {
            let meta = meta.trim_end_matches(')');
            let mut parts = meta.split(',');
            let hits = parts
                .next()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(1);
            let date = parts
                .next()
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            (body.trim().to_string(), hits, date)
        } else {
            (after_scope.trim().to_string(), 1, String::new())
        };
        if !text.is_empty() {
            items.push(MemoryInboxItem {
                id: id.to_string(),
                scope: scope.to_string(),
                text,
                hits,
                date,
            });
        }
    }
    items
}

fn save_memory_inbox(workspace_root: &Path, items: &[MemoryInboxItem]) -> Result<()> {
    let path = memory_inbox_path(workspace_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut out = String::from("# gcode 候选记忆收件箱 (memory_inbox.md)\n\n");
    for item in items {
        out.push_str(&format!(
            "- [{}] [{}] {} (hits: {}, {})\n",
            item.id, item.scope, item.text, item.hits, item.date
        ));
    }
    fs::write(&path, out)?;
    Ok(())
}

/// 向候选收件箱写入一条候选记忆（若已有相同文本则累加 `hits` 去重）。
pub fn push_memory_inbox(
    workspace_root: &Path,
    scope: &str,
    text: &str,
) -> Result<MemoryInboxItem> {
    let cleaned = text.trim();
    if cleaned.is_empty() {
        anyhow::bail!("候选记忆不能为空");
    }
    let norm_scope = match scope.trim().to_lowercase().as_str() {
        "user" | "global" => "user",
        "model" | "glm" | "deepseek" | "kimi" | "openai" | "anthropic" => scope.trim(),
        _ => "project",
    };

    let mut items = load_memory_inbox(workspace_root);
    let lower = cleaned.to_lowercase();
    if let Some(existing) = items
        .iter_mut()
        .find(|i| i.scope == norm_scope && i.text.to_lowercase() == lower)
    {
        existing.hits += 1;
        let cloned = existing.clone();
        save_memory_inbox(workspace_root, &items)?;
        return Ok(cloned);
    }

    let id = make_entry_id(cleaned).replacen("m-", "in-", 1);
    let item = MemoryInboxItem {
        id,
        scope: norm_scope.to_string(),
        text: cleaned.to_string(),
        hits: 1,
        date: Utc::now().format("%Y-%m-%d").to_string(),
    };
    items.push(item.clone());
    save_memory_inbox(workspace_root, &items)?;
    Ok(item)
}

/// 将候选收件箱中的指定 ID（或 `all`）转正写入对应长期记忆文件，返回转正条数。
pub fn accept_memory_inbox(
    workspace_root: &Path,
    target: &str,
    current_family: ModelFamily,
) -> Result<usize> {
    let items = load_memory_inbox(workspace_root);
    let accept_all = target.eq_ignore_ascii_case("all");
    let mut kept = Vec::new();
    let mut accepted = 0usize;

    for item in items {
        if accept_all || item.id.eq_ignore_ascii_case(target) {
            let scope = match item.scope.as_str() {
                "user" => MemoryScope::User,
                "model" => MemoryScope::Model(current_family),
                "glm" => MemoryScope::Model(ModelFamily::Glm),
                "deepseek" => MemoryScope::Model(ModelFamily::DeepSeek),
                "kimi" => MemoryScope::Model(ModelFamily::Kimi),
                "openai" => MemoryScope::Model(ModelFamily::OpenAi),
                "anthropic" => MemoryScope::Model(ModelFamily::Anthropic),
                _ => MemoryScope::Project,
            };
            add_memory_entry(scope, workspace_root, &item.text)?;
            accepted += 1;
        } else {
            kept.push(item);
        }
    }

    save_memory_inbox(workspace_root, &kept)?;
    Ok(accepted)
}

/// 丢弃候选收件箱中的指定 ID（或 `all`），返回丢弃条数。
pub fn drop_memory_inbox(workspace_root: &Path, target: &str) -> Result<usize> {
    let items = load_memory_inbox(workspace_root);
    let drop_all = target.eq_ignore_ascii_case("all");
    let before = items.len();
    let kept: Vec<_> = items
        .into_iter()
        .filter(|i| !(drop_all || i.id.eq_ignore_ascii_case(target)))
        .collect();
    let dropped = before.saturating_sub(kept.len());
    save_memory_inbox(workspace_root, &kept)?;
    Ok(dropped)
}

/// 格式化展示候选记忆收件箱列表。
pub fn format_memory_inbox(workspace_root: &Path) -> String {
    let items = load_memory_inbox(workspace_root);
    if items.is_empty() {
        return "候选记忆收件箱为空。当复杂任务完成或触发 `/reflect` 时，新提炼的经验会进入这里等待确认。".to_string();
    }
    let mut lines = vec![
        format!("### 待确认候选记忆（共 {} 条）", items.len()),
        "使用 `/memory accept <id>`（或 `/memory accept all`）采纳转正；`/memory drop <id>`（或 `all`）丢弃。".to_string(),
        String::new(),
    ];
    for item in items {
        lines.push(format!(
            "- `[{}]` **{}** — {} *(出现 {} 次, {})*",
            item.id, item.scope, item.text, item.hits, item.date
        ));
    }
    lines.join("\n")
}

/// 记录被用户拒绝的 `/reflect` 提案原因，避免后续离线复盘重复提议。
pub fn record_reflect_rejection(workspace_root: &Path, reason: &str) -> Result<PathBuf> {
    let path = reflect_rejected_path(workspace_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    let date = Utc::now().format("%Y-%m-%d");
    writeln!(file, "- ({date}) {}", reason.trim())?;
    Ok(path)
}

/// `/reflect` 跨会话自动提醒与候选收件箱状态（供状态栏展示与 Turn 结束提醒）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReflectReminderStatus {
    pub due: bool,
    pub new_feedback_count: usize,
    pub days_since_last: Option<i64>,
    pub inbox_count: usize,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct ReflectStateFile {
    last_reflect_at: Option<chrono::DateTime<Utc>>,
}

fn reflect_state_path(workspace_root: &Path) -> PathBuf {
    gcode_protocol::workspace_state_dir(workspace_root).join("reflect_state.json")
}

/// 记录一次 `/reflect` 复盘完成时间戳，重置新增反馈计数基准。
pub fn mark_reflect_completed(workspace_root: &Path) -> Result<()> {
    let path = reflect_state_path(workspace_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let state = ReflectStateFile {
        last_reflect_at: Some(Utc::now()),
    };
    fs::write(path, serde_json::to_string_pretty(&state)?)?;
    Ok(())
}

/// 计算当前工作区是否达到 `/reflect` 提醒条件（新增 ≥ 10 条 Feedback，或距上次复盘 ≥ 7 天且有新反馈），
/// 同时返回当前待确认候选记忆条数 `inbox_count`。
pub fn compute_reflect_reminder(workspace_root: &Path) -> ReflectReminderStatus {
    let inbox_count = load_memory_inbox(workspace_root).len();
    let last_reflect_at = fs::read_to_string(reflect_state_path(workspace_root))
        .ok()
        .and_then(|raw| serde_json::from_str::<ReflectStateFile>(&raw).ok())
        .and_then(|s| s.last_reflect_at);

    let days_since_last = last_reflect_at.map(|ts| (Utc::now() - ts).num_days());
    let dir = gcode_protocol::workspace_sessions_dir(workspace_root);
    let mut new_feedback_count = 0usize;

    if let Ok(entries) = fs::read_dir(&dir) {
        let mut files: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
            .collect();
        files.sort();
        files.reverse();

        for path in files.into_iter().take(20) {
            let Ok(file) = fs::File::open(&path) else {
                continue;
            };
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                // 快速字符串预过滤：跳过 99% 不含 feedback 的巨型工具/正文行，避免启动卡顿
                if !line.contains("\"feedback\"") {
                    continue;
                }
                let Ok(ev) = serde_json::from_str::<SessionEvent>(&line) else {
                    continue;
                };
                if matches!(ev.kind, EventKind::Feedback { .. })
                    && last_reflect_at.is_none_or(|since| ev.timestamp > since)
                {
                    new_feedback_count += 1;
                }
            }
        }
    }

    let due = new_feedback_count >= 10
        || (new_feedback_count > 0 && days_since_last.is_some_and(|d| d >= 7));

    ReflectReminderStatus {
        due,
        new_feedback_count,
        days_since_last,
        inbox_count,
    }
}

/// 收集当前工作区最近 N 个会话中的 `Feedback` 隐式信号摘要（供 `/reflect` 离线复盘使用）。
pub fn collect_recent_feedback_summary(workspace_root: &Path, max_sessions: usize) -> String {
    let dir = gcode_protocol::workspace_sessions_dir(workspace_root);
    let Ok(entries) = fs::read_dir(&dir) else {
        return String::new();
    };
    let mut files: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
        .collect();
    files.sort();
    files.reverse();

    let mut lines = Vec::new();
    for path in files.into_iter().take(max_sessions) {
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            let Ok(ev) = serde_json::from_str::<SessionEvent>(&line) else {
                continue;
            };
            if let EventKind::Feedback {
                signal,
                model_id,
                detail,
            } = ev.kind
            {
                lines.push(format!("- [{signal:?}] ({model_id}) {detail}"));
                if lines.len() >= 40 {
                    return lines.join("\n");
                }
            }
        }
    }
    lines.join("\n")
}

/// 规则判断用户输入是否属于纠正/反驳模型行为（用于隐式 `FeedbackSignal::UserCorrection` 埋点）。
pub fn detect_user_correction(input: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 240 {
        return false;
    }
    let prefixes = [
        "不对",
        "不是",
        "错了",
        "改错了",
        "我说的是",
        "别这样",
        "不要这样",
        "你理解错了",
        "不是这个意思",
        "搞错了",
        "wrong",
        "no, ",
        "nope",
    ];
    let lower = trimmed.to_lowercase();
    prefixes.iter().any(|p| lower.starts_with(p))
}

/// 格式化展示当前全局 `USER.md` 与项目 `MEMORY.md` 的内容摘要。
pub fn format_memory_overview(workspace_root: &Path) -> String {
    let mut sections = Vec::new();
    let user_path = global_user_memory_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "~/.gcode/USER.md".to_string());
    match load_user_memory() {
        Some(u) => sections.push(format!("### 全局个人画像 (`{user_path}`)\n{u}")),
        None => sections.push(format!(
            "### 全局个人画像 (`{user_path}`)\n（暂无记录，可输入 `# 你的偏好` 或 `/remember 内容` 快速添加）"
        )),
    }

    let proj_path = workspace_memory_path(workspace_root);
    match load_workspace_memory(workspace_root) {
        Some(m) => sections.push(format!("### 项目长期记忆 (`{}`)\n{m}", proj_path.display())),
        None => sections.push(format!(
            "### 项目长期记忆 (`{}`)\n（暂无记录，可输入 `#p 项目约定` 或 `/remember -p 内容` 快速添加）",
            proj_path.display()
        )),
    }
    sections.join("\n\n")
}

/// 扫描当前工作区所有历史会话 JSONL，按 `model_id` 汇总表现指标（供 `/stats models` 使用）。
pub fn compute_workspace_model_stats(workspace_root: &Path) -> Result<Vec<ModelPerformanceStats>> {
    let dir = gcode_protocol::workspace_sessions_dir(workspace_root);
    if !dir.exists() {
        return Ok(Vec::new());
    }

    let mut by_model: BTreeMap<String, ModelPerformanceStats> = BTreeMap::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        let mut session_default_model = String::from("unknown");
        let mut last_step_model = String::from("unknown");
        let mut seen_turns: BTreeMap<(String, u64), ()> = BTreeMap::new();

        for line in BufReader::new(file).lines().map_while(Result::ok) {
            if line.trim().is_empty() {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<SessionEvent>(&line) else {
                continue;
            };
            match ev.kind {
                EventKind::SessionStarted { model_id, .. } => {
                    session_default_model = model_id.clone();
                    last_step_model = model_id;
                }
                EventKind::AssistantMessage {
                    usage, model_id, ..
                } => {
                    let m = model_id.unwrap_or_else(|| session_default_model.clone());
                    last_step_model = m.clone();
                    let st = by_model
                        .entry(m.clone())
                        .or_insert_with(|| ModelPerformanceStats {
                            model_id: m.clone(),
                            ..Default::default()
                        });
                    st.steps += 1;
                    st.prompt_tokens += usage.prompt_tokens;
                    st.cache_hit_tokens += usage.cache_hit_tokens;
                    if seen_turns.insert((m, ev.turn_id), ()).is_none() {
                        st.turns += 1;
                    }
                }
                EventKind::ToolResult {
                    tool_name,
                    is_error,
                    ..
                } => {
                    if tool_name == "edit_file" {
                        let st = by_model.entry(last_step_model.clone()).or_insert_with(|| {
                            ModelPerformanceStats {
                                model_id: last_step_model.clone(),
                                ..Default::default()
                            }
                        });
                        st.edit_calls += 1;
                        if is_error {
                            st.edit_errors += 1;
                        }
                    }
                }
                EventKind::Feedback {
                    signal, model_id, ..
                } => {
                    let m = if model_id.is_empty() {
                        last_step_model.clone()
                    } else {
                        model_id
                    };
                    let st = by_model
                        .entry(m.clone())
                        .or_insert_with(|| ModelPerformanceStats {
                            model_id: m,
                            ..Default::default()
                        });
                    match signal {
                        FeedbackSignal::Undo | FeedbackSignal::Rollback => st.undo_count += 1,
                        FeedbackSignal::DoomLoop => st.doom_loops += 1,
                        FeedbackSignal::Truncated => st.truncations += 1,
                        FeedbackSignal::VerifyFailed => st.verify_failures += 1,
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    Ok(by_model.into_values().collect())
}

/// 将分模型统计格式化为 Markdown 表格。
pub fn format_model_stats_report(stats: &[ModelPerformanceStats]) -> String {
    if stats.is_empty() {
        return "当前工作区暂无分模型统计数据。随着对话进行，`gcode` 会自动记录每个模型的步数、编辑成功率与缓存命中率。".to_string();
    }
    let mut lines = vec![
        "### 分模型表现统计 (`/stats models`)".to_string(),
        "| 模型 | Turn 数 | 均步/Turn | 编辑失败率 | Undo | 熔断/截断/验错 | 缓存命中率 |"
            .to_string(),
        "| :--- | ---: | ---: | ---: | ---: | :---: | ---: |".to_string(),
    ];
    for s in stats {
        let avg_steps = if s.turns > 0 {
            format!("{:.1}", s.steps as f64 / s.turns as f64)
        } else {
            "-".to_string()
        };
        let edit_err = if s.edit_calls > 0 {
            format!(
                "{:.0}% ({}/{})",
                s.edit_errors as f64 * 100.0 / s.edit_calls as f64,
                s.edit_errors,
                s.edit_calls
            )
        } else {
            "-".to_string()
        };
        let cache_rate = if s.prompt_tokens > 0 {
            format!(
                "{:.0}%",
                s.cache_hit_tokens as f64 * 100.0 / s.prompt_tokens as f64
            )
        } else {
            "-".to_string()
        };
        lines.push(format!(
            "| `{}` | {} | {} | {} | {} | {}/{}/{} | {} |",
            s.model_id,
            s.turns,
            avg_steps,
            edit_err,
            s.undo_count,
            s.doom_loops,
            s.truncations,
            s.verify_failures,
            cache_rate
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quick_memory_commands_and_corrections() {
        assert_eq!(
            parse_quick_memory_command("# 以后回答尽量简洁"),
            Some(QuickMemoryAction::Remember {
                scope: MemoryScope::User,
                content: "以后回答尽量简洁".to_string()
            })
        );
        assert_eq!(
            parse_quick_memory_command("#p 测试用 cargo test -p gcode-core"),
            Some(QuickMemoryAction::Remember {
                scope: MemoryScope::Project,
                content: "测试用 cargo test -p gcode-core".to_string()
            })
        );
        assert_eq!(
            parse_quick_memory_command("/remember -p 不要改 Cargo.lock"),
            Some(QuickMemoryAction::Remember {
                scope: MemoryScope::Project,
                content: "不要改 Cargo.lock".to_string()
            })
        );
        assert_eq!(
            parse_quick_memory_command("/forget m-1234"),
            Some(QuickMemoryAction::Forget {
                query: "m-1234".to_string()
            })
        );
        assert_eq!(
            parse_quick_memory_command("/stats models"),
            Some(QuickMemoryAction::ShowModelStats)
        );
        assert!(detect_user_correction(
            "不对，我说的是修改 desktop 不是 tui"
        ));
        assert!(!detect_user_correction("帮我看看 main.rs 的结构"));
    }

    #[test]
    fn add_and_forget_project_memory_entries_roundtrip() {
        let dir = std::env::temp_dir().join(format!("gcode_mem_mod_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let (id, path) =
            add_memory_entry(MemoryScope::Project, &dir, "编译用 cargo check").unwrap();
        assert!(path.exists());
        let content = load_workspace_memory(&dir).unwrap();
        assert!(content.contains(&id));
        assert!(content.contains("编译用 cargo check"));

        let removed = forget_memory_entries(&dir, &id).unwrap();
        assert_eq!(removed, 1);
        let after = fs::read_to_string(&path).unwrap();
        assert!(!after.contains("编译用 cargo check"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_inbox_deduplicates_and_promotes_on_accept() {
        let dir = std::env::temp_dir().join(format!("gcode_inbox_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let i1 = push_memory_inbox(&dir, "project", "桌面端需单独编译").unwrap();
        assert_eq!(i1.hits, 1);
        let i2 = push_memory_inbox(&dir, "project", "桌面端需单独编译").unwrap();
        assert_eq!(i2.hits, 2);
        assert_eq!(load_memory_inbox(&dir).len(), 1);

        let accepted = accept_memory_inbox(&dir, &i1.id, ModelFamily::DeepSeek).unwrap();
        assert_eq!(accepted, 1);
        assert!(load_memory_inbox(&dir).is_empty());
        let mem = load_workspace_memory(&dir).unwrap();
        assert!(mem.contains("桌面端需单独编译"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn situational_memory_splits_base_and_matches_by_trigger() {
        let dir = std::env::temp_dir().join(format!("gcode_smr_mem_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".gcode")).unwrap();

        let md = "# gcode 项目长期记忆 (MEMORY.md)\n\
                  ## 约定\n\
                  - [m-0001] 始终用中文回复\n\
                  ## 踩坑\n\
                  - [m-0002] [when: cocos_engine, sanguosha_cli] 编译 CLI 必须使用 v141\n\
                  - [m-0003] [when: vulkan] 修改着色器需校验 SPIR-V\n";
        fs::write(workspace_memory_path(&dir), md).unwrap();

        let base = load_base_workspace_memory(&dir).unwrap();
        assert!(base.contains("始终用中文回复"));
        assert!(!base.contains("v141"));
        assert!(!base.contains("SPIR-V"));

        // 无关输入不触发
        let none = match_situational_memories(&dir, "帮我写个单元测试", &[]);
        assert!(none.is_empty());

        // 关键词命中触发
        let hit1 = match_situational_memories(&dir, "排查 sanguosha_cli 编译报错", &[]);
        assert_eq!(hit1.len(), 1);
        assert!(hit1[0].contains("v141"));

        // @file 路径命中触发
        let hit2 = match_situational_memories(
            &dir,
            "帮我看下这个文件",
            &["cocos2d-x/renderer/backend/vulkan/ContextVk.cpp".to_string()],
        );
        assert_eq!(hit2.len(), 1);
        assert!(hit2[0].contains("SPIR-V"));

        let _ = fs::remove_dir_all(&dir);
    }
}
