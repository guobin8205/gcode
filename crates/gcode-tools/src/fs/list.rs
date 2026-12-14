use std::fs;

use async_trait::async_trait;
use gcode_protocol::ToolDefinition;
use ignore::WalkBuilder;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::fs::{build_object_schema, resolve_workspace_path};
use crate::registry::{Tool, ToolContext, ToolOutput};

#[derive(Deserialize)]
struct ListDirArgs {
    #[serde(default = "default_path")]
    path: String,
    #[serde(default = "default_depth")]
    max_depth: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_path() -> String {
    ".".to_string()
}

fn default_depth() -> usize {
    2
}

fn default_limit() -> usize {
    200
}

/// 跨平台只读目录树工具：自动遵守 `.gitignore` 并跳过 `.git` / `target` / `node_modules`，
/// 避免模型在 Windows 下使用 `ls` / `find` 报错。
pub struct ListDirTool;

#[async_trait]
impl Tool for ListDirTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "list_dir".to_string(),
            description: "跨平台列出工作区内目录树（自动遵守 .gitignore 并显示文件大小），优先替代 shell ls/dir 用于项目结构探索。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("path", json!({ "type": "string", "description": "相对工作区的目录路径（默认 '.'）" })),
                    ("max_depth", json!({ "type": "integer", "description": "递归深度（默认 2，最大 5）" })),
                    ("limit", json!({ "type": "integer", "description": "最多返回条目数（默认 200）" })),
                ],
                vec![],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let parsed: ListDirArgs = match serde_json::from_value(args) {
            Ok(v) => v,
            Err(e) => {
                return ToolOutput {
                    content: format!("list_dir 参数解析失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let target = match resolve_workspace_path(&ctx.workspace_root, &parsed.path) {
            Ok(p) => p,
            Err(e) => {
                return ToolOutput {
                    content: e,
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        if !target.is_dir() {
            return ToolOutput {
                content: format!("目标路径不是目录: {}", parsed.path),
                is_error: true,
                images: Vec::new(),
            };
        }

        let depth = parsed.max_depth.clamp(1, 5);
        let limit = parsed.limit.clamp(1, 500);

        let mut rows: Vec<(String, bool, u64)> = Vec::new();
        let mut truncated = false;

        let walk_root = target.clone();
        let walker = WalkBuilder::new(&target)
            .max_depth(Some(depth))
            .hidden(false)
            .follow_links(false)
            .filter_entry(move |e| {
                let name = e.file_name().to_string_lossy();
                !matches!(
                    name.as_ref(),
                    ".git" | "node_modules" | "target" | "__pycache__"
                ) && gcode_protocol::paths::resolve_path_under_root(&walk_root, e.path()).is_ok()
            })
            .build();

        for entry in walker.flatten() {
            let p = entry.path();
            if p == target {
                continue;
            }
            if rows.len() >= limit {
                truncated = true;
                break;
            }
            let rel = p
                .strip_prefix(&target)
                .unwrap_or(p)
                .to_string_lossy()
                .replace('\\', "/");
            let Ok(meta) = fs::symlink_metadata(p) else {
                continue;
            };
            let is_dir = meta.is_dir();
            let size = if is_dir { 0 } else { meta.len() };
            rows.push((rel, is_dir, size));
        }

        rows.sort_by(|a, b| a.0.cmp(&b.0));

        if rows.is_empty() {
            return ToolOutput {
                content: format!("[{} | 空目录]", parsed.path),
                is_error: false,
                images: Vec::new(),
            };
        }

        let mut out = vec![format!(
            "[{} | 共 {} 项{}]",
            parsed.path,
            rows.len(),
            if truncated { "（已截断）" } else { "" }
        )];
        for (rel, is_dir, size) in rows {
            if is_dir {
                out.push(format!("  {rel}/"));
            } else {
                out.push(format!("  {rel}  ({})", format_bytes(size)));
            }
        }

        ToolOutput {
            content: out.join("\n"),
            is_error: false,
            images: Vec::new(),
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes}B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn list_dir_skips_git_and_lists_entries() {
        let dir = std::env::temp_dir().join(format!("gcode_listdir_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join("src").join("main.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let out = ListDirTool
            .execute(
                ToolContext {
                    workspace_root: dir.clone(),
                    call_id: "l1".into(),
                },
                json!({ "path": ".", "max_depth": 2 }),
            )
            .await;

        assert!(!out.is_error);
        assert!(out.content.contains("src/"));
        assert!(out.content.contains("src/main.rs"));
        assert!(!out.content.contains(".git"));

        let _ = fs::remove_dir_all(&dir);
    }
}
