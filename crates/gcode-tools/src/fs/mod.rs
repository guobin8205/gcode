pub mod edit;
pub mod list;
pub mod read;
pub mod search;
pub mod view_image;
pub mod view_video;
pub mod write;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gcode_protocol::paths::{gcode_home_dir, resolve_path_under_root, workspace_state_location};

use serde_json::{Value, json};

/// 将相对或绝对路径安全解析到工作区根目录内，防止路径穿越越界。
pub fn resolve_workspace_path(workspace_root: &Path, raw_path: &str) -> Result<PathBuf, String> {
    resolve_path_under_root(workspace_root, Path::new(raw_path))
}

pub(crate) fn resolve_writable_path(
    workspace_root: &Path,
    raw_path: &str,
) -> Result<PathBuf, String> {
    let target = resolve_workspace_path(workspace_root, raw_path)?;
    let root = workspace_root.canonicalize().map_err(|e| e.to_string())?;
    let guarded = |path: &Path| {
        path.components().any(|c| {
            if let std::path::Component::Normal(name) = c {
                let name = name.to_string_lossy();
                name.eq_ignore_ascii_case(".gcode") || name.eq_ignore_ascii_case(".git")
            } else {
                false
            }
        })
    };
    let relative = target.strip_prefix(root).unwrap_or(&target);
    let input = Path::new(raw_path);
    let lexical = input.strip_prefix(workspace_root).unwrap_or(input);
    if guarded(relative) || guarded(lexical) {
        return Err("工作区运行配置和 Git 元数据禁止通过文件工具写入".into());
    }
    Ok(target)
}

/// 允许读取当前工作区及其输出日志，并保留全局技能的只读访问。
pub fn resolve_readable_path(workspace_root: &Path, raw_path: &str) -> Result<PathBuf, String> {
    let workspace_result = resolve_workspace_path(workspace_root, raw_path);
    if workspace_result.is_ok() {
        return workspace_result;
    }
    let candidate = Path::new(raw_path);
    if !candidate.is_absolute() {
        return workspace_result;
    }

    if let Some(home) = gcode_home_dir() {
        let outputs = workspace_state_location(workspace_root).join("outputs");
        if candidate.extension().is_some_and(|ext| ext == "log")
            && let Ok(path) = resolve_readonly_subtree(&home, &outputs, candidate)
            && path.extension().is_some_and(|ext| ext == "log")
            && path.is_file()
        {
            return Ok(path);
        }
        if let Ok(path) = resolve_readonly_subtree(&home, &home.join("skills"), candidate) {
            return Ok(path);
        }
    }
    workspace_result
}

fn resolve_readonly_subtree(
    anchor: &Path,
    root: &Path,
    candidate: &Path,
) -> Result<PathBuf, String> {
    let root_absolute = std::path::absolute(root).map_err(|e| e.to_string())?;
    let anchor_absolute = std::path::absolute(anchor).map_err(|e| e.to_string())?;
    let suffix = root_absolute
        .strip_prefix(&anchor_absolute)
        .map_err(|e| e.to_string())?;
    let expected = anchor
        .canonicalize()
        .map_err(|e| e.to_string())?
        .join(suffix);
    let canonical = root.canonicalize().map_err(|e| e.to_string())?;
    if canonical != expected {
        return Err("只读目录的位置与配置不符".into());
    }
    let relative = candidate
        .strip_prefix(&root_absolute)
        .or_else(|_| candidate.strip_prefix(&canonical))
        .map_err(|e| e.to_string())?;
    resolve_path_under_root(&canonical, relative)
}

/// 构造键序固定的 JSON Schema 参数对象，保证 Prefix Cache 字节级稳定。
pub fn build_object_schema(
    properties: Vec<(&str, Value)>,
    required: Vec<&str>,
) -> BTreeMap<String, Value> {
    let mut props_map = serde_json::Map::new();
    let mut sorted = properties;
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    for (k, v) in sorted {
        props_map.insert(k.to_string(), v);
    }

    let mut schema = BTreeMap::new();
    schema.insert("type".to_string(), json!("object"));
    schema.insert("properties".to_string(), Value::Object(props_map));
    if !required.is_empty() {
        schema.insert("required".to_string(), json!(required));
    }
    schema
}

#[cfg(test)]
mod writable_tests {
    use super::*;

    #[test]
    fn ordinary_edits_cannot_modify_runtime_configuration() {
        let workspace =
            std::env::temp_dir().join(format!("gcode_write_scope_{}", std::process::id()));
        std::fs::create_dir_all(&workspace).unwrap();
        assert!(resolve_writable_path(&workspace, "src/lib.rs").is_ok());
        assert!(resolve_writable_path(&workspace, ".gcode/config.toml").is_err());
        assert!(resolve_writable_path(&workspace, ".git/config").is_err());
        std::fs::remove_dir(&workspace).unwrap();
    }
}
