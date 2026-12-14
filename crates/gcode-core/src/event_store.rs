use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use chrono::Utc;
use gcode_protocol::{EventKind, Message, Role, SessionEvent};

/// 从事件流纯函数投影出的会话统计指标（供 `/stats` 命令展示）。
#[derive(Debug, Clone, Default)]
pub struct SessionStats {
    pub active_turns: usize,
    pub model_steps: usize,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub total_cache_hit_tokens: u64,
    pub compactions: usize,
    /// `tool_name -> (成功次数, 失败次数)`
    pub tool_counts: BTreeMap<String, (usize, usize)>,
}

/// 历史会话摘要（供 `/sessions` 命令列出与切换）。
#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub session_id: String,
    pub path: PathBuf,
    pub turns: usize,
    pub preview: String,
}

/// 作为会话唯一事实源的只追加（Append-Only）JSONL 事件存储。
pub struct EventStore {
    log_path: PathBuf,
    writable: bool,
    events: Vec<SessionEvent>,
    active: Vec<usize>,
    next_seq: u64,
    log_len: u64,
    last_turn: u64,
}

impl EventStore {
    pub fn open_or_create(log_path: impl AsRef<Path>) -> Result<Self> {
        Self::open(log_path.as_ref(), true)
    }

    pub fn open_readonly(log_path: impl AsRef<Path>) -> Result<Self> {
        Self::open(log_path.as_ref(), false)
    }

    fn open(log_path: &Path, writable: bool) -> Result<Self> {
        let log_path = log_path.to_path_buf();
        if writable && let Some(parent) = log_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut file = match OpenOptions::new()
            .read(true)
            .write(writable)
            .open(&log_path)
        {
            Ok(file) => file,
            Err(error) if writable && error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    log_path,
                    writable,
                    events: Vec::new(),
                    active: Vec::new(),
                    next_seq: 1,
                    log_len: 0,
                    last_turn: 0,
                });
            }
            Err(error) => return Err(error.into()),
        };
        if writable {
            file.lock()?;
        } else {
            file.lock_shared()?;
        }
        let mut events: Vec<SessionEvent> = Vec::new();
        let mut log_len = 0;
        let mut last_turn = 0;
        let mut active = Vec::new();
        let mut line = Vec::new();
        let mut reader = BufReader::new(&file);
        while reader.read_until(b'\n', &mut line)? != 0 {
            let terminated = line.ends_with(b"\n");
            if !line.iter().all(u8::is_ascii_whitespace) {
                match serde_json::from_slice::<SessionEvent>(&line) {
                    Ok(event) => {
                        ensure!(
                            events.last().is_none_or(|prev| event.seq > prev.seq),
                            "事件序号乱序或重复（日志偏移 {log_len}）"
                        );
                        last_turn = last_turn.max(event.turn_id);
                        update_active(&mut active, &events, &event);
                        events.push(event);
                    }
                    Err(_) if !terminated => {
                        if writable {
                            file.set_len(log_len)?;
                        }
                        break;
                    }
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("事件日志损坏（偏移 {log_len}）"));
                    }
                }
            }
            log_len += line.len() as u64;
            if !terminated {
                if writable {
                    drop(reader);
                    file.seek(SeekFrom::End(0))?;
                    file.write_all(b"\n")?;
                    log_len += 1;
                }
                break;
            }
            line.clear();
        }

        let next_seq = events
            .last()
            .map_or(Some(1), |e| e.seq.checked_add(1))
            .context("事件序号已耗尽")?;
        Ok(Self {
            log_path,
            writable,
            events,
            active,
            next_seq,
            log_len,
            last_turn,
        })
    }

    pub(crate) fn log_path(&self) -> &Path {
        &self.log_path
    }

    pub fn append(
        &mut self,
        turn_id: u64,
        step_id: Option<u64>,
        kind: EventKind,
    ) -> Result<SessionEvent> {
        self.append_with_ignorable(turn_id, step_id, kind, false)
    }

    /// 追加一条仅用于 UI 展示/本地指令反馈的事件（投影给 LLM 时自动忽略，不污染模型上下文与缓存）。
    pub fn append_ignorable(
        &mut self,
        turn_id: u64,
        step_id: Option<u64>,
        kind: EventKind,
    ) -> Result<SessionEvent> {
        self.append_with_ignorable(turn_id, step_id, kind, true)
    }

    fn append_with_ignorable(
        &mut self,
        turn_id: u64,
        step_id: Option<u64>,
        kind: EventKind,
        ignorable: bool,
    ) -> Result<SessionEvent> {
        ensure!(self.writable, "会话以只读模式打开");
        let event = SessionEvent {
            seq: self.next_seq,
            timestamp: Utc::now(),
            turn_id,
            step_id,
            ignorable,
            kind,
        };
        let next_seq = self.next_seq.checked_add(1).context("事件序号已耗尽")?;
        let mut record = serde_json::to_vec(&event)?;
        record.push(b'\n');
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(self.log_len == 0)
            .truncate(false)
            .open(&self.log_path)?;
        file.lock()?;
        ensure!(
            file.seek(SeekFrom::End(0))? == self.log_len,
            "事件日志已由另一运行时修改，请重新打开会话"
        );
        if let Err(error) = file.write_all(&record) {
            file.set_len(self.log_len)
                .context("追加事件失败，且无法修复部分写入")?;
            return Err(error).context("追加事件失败");
        }
        self.log_len += record.len() as u64;
        self.next_seq = next_seq;
        self.last_turn = self.last_turn.max(turn_id);

        update_active(&mut self.active, &self.events, &event);
        self.events.push(event.clone());
        Ok(event)
    }

    pub fn events(&self) -> &[SessionEvent] {
        &self.events
    }

    /// 计算当前活跃事件流：按只追加语义顺序回放，遇到 `TurnForked { target_turn_id, .. }` 时
    /// 截断 `turn_id >= target_turn_id` 的历史分支，保留完整可审计底层日志。
    pub fn active_events(&self) -> Vec<SessionEvent> {
        self.active_event_refs().cloned().collect()
    }

    fn active_event_refs(&self) -> impl DoubleEndedIterator<Item = &SessionEvent> {
        self.active.iter().map(|&index| &self.events[index])
    }

    /// 列出当前活跃的所有 Turn：`(turn_id, 用户输入摘要, 是否记录了 Git 快照)`。
    pub fn active_turns(&self) -> Vec<(u64, String, bool)> {
        self.active_event_refs()
            .filter(|ev| !ev.ignorable)
            .filter_map(|ev| match &ev.kind {
                EventKind::TurnStarted {
                    user_input,
                    git_tree_hash,
                    ..
                } => Some((ev.turn_id, user_input.clone(), git_tree_hash.is_some())),
                _ => None,
            })
            .collect()
    }

    /// 查找指定活跃 Turn 启动时记录的 Git Tree 快照哈希。
    pub fn find_turn_snapshot(&self, target_turn_id: u64) -> Option<Option<String>> {
        self.find_revertible_turn(target_turn_id)
            .map(|(_, tree)| tree.map(str::to_owned))
    }

    pub(crate) fn find_revertible_turn(&self, target_turn_id: u64) -> Option<(u64, Option<&str>)> {
        self.active_event_refs()
            .filter(|ev| !ev.ignorable)
            .find_map(|ev| match &ev.kind {
                EventKind::TurnStarted { git_tree_hash, .. } if ev.turn_id == target_turn_id => {
                    Some((ev.seq, git_tree_hash.as_deref()))
                }
                _ => None,
            })
    }

    /// 纯函数投影：统计当前活跃会话的轮次、Token 消耗、缓存命中与工具调用成功率。
    pub fn compute_stats(&self) -> SessionStats {
        let mut stats = SessionStats::default();
        for ev in self.active_event_refs().filter(|ev| !ev.ignorable) {
            match &ev.kind {
                EventKind::TurnStarted { .. } => stats.active_turns += 1,
                EventKind::AssistantMessage { usage, .. } => {
                    stats.model_steps += 1;
                    stats.total_prompt_tokens = stats
                        .total_prompt_tokens
                        .saturating_add(usage.prompt_tokens);
                    stats.total_completion_tokens = stats
                        .total_completion_tokens
                        .saturating_add(usage.completion_tokens);
                    stats.total_cache_hit_tokens = stats
                        .total_cache_hit_tokens
                        .saturating_add(usage.cache_hit_tokens);
                }
                EventKind::ToolResult {
                    tool_name,
                    is_error,
                    ..
                } => {
                    let entry = stats.tool_counts.entry(tool_name.clone()).or_insert((0, 0));
                    if *is_error {
                        entry.1 += 1;
                    } else {
                        entry.0 += 1;
                    }
                }
                EventKind::CompactionPerformed { .. } => stats.compactions += 1,
                _ => {}
            }
        }
        stats
    }

    /// 返回当前事件流中最大的 `turn_id`（全局单调递增，避免分叉后 Turn ID 冲突）。
    pub fn last_turn_id(&self) -> u64 {
        self.last_turn
    }

    /// 查找工作区 `.gcode/sessions/` 下最近一次会话的 `(session_id, path)`。
    pub fn find_latest_session_path(workspace_root: &Path) -> Result<Option<(String, PathBuf)>> {
        let dir = gcode_protocol::workspace_sessions_dir(workspace_root);
        if !dir.exists() {
            return Ok(None);
        }
        let mut candidates: Vec<(String, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("jsonl")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                candidates.push((stem.to_string(), path));
            }
        }
        candidates.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(candidates.pop())
    }

    /// 列出工作区 `.gcode/sessions/` 下所有历史会话（按时间倒序，最新在前）。
    pub fn list_sessions(workspace_root: &Path) -> Result<Vec<SessionSummary>> {
        let dir = gcode_protocol::workspace_sessions_dir(workspace_root);
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut candidates: Vec<(String, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("jsonl")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                candidates.push((stem.to_string(), path));
            }
        }
        candidates.sort_by(|a, b| b.0.cmp(&a.0));

        let mut out = Vec::with_capacity(candidates.len());
        for (session_id, path) in candidates {
            let (turns, preview) = cached_session_summary(&path);
            out.push(SessionSummary {
                session_id,
                path,
                turns,
                preview,
            });
        }
        Ok(out)
    }

    /// 纯函数折叠（投影）：将活跃事件流转换为供 LLM 使用的对话消息列表。
    /// 若活跃事件流中存在 `CompactionPerformed`，则以最近一次压缩摘要为起点，仅投影 `seq >= first_kept_seq` 的事件。
    pub fn project_messages(&self) -> Vec<Message> {
        let mut messages = Vec::new();
        let last_compaction = self
            .active_event_refs()
            .rev()
            .filter(|ev| !ev.ignorable)
            .find_map(|ev| match &ev.kind {
                EventKind::CompactionPerformed {
                    summary,
                    first_kept_seq,
                } => Some((summary.as_str(), *first_kept_seq)),
                _ => None,
            });

        let min_seq = if let Some((summary, first_kept_seq)) = last_compaction {
            messages.push(Message {
                role: Role::User,
                content: format!("[历史对话压缩摘要]\n{summary}"),
                reasoning_content: None,
                anthropic_blocks: Vec::new(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                images: Vec::new(),
            });
            first_kept_seq
        } else {
            0
        };

        let mut pending_calls = HashSet::new();
        let mut assistant_index = None;
        let first_kept = self
            .active
            .partition_point(|&index| self.events[index].seq < min_seq);
        for &index in &self.active[first_kept..] {
            let ev = &self.events[index];
            if ev.ignorable {
                continue;
            }
            match &ev.kind {
                EventKind::TurnStarted {
                    user_input, images, ..
                } => {
                    finish_tool_group(&mut messages, assistant_index.take(), &mut pending_calls);
                    messages.push(Message {
                        role: Role::User,
                        content: user_input.clone(),
                        reasoning_content: None,
                        anthropic_blocks: Vec::new(),
                        tool_calls: Vec::new(),
                        tool_call_id: None,
                        images: images.clone(),
                    });
                }
                EventKind::SystemNudge { content } => {
                    finish_tool_group(&mut messages, assistant_index.take(), &mut pending_calls);
                    messages.push(Message {
                        role: Role::User,
                        content: content.clone(),
                        reasoning_content: None,
                        anthropic_blocks: Vec::new(),
                        tool_calls: Vec::new(),
                        tool_call_id: None,
                        images: Vec::new(),
                    });
                }
                EventKind::AssistantMessage {
                    content,
                    reasoning_content,
                    anthropic_blocks,
                    tool_calls,
                    ..
                } => {
                    finish_tool_group(&mut messages, assistant_index.take(), &mut pending_calls);
                    if !tool_calls.is_empty() {
                        assistant_index = Some(messages.len());
                        pending_calls.extend(
                            tool_calls
                                .iter()
                                .map(|call| (ev.turn_id, ev.step_id, call.id.as_str())),
                        );
                    }
                    messages.push(Message {
                        role: Role::Assistant,
                        content: content.clone(),
                        reasoning_content: reasoning_content.clone(),
                        anthropic_blocks: anthropic_blocks.clone(),
                        tool_calls: tool_calls.clone(),
                        tool_call_id: None,
                        images: Vec::new(),
                    });
                }
                EventKind::ToolResult {
                    call_id,
                    output,
                    images,
                    ..
                } => {
                    // 防止压缩边界恰好截断在 tool_call 之后产生孤立 Tool 消息导致上游 400
                    if !pending_calls.remove(&(ev.turn_id, ev.step_id, call_id.as_str())) {
                        continue;
                    }
                    messages.push(Message {
                        role: Role::Tool,
                        content: output.clone(),
                        reasoning_content: None,
                        anthropic_blocks: Vec::new(),
                        tool_calls: Vec::new(),
                        tool_call_id: Some(call_id.clone()),
                        images: images.clone(),
                    });
                }
                _ => {}
            }
        }
        finish_tool_group(&mut messages, assistant_index, &mut pending_calls);
        messages
    }
}

fn cached_session_summary(path: &Path) -> (usize, String) {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::SystemTime;

    type Entry = (SystemTime, u64, (usize, String));
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Entry>>> = OnceLock::new();
    let Ok(metadata) = path.metadata() else {
        return scan_session_summary_fast(path);
    };
    let Ok(modified) = metadata.modified() else {
        return scan_session_summary_fast(path);
    };
    let len = metadata.len();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some((time, size, summary)) = guard.get(path)
        && (*time, *size) == (modified, len)
    {
        return summary.clone();
    }
    let summary = scan_session_summary_fast(path);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 4096 {
            guard.clear();
        }
        guard.insert(path.to_path_buf(), (modified, len, summary.clone()));
    }
    summary
}

fn update_active(active: &mut Vec<usize>, events: &[SessionEvent], event: &SessionEvent) {
    if let EventKind::TurnForked { target_turn_id, .. } = event.kind {
        active.retain(|&index| events[index].turn_id < target_turn_id);
    } else {
        active.push(events.len());
    }
}

fn finish_tool_group(
    messages: &mut Vec<Message>,
    assistant_index: Option<usize>,
    pending: &mut HashSet<(u64, Option<u64>, &str)>,
) {
    if let Some(index) = assistant_index
        && !pending.is_empty()
    {
        let message = &mut messages[index];
        let missing: HashSet<_> = pending.drain().map(|(_, _, id)| id).collect();
        message
            .tool_calls
            .retain(|call| !missing.contains(call.id.as_str()));
        if message.tool_calls.is_empty()
            && message.content.is_empty()
            && message.reasoning_content.is_none()
        {
            messages.remove(index);
        }
    }
}

#[cfg(test)]
mod recovery_tests {
    #[test]
    fn readonly_open_does_not_create_or_repair_a_log() {
        let dir = crate::state_file::test_dir();
        let path = dir.join("session.jsonl");
        assert!(super::EventStore::open_readonly(&path).is_err());
        assert!(!path.exists());
        std::fs::write(&path, b"{").unwrap();
        let mut store = super::EventStore::open_readonly(&path).unwrap();
        assert!(store.events().is_empty());
        assert!(
            store
                .append(
                    1,
                    None,
                    gcode_protocol::EventKind::TurnFinished { aborted: false }
                )
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{");
    }
    use super::*;

    #[test]
    fn stale_writers_and_corrupt_complete_records_fail() {
        let dir = crate::state_file::test_dir();
        let path = dir.join("session.jsonl");
        let mut first = EventStore::open_or_create(&path).unwrap();
        let mut stale = EventStore::open_or_create(&path).unwrap();
        first
            .append(1, None, EventKind::TurnFinished { aborted: false })
            .unwrap();
        assert!(
            stale
                .append(2, None, EventKind::TurnFinished { aborted: false })
                .is_err()
        );
        assert!(stale.events().is_empty());
        assert_eq!(EventStore::open_or_create(&path).unwrap().events().len(), 1);
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"invalid\n")
            .unwrap();
        assert!(EventStore::open_or_create(&path).is_err());
    }

    #[test]
    fn active_index_reopens_across_forks() {
        let dir = crate::state_file::test_dir();
        let path = dir.join("session.jsonl");
        let mut store = EventStore::open_or_create(&path).unwrap();
        for turn in 1..=2 {
            store
                .append(turn, None, EventKind::TurnFinished { aborted: false })
                .unwrap();
        }
        store
            .append(
                2,
                None,
                EventKind::TurnForked {
                    target_turn_id: 2,
                    restored_git_tree: None,
                },
            )
            .unwrap();
        store
            .append(3, None, EventKind::TurnFinished { aborted: false })
            .unwrap();
        assert_eq!(
            store
                .active_events()
                .iter()
                .map(|ev| ev.turn_id)
                .collect::<Vec<_>>(),
            [1, 3]
        );
        let reopened = EventStore::open_or_create(path).unwrap();
        assert_eq!(
            reopened
                .active_events()
                .iter()
                .map(|ev| ev.turn_id)
                .collect::<Vec<_>>(),
            [1, 3]
        );
        assert_eq!(reopened.last_turn_id(), 3);
    }

    #[test]
    fn projection_pairs_only_matching_calls_and_drops_incomplete_calls() {
        let dir = crate::state_file::test_dir();
        let mut store = EventStore::open_or_create(dir.join("session.jsonl")).unwrap();
        store
            .append(
                1,
                Some(2),
                EventKind::AssistantMessage {
                    content: "Checking files".into(),
                    reasoning_content: None,
                    anthropic_blocks: Vec::new(),
                    tool_calls: ["ok", "missing"]
                        .into_iter()
                        .map(|id| gcode_protocol::ToolCall {
                            id: id.to_owned(),
                            name: "read_file".into(),
                            arguments: serde_json::json!({}),
                        })
                        .collect(),
                    usage: Default::default(),
                    model_id: None,
                },
            )
            .unwrap();
        for (id, step) in [("unrelated", 2), ("missing", 1), ("ok", 2), ("ok", 2)] {
            store
                .append(
                    1,
                    Some(step),
                    EventKind::ToolResult {
                        call_id: id.into(),
                        tool_name: "read_file".into(),
                        output: "result".into(),
                        is_error: false,
                        images: Vec::new(),
                    },
                )
                .unwrap();
        }
        let messages = store.project_messages();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].tool_calls.len(), 1);
        assert_eq!(messages[0].tool_calls[0].id, "ok");
        assert_eq!(messages[1].tool_call_id.as_deref(), Some("ok"));
    }

    #[test]
    fn a_torn_tail_is_removed_before_the_next_append() {
        let dir = crate::state_file::test_dir();
        let path = dir.join("session.jsonl");
        let mut store = EventStore::open_or_create(&path).unwrap();
        store
            .append(1, None, EventKind::TurnFinished { aborted: false })
            .unwrap();
        drop(store);
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"seq\":")
            .unwrap();
        let mut store = EventStore::open_or_create(&path).unwrap();
        store
            .append(2, None, EventKind::TurnFinished { aborted: false })
            .unwrap();
        assert_eq!(EventStore::open_or_create(&path).unwrap().events().len(), 2);
    }
}

/// 轻量流式扫描单个会话 JSONL 摘要：通过字符串预过滤跳过 99% 的超大工具/正文行，
/// 仅反序列化 `turn_started` 与 `turn_forked` 事件以计算活跃轮次数与首条预览。
fn scan_session_summary_fast(path: &Path) -> (usize, String) {
    let Ok(file) = fs::File::open(path) else {
        return (0, "(读取失败)".to_string());
    };
    let mut active_turns: Vec<(u64, String)> = Vec::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if !line.contains("\"turn_started\"") && !line.contains("\"turn_forked\"") {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<SessionEvent>(&line) else {
            continue;
        };
        if ev.ignorable {
            continue;
        }
        match ev.kind {
            EventKind::TurnStarted { user_input, .. } => {
                let snippet: String = user_input
                    .lines()
                    .next()
                    .unwrap_or(&user_input)
                    .chars()
                    .take(48)
                    .collect();
                active_turns.push((ev.turn_id, snippet));
            }
            EventKind::TurnForked { target_turn_id, .. } => {
                active_turns.retain(|(tid, _)| *tid < target_turn_id);
            }
            _ => {}
        }
    }
    let first = active_turns
        .first()
        .map(|(_, s)| s.clone())
        .unwrap_or_else(|| "(空会话)".to_string());
    (active_turns.len(), first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gcode_protocol::TokenUsage;

    #[test]
    fn find_latest_session_and_resume_preserves_turns() {
        let dir = std::env::temp_dir().join(format!("gcode_resume_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sessions_dir = dir.join(".gcode").join("sessions");
        std::fs::create_dir_all(&sessions_dir).unwrap();

        let p1 = sessions_dir.join("20261126_100000.jsonl");
        let p2 = sessions_dir.join("20261126_120000.jsonl");
        let mut s1 = EventStore::open_or_create(&p1).unwrap();
        s1.append(
            1,
            None,
            EventKind::TurnStarted {
                user_input: "old".into(),
                git_tree_hash: None,
                images: Vec::new(),
            },
        )
        .unwrap();

        let mut s2 = EventStore::open_or_create(&p2).unwrap();
        s2.append(
            1,
            None,
            EventKind::TurnStarted {
                user_input: "hi".into(),
                git_tree_hash: None,
                images: Vec::new(),
            },
        )
        .unwrap();
        s2.append(
            1,
            Some(1),
            EventKind::AssistantMessage {
                content: "hello".into(),
                reasoning_content: None,
                anthropic_blocks: Vec::new(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                model_id: None,
            },
        )
        .unwrap();

        let (latest_id, latest_path) = EventStore::find_latest_session_path(&dir).unwrap().unwrap();
        assert_eq!(latest_id, "20261126_120000");

        let reopened = EventStore::open_or_create(latest_path).unwrap();
        assert_eq!(reopened.last_turn_id(), 1);
        assert_eq!(reopened.project_messages().len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_messages_respects_latest_compaction_boundary() {
        let dir = std::env::temp_dir().join(format!("gcode_compact_proj_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut store = EventStore::open_or_create(dir.join("session.jsonl")).unwrap();
        store
            .append(
                1,
                None,
                EventKind::TurnStarted {
                    user_input: "第一轮任务".into(),
                    git_tree_hash: None,
                    images: Vec::new(),
                },
            )
            .unwrap();
        store
            .append(
                1,
                Some(1),
                EventKind::AssistantMessage {
                    content: "第一轮回复".into(),
                    reasoning_content: None,
                    anthropic_blocks: Vec::new(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    model_id: None,
                },
            )
            .unwrap();
        let t2 = store
            .append(
                2,
                None,
                EventKind::TurnStarted {
                    user_input: "第二轮任务".into(),
                    git_tree_hash: None,
                    images: Vec::new(),
                },
            )
            .unwrap();
        store
            .append(
                2,
                Some(1),
                EventKind::CompactionPerformed {
                    summary: "已总结第一轮任务。".into(),
                    first_kept_seq: t2.seq,
                },
            )
            .unwrap();

        let msgs = store.project_messages();
        assert_eq!(msgs.len(), 2);
        assert!(msgs[0].content.contains("已总结第一轮任务"));
        assert_eq!(msgs[1].content, "第二轮任务");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
