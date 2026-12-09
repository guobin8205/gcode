use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// 全局 gcode 配置根目录（优先 `GCODE_HOME` 环境变量，否则 `~/.gcode`）。
pub fn gcode_home_dir() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("GCODE_HOME")
        && !custom.is_empty()
    {
        return Some(PathBuf::from(custom));
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| PathBuf::from(h).join(".gcode"))
}

/// 将工作区路径规范化为稳定字符串，用于计算确定性哈希（避免盘符大小写、`\\?\` 前缀、尾斜杠导致同一项目分裂出多个状态目录）。
fn canonical_workspace_key_str(workspace_root: &Path) -> String {
    let resolved = fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let mut s = resolved.to_string_lossy().to_string();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        s = stripped.to_string();
    }
    while s.len() > 3 && (s.ends_with('\\') || s.ends_with('/')) {
        s.pop();
    }
    if cfg!(windows) {
        s = s.replace('/', "\\").to_lowercase();
    }
    s
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// 为工作区生成人类可读且无碰撞的目录名，例如 `CodeProj-3a9f12c0e8b1`。
pub fn workspace_project_key(workspace_root: &Path) -> String {
    let norm = canonical_workspace_key_str(workspace_root);
    let hash = fnv1a_64(norm.as_bytes());
    let raw_name = workspace_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("workspace");
    let mut slug: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    if slug.is_empty() {
        slug = "workspace".to_string();
    }
    format!("{slug}-{:012x}", hash & 0xffff_ffff_ffff)
}

fn is_under_temp_dir(path: &Path) -> bool {
    let temp = std::env::temp_dir();
    let norm_p = canonical_workspace_key_str(path);
    let norm_t = canonical_workspace_key_str(&temp);
    norm_p.starts_with(&norm_t)
}

/// 返回该工作区的**用户级运行态数据目录**（存放 `sessions/`、`MEMORY.md`、`todo.json`、`outputs/`、`permissions.json` 等）。
///
/// - 正式项目统一落在 `~/.gcode/projects/<name>-<hash12>/`，彻底脱离项目 Git 仓库，
///   避免 `git stash -u` / UGit 切分支储藏 / `git clean -fd` 导致历史会话与记忆丢失。
/// - 首次访问时自动幂等迁移旧 `<workspace>/.gcode/` 下的运行态文件（不覆盖新目录已有文件）。
/// - 团队共享配置（`config.toml`、`mcp.json`、`hooks.json`、`skills/`）仍留在 `<workspace>/.gcode/`。
pub fn workspace_state_dir(workspace_root: &Path) -> PathBuf {
    let explicit_home = std::env::var_os("GCODE_HOME").is_some_and(|v| !v.is_empty());
    if !explicit_home && is_under_temp_dir(workspace_root) {
        return workspace_root.join(".gcode");
    }
    let Some(home) = gcode_home_dir() else {
        return workspace_root.join(".gcode");
    };
    let state_dir = workspace_state_dir_with_home(workspace_root, &home);
    migrate_legacy_once(workspace_root, &state_dir);
    state_dir
}

/// 指定 `gcode_home` 计算工作区状态目录（便于测试与自定义路径）。
pub fn workspace_state_dir_with_home(workspace_root: &Path, gcode_home: &Path) -> PathBuf {
    gcode_home
        .join("projects")
        .join(workspace_project_key(workspace_root))
}

/// 返回该工作区的历史会话目录（`~/.gcode/projects/<key>/sessions`）。
pub fn workspace_sessions_dir(workspace_root: &Path) -> PathBuf {
    workspace_state_dir(workspace_root).join("sessions")
}

fn migrate_legacy_once(workspace_root: &Path, target_state_dir: &Path) {
    static MIGRATED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let set = MIGRATED.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(mut guard) = set.lock() {
        if !guard.insert(target_state_dir.to_path_buf()) {
            return;
        }
    }
    migrate_legacy_workspace_state(workspace_root, target_state_dir);
}

/// 将旧版 `<workspace>/.gcode/` 下的运行态文件幂等复制到 `~/.gcode/projects/<key>/`（仅补缺，绝不覆盖目标已有文件）。
pub fn migrate_legacy_workspace_state(workspace_root: &Path, target_state_dir: &Path) {
    let legacy_dir = workspace_root.join(".gcode");
    if legacy_dir == target_state_dir {
        return;
    }
    let _ = fs::create_dir_all(target_state_dir);
    let breadcrumb = target_state_dir.join("workspace.txt");
    if !breadcrumb.exists() {
        let _ = fs::write(&breadcrumb, workspace_root.display().to_string());
    }
    if !legacy_dir.is_dir() {
        return;
    }

    const LEGACY_FILES: &[&str] = &[
        "MEMORY.md",
        "memory_inbox.md",
        "reflect_rejected.md",
        "reflect_state.json",
        "permissions.json",
        "session_meta.json",
        "todo.json",
    ];
    for name in LEGACY_FILES {
        let src = legacy_dir.join(name);
        let dst = target_state_dir.join(name);
        if src.is_file() && !dst.exists() {
            let _ = fs::copy(&src, &dst);
        }
    }

    const LEGACY_DIRS: &[&str] = &["sessions", "outputs"];
    for dir_name in LEGACY_DIRS {
        let src_dir = legacy_dir.join(dir_name);
        if !src_dir.is_dir() {
            continue;
        }
        let dst_dir = target_state_dir.join(dir_name);
        let _ = fs::create_dir_all(&dst_dir);
        if let Ok(entries) = fs::read_dir(&src_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && let Some(fname) = path.file_name()
                {
                    let dst = dst_dir.join(fname);
                    if !dst.exists() {
                        let _ = fs::copy(&path, &dst);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_key_is_stable_and_migrates_legacy_state() {
        let root = std::env::temp_dir().join(format!("gcode_paths_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("MyRepo");
        let home = root.join("home_gcode");
        fs::create_dir_all(ws.join(".gcode").join("sessions")).unwrap();
        fs::write(ws.join(".gcode").join("MEMORY.md"), "# mem\n").unwrap();
        fs::write(
            ws.join(".gcode").join("sessions").join("20261204_100000.jsonl"),
            "{\"seq\":1}\n",
        )
        .unwrap();

        let state_dir = workspace_state_dir_with_home(&ws, &home);
        assert!(state_dir.starts_with(home.join("projects")));
        migrate_legacy_workspace_state(&ws, &state_dir);

        assert_eq!(
            fs::read_to_string(state_dir.join("MEMORY.md")).unwrap(),
            "# mem\n"
        );
        assert_eq!(
            fs::read_to_string(state_dir.join("sessions").join("20261204_100000.jsonl")).unwrap(),
            "{\"seq\":1}\n"
        );
        // Existing files in target are never overwritten by legacy copies
        fs::write(state_dir.join("MEMORY.md"), "# newer\n").unwrap();
        migrate_legacy_workspace_state(&ws, &state_dir);
        assert_eq!(
            fs::read_to_string(state_dir.join("MEMORY.md")).unwrap(),
            "# newer\n"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
