use thiserror::Error;
use xxhash_rust::xxh32::xxh32;

#[derive(Debug, Error)]
pub enum HashlineError {
    #[error("invalid anchor format '{0}', expected '<line>:<4-hex>'")]
    InvalidAnchor(String),
    #[error("line {0} is out of bounds (file has {1} lines)")]
    OutOfBounds(usize, usize),
    #[error("stale read at line {line}: expected hash {expected}, found {actual}")]
    StaleHash {
        line: usize,
        expected: String,
        actual: String,
    },
    #[error("end line {end} is before start line {start}")]
    InvalidRange { start: usize, end: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashlineAnchor {
    pub line: usize,
    pub hash: String,
}

impl HashlineAnchor {
    pub fn parse(raw: &str) -> Result<Self, HashlineError> {
        let (line_str, hash_str) = raw
            .split_once(':')
            .ok_or_else(|| HashlineError::InvalidAnchor(raw.to_string()))?;
        let line: usize = line_str
            .trim()
            .parse()
            .map_err(|_| HashlineError::InvalidAnchor(raw.to_string()))?;
        if line == 0 || hash_str.len() != 4 {
            return Err(HashlineError::InvalidAnchor(raw.to_string()));
        }
        Ok(Self {
            line,
            hash: hash_str.to_lowercase(),
        })
    }
}

/// 计算单行内容（去除末尾 `\r`/`\n`）的 4 位十六进制短哈希。
pub fn line_hash(line: &str) -> String {
    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
    let digest = xxh32(trimmed.as_bytes(), 0);
    format!("{:04x}", digest & 0xffff)
}

/// 为文件内容添加 `行号:哈希| 代码` 前缀，供 `read_file` 输出。
pub fn format_with_hashlines(content: &str, start_line: usize) -> String {
    content
        .lines()
        .enumerate()
        .map(|(idx, line)| {
            let line_no = start_line + idx;
            format!("{line_no}:{}| {line}", line_hash(line))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 检测文本主导换行符（保留 Windows 文件的 `\r\n`，避免编辑一行把整个文件改成 LF）。
pub fn detect_line_ending(content: &str) -> &'static str {
    if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// 锚点自动重定位默认搜索半径（行）：当行号轻微偏移但附近存在唯一哈希匹配时自动纠偏。
pub const DEFAULT_RELOCATE_RADIUS: usize = 15;

/// 在原行号或附近 `±radius` 行内解析锚点：
/// - 优先精确命中原行号；
/// - 若行号偏移但 `±radius` 内存在**唯一**哈希匹配行，则自动重定位返回实际行号（1-based）；
/// - 若 0 匹配或多匹配（有歧义），返回错误避免误改。
pub fn resolve_anchor_line(
    lines: &[&str],
    anchor: &HashlineAnchor,
    radius: usize,
) -> Result<usize, HashlineError> {
    let total = lines.len();
    if total == 0 {
        return Err(HashlineError::OutOfBounds(anchor.line, 0));
    }

    if anchor.line >= 1 && anchor.line <= total {
        let actual = line_hash(lines[anchor.line - 1]);
        if actual == anchor.hash {
            return Ok(anchor.line);
        }
    }

    if radius > 0 {
        let low = anchor.line.saturating_sub(radius).max(1);
        let high = anchor.line.saturating_add(radius).min(total);
        if low <= high {
            let mut matched = Vec::new();
            for ln in low..=high {
                if line_hash(lines[ln - 1]) == anchor.hash {
                    matched.push(ln);
                }
            }
            if matched.len() == 1 {
                return Ok(matched[0]);
            }
        }
    }

    if anchor.line > total {
        return Err(HashlineError::OutOfBounds(anchor.line, total));
    }
    let actual = line_hash(lines[anchor.line - 1]);
    Err(HashlineError::StaleHash {
        line: anchor.line,
        expected: anchor.hash.clone(),
        actual,
    })
}

/// 校验起止行锚点（支持 ±15 行唯一哈希自动重定位）并替换 `[start..=end]` 范围，
/// 返回 `(更新后文本, 实际起始行, 实际结束行)`，完整保留原文件 CRLF/LF 换行符。
pub fn apply_hashline_replace_resolved(
    content: &str,
    start: &HashlineAnchor,
    end: Option<&HashlineAnchor>,
    replacement: &str,
) -> Result<(String, usize, usize), HashlineError> {
    let eol = detect_line_ending(content);
    let mut lines: Vec<&str> = content.lines().collect();
    let end_anchor = end.unwrap_or(start);

    let resolved_start = resolve_anchor_line(&lines, start, DEFAULT_RELOCATE_RADIUS)?;
    let resolved_end = if end.is_some() {
        resolve_anchor_line(&lines, end_anchor, DEFAULT_RELOCATE_RADIUS)?
    } else {
        resolved_start
    };

    if resolved_end < resolved_start {
        return Err(HashlineError::InvalidRange {
            start: resolved_start,
            end: resolved_end,
        });
    }

    let replacement_lines: Vec<&str> = if replacement.is_empty() {
        Vec::new()
    } else {
        replacement.lines().collect()
    };
    let rep_count = replacement_lines.len();
    lines.splice((resolved_start - 1)..resolved_end, replacement_lines);
    let mut out = lines.join(eol);
    if content.ends_with('\n') {
        out.push_str(eol);
    }
    let focus_end = resolved_start + rep_count.saturating_sub(1);
    Ok((out, resolved_start, focus_end))
}

/// 校验起止行锚点与磁盘内容哈希一致后，替换 `[start..=end]`（从 1 开始计行）范围内的代码，
/// 完整保留原文件的换行符风格（CRLF / LF）与末尾换行状态。
pub fn apply_hashline_replace(
    content: &str,
    start: &HashlineAnchor,
    end: Option<&HashlineAnchor>,
    replacement: &str,
) -> Result<String, HashlineError> {
    let (out, _, _) = apply_hashline_replace_resolved(content, start, end, replacement)?;
    Ok(out)
}

/// 在指定锚点行之后插入新代码行（支持 ±15 行自动重定位，完整保留原文件换行符）。
pub fn apply_hashline_insert_after(
    content: &str,
    anchor: &HashlineAnchor,
    new_content: &str,
) -> Result<(String, usize, usize), HashlineError> {
    let eol = detect_line_ending(content);
    let mut lines: Vec<&str> = content.lines().collect();
    let resolved = resolve_anchor_line(&lines, anchor, DEFAULT_RELOCATE_RADIUS)?;
    let insert_lines: Vec<&str> = if new_content.is_empty() {
        Vec::new()
    } else {
        new_content.lines().collect()
    };
    let ins_count = insert_lines.len();
    lines.splice(resolved..resolved, insert_lines);
    let mut out = lines.join(eol);
    if content.ends_with('\n') || !out.is_empty() && content.is_empty() {
        out.push_str(eol);
    }
    let focus_start = resolved + 1;
    let focus_end = resolved + ins_count.max(1);
    Ok((out, focus_start, focus_end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashline_replace_succeeds_and_rejects_stale_hash() {
        let src = "fn main() {\n    println!(\"old\");\n}\n";
        let anchor = HashlineAnchor {
            line: 2,
            hash: line_hash("    println!(\"old\");"),
        };
        let updated = apply_hashline_replace(src, &anchor, None, "    println!(\"new\");").unwrap();
        assert!(updated.contains("\"new\""));

        let err = apply_hashline_replace(&updated, &anchor, None, "x").unwrap_err();
        assert!(matches!(err, HashlineError::StaleHash { line: 2, .. }));
    }

    #[test]
    fn hashline_replace_preserves_crlf_line_endings() {
        let src = "line1\r\nline2\r\nline3\r\n";
        let anchor = HashlineAnchor {
            line: 2,
            hash: line_hash("line2"),
        };
        let updated = apply_hashline_replace(src, &anchor, None, "line2_a\nline2_b").unwrap();
        assert_eq!(updated, "line1\r\nline2_a\r\nline2_b\r\nline3\r\n");
    }

    #[test]
    fn hashline_relocates_shifted_anchor_and_supports_insert_after() {
        let src = "fn a() {}\nfn b() {}\nfn target() {\n    let x = 1;\n}\n";
        // 故意给偏移的行号（实际在第 3 行，传入第 1 行），验证 ±15 行唯一哈希自动重定位
        let shifted = HashlineAnchor {
            line: 1,
            hash: line_hash("fn target() {"),
        };
        let (out, start, _) =
            apply_hashline_replace_resolved(src, &shifted, None, "fn target_v2() {").unwrap();
        assert_eq!(start, 3);
        assert!(out.contains("fn target_v2() {"));

        // 验证 insert_after 在目标行之后插入且不覆盖目标行
        let anchor_after = HashlineAnchor {
            line: 4,
            hash: line_hash("    let x = 1;"),
        };
        let (out2, ins_start, _) =
            apply_hashline_insert_after(&out, &anchor_after, "    let y = 2;").unwrap();
        assert_eq!(ins_start, 5);
        assert!(out2.contains("    let x = 1;\n    let y = 2;\n}"));
    }
}
