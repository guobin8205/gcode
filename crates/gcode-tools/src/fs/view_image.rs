use std::path::Path;

use async_trait::async_trait;
use gcode_protocol::{ImageAttachment, MAX_IMAGE_BYTES, ToolDefinition, image_mime_from_path};
use serde_json::{Value, json};

use crate::fs::build_object_schema;
use crate::registry::{Tool, ToolContext, ToolOutput};
use gcode_protocol::resolve_media_path;

/// 对标 Codex 的 `view_image` 工具：安全校验本地图片并将其作为多模态图片附件返回给模型查看，同时供桌面端内嵌渲染预览。
pub struct ViewImageTool;

#[async_trait]
impl Tool for ViewImageTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "view_image".to_string(),
            description: "Attach a local image file (.png/.jpg/.jpeg/.webp/.gif) to the conversation so you can visually inspect screenshots or UI captures, and display it inline in the desktop UI.".to_string(),
            parameters: build_object_schema(
                vec![(
                    "path",
                    json!({
                        "type": "string",
                        "description": "Relative (to workspace) or absolute path to a local image file."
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

        let Some(mime) = image_mime_from_path(&resolved) else {
            return ToolOutput {
                content: format!(
                    "不支持的图片格式（仅支持 .png/.jpg/.jpeg/.webp/.gif）：{}",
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
                    content: format!("读取图片失败 {}：{e}", resolved.display()),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let size_bytes = meta.len();
        if size_bytes as usize > MAX_IMAGE_BYTES {
            return ToolOutput {
                content: format!(
                    "图片过大：{}（{} bytes，上限 {} bytes）",
                    resolved.display(),
                    size_bytes,
                    MAX_IMAGE_BYTES
                ),
                is_error: true,
                images: Vec::new(),
            };
        }

        let canonical_str = resolved.to_string_lossy().to_string();
        let dims = probe_image_dimensions(&resolved, mime)
            .map(|(w, h)| format!(", {w}x{h}"))
            .unwrap_or_default();

        ToolOutput {
            content: format!("已加载图片：{canonical_str} ({mime}{dims}, {size_bytes} bytes)"),
            is_error: false,
            images: vec![ImageAttachment {
                path: canonical_str,
                mime_type: mime.to_string(),
            }],
        }
    }
}

/// 轻量读取 PNG/GIF 头部尺寸（无需引入重型图像解码库）。
fn probe_image_dimensions(path: &Path, mime: &str) -> Option<(u32, u32)> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 24];
    let n = f.read(&mut buf).ok()?;
    if mime == "image/png" && n >= 24 && &buf[0..8] == b"\x89PNG\r\n\x1a\n" {
        let w = u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]);
        let h = u32::from_be_bytes([buf[20], buf[21], buf[22], buf[23]]);
        return Some((w, h));
    }
    if mime == "image/gif" && n >= 10 && (&buf[0..6] == b"GIF87a" || &buf[0..6] == b"GIF89a") {
        let w = u16::from_le_bytes([buf[6], buf[7]]) as u32;
        let h = u16::from_le_bytes([buf[8], buf[9]]) as u32;
        return Some((w, h));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn view_image_loads_png_and_rejects_non_image() {
        let dir = std::env::temp_dir().join(format!("gcode_view_img_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 最小合法 PNG 头（16x8）
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&16u32.to_be_bytes());
        png.extend_from_slice(&8u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        let img_path = dir.join("shot.png");
        std::fs::write(&img_path, &png).unwrap();

        let txt_path = dir.join("note.txt");
        std::fs::write(&txt_path, "hello").unwrap();

        let tool = ViewImageTool;
        let ctx = ToolContext {
            workspace_root: dir.clone(),
            call_id: "img1".to_string(),
        };

        let ok_res = tool
            .execute(ctx.clone(), json!({ "path": "shot.png" }))
            .await;
        assert!(!ok_res.is_error, "unexpected error: {}", ok_res.content);
        assert_eq!(ok_res.images.len(), 1);
        assert_eq!(ok_res.images[0].mime_type, "image/png");
        assert!(ok_res.content.contains("16x8"));

        let bad_res = tool.execute(ctx, json!({ "path": "note.txt" })).await;
        assert!(bad_res.is_error);
        assert!(bad_res.images.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
