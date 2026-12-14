use std::path::Path;

use async_trait::async_trait;
use gcode_protocol::{ImageAttachment, ToolDefinition, media_mime_from_path};
use serde_json::{Value, json};

use crate::fs::build_object_schema;
use crate::registry::{Tool, ToolContext, ToolOutput};
use gcode_protocol::resolve_media_path;

/// 对标 `view_image` 的视频展示工具：校验本地视频文件并将其挂载到工具结果中，供桌面端渲染可点击预览播放的视频卡片。
pub struct ViewVideoTool;

#[async_trait]
impl Tool for ViewVideoTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "view_video".to_string(),
            description: "Attach a local video file (.mp4/.webm/.mov) to the conversation so the desktop UI renders a clickable preview card and video player for the user.".to_string(),
            parameters: build_object_schema(
                vec![(
                    "path",
                    json!({
                        "type": "string",
                        "description": "Relative (to workspace) or absolute path to a local video file (.mp4/.webm/.mov)."
                    }),
                )],
                vec!["path"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let Some(raw_path) = args.get("path").and_then(|v| v.as_str()) else {
            return ToolOutput {
                content: "缺少必填参数 `path`".to_string(),
                is_error: true,
                images: Vec::new(),
            };
        };

        let raw_trimmed = raw_path.trim();
        if raw_trimmed.is_empty() {
            return ToolOutput {
                content: "参数 `path` 不能为空".to_string(),
                is_error: true,
                images: Vec::new(),
            };
        }

        let resolved = match resolve_media_path(&ctx.workspace_root, Path::new(raw_trimmed)) {
            Ok(path) => path,
            Err(content) => {
                return ToolOutput {
                    content,
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let Some(mime) = media_mime_from_path(&resolved).filter(|m| m.starts_with("video/")) else {
            return ToolOutput {
                content: format!(
                    "不支持的视频格式（仅支持 .mp4/.webm/.mov）：{}",
                    resolved.display()
                ),
                is_error: true,
                images: Vec::new(),
            };
        };

        let meta = match std::fs::metadata(&resolved) {
            Ok(m) if m.is_file() => m,
            Ok(_) => {
                return ToolOutput {
                    content: format!("路径不是普通文件：{}", resolved.display()),
                    is_error: true,
                    images: Vec::new(),
                };
            }
            Err(e) => {
                return ToolOutput {
                    content: format!("读取视频失败 {}：{e}", resolved.display()),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let size_bytes = meta.len();
        let canonical_str = resolved.to_string_lossy().to_string();
        let size_mb = (size_bytes as f64) / (1024.0 * 1024.0);

        ToolOutput {
            content: format!("已挂载视频供前端预览播放：{canonical_str} ({mime}, {size_mb:.2} MB)"),
            is_error: false,
            images: vec![ImageAttachment {
                path: canonical_str,
                mime_type: mime.to_string(),
            }],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn view_video_accepts_mp4_and_rejects_png() {
        let dir = std::env::temp_dir().join(format!("gcode_view_vid_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let vid_path = dir.join("demo.mp4");
        std::fs::write(&vid_path, b"fake mp4 bytes").unwrap();
        let img_path = dir.join("shot.png");
        std::fs::write(&img_path, b"fake png").unwrap();

        let tool = ViewVideoTool;
        let ctx = ToolContext {
            workspace_root: dir.clone(),
            call_id: "vid1".to_string(),
        };

        let ok_res = tool
            .execute(ctx.clone(), json!({ "path": "demo.mp4" }))
            .await;
        assert!(!ok_res.is_error, "unexpected error: {}", ok_res.content);
        assert_eq!(ok_res.images.len(), 1);
        assert_eq!(ok_res.images[0].mime_type, "video/mp4");

        let bad_res = tool.execute(ctx, json!({ "path": "shot.png" })).await;
        assert!(bad_res.is_error);
        assert!(bad_res.images.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
