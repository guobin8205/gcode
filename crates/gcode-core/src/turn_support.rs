use super::*;
use std::collections::VecDeque;

/// 判断工具是否属于纯只读、可安全并发执行的查询工具。
pub(super) fn is_parallel_readonly_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "view_image"
            | "view_video"
            | "grep"
            | "glob"
            | "list_dir"
            | "session_search"
            | "web_fetch"
            | "web_search"
    )
}

/// 确定性展开用户输入中的 `@diff` 与 `@<相对路径>` 上下文引用（最多展开 3 个文件，返回 `(展开块, 命中相对路径列表)`）。
pub(super) fn expand_at_mentions(workspace_root: &Path, input: &str) -> (Vec<String>, Vec<String>) {
    let mut blocks = Vec::new();
    let mut paths = Vec::new();
    let mut included_diff = false;

    for raw_tok in input.split_whitespace() {
        let tok = raw_tok.trim_matches(|c: char| {
            matches!(
                c,
                ',' | '，' | '.' | '。' | ';' | '；' | '(' | ')' | '（' | '）' | '"' | '\'' | '`'
            )
        });
        let Some(target) = tok.strip_prefix('@') else {
            continue;
        };
        if target.is_empty() {
            continue;
        }
        if target.eq_ignore_ascii_case("diff") && !included_diff {
            included_diff = true;
            let mut cmd = std::process::Command::new("git");
            cmd.arg("-C").arg(workspace_root).args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--stat",
            ]);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let stat = cmd
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default();

            let mut diff_cmd = std::process::Command::new("git");
            diff_cmd
                .arg("-C")
                .arg(workspace_root)
                .args(["diff", "--no-ext-diff", "--no-textconv"]);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                diff_cmd.creation_flags(0x0800_0000);
            }
            let diff_body: String = diff_cmd
                .output()
                .ok()
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .chars()
                        .take(6_000)
                        .collect()
                })
                .unwrap_or_default();
            if !stat.is_empty() || !diff_body.is_empty() {
                blocks.push(format!(
                    "[自动展开 @diff]\n```diff\n{stat}\n\n{diff_body}\n```"
                ));
            }
            continue;
        }

        if paths.len() >= 3 || target.contains("..") {
            continue;
        }
        let rel = target.replace('\\', "/");
        let candidate = workspace_root.join(&rel);
        if candidate.is_file()
            && !paths.iter().any(|p| p == &rel)
            && let Ok(content) = std::fs::read_to_string(&candidate)
        {
            let truncated: String = content.chars().take(6_000).collect();
            let anchored = format_with_hashlines(&truncated, 1);
            blocks.push(format!("[自动展开 @{rel}（带 Hashline 锚点）]\n{anchored}"));
            paths.push(rel);
        }
    }

    (blocks, paths)
}

/// 运行 `config.toml` 配置的完成前自动验证门禁命令：
/// - `Ok(None)`：退出码为 0，验证通过；
/// - `Ok(Some(output))`：退出码非 0，返回截断后的标准输出/错误以便回喂模型修复；
/// - `Err(())`：命令被用户取消或无法启动。
pub(super) async fn run_verify_command(
    workspace_root: &Path,
    command: &str,
    cancel: &CancellationToken,
) -> std::result::Result<Option<String>, ()> {
    let mut cmd = if cfg!(windows) {
        let mut c = tokio::process::Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
        }
        c
    } else {
        let mut c = tokio::process::Command::new("sh");
        c.args(["-c", command]);
        c
    };
    cmd.current_dir(workspace_root);

    let output = tokio::select! {
        _ = cancel.cancelled() => return Err(()),
        res = tokio::time::timeout(Duration::from_secs(90), cmd.output()) => {
            match res {
                Ok(Ok(out)) => out,
                _ => return Err(()),
            }
        }
    };

    if output.status.success() {
        return Ok(None);
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}").trim().to_string();
    let snippet: String = combined.chars().take(3_000).collect();
    Ok(Some(if snippet.is_empty() {
        format!("命令退出码 {:?}", output.status.code())
    } else {
        snippet
    }))
}

/// 为单步内的一组工具调用生成确定性签名，用于检测连续重复调用（Doom-loop）。
pub(super) fn tool_batch_signature(calls: &[gcode_protocol::ToolCall]) -> String {
    let mut parts = Vec::with_capacity(calls.len());
    for c in calls {
        let args_str = serde_json::to_string(&c.arguments).unwrap_or_default();
        parts.push(format!("{}::{}", c.name, args_str));
    }
    parts.join("||")
}

/// 对本步全部工具输出计算 FNV-1a 64 位指纹，与参数签名组合判定死循环（输出有进展则不误杀）。
pub(super) fn hash_tool_results(
    results: &[(
        gcode_protocol::ToolCall,
        String,
        bool,
        Vec<gcode_protocol::ImageAttachment>,
    )],
) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for (call, output, is_error, _) in results {
        mix(&mut hash, call.name.as_bytes());
        mix(&mut hash, if *is_error { b"|err|" } else { b"|ok|" });
        mix(&mut hash, output.as_bytes());
        mix(&mut hash, b"\x1e");
    }
    hash
}

pub(super) enum DoomLoopState {
    Normal,
    Warn(String),
    Abort(String),
}

/// 基于“调用参数 + 结果哈希”的死循环检测器：支持连续重复与 A/B 交替循环检测。
#[derive(Default)]
pub(super) struct DoomLoopDetector {
    recent: VecDeque<String>,
}

impl DoomLoopDetector {
    pub(super) fn record(&mut self, sig: String) -> DoomLoopState {
        if self.recent.len() >= 8 {
            self.recent.pop_front();
        }
        self.recent.push_back(sig);

        let len = self.recent.len();
        let last = &self.recent[len - 1];

        // 1. 连续相同（周期 1）：参数与结果完全一致
        let mut consecutive = 0usize;
        for item in self.recent.iter().rev() {
            if item == last {
                consecutive += 1;
            } else {
                break;
            }
        }
        if consecutive >= DOOM_LOOP_ABORT_THRESHOLD {
            return DoomLoopState::Abort(format!(
                "检测到模型连续 {consecutive} 次重复相同工具调用且输出完全一致，已自动熔断以防止死循环。"
            ));
        }
        if consecutive >= DOOM_LOOP_WARN_THRESHOLD {
            return DoomLoopState::Warn(format!(
                "[系统警告：检测到你已连续 {consecutive} 次执行完全相同的工具调用且返回结果无任何变化。请立即停止重复尝试，换用其他排查思路，或直接向用户说明阻塞原因。]"
            ));
        }

        // 2. A/B 交替循环（周期 2）：如 A -> B -> A -> B -> A -> B
        if len >= 6 {
            let a = &self.recent[len - 1];
            let b = &self.recent[len - 2];
            if a != b
                && &self.recent[len - 3] == a
                && &self.recent[len - 5] == a
                && &self.recent[len - 4] == b
                && &self.recent[len - 6] == b
            {
                return DoomLoopState::Abort(
                    "检测到模型陷入 A/B 交替死循环（连续 3 轮相同工具调用且输出无变化），已自动熔断。".to_string(),
                );
            }
        }
        if len >= 4 {
            let a = &self.recent[len - 1];
            let b = &self.recent[len - 2];
            if a != b && &self.recent[len - 3] == a && &self.recent[len - 4] == b {
                return DoomLoopState::Warn(
                    "[系统警告：检测到你正在 A/B 交替重复相同的工具调用且返回结果毫无变化。请立即打破循环，换用其他方案或向用户汇报当前状态。]".to_string(),
                );
            }
        }

        DoomLoopState::Normal
    }
}

/// 计算第 `attempt` 次（从 1 开始）重试的等待时长：优先采用服务端 `Retry-After`，否则指数退避。
pub(super) fn compute_retry_delay(err: &ModelError, attempt: usize, base_ms: u64) -> Duration {
    if let Some(secs) = err.retry_after_secs() {
        return Duration::from_secs(secs.clamp(1, MAX_RETRY_DELAY_SECS));
    }
    let shift = attempt.saturating_sub(1).min(6) as u32;
    let ms = base_ms.saturating_mul(1u64 << shift);
    let max_ms = MAX_RETRY_DELAY_SECS * 1000;
    Duration::from_millis(ms.min(max_ms))
}

/// 将工具参数格式化为简洁可读的审批预览（含真实 Diff 行），避免在 UI 中展示原始转义 JSON。
pub(super) fn format_approval_summary(
    workspace_root: &Path,
    tool_name: &str,
    args: &serde_json::Value,
) -> String {
    match tool_name {
        "shell" => {
            let cmd = args
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("(空)");
            format!("执行命令: {cmd}")
        }
        "write_file" => {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("?");
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let lines_cnt = content.lines().count();
            let exists = workspace_root.join(path).exists();
            let action = if exists {
                "覆盖文件"
            } else {
                "新建文件"
            };
            let mut out = vec![format!("{action}: {path}（共 {lines_cnt} 行）")];
            for l in content.lines().take(5) {
                out.push(format!("+ {l}"));
            }
            out.join("\n")
        }
        "edit_file" => {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("?");
            if let Some(start) = args.get("start_anchor").and_then(|v| v.as_str()) {
                let end = args
                    .get("end_anchor")
                    .and_then(|v| v.as_str())
                    .unwrap_or(start);
                let mut out = vec![format!("@@ {path}（锚点 {start}..{end}）@@")];
                // 尝试读取原文件目标行范围生成真实 '-' 对比行
                if let (Some(s_line), Some(e_line)) =
                    (parse_anchor_line(start), parse_anchor_line(end))
                    && let Ok(disk) = std::fs::read_to_string(workspace_root.join(path))
                {
                    let disk_lines: Vec<&str> = disk.lines().collect();
                    let from = s_line.saturating_sub(1).min(disk_lines.len());
                    let to = e_line.min(disk_lines.len());
                    for l in disk_lines[from..to].iter().take(4) {
                        out.push(format!("- {l}"));
                    }
                }
                if let Some(new_c) = args.get("new_content").and_then(|v| v.as_str()) {
                    for l in new_c.lines().take(4) {
                        out.push(format!("+ {l}"));
                    }
                }
                out.join("\n")
            } else {
                let mut out = vec![format!("@@ {path}（文本替换）@@")];
                if let Some(old_s) = args.get("old_string").and_then(|v| v.as_str()) {
                    for l in old_s.lines().take(4) {
                        out.push(format!("- {l}"));
                    }
                }
                if let Some(new_s) = args.get("new_string").and_then(|v| v.as_str()) {
                    for l in new_s.lines().take(4) {
                        out.push(format!("+ {l}"));
                    }
                }
                out.join("\n")
            }
        }
        "spawn_agent" => {
            let task = args.get("task").and_then(|v| v.as_str()).unwrap_or("(空)");
            let wt = args
                .get("use_worktree")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mode = if wt {
                "Git Worktree 隔离"
            } else {
                "共享工作区"
            };
            format!("派生子代理（{mode}）\n任务: {task}")
        }
        _ => serde_json::to_string_pretty(args).unwrap_or_default(),
    }
}

fn parse_anchor_line(anchor: &str) -> Option<usize> {
    anchor.split(':').next()?.trim().parse::<usize>().ok()
}

/// 工具输出超过此字符数时自动落盘到 `.gcode/outputs/`，上下文仅保留首尾摘要与文件路径。
const TOOL_OUTPUT_OVERFLOW_CHARS: usize = 12_000;
const TOOL_OUTPUT_PREVIEW_EDGE_CHARS: usize = 3_000;

pub(super) fn spool_large_tool_output(
    workspace_root: &Path,
    call_id: &str,
    content: String,
) -> String {
    let char_count = content.chars().count();
    if char_count <= TOOL_OUTPUT_OVERFLOW_CHARS {
        return content;
    }

    let safe_id: String = call_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let file_name = format!("{}.log", crate::state_file::unique_name(&safe_id));
    let abs_path = gcode_protocol::workspace_state_dir(workspace_root)
        .join("outputs")
        .join(&file_name);
    let display_path = abs_path
        .strip_prefix(workspace_root)
        .map(|p| p.display().to_string().replace('\\', "/"))
        .unwrap_or_else(|_| abs_path.display().to_string());

    let saved = abs_path
        .parent()
        .is_some_and(|p| std::fs::create_dir_all(p).is_ok())
        && crate::state_file::atomic_write(&abs_path, content.as_bytes()).is_ok();
    let access_hint =
        if gcode_tools::fs::resolve_readable_path(workspace_root, &display_path).is_ok() {
            "，可用 read_file 的 start_line 和 limit 分段查阅"
        } else {
            "，可在本地打开该文件"
        };

    let line_count = content.lines().count();
    let head: String = content
        .chars()
        .take(TOOL_OUTPUT_PREVIEW_EDGE_CHARS)
        .collect();
    let tail: String = content
        .chars()
        .rev()
        .take(TOOL_OUTPUT_PREVIEW_EDGE_CHARS)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    if saved {
        format!(
            "{head}\n\n... [输出过长已自动落盘：共 {char_count} 字符 / {line_count} 行，完整输出已保存至 `{display_path}`{access_hint}] ...\n\n{tail}"
        )
    } else {
        format!(
            "{head}\n\n... [输出过长已截断：共 {char_count} 字符 / {line_count} 行] ...\n\n{tail}"
        )
    }
}

/// 提取简洁的单行工具动作描述，用于 UI 实时状态指示器。
pub(super) fn summarize_tool_action(tool_name: &str, args: &serde_json::Value) -> String {
    let raw = match tool_name {
        "shell" => args.get("command").and_then(|v| v.as_str()).unwrap_or(""),
        "read_file" | "edit_file" | "write_file" | "list_dir" => {
            args.get("path").and_then(|v| v.as_str()).unwrap_or(".")
        }
        "web_fetch" => args.get("url").and_then(|v| v.as_str()).unwrap_or(""),
        "grep" | "glob" => args.get("pattern").and_then(|v| v.as_str()).unwrap_or(""),
        "spawn_agent" => args.get("task").and_then(|v| v.as_str()).unwrap_or(""),
        _ => "",
    };
    let one_line = raw.lines().next().unwrap_or(raw).trim();
    let mut s: String = one_line.chars().take(64).collect();
    if one_line.chars().count() > 64 {
        s.push('…');
    }
    s
}
