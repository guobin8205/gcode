use async_trait::async_trait;
use gcode_protocol::ToolDefinition;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::fs::{build_object_schema, resolve_writable_path};
use crate::hashline::{
    HashlineAnchor, apply_hashline_insert_after, apply_hashline_replace_resolved,
    detect_line_ending, format_with_hashlines,
};
use crate::registry::{Tool, ToolContext, ToolOutput};

/// 代码编辑工具：支持 Hashline 行哈希锚点替换（含 ±15 行自动重定位）、`insert_after`、单次批量 `edits` 以及 `old_string`/`new_string` 兜底。
pub struct EditFileTool;

#[derive(Deserialize, Clone)]
struct EditOperation {
    start_anchor: Option<String>,
    end_anchor: Option<String>,
    insert_after: Option<String>,
    new_content: Option<String>,
    old_string: Option<String>,
    new_string: Option<String>,
}

#[derive(Deserialize)]
struct EditArgs {
    path: String,
    start_anchor: Option<String>,
    end_anchor: Option<String>,
    insert_after: Option<String>,
    new_content: Option<String>,
    old_string: Option<String>,
    new_string: Option<String>,
    /// 可选：单次对同一文件执行多处批量编辑（Hashline 锚点会自动从大行号到小行号倒序应用并支持自动重定位）。
    edits: Option<Vec<EditOperation>>,
}

#[async_trait]
impl Tool for EditFileTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "edit_file".to_string(),
            description: "编辑文件。优先使用 read_file 返回的 Hashline 锚点（start_anchor/end_anchor + new_content，或 insert_after + new_content）；支持 edits 数组单次批量修改同文件多处；也支持 old_string/new_string 精确替换。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("path", json!({ "type": "string", "description": "相对于工作区根目录的文件路径" })),
                    ("start_anchor", json!({ "type": "string", "description": "起始行锚点，格式 `<行号>:<4位哈希>`" })),
                    ("end_anchor", json!({ "type": "string", "description": "可选结束行锚点，省略则只替换单行" })),
                    ("insert_after", json!({ "type": "string", "description": "可选：在指定锚点行之后插入 new_content（不替换该行）" })),
                    ("new_content", json!({ "type": "string", "description": "替换或插入的新代码内容（替换模式传空字符串可删除指定行）" })),
                    ("edits", json!({
                        "type": "array",
                        "description": "可选：批量编辑操作列表，每项可包含 start_anchor/end_anchor/insert_after/new_content 或 old_string/new_string",
                        "items": { "type": "object" }
                    })),
                    ("old_string", json!({ "type": "string", "description": "备选模式：待替换的原文片段" })),
                    ("new_string", json!({ "type": "string", "description": "备选模式：替换后的新文本" })),
                ],
                vec!["path"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let parsed: EditArgs = match serde_json::from_value(args) {
            Ok(v) => v,
            Err(e) => {
                return ToolOutput {
                    content: format!("参数解析失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let target = match resolve_writable_path(&ctx.workspace_root, &parsed.path) {
            Ok(p) => p,
            Err(e) => {
                return ToolOutput {
                    content: e,
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let current = match tokio::fs::read_to_string(&target).await {
            Ok(s) => s,
            Err(e) => {
                return ToolOutput {
                    content: format!("读取目标文件失败 {}: {e}", parsed.path),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let mut ops: Vec<EditOperation> = if let Some(batch) = parsed.edits {
            if batch.is_empty() {
                return ToolOutput {
                    content: "edits 数组不能为空。".to_string(),
                    is_error: true,
                    images: Vec::new(),
                };
            }
            batch
        } else {
            vec![EditOperation {
                start_anchor: parsed.start_anchor,
                end_anchor: parsed.end_anchor,
                insert_after: parsed.insert_after,
                new_content: parsed.new_content,
                old_string: parsed.old_string,
                new_string: parsed.new_string,
            }]
        };

        // 若包含多个带行号锚点的编辑，按行号从大到小倒序执行，防止前序增删行导致后续锚点行号大范围漂移
        if ops.len() > 1 {
            ops.sort_by(|a, b| {
                let la = op_anchor_line(a).unwrap_or(0);
                let lb = op_anchor_line(b).unwrap_or(0);
                lb.cmp(&la)
            });
        }

        let mut working = current.clone();
        let mut focus_start = usize::MAX;
        let mut focus_end = 0usize;

        for (idx, op) in ops.iter().enumerate() {
            match apply_single_op(&working, op) {
                Ok((next, f_start, f_end)) => {
                    working = next;
                    focus_start = focus_start.min(f_start);
                    focus_end = focus_end.max(f_end);
                }
                Err(err_msg) => {
                    let prefix = if ops.len() > 1 {
                        format!("批量编辑第 {} 项失败（未写入磁盘）：", idx + 1)
                    } else {
                        String::new()
                    };
                    return ToolOutput {
                        content: format!("{prefix}{err_msg}"),
                        is_error: true,
                        images: Vec::new(),
                    };
                }
            }
        }
        let updated = working;
        if focus_start == usize::MAX {
            focus_start = 1;
        }

        if let Err(e) = tokio::fs::write(&target, &updated).await {
            return ToolOutput {
                content: format!("写入文件失败 {}: {e}", parsed.path),
                is_error: true,
                images: Vec::new(),
            };
        }

        let old_lines = current.lines().count();
        let new_lines = updated.lines().count();
        let diff_hint = if new_lines >= old_lines {
            format!("+{} 行", new_lines - old_lines)
        } else {
            format!("-{} 行", old_lines - new_lines)
        };
        let batch_note = if ops.len() > 1 {
            format!("，共应用 {} 处修改", ops.len())
        } else {
            String::new()
        };
        let fresh_anchors = preview_line_range(&updated, focus_start, focus_end, 5);

        ToolOutput {
            content: format!(
                "已成功更新 {}（总行数 {} → {}，{}{batch_note}）。\n修改点周边最新锚点（后续连续编辑请直接使用以下新行号与哈希）：\n{}",
                parsed.path, old_lines, new_lines, diff_hint, fresh_anchors
            ),
            is_error: false,
            images: Vec::new(),
        }
    }
}

fn op_anchor_line(op: &EditOperation) -> Option<usize> {
    let raw = op.start_anchor.as_deref().or(op.insert_after.as_deref())?;
    HashlineAnchor::parse(raw).ok().map(|a| a.line)
}

fn apply_single_op(current: &str, op: &EditOperation) -> Result<(String, usize, usize), String> {
    if let Some(after_raw) = &op.insert_after {
        let anchor = HashlineAnchor::parse(after_raw).map_err(|e| e.to_string())?;
        let new_content = op.new_content.as_deref().unwrap_or("");
        apply_hashline_insert_after(current, &anchor, new_content).map_err(|e| {
            let preview = preview_around_line(current, anchor.line, 3);
            format!("{e}\n最新周边行如下，请核对锚点后重试：\n{preview}")
        })
    } else if let Some(start_raw) = &op.start_anchor {
        let start = HashlineAnchor::parse(start_raw).map_err(|e| e.to_string())?;
        let end = match &op.end_anchor {
            Some(raw) => Some(HashlineAnchor::parse(raw).map_err(|e| e.to_string())?),
            None => None,
        };
        let replacement = op.new_content.as_deref().unwrap_or("");
        apply_hashline_replace_resolved(current, &start, end.as_ref(), replacement).map_err(|e| {
            let preview = preview_around_line(current, start.line, 3);
            format!("{e}\n最新周边行如下，请核对锚点后重试：\n{preview}")
        })
    } else if let (Some(old), Some(new)) = (&op.old_string, &op.new_string) {
        let eol = detect_line_ending(current);
        let (effective_old, effective_new) = if current.contains(old.as_str()) {
            (old.clone(), new.clone())
        } else {
            let norm_old = old.replace("\r\n", "\n").replace('\n', eol);
            let norm_new = new.replace("\r\n", "\n").replace('\n', eol);
            (norm_old, norm_new)
        };

        let count = current.matches(&effective_old).count();
        if count == 0 {
            return Err(
                "old_string 未在文件中匹配到，建议改用 read_file + Hashline 锚点编辑。".to_string(),
            );
        }
        if count > 1 {
            return Err(format!(
                "old_string 匹配到 {count} 处，请提供更精确上下文或改用 Hashline 锚点。"
            ));
        }
        let match_byte = current.find(&effective_old).unwrap_or(0);
        let start_line = current[..match_byte].matches('\n').count() + 1;
        let new_span = effective_new.lines().count().max(1);
        let next = current.replacen(&effective_old, &effective_new, 1);
        Ok((next, start_line, start_line + new_span.saturating_sub(1)))
    } else {
        Err("必须提供 start_anchor、insert_after（Hashline 模式）、edits 数组，或 old_string + new_string。".to_string())
    }
}

fn preview_around_line(content: &str, center_line: usize, radius: usize) -> String {
    preview_line_range(content, center_line, center_line, radius)
}

fn preview_line_range(
    content: &str,
    range_start: usize,
    range_end: usize,
    context: usize,
) -> String {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return String::new();
    }
    let start = range_start.saturating_sub(context).max(1);
    let end = (range_end.max(range_start) + context).min(lines.len());
    let slice = lines[(start - 1)..end].join("\n");
    format_with_hashlines(&slice, start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hashline::line_hash;

    #[tokio::test]
    async fn edit_file_preserves_crlf_matches_lf_old_string_and_returns_fresh_anchors() {
        let dir = std::env::temp_dir().join(format!("gcode_edit_crlf_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("demo.rs");
        std::fs::write(&file_path, "fn a() {\r\n    let x = 1;\r\n}\r\n").unwrap();

        let tool = EditFileTool;
        let ctx = ToolContext {
            workspace_root: dir.clone(),
            call_id: "e1".into(),
        };

        // 1. 用 LF 格式的 old_string 匹配 CRLF 文件，并验证返回新锚点 + 保持 CRLF
        let out = tool
            .execute(
                ctx.clone(),
                json!({
                    "path": "demo.rs",
                    "old_string": "fn a() {\n    let x = 1;\n}",
                    "new_string": "fn a() {\n    let x = 1;\n    let y = 2;\n}"
                }),
            )
            .await;
        assert!(!out.is_error, "unexpected error: {}", out.content);
        assert!(out.content.contains("修改点周边最新锚点"));
        assert!(out.content.contains("3:"));
        let disk = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(
            disk,
            "fn a() {\r\n    let x = 1;\r\n    let y = 2;\r\n}\r\n"
        );

        // 2. 用 Hashline 锚点再改一次，验证同样返回新锚点且保持 CRLF
        let anchor3 = format!("3:{}", line_hash("    let y = 2;"));
        let out2 = tool
            .execute(
                ctx,
                json!({
                    "path": "demo.rs",
                    "start_anchor": anchor3,
                    "new_content": "    let y = 42;"
                }),
            )
            .await;
        assert!(!out2.is_error, "unexpected error: {}", out2.content);
        assert!(out2.content.contains("修改点周边最新锚点"));
        assert!(out2.content.contains("let y = 42;"));
        let disk2 = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(
            disk2,
            "fn a() {\r\n    let x = 1;\r\n    let y = 42;\r\n}\r\n"
        );

        // 3. 批量编辑 + insert_after 一次性修改同文件多处
        let anchor2 = format!("2:{}", line_hash("    let x = 1;"));
        let anchor3_new = format!("3:{}", line_hash("    let y = 42;"));
        let out3 = tool
            .execute(
                ToolContext {
                    workspace_root: dir.clone(),
                    call_id: "e3".into(),
                },
                json!({
                    "path": "demo.rs",
                    "edits": [
                        { "start_anchor": anchor2, "new_content": "    let x = 10;" },
                        { "insert_after": anchor3_new, "new_content": "    let z = 99;" }
                    ]
                }),
            )
            .await;
        assert!(!out3.is_error, "unexpected error: {}", out3.content);
        assert!(out3.content.contains("共应用 2 处修改"));
        let disk3 = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(
            disk3,
            "fn a() {\r\n    let x = 10;\r\n    let y = 42;\r\n    let z = 99;\r\n}\r\n"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
