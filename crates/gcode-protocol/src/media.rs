use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 单张本地图片读盘编码上限（10 MB），防止超大图片撑爆模型上下文或内存。
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// 本地图片附件引用：JSONL 中仅持久化路径与 MIME，发送给模型前按需读盘编码为 base64。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub path: String,
    pub mime_type: String,
}

/// 识别可作为多模态图片喂给 LLM 的扩展名（不含 `.`）。
pub fn mime_type_for_image_ext(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

/// 识别可供桌面端 `/api/media` 预览的图片/视频扩展名白名单（不含 `.`）。
pub fn mime_type_for_media_ext(ext: &str) -> Option<&'static str> {
    if let Some(m) = mime_type_for_image_ext(ext) {
        return Some(m);
    }
    match ext.to_ascii_lowercase().as_str() {
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        "mp4" => Some("video/mp4"),
        "webm" => Some("video/webm"),
        "mov" => Some("video/quicktime"),
        _ => None,
    }
}

/// 解析工作区内的普通媒体文件。调用方负责提供已授权的工作区根目录。
pub fn resolve_media_path(workspace_root: &Path, path: &Path) -> Result<PathBuf, String> {
    let resolved = crate::paths::resolve_path_under_root(workspace_root, path)?;
    let meta = resolved
        .metadata()
        .map_err(|e| format!("无法读取媒体文件：{e}"))?;
    if !meta.is_file() || media_mime_from_path(&resolved).is_none() {
        return Err(format!("路径不是受支持的媒体文件：{}", resolved.display()));
    }
    Ok(resolved)
}

/// 根据文件路径推断 LLM 图片 MIME。
pub fn image_mime_from_path(path: &Path) -> Option<&'static str> {
    path.extension()
        .and_then(|s| s.to_str())
        .and_then(mime_type_for_image_ext)
}

/// 根据文件路径推断媒体预览 MIME（图片 + 视频）。
pub fn media_mime_from_path(path: &Path) -> Option<&'static str> {
    path.extension()
        .and_then(|s| s.to_str())
        .and_then(mime_type_for_media_ext)
}

/// 标准 RFC 4648 Base64 编码（零外部依赖）。
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i];
        let b1 = if i + 1 < input.len() { input[i + 1] } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] } else { 0 };
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);

        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

/// 标准 RFC 4648 Base64 解码（自动忽略空白符）。
pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let cleaned: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return Some(Vec::new());
    }
    if !cleaned.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3);
    for chunk in cleaned.chunks_exact(4) {
        let v0 = val(chunk[0])?;
        let v1 = val(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        let v2 = if pad2 { 0 } else { val(chunk[2])? };
        let v3 = if pad3 { 0 } else { val(chunk[3])? };
        out.push((v0 << 2) | (v1 >> 4));
        if !pad2 {
            out.push((v1 << 4) | (v2 >> 2));
        }
        if !pad3 {
            out.push((v2 << 6) | v3);
        }
    }
    Some(out)
}

/// 按需从磁盘读取图片并编码为 `(raw_base64, data_url)`；文件缺失或超限时返回可读错误。
pub fn read_image_base64(path: &str, mime_type: &str) -> Result<(String, String), String> {
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return Err(format!("路径不是有效文件: {path}"));
    }
    let file = std::fs::File::open(path).map_err(|e| format!("无法打开图片 {path}: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("无法读取图片 {path}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("路径不是有效文件: {path}"));
    }
    if meta.len() > MAX_IMAGE_BYTES as u64 {
        return Err(format!(
            "图片 {path} 过大（{} bytes，上限 {} bytes）",
            meta.len(),
            MAX_IMAGE_BYTES
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取图片失败 {path}: {e}"))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!("图片 {path} 超出 {MAX_IMAGE_BYTES} bytes 上限"));
    }
    let b64 = encode_base64(&bytes);
    let data_url = format!("data:{mime_type};base64,{b64}");
    Ok((b64, data_url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip() {
        for sample in [
            b"".as_slice(),
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            &[0u8, 1, 2, 254, 255],
        ] {
            let enc = encode_base64(sample);
            let dec = decode_base64(&enc).expect("decode should succeed");
            assert_eq!(dec, sample);
        }
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn mime_whitelist_works() {
        assert_eq!(mime_type_for_image_ext("PNG"), Some("image/png"));
        assert_eq!(mime_type_for_image_ext("mp4"), None);
        assert_eq!(mime_type_for_media_ext("mp4"), Some("video/mp4"));
        assert_eq!(mime_type_for_media_ext("rs"), None);
    }
}
