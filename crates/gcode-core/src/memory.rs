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
}

/// 快捷记忆指令解析结果（不发送给模型，直接由 Harness 确定性处理）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickMemoryAction {
    Remember { scope: MemoryScope, content: String },
    Forget { query: String },
    ShowMemory,
    ShowModelStats,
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
        ModelFamily::Generic => "generic",
    };
    global_gcode_dir().map(|d| d.join("models").join(format!("{slug}.md")))
}

/// 返回当前项目长期记忆路径 `<workspace>/.gcode/MEMORY.md`。
pub fn workspace_memory_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".gcode").join("MEMORY.md")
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

/// 读取当前项目长期记忆（上限 ~8000 字符）。
pub fn load_workspace_memory(workspace_root: &Path) -> Option<String> {
    let path = workspace_memory_path(workspace_root);
    read_capped_markdown(&path, 8_000)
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
    if trimmed == "/stats models" {
        return Some(QuickMemoryAction::ShowModelStats);
    }
    None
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
    let dir = workspace_root.join(".gcode").join("sessions");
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
                        let st = by_model
                            .entry(last_step_model.clone())
                            .or_insert_with(|| ModelPerformanceStats {
                                model_id: last_step_model.clone(),
                                ..Default::default()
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
        "| 模型 | Turn 数 | 均步/Turn | 编辑失败率 | Undo | 熔断/截断/验错 | 缓存命中率 |".to_string(),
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
        assert!(detect_user_correction("不对，我说的是修改 desktop 不是 tui"));
        assert!(!detect_user_correction("帮我看看 main.rs 的结构"));
    }

    #[test]
    fn add_and_forget_project_memory_entries_roundtrip() {
        let dir = std::env::temp_dir().join(format!("gcode_mem_mod_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let (id, path) = add_memory_entry(MemoryScope::Project, &dir, "编译用 cargo check").unwrap();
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
}
