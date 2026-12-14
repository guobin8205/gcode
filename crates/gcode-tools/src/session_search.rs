use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;

use async_trait::async_trait;
use gcode_protocol::{EventKind, SessionEvent, ToolDefinition};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::fs::build_object_schema;
use crate::registry::{Tool, ToolContext, ToolOutput};

/// 本地零依赖跨会话历史检索工具：扫描 `.gcode/sessions/*.jsonl`、`.gcode/subagents/*.jsonl`
/// 与 `.gcode/episodes/*.md`，按多关键词相关性与时间倒序召回相关历史片段。
pub struct SessionSearchTool;

#[derive(Deserialize)]
struct SessionSearchArgs {
    query: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    6
}

struct SearchHit {
    score: usize,
    source: String,
    turn_id: u64,
    role: &'static str,
    snippet: String,
}

#[async_trait]
impl Tool for SessionSearchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "session_search".to_string(),
            description: "跨会话检索当前工作区过去聊过的内容、排查过的报错、改过的文件和子代理记录（支持空格分隔多关键词）。当用户提及“上次/之前/之前那个报错”时优先调用。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("query", json!({ "type": "string", "description": "检索关键词（支持空格分隔多个词）" })),
                    ("limit", json!({ "type": "integer", "description": "最多返回条数（默认 6，最大 15）" })),
                ],
                vec!["query"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let parsed: SessionSearchArgs = match serde_json::from_value(args) {
            Ok(v) => v,
            Err(e) => {
                return ToolOutput {
                    content: format!("session_search 参数解析失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let terms: Vec<String> = parsed
            .query
            .split_whitespace()
            .map(|t| t.trim().to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        if terms.is_empty() {
            return ToolOutput {
                content: "query 不能为空。".to_string(),
                is_error: true,
                images: Vec::new(),
            };
        }

        let limit = parsed.limit.clamp(1, 15);
        let hits = search_workspace_history(&ctx.workspace_root, &terms, limit);
        if hits.is_empty() {
            return ToolOutput {
                content: format!(
                    "未在历史会话与子代理记录中找到与 `{}` 匹配的内容。",
                    parsed.query
                ),
                is_error: false,
                images: Vec::new(),
            };
        }

        let mut lines = vec![format!(
            "在历史会话中找到 {} 条与 `{}` 相关的记录：",
            hits.len(),
            parsed.query
        )];
        for (idx, h) in hits.iter().enumerate() {
            lines.push(format!(
                "{}. [{} | Turn #{} | {} | 相关度 {}]\n   {}",
                idx + 1,
                h.source,
                h.turn_id,
                h.role,
                h.score,
                h.snippet
            ));
        }

        ToolOutput {
            content: lines.join("\n\n"),
            is_error: false,
            images: Vec::new(),
        }
    }
}

fn score_text(text: &str, terms: &[String]) -> usize {
    let lower = text.to_lowercase();
    let mut score = 0usize;
    let mut matched_terms = 0usize;
    for t in terms {
        let count = lower.matches(t.as_str()).count();
        if count > 0 {
            matched_terms += 1;
            score += count.min(5) * 2;
        }
    }
    // 命中全部关键词给予显著加权
    if matched_terms == terms.len() && terms.len() > 1 {
        score += 10;
    }
    score
}

fn extract_snippet(text: &str, terms: &[String], max_chars: usize) -> String {
    let lower = text.to_lowercase();
    let first_byte = terms
        .iter()
        .filter_map(|t| lower.find(t.as_str()))
        .min()
        .unwrap_or(0);
    let prefix_chars = text[..first_byte].chars().count();
    let start_char = prefix_chars.saturating_sub(60);
    let snippet: String = text
        .chars()
        .skip(start_char)
        .take(max_chars)
        .collect::<String>()
        .replace('\n', " ");
    if start_char > 0 {
        format!("…{snippet}…")
    } else {
        snippet
    }
}

fn search_workspace_history(
    workspace_root: &Path,
    terms: &[String],
    limit: usize,
) -> Vec<SearchHit> {
    let mut hits: Vec<SearchHit> = Vec::new();
    let gcode_dir = gcode_protocol::workspace_state_dir(workspace_root);

    // 1. 检索主会话与子代理 JSONL
    for sub in ["sessions", "subagents"] {
        let dir = gcode_dir.join(sub);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
            .collect();
        files.sort();
        files.reverse(); // 最新会话优先

        for path in files.into_iter().take(40) {
            let source = format!(
                "{}/{}",
                sub,
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown")
            );
            let Ok(file) = fs::File::open(&path) else {
                continue;
            };
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(ev) = serde_json::from_str::<SessionEvent>(&line) else {
                    continue;
                };
                let (role, text): (&'static str, &str) = match &ev.kind {
                    EventKind::TurnStarted { user_input, .. } => ("用户", user_input.as_str()),
                    EventKind::AssistantMessage { content, .. } => ("助手", content.as_str()),
                    EventKind::ToolResult { output, .. } => ("工具", output.as_str()),
                    EventKind::CompactionPerformed { summary, .. } => ("摘要", summary.as_str()),
                    _ => continue,
                };
                let score = score_text(text, terms);
                if score > 0 {
                    hits.push(SearchHit {
                        score,
                        source: source.clone(),
                        turn_id: ev.turn_id,
                        role,
                        snippet: extract_snippet(text, terms, 240),
                    });
                }
            }
        }
    }

    // 2. 检索 episodes/*.md 会话摘要
    let ep_dir = gcode_dir.join("episodes");
    if let Ok(entries) = fs::read_dir(&ep_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&path) {
                let score = score_text(&content, terms);
                if score > 0 {
                    let name = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("episode.md");
                    hits.push(SearchHit {
                        score: score + 3,
                        source: format!("episodes/{name}"),
                        turn_id: 0,
                        role: "摘要",
                        snippet: extract_snippet(&content, terms, 260),
                    });
                }
            }
        }
    }

    hits.sort_by(|a, b| b.score.cmp(&a.score));
    hits.truncate(limit);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[tokio::test]
    async fn session_search_finds_matching_history_across_sessions() {
        let dir = std::env::temp_dir().join(format!("gcode_sess_search_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sess_dir = dir.join(".gcode").join("sessions");
        fs::create_dir_all(&sess_dir).unwrap();

        let ev = SessionEvent {
            seq: 1,
            timestamp: Utc::now(),
            turn_id: 2,
            step_id: Some(1),
            ignorable: false,
            kind: EventKind::AssistantMessage {
                content: "修复了 DeepSeek V4.1 传入 reasoning_effort medium 报 HTTP 400 的问题。"
                    .into(),
                reasoning_content: None,
                anthropic_blocks: Vec::new(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                model_id: Some("deepseek-reasoner".into()),
            },
        };
        fs::write(
            sess_dir.join("20261201_100000.jsonl"),
            format!("{}\n", serde_json::to_string(&ev).unwrap()),
        )
        .unwrap();

        let tool = SessionSearchTool;
        let out = tool
            .execute(
                ToolContext {
                    workspace_root: dir.clone(),
                    call_id: "ss1".into(),
                },
                json!({ "query": "DeepSeek 400" }),
            )
            .await;

        assert!(!out.is_error);
        assert!(out.content.contains("DeepSeek V4.1"));
        assert!(out.content.contains("sessions/20261201_100000"));

        let _ = fs::remove_dir_all(&dir);
    }
}
