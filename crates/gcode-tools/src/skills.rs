use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// 发现的 `SKILL.md` 元数据索引；常驻前缀仅注入名称、一句话描述与路径，
/// 若命中 `triggers`/`paths` 或 `/技能名` 则由 Harness 自动将全文附在本轮消息尾部（保护 KV Cache）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillMeta {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub triggers: Vec<String>,
    pub paths: Vec<String>,
}

/// 扫描全局 `~/.gcode/skills` 与当前项目技能目录（不扫描全局 `~/.claude/skills`）：
/// 优先级从低到高：`~/.gcode/skills` < `<ws>/.claude/skills` < `<ws>/.gcode/skills` < `<ws>/.agents/skills` < `<ws>/.agent/skills`；
/// 结果按名称字典序稳定排序以保障 Prefix Cache。
pub fn discover_skills(workspace_root: &Path) -> Vec<SkillMeta> {
    let mut map: BTreeMap<String, SkillMeta> = BTreeMap::new();

    // 1. 先加载 gcode 全局技能（不加载全局 ~/.claude/skills，避免被外部旧技能刷屏）
    if let Some(home) = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
    {
        scan_skills_dir(&home.join(".gcode").join("skills"), &mut map);
    }

    // 2. 再加载项目级技能（优先级：.claude/skills < .gcode/skills < .agents/skills < .agent/skills）
    scan_skills_dir(&workspace_root.join(".claude").join("skills"), &mut map);
    scan_skills_dir(&workspace_root.join(".gcode").join("skills"), &mut map);
    scan_skills_dir(&workspace_root.join(".agents").join("skills"), &mut map);
    scan_skills_dir(&workspace_root.join(".agent").join("skills"), &mut map);

    map.into_values().collect()
}

/// 将发现的技能索引格式化为字节级稳定的系统提示词片段。
pub fn format_skills_prompt(skills: &[SkillMeta]) -> Option<String> {
    if skills.is_empty() {
        return None;
    }
    let mut lines = vec![
        "## 可用技能 (Skills)".to_string(),
        "以下领域技能采用按需加载模式：当任务匹配某项技能时，先用 `read_file` 读取其 `SKILL.md` 完整指令后再执行。".to_string(),
    ];
    for s in skills {
        lines.push(format!(
            "- `{}` ({}): {}",
            s.name,
            s.path.display(),
            s.description
        ));
    }
    Some(lines.join("\n"))
}

fn scan_skills_dir(dir: &Path, out: &mut BTreeMap<String, SkillMeta>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let skill_file = path.join("SKILL.md");
        if !skill_file.is_file() {
            continue;
        }
        let Ok(content) = fs::read_to_string(&skill_file) else {
            continue;
        };
        let fallback_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("unnamed")
            .to_string();
        let (name, description, triggers, paths) =
            parse_skill_frontmatter(&content, &fallback_name);
        out.insert(
            name.clone(),
            SkillMeta {
                name,
                description,
                path: skill_file,
                triggers,
                paths,
            },
        );
    }
}

/// 轻量解析 YAML Frontmatter 中的 `name`、`description`、`triggers` 与 `paths`。
fn parse_skill_frontmatter(
    content: &str,
    fallback_name: &str,
) -> (String, String, Vec<String>, Vec<String>) {
    let mut name = fallback_name.to_string();
    let mut description = String::new();
    let mut triggers: Vec<String> = Vec::new();
    let mut paths: Vec<String> = Vec::new();

    let trimmed = content.trim_start();
    if let Some(rest) = trimmed.strip_prefix("---")
        && let Some(end_idx) = rest.find("\n---")
    {
        let front = &rest[..end_idx];
        let mut active_list: Option<&str> = None;
        for line in front.lines() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            if let Some(item) = l.strip_prefix("- ") {
                let v = item.trim().trim_matches('"').trim_matches('\'').to_string();
                if !v.is_empty() {
                    match active_list {
                        Some("triggers") => triggers.push(v),
                        Some("paths") => paths.push(v),
                        _ => {}
                    }
                }
                continue;
            }
            active_list = None;
            if let Some(val) = l.strip_prefix("name:") {
                let v = val.trim().trim_matches('"').trim_matches('\'');
                if !v.is_empty() {
                    name = v.to_string();
                }
            } else if let Some(val) = l.strip_prefix("description:") {
                let v = val.trim().trim_matches('"').trim_matches('\'');
                if !v.is_empty() {
                    description = v.to_string();
                }
            } else if let Some(val) = l.strip_prefix("triggers:") {
                let inline = parse_inline_yaml_list(val);
                if inline.is_empty() {
                    active_list = Some("triggers");
                } else {
                    triggers.extend(inline);
                }
            } else if let Some(val) = l.strip_prefix("paths:") {
                let inline = parse_inline_yaml_list(val);
                if inline.is_empty() {
                    active_list = Some("paths");
                } else {
                    paths.extend(inline);
                }
            }
        }
    }

    if description.is_empty() {
        description = content
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && *l != "---" && !l.starts_with('#'))
            .unwrap_or("按需读取 SKILL.md 获取详细指令")
            .chars()
            .take(120)
            .collect();
    }

    (name, description, triggers, paths)
}

fn parse_inline_yaml_list(raw: &str) -> Vec<String> {
    let t = raw.trim();
    let Some(inner) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Vec::new();
    };
    inner
        .split(',')
        .map(|part| part.trim().trim_matches('"').trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 确定性技能路由：根据用户输入（支持 `/技能名` 与 `triggers` 关键词）及 `@` 引用文件路径（`paths`）
/// 匹配需要本轮自动加载的技能，并返回 `(技能元数据, 截断后的正文)`（最多返回 2 个技能以控上下文）。
pub fn match_skills_for_turn<'a>(
    skills: &'a [SkillMeta],
    user_input: &str,
    referenced_paths: &[String],
) -> Vec<(&'a SkillMeta, String)> {
    let lower_input = user_input.to_lowercase();
    let mut matched = Vec::new();

    for skill in skills {
        let explicit_slash = format!("/{}", skill.name.to_lowercase());
        let hit_slash = lower_input
            .split_whitespace()
            .any(|tok| tok == explicit_slash);
        let hit_trigger = skill
            .triggers
            .iter()
            .any(|t| !t.trim().is_empty() && lower_input.contains(&t.to_lowercase()));
        let hit_path = skill.paths.iter().any(|pat| {
            let prefix = pat.trim().trim_end_matches('*').trim_end_matches('/');
            !prefix.is_empty()
                && referenced_paths
                    .iter()
                    .any(|p| p.replace('\\', "/").starts_with(prefix))
        });

        if (hit_slash || hit_trigger || hit_path)
            && let Ok(raw) = fs::read_to_string(&skill.path)
        {
            let body: String = raw.chars().take(10_000).collect();
            matched.push((skill, body));
            if matched.len() >= 2 {
                break;
            }
        }
    }

    matched
}

/// 创建或增量更新技能 `SKILL.md`，并将变更写入 `.gcode/skills/.curator_ledger.jsonl` 审计账本（旧版本自动留档备份）。
pub fn upsert_skill_with_audit(
    workspace_root: &Path,
    skill_name: &str,
    new_markdown: &str,
    reason: &str,
) -> std::io::Result<(PathBuf, bool)> {
    let safe_name: String = skill_name
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let safe_name = safe_name.trim_matches('-').to_string();
    let safe_name = if safe_name.is_empty() {
        "learned-skill".to_string()
    } else {
        safe_name
    };

    let skills_root = workspace_root.join(".gcode").join("skills");
    let skill_dir = skills_root.join(&safe_name);
    fs::create_dir_all(&skill_dir)?;
    let skill_file = skill_dir.join("SKILL.md");

    let is_patch = skill_file.exists();
    if is_patch {
        let old_content = fs::read_to_string(&skill_file).unwrap_or_default();
        let backup_path = skill_dir.join("SKILL.md.bak");
        let _ = fs::write(&backup_path, &old_content);
        // 增量追加/更新：保留原正文并在末尾追加新增经验节，防止弱模型误删已有步骤
        let merged = format!(
            "{}\n\n## 增量补充 ({reason})\n{}\n",
            old_content.trim_end(),
            new_markdown.trim()
        );
        fs::write(&skill_file, merged)?;
    } else {
        fs::write(&skill_file, new_markdown)?;
    }

    // 写入审计账本 `.curator_ledger.jsonl`
    let ledger_path = skills_root.join(".curator_ledger.jsonl");
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&ledger_path)
    {
        let entry = serde_json::json!({
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "skill": safe_name,
            "action": if is_patch { "patch" } else { "create" },
            "reason": reason,
            "path": skill_file.display().to_string(),
        });
        let _ = writeln!(file, "{entry}");
    }

    Ok((skill_file, is_patch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_workspace_skills_and_parses_frontmatter() {
        let dir = std::env::temp_dir().join(format!("gcode_skills_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let skill_dir = dir.join(".gcode").join("skills").join("rust-refactor");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: rust-refactor\ndescription: 安全重构 Rust 代码并跑 clippy\n---\n\n# 详细步骤\n1. 先跑测试\n",
        )
        .unwrap();

        let skills = discover_skills(&dir);
        let found = skills.iter().find(|s| s.name == "rust-refactor").unwrap();
        assert_eq!(found.description, "安全重构 Rust 代码并跑 clippy");

        let prompt = format_skills_prompt(&skills).unwrap();
        assert!(prompt.contains("`rust-refactor`"));
        assert!(prompt.contains("安全重构 Rust 代码并跑 clippy"));

        // 验证 triggers/paths 路由与 upsert_skill_with_audit 增量审计
        let (path, is_patch) = upsert_skill_with_audit(
            &dir,
            "add-tool",
            "---\nname: add-tool\ndescription: 新增工具规范\ntriggers: [\"新增工具\", \"register tool\"]\npaths: [\"crates/gcode-tools/**\"]\n---\n\n1. 注册到 default_core_registry\n",
            "initial",
        )
        .unwrap();
        assert!(!is_patch);
        assert!(path.exists());

        let skills2 = discover_skills(&dir);
        let hit1 = match_skills_for_turn(&skills2, "帮我新增工具一个", &[]);
        assert_eq!(hit1.len(), 1);
        assert_eq!(hit1[0].0.name, "add-tool");

        let hit2 = match_skills_for_turn(
            &skills2,
            "看看这里",
            &["crates/gcode-tools/src/lib.rs".into()],
        );
        assert_eq!(hit2.len(), 1);

        let (_, is_patch2) =
            upsert_skill_with_audit(&dir, "add-tool", "2. 补充单测", "second").unwrap();
        assert!(is_patch2);
        let ledger = fs::read_to_string(dir.join(".gcode/skills/.curator_ledger.jsonl")).unwrap();
        assert!(ledger.contains("\"action\":\"patch\""));

        let _ = fs::remove_dir_all(&dir);
    }
}
