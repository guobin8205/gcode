use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};

/// 创建隐藏控制台窗口的 `git` 子进程（防止在 Windows GUI 桌面端触发黑框闪烁）。
fn git_cmd() -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.args(["-c", "core.fsmonitor=false"]);
    cmd
}

/// 检测工作区是否位于有效的 Git 仓库工作树内。
pub fn is_git_repo(workspace_root: &Path) -> bool {
    git_cmd()
        .arg("-C")
        .arg(workspace_root)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
        .unwrap_or(false)
}

/// 使用独立临时索引拍摄当前工作区的轻量 Git Tree 快照（排除 `.gcode/`），
/// 完全不修改用户的 `.git/index` 或提交历史。非 Git 仓库返回 `Ok(None)`。
pub fn capture_tree_snapshot(workspace_root: &Path) -> Result<Option<String>> {
    capture_with_index(workspace_root, &TempIndex::new()?)
}

fn capture_with_index(workspace_root: &Path, temp_index: &TempIndex) -> Result<Option<String>> {
    let probe = git_cmd()
        .arg("-C")
        .arg(workspace_root)
        .env("LC_ALL", "C")
        .args(["rev-parse", "--is-inside-work-tree", "--show-prefix"])
        .output()
        .context("检测 Git 工作区失败")?;
    if !probe.status.success() {
        let detail = String::from_utf8_lossy(&probe.stderr);
        if detail.contains("not a git repository") {
            return Ok(None);
        }
        bail!("检测 Git 工作区失败：{}", detail.trim());
    }
    let location = String::from_utf8_lossy(&probe.stdout);
    let mut lines = location.lines();
    if lines.next() != Some("true") {
        return Ok(None);
    }
    ensure!(
        lines.next().unwrap_or_default().is_empty(),
        "Git 快照要求从工作树根目录打开工作区"
    );

    let head = git_cmd()
        .arg("-C")
        .arg(workspace_root)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()
        .context("检测 Git HEAD 失败")?;
    ensure!(
        head.status.success() || head.status.code() == Some(1),
        "检测 Git HEAD 失败：{}",
        String::from_utf8_lossy(&head.stderr).trim()
    );
    let baseline = if head.status.success() {
        "HEAD"
    } else {
        "--empty"
    };
    temp_index.run(workspace_root, &["read-tree", baseline])?;

    temp_index.run(
        workspace_root,
        &[
            "-c",
            "core.autocrlf=false",
            "add",
            "-A",
            "--",
            ".",
            ":(icase,exclude).gcode",
        ],
    )?;
    temp_index.run(
        workspace_root,
        &[
            "rm",
            "-r",
            "-f",
            "--cached",
            "--ignore-unmatch",
            "--",
            ":(icase).gcode",
        ],
    )?;
    let tree = temp_index.run(workspace_root, &["write-tree"])?;
    let hash = String::from_utf8_lossy(&tree).trim().to_string();
    ensure!(valid_hash(&hash), "Git 未返回有效的快照哈希");
    Ok(Some(hash))
}

fn valid_hash(hash: &str) -> bool {
    matches!(hash.len(), 40 | 64) && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// 以当前文件树为基线恢复指定快照，保留真实 Git 暂存区。
pub fn restore_tree_snapshot(workspace_root: &Path, tree_hash: &str) -> Result<()> {
    let current = capture_tree_snapshot(workspace_root)?.context("当前工作区没有 Git 快照")?;
    restore_tree_snapshot_checked(workspace_root, &current, tree_hash)
}

pub(crate) fn restore_tree_snapshot_checked(
    workspace_root: &Path,
    expected: &str,
    target: &str,
) -> Result<()> {
    ensure!(valid_hash(expected) && valid_hash(target), "快照哈希无效");
    let index = TempIndex::new()?;
    let current = capture_with_index(workspace_root, &index)?.context("当前工作区没有 Git 快照")?;
    ensure!(
        current == expected,
        "回滚冲突：工作区文件自上次会话操作后已改变"
    );

    // 旧版快照可能带有已跟踪的 .gcode 路径。拒绝恢复这类目标，
    // 避免覆写仍在使用的配置与运行态文件。
    let names = index.run(workspace_root, &["ls-tree", "-z", "--name-only", target])?;
    ensure!(
        !names
            .split(|&byte| byte == 0)
            .any(|name| name.eq_ignore_ascii_case(b".gcode")),
        "回滚冲突：目标快照包含 .gcode 路径"
    );
    let additions = index.run(
        workspace_root,
        &[
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            "--diff-filter=A",
            expected,
            target,
        ],
    )?;
    for raw in additions
        .split(|&byte| byte == 0)
        .filter(|part| !part.is_empty())
    {
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStrExt;
            Path::new(std::ffi::OsStr::from_bytes(raw))
        };
        #[cfg(not(unix))]
        let path = Path::new(std::str::from_utf8(raw).context("无法解码快照路径")?);
        check_added_path(workspace_root, path)?;
    }

    index.run(
        workspace_root,
        &[
            "-c",
            "core.autocrlf=false",
            "read-tree",
            "-n",
            "-m",
            "-u",
            expected,
            target,
        ],
    )?;
    index.run(
        workspace_root,
        &[
            "-c",
            "core.autocrlf=false",
            "read-tree",
            "-m",
            "-u",
            expected,
            target,
        ],
    )?;
    Ok(())
}

fn check_added_path(root: &Path, path: &Path) -> Result<()> {
    use std::io::ErrorKind;
    use std::path::Component;

    let mut current = root.to_path_buf();
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            bail!("无效的快照路径：{}", path.display());
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                #[cfg(windows)]
                let is_link = {
                    use std::os::windows::fs::MetadataExt;
                    metadata.file_attributes() & 0x400 != 0
                };
                #[cfg(not(windows))]
                let is_link = metadata.file_type().is_symlink();
                ensure!(
                    components.peek().is_some() && metadata.is_dir() && !is_link,
                    "回滚冲突：快照路径与现有文件冲突：{}",
                    current.display()
                );
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("无法检查回滚路径 {}", current.display()));
            }
        }
    }
    Ok(())
}

struct TempIndex(PathBuf);

impl TempIndex {
    fn new() -> Result<Self> {
        let dir = std::env::temp_dir().join(crate::state_file::unique_name("gcode-index"));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> PathBuf {
        self.0.join("index")
    }

    fn run(&self, root: &Path, args: &[&str]) -> Result<Vec<u8>> {
        let output = git_cmd()
            .arg("-C")
            .arg(root)
            .env("GIT_INDEX_FILE", self.path())
            .args(args)
            .output()
            .with_context(|| format!("执行 git {} 失败", args.join(" ")))?;
        ensure!(
            output.status.success(),
            "git {} 失败：{}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(output.stdout)
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.path());
        let _ = fs::remove_file(self.0.join("index.lock"));
        let _ = fs::remove_dir(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_refuses_an_ignored_file_collision() {
        let dir = crate::state_file::test_dir();
        let init = git_cmd().arg("-C").arg(&*dir).arg("init").output().unwrap();
        assert!(init.status.success());
        fs::write(dir.join("settings.txt"), "old snapshot").unwrap();
        let target = capture_tree_snapshot(&dir).unwrap().unwrap();
        fs::write(dir.join(".gitignore"), "settings.txt\n").unwrap();
        fs::write(dir.join("settings.txt"), "local ignored file").unwrap();
        let expected = capture_tree_snapshot(&dir).unwrap().unwrap();
        assert!(restore_tree_snapshot_checked(&dir, &expected, &target).is_err());
        assert_eq!(
            fs::read_to_string(dir.join("settings.txt")).unwrap(),
            "local ignored file"
        );
        assert!(dir.join(".gitignore").is_file());
    }

    #[test]
    fn capture_and_restore_snapshot_preserves_gcode_and_cleans_new_files() {
        let dir = std::env::temp_dir().join(format!("gcode_snap_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let init = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["init"])
            .output()
            .unwrap();
        assert!(init.status.success());

        fs::write(dir.join("main.txt"), "v1\n").unwrap();
        fs::create_dir_all(dir.join(".gcode")).unwrap();
        fs::write(dir.join(".gcode").join("keep.log"), "session-log\n").unwrap();

        let tree = capture_tree_snapshot(&dir)
            .unwrap()
            .expect("应生成 tree hash");
        assert_eq!(tree.len(), 40);

        // 模拟 Turn 中修改旧文件、新增新文件，并更新 .gcode 日志
        fs::write(dir.join("main.txt"), "v2-broken\n").unwrap();
        fs::write(dir.join("extra.txt"), "should-be-removed\n").unwrap();
        fs::write(dir.join(".gcode").join("keep.log"), "session-log-updated\n").unwrap();

        restore_tree_snapshot(&dir, &tree).unwrap();

        assert_eq!(fs::read_to_string(dir.join("main.txt")).unwrap(), "v1\n");
        assert!(!dir.join("extra.txt").exists());
        assert_eq!(
            fs::read_to_string(dir.join(".gcode").join("keep.log")).unwrap(),
            "session-log-updated\n"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
