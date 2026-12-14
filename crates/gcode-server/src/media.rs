use super::*;

#[derive(Deserialize)]
pub(super) struct MediaQuery {
    path: String,
    #[serde(default)]
    workspace: Option<String>,
}

/// 只读文本/文档文件预览接口（供桌面端右侧预览栏查看代码与 Markdown，单次上限 512 KB）。
pub(super) async fn get_file_preview(
    State(state): State<Arc<ServerState>>,
    Query(q): Query<MediaQuery>,
) -> impl IntoResponse {
    use tokio::io::AsyncReadExt;
    let raw = q.path.trim();
    if raw.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "empty file path" })),
        );
    }
    // 去掉 #L10-L20 等行号锚点与 file:/// 前缀
    let no_hash = raw.split('#').next().unwrap_or(raw).trim();
    let cleaned = if let Some(rest) = no_hash.strip_prefix("file:///") {
        if rest.len() >= 2 && rest.as_bytes()[1] == b':' {
            rest.to_string()
        } else {
            format!("/{rest}")
        }
    } else if let Some(rest) = no_hash.strip_prefix("file://") {
        rest.to_string()
    } else {
        no_hash.to_string()
    };

    let resolved =
        match preview_path(&state, q.workspace.as_deref(), Path::new(&cleaned), false).await {
            Ok(path) => path,
            Err(status) => {
                return (
                    status,
                    Json(serde_json::json!({ "error": "无法预览此路径" })),
                );
            }
        };

    let meta = match tokio::fs::metadata(&resolved).await {
        Ok(m) if m.is_file() => m,
        Ok(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "路径不是普通文件" })),
            );
        }
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": format!("文件不存在: {}", resolved.display()) })),
            );
        }
    };

    const MAX_PREVIEW_BYTES: usize = 512 * 1024;
    let total_bytes = meta.len() as usize;
    let mut bytes = Vec::new();
    let read_result = async {
        tokio::fs::File::open(&resolved)
            .await?
            .take(MAX_PREVIEW_BYTES as u64)
            .read_to_end(&mut bytes)
            .await
    }
    .await;
    match read_result {
        Ok(_) => {}
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("读取文件失败: {e}") })),
            );
        }
    };
    let slice = &bytes[..];
    // 简单检测二进制文件（前 8KB 内含 NUL 字节）
    let probe_len = slice.len().min(8192);
    if slice[..probe_len].contains(&0) {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(serde_json::json!({ "error": "该文件为二进制文件，无法以文本预览" })),
        );
    }

    let content = String::from_utf8_lossy(slice).to_string();
    let line_count = content.lines().count();
    let name = resolved
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let ext = resolved
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "path": resolved.to_string_lossy().to_string(),
            "name": name,
            "ext": ext,
            "content": content,
            "truncated": total_bytes > MAX_PREVIEW_BYTES,
            "line_count": line_count,
        })),
    )
}

/// 只读本地媒体文件服务（图片 + 视频），支持 HTTP `Range`（206）以供 `<video>` 自由拖动进度条。
pub(super) async fn get_media(
    State(state): State<Arc<ServerState>>,
    Query(q): Query<MediaQuery>,
    headers: HeaderMap,
) -> Response {
    let raw = q.path.trim();
    if raw.is_empty() {
        return (StatusCode::BAD_REQUEST, "empty media path").into_response();
    }
    // 兼容 file:///C:/... 或 file:///path 格式
    let cleaned = if let Some(rest) = raw.strip_prefix("file:///") {
        // Windows 盘符路径 file:///C:/... 去掉前导斜杠；Unix 保留 /
        if rest.len() >= 2 && rest.as_bytes()[1] == b':' {
            rest.to_string()
        } else {
            format!("/{rest}")
        }
    } else if let Some(rest) = raw.strip_prefix("file://") {
        rest.to_string()
    } else {
        raw.to_string()
    };

    let resolved =
        match preview_path(&state, q.workspace.as_deref(), Path::new(&cleaned), true).await {
            Ok(path) => path,
            Err(status) => return status.into_response(),
        };

    let Some(mime) = media_mime_from_path(&resolved) else {
        return (
            StatusCode::FORBIDDEN,
            "unsupported media extension (only image/video files are served)",
        )
            .into_response();
    };
    if mime == "image/svg+xml" {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }

    let meta = match tokio::fs::metadata(&resolved).await {
        Ok(m) if m.is_file() => m,
        _ => return (StatusCode::NOT_FOUND, "media file not found").into_response(),
    };
    let total_len = meta.len();

    if let Some(range) = headers.get(header::RANGE) {
        let Some((start, end)) = range
            .to_str()
            .ok()
            .and_then(|value| parse_http_byte_range(value, total_len))
        else {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{total_len}"))],
            )
                .into_response();
        };
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let chunk_len = (end - start + 1).min(4 * 1024 * 1024);
        let actual_end = start + chunk_len - 1;
        let Ok(mut file) = tokio::fs::File::open(&resolved).await else {
            return (StatusCode::INTERNAL_SERVER_ERROR, "failed to open media").into_response();
        };
        if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            return (StatusCode::RANGE_NOT_SATISFIABLE, "seek failed").into_response();
        }
        let mut buf = vec![0u8; chunk_len as usize];
        if file.read_exact(&mut buf).await.is_err() {
            return (StatusCode::INTERNAL_SERVER_ERROR, "read failed").into_response();
        }
        return Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, mime)
            .header("x-content-type-options", "nosniff")
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, chunk_len.to_string())
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{actual_end}/{total_len}"),
            )
            .header(header::CACHE_CONTROL, "private, max-age=3600")
            .body(Body::from(buf))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    match tokio::fs::File::open(&resolved).await {
        Ok(file) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::ACCEPT_RANGES, "bytes")
            .header("x-content-type-options", "nosniff")
            .header(header::CONTENT_LENGTH, total_len.to_string())
            .header(header::CACHE_CONTROL, "private, max-age=3600")
            .body(Body::from_stream(tokio_util::io::ReaderStream::new(file)))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "failed to read media").into_response(),
    }
}

pub(super) fn attachment_dir() -> PathBuf {
    gcode_protocol::gcode_home_dir()
        .unwrap_or_else(|| std::env::temp_dir().join(".gcode"))
        .join("attachments")
}

async fn preview_path(
    state: &ServerState,
    requested_workspace: Option<&str>,
    path: &Path,
    allow_attachments: bool,
) -> Result<PathBuf, StatusCode> {
    let active = state.active_view.read().await.workspace.clone();
    let path = path.to_path_buf();
    let requested_workspace = requested_workspace.map(PathBuf::from);
    tokio::task::spawn_blocking(move || {
        resolve_preview_path(
            &active,
            requested_workspace.as_deref(),
            &load_known_workspaces(),
            &path,
            allow_attachments.then(attachment_dir).as_deref(),
        )
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

fn resolve_preview_path(
    active: &Path,
    requested_workspace: Option<&Path>,
    known_workspaces: &[PathBuf],
    path: &Path,
    attachments: Option<&Path>,
) -> Result<PathBuf, StatusCode> {
    use gcode_protocol::paths::resolve_path_under_root;

    let known: Vec<_> = known_workspaces
        .iter()
        .map(|p| clean_canonical_path(p))
        .collect();
    let workspace = requested_workspace
        .map(clean_canonical_path)
        .unwrap_or_else(|| active.to_path_buf());
    if workspace != active && !known.contains(&workspace) {
        return Err(StatusCode::FORBIDDEN);
    }
    if let Ok(path) = resolve_path_under_root(&workspace, path) {
        return Ok(path);
    }
    if path.is_absolute() {
        for root in std::iter::once(active)
            .chain(known.iter().map(PathBuf::as_path))
            .chain(attachments)
        {
            if root != workspace
                && let Ok(path) = resolve_path_under_root(root, path)
            {
                return Ok(path);
            }
        }
    }
    Err(StatusCode::FORBIDDEN)
}

fn parse_http_byte_range(header_val: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header_val.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (s_part, e_part) = first.split_once('-')?;
    if s_part.is_empty() {
        let suffix: u64 = e_part.parse().ok()?;
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = s_part.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if e_part.is_empty() {
        total - 1
    } else {
        e_part.parse::<u64>().ok()?.min(total - 1)
    };
    if start > end {
        return None;
    }
    Some((start, end))
}

#[derive(Deserialize)]
pub(super) struct UploadAttachmentReq {
    data_base64: String,
    mime_type: String,
}

/// 接收前端粘贴或拖入的截图，落盘至 `~/.gcode/attachments/` 并返回本地路径引用。
pub(super) async fn post_attachment(Json(req): Json<UploadAttachmentReq>) -> impl IntoResponse {
    let ext = match req.mime_type.trim().to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        other => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("不支持的图片 MIME: {other}") })),
            );
        }
    };
    let raw_b64 = req
        .data_base64
        .split_once(",")
        .map(|(_, rhs)| rhs)
        .unwrap_or(&req.data_base64);
    let Some(bytes) = decode_base64(raw_b64) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "无效的 base64 图片数据" })),
        );
    };
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(
                serde_json::json!({ "error": format!("图片大小超限（上限 {} MB）", MAX_IMAGE_BYTES / 1024 / 1024) }),
            ),
        );
    }

    let valid_image = match ext {
        "png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" => bytes.starts_with(b"\xff\xd8\xff"),
        "webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        "gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        _ => false,
    };
    if !valid_image {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(serde_json::json!({ "error": "图片内容与 MIME 类型不符" })),
        );
    }
    let dir = attachment_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("创建附件目录失败: {e}") })),
        );
    }
    static ATT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = ATT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ts = Utc::now().timestamp_millis();
    let filename = format!("att_{ts}_{seq}.{ext}");
    let dest = dir.join(filename);
    if let Err(e) = tokio::fs::write(&dest, &bytes).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("写入附件失败: {e}") })),
        );
    }
    let normalized_mime = match ext {
        "jpg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "image/png",
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "path": dest.to_string_lossy().to_string(),
            "mime_type": normalized_mime,
        })),
    )
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn previews_absolute_paths_from_registered_projects_only() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let active = root.join("code");
        let other = root.join("daily-digest");
        let outside = root.join("private");
        for dir in [&active, &other, &outside] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("report.md"), "report").unwrap();
        }
        let active = clean_canonical_path(&active);
        let other = clean_canonical_path(&other);
        let known = [other.clone()];
        let result = resolve_preview_path(
            &active,
            Some(&active),
            &known,
            &other.join("report.md"),
            None,
        );
        assert_eq!(
            result.unwrap(),
            other.join("report.md").canonicalize().unwrap()
        );
        let relative =
            resolve_preview_path(&active, Some(&other), &known, Path::new("report.md"), None);
        assert_eq!(
            relative.unwrap(),
            other.join("report.md").canonicalize().unwrap()
        );
        assert_eq!(
            resolve_preview_path(&active, None, &known, &outside.join("report.md"), None),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            resolve_preview_path(
                &active,
                None,
                &known,
                Path::new("../daily-digest/report.md"),
                None
            ),
            Err(StatusCode::FORBIDDEN)
        );
        #[cfg(unix)]
        {
            let link = other.join("external.md");
            std::os::unix::fs::symlink(outside.join("report.md"), &link).unwrap();
            assert_eq!(
                resolve_preview_path(&active, None, &known, &link, None),
                Err(StatusCode::FORBIDDEN)
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
