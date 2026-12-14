use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use gcode_models::{ModelError, ModelFamily, provider::ModelStream};
use gcode_protocol::ToolCall;
use gcode_tools::default_core_registry;
use serde_json::json;

use super::*;
use crate::governance::AutoApproveHandler;

struct MockProvider {
    step: AtomicUsize,
}

fn signed_tool_blocks() -> Vec<serde_json::Value> {
    vec![
        json!({"type": "thinking", "thinking": "先写入测试文件", "signature": "opaque-signature"}),
        json!({"type": "redacted_thinking", "data": "opaque-data"}),
        json!({"type": "tool_use", "id": "c1", "name": "write_file", "input": {"path": "demo.txt", "content": "ok\n"}}),
    ]
}

#[async_trait]
impl ModelProvider for MockProvider {
    async fn stream_chat(&self, req: ModelRequest) -> Result<ModelStream, ModelError> {
        let current = self.step.fetch_add(1, Ordering::SeqCst);
        let items: Vec<Result<StreamChunk, ModelError>> = if current == 0 {
            vec![
                Ok(StreamChunk::ReasoningDelta("先写入测试文件".to_string())),
                Ok(StreamChunk::ToolCallCompleted(ToolCall {
                    id: "c1".to_string(),
                    name: "write_file".to_string(),
                    arguments: json!({"path": "demo.txt", "content": "ok\n"}),
                })),
                Ok(StreamChunk::AnthropicBlocks(signed_tool_blocks())),
                Ok(StreamChunk::Done(TokenUsage::default())),
            ]
        } else {
            assert!(
                req.messages
                    .iter()
                    .any(|m| m.anthropic_blocks == signed_tool_blocks())
            );
            assert!(
                req.messages
                    .iter()
                    .any(|m| m.role == Role::Tool && m.content.contains("demo.txt"))
            );
            vec![
                Ok(StreamChunk::TextDelta("已完成写入".to_string())),
                Ok(StreamChunk::Done(TokenUsage::default())),
            ]
        };
        Ok(Box::pin(futures::stream::iter(items)))
    }
}

#[tokio::test]
async fn runtime_executes_tool_and_completes_turn() {
    let dir = std::env::temp_dir().join(format!("gcode_core_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let store = EventStore::open_or_create(dir.join("session.jsonl")).unwrap();
    let mut runtime = AgentRuntime::new(
        &dir,
        Arc::new(MockProvider {
            step: AtomicUsize::new(0),
        }),
        ModelProfile::for_model(ModelFamily::Anthropic, "claude-test"),
        default_core_registry(),
        store,
        Arc::new(AutoApproveHandler),
        "你是 gcode 编程助手。",
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    runtime
        .run_turn(
            1,
            "创建 demo.txt".to_string(),
            CancellationToken::new(),
            &tx,
        )
        .await
        .unwrap();

    let disk = std::fs::read_to_string(dir.join("demo.txt")).unwrap();
    assert_eq!(disk, "ok\n");
    assert!(runtime.store.events().iter().any(|e| matches!(
        e.kind,
        EventKind::ToolResult {
            is_error: false,
            ..
        }
    )));

    let reopened = EventStore::open_readonly(dir.join("session.jsonl")).unwrap();
    let mut messages = reopened.project_messages();
    messages.truncate(messages.iter().position(|m| m.role == Role::Tool).unwrap() + 1);
    let provider = gcode_models::AnthropicProvider::new(gcode_models::ProviderConfig {
        family: ModelFamily::Anthropic,
        protocol: gcode_models::ApiProtocol::Anthropic,
        base_url: "https://api.anthropic.com".into(),
        model_id: "claude-test".into(),
        api_key: "fixture".into(),
    });
    let payload = provider.build_payload(&ModelRequest {
        model_id: "claude-test".into(),
        reasoning_effort: Some(ReasoningEffort::High),
        messages,
        tools: runtime.tools.definitions(),
    });
    assert_eq!(payload["thinking"]["type"], "enabled");
    assert_eq!(
        payload["messages"][1]["content"],
        json!(signed_tool_blocks())
    );
    assert_eq!(payload["messages"][2]["content"][0]["tool_use_id"], "c1");

    let _ = std::fs::remove_dir_all(&dir);
}

struct FlakyRateLimitedProvider {
    attempts: AtomicUsize,
}

#[async_trait]
impl ModelProvider for FlakyRateLimitedProvider {
    async fn stream_chat(&self, _req: ModelRequest) -> Result<ModelStream, ModelError> {
        let n = self.attempts.fetch_add(1, Ordering::SeqCst);
        if n < 2 {
            return Err(ModelError::RateLimited {
                retry_after_secs: None,
                detail: ": too many requests".to_string(),
            });
        }
        Ok(Box::pin(futures::stream::iter(vec![
            Ok(StreamChunk::TextDelta("重试后成功完成".to_string())),
            Ok(StreamChunk::Done(TokenUsage::default())),
        ])))
    }
}

#[tokio::test]
async fn runtime_retries_on_rate_limit_and_succeeds() {
    let dir = std::env::temp_dir().join(format!("gcode_retry_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let store = EventStore::open_or_create(dir.join("session.jsonl")).unwrap();
    let mut runtime = AgentRuntime::new(
        &dir,
        Arc::new(FlakyRateLimitedProvider {
            attempts: AtomicUsize::new(0),
        }),
        ModelProfile::for_model(ModelFamily::Glm, "glm-5.2-local"),
        default_core_registry(),
        store,
        Arc::new(AutoApproveHandler),
        "你是 gcode 编程助手。",
    );
    // 单元测试中缩短退避基数以秒级完成
    runtime.retry_base_ms = 10;

    let (tx, mut rx) = mpsc::unbounded_channel();
    runtime
        .run_turn(1, "继续".to_string(), CancellationToken::new(), &tx)
        .await
        .unwrap();

    let mut status_count = 0usize;
    while let Ok(notif) = rx.try_recv() {
        if matches!(notif, ServerNotification::StatusMessage { .. }) {
            status_count += 1;
        }
    }
    assert_eq!(status_count, 2);
    assert!(runtime.store.events().iter().any(|e| matches!(
        &e.kind,
        EventKind::AssistantMessage { content, .. } if content == "重试后成功完成"
    )));

    let _ = std::fs::remove_dir_all(&dir);
}

struct CompactionMockProvider;

#[async_trait]
impl ModelProvider for CompactionMockProvider {
    async fn stream_chat(&self, _req: ModelRequest) -> Result<ModelStream, ModelError> {
        Ok(Box::pin(futures::stream::iter(vec![
            Ok(StreamChunk::TextDelta(
                "## 长期记忆\n- 本项目使用 Rust 2024\n\n## 对话摘要\n已初始化工作区并完成基础测试。"
                    .to_string(),
            )),
            Ok(StreamChunk::Done(TokenUsage::default())),
        ])))
    }
}

#[tokio::test]
async fn runtime_compact_flushes_memory_and_shrinks_projection() {
    let dir = std::env::temp_dir().join(format!("gcode_compact_rt_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut store = EventStore::open_or_create(dir.join("session.jsonl")).unwrap();
    for t in 1..=3 {
        store
            .append(
                t,
                None,
                EventKind::TurnStarted {
                    user_input: format!("第 {t} 轮任务：{}", "详细上下文".repeat(40)),
                    git_tree_hash: None,
                    images: Vec::new(),
                },
            )
            .unwrap();
        store
            .append(
                t,
                Some(1),
                EventKind::AssistantMessage {
                    content: format!("第 {t} 轮回复：{}", "执行详情".repeat(40)),
                    reasoning_content: None,
                    anthropic_blocks: Vec::new(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    model_id: None,
                },
            )
            .unwrap();
    }

    let mut runtime = AgentRuntime::new(
        &dir,
        Arc::new(CompactionMockProvider),
        ModelProfile::for_model(ModelFamily::DeepSeek, "deepseek-chat"),
        default_core_registry(),
        store,
        Arc::new(AutoApproveHandler),
        "你是 gcode 编程助手。",
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    let report = runtime
        .compact(3, 1, CancellationToken::new(), &tx)
        .await
        .unwrap();

    assert!(report.compacted);
    assert!(report.memory_saved);
    assert!(report.after_tokens < report.before_tokens);
    let mem = std::fs::read_to_string(dir.join(".gcode").join("MEMORY.md")).unwrap();
    assert!(mem.contains("本项目使用 Rust 2024"));

    let projected = runtime.store.project_messages();
    assert!(
        projected[0]
            .content
            .contains("已初始化工作区并完成基础测试")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn runtime_undo_restores_disk_and_truncates_active_projection() {
    let dir = std::env::temp_dir().join(format!("gcode_undo_rt_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let init = std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["init"])
        .output()
        .unwrap();
    assert!(init.status.success());
    std::fs::write(dir.join("base.txt"), "original\n").unwrap();

    let store = EventStore::open_or_create(dir.join(".gcode/sessions/s1.jsonl")).unwrap();
    let mut runtime = AgentRuntime::new(
        &dir,
        Arc::new(MockProvider {
            step: AtomicUsize::new(0),
        }),
        ModelProfile::for_model(ModelFamily::DeepSeek, "deepseek-chat"),
        default_core_registry(),
        store,
        Arc::new(AutoApproveHandler),
        "你是 gcode 编程助手。",
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    runtime
        .run_turn(
            1,
            "创建 demo.txt".to_string(),
            CancellationToken::new(),
            &tx,
        )
        .await
        .unwrap();
    assert!(dir.join("demo.txt").exists());
    assert!(!runtime.store.project_messages().is_empty());

    std::fs::write(dir.join("base.txt"), "user edit\n").unwrap();
    let event_count = runtime.store.events().len();
    let error = runtime.undo_last_turn(&tx).unwrap_err();
    assert!(error.to_string().contains("回滚冲突"));
    assert_eq!(runtime.store.events().len(), event_count);
    assert!(dir.join("demo.txt").exists());
    assert_eq!(
        std::fs::read_to_string(dir.join("base.txt")).unwrap(),
        "user edit\n"
    );

    std::fs::write(dir.join("base.txt"), "original\n").unwrap();
    let report = runtime.undo_last_turn(&tx).unwrap();
    assert_eq!(report.target_turn_id, 1);
    assert!(report.restored_git_tree.is_some());
    assert!(!dir.join("demo.txt").exists());
    assert_eq!(
        std::fs::read_to_string(dir.join("base.txt")).unwrap(),
        "original\n"
    );
    assert!(runtime.store.project_messages().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn plan_blocks_explicit_memory_writes_and_untrusted_verify() {
    let dir = crate::state_file::test_dir();
    std::fs::create_dir(dir.join(".gcode")).unwrap();
    std::fs::write(
        dir.join(".gcode/config.toml"),
        "verify_command = 'echo verification'\n",
    )
    .unwrap();
    let mut runtime = AgentRuntime::new(
        dir.to_path_buf(),
        Arc::new(MockProvider {
            step: AtomicUsize::new(0),
        }),
        ModelProfile::for_model(ModelFamily::DeepSeek, "deepseek-chat"),
        default_core_registry(),
        EventStore::open_or_create(dir.join("session.jsonl")).unwrap(),
        Arc::new(AutoApproveHandler),
        "测试",
    );
    runtime.policy.set_mode(PermissionMode::Plan);
    runtime.refresh_project_trust().await;
    assert!(runtime.verify_command.is_none());
    let (tx, _rx) = mpsc::unbounded_channel();
    runtime
        .run_turn(
            1,
            "/remember project: example".into(),
            CancellationToken::new(),
            &tx,
        )
        .await
        .unwrap();
    assert!(!workspace_memory_path(&dir).exists());
    assert!(
        runtime
            .store
            .events()
            .iter()
            .any(|event| matches!(&event.kind,
        EventKind::AssistantMessage { content, .. } if content.contains("规划模式禁止修改记忆")))
    );
}

#[test]
fn overflow_tool_output_spools_to_file_with_pointer() {
    let dir = std::env::temp_dir().join(format!("gcode_spool_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let huge = format!("HEAD_MARKER\n{}\nTAIL_MARKER", "x".repeat(15_000));
    let res = spool_large_tool_output(&dir, "call_42", huge.clone());
    assert!(res.contains("HEAD_MARKER"));
    assert!(res.contains("TAIL_MARKER"));
    let path = std::fs::read_dir(gcode_protocol::workspace_state_dir(&dir).join("outputs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(res.contains(path.file_name().unwrap().to_str().unwrap()));
    let second = spool_large_tool_output(&dir, "call_42", huge.replace("HEAD_MARKER", "SECOND"));
    assert!(!second.contains(path.file_name().unwrap().to_str().unwrap()));
    let on_disk = std::fs::read_to_string(path).unwrap();
    assert_eq!(on_disk, huge);

    let _ = std::fs::remove_dir_all(&dir);
}

struct EndlessToolProvider {
    step: AtomicUsize,
}

#[async_trait]
impl ModelProvider for EndlessToolProvider {
    async fn stream_chat(&self, _req: ModelRequest) -> Result<ModelStream, ModelError> {
        let n = self.step.fetch_add(1, Ordering::SeqCst);
        Ok(Box::pin(futures::stream::iter(vec![
            Ok(StreamChunk::ToolCallCompleted(ToolCall {
                id: format!("loop_{n}"),
                name: "list_dir".to_string(),
                arguments: json!({"path": "."}),
            })),
            Ok(StreamChunk::Done(TokenUsage::default())),
        ])))
    }
}

#[tokio::test]
async fn runtime_aborts_on_doom_loop_and_preserves_tool_result_pairing() {
    let dir = std::env::temp_dir().join(format!("gcode_doom_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hello.txt"), "hi\n").unwrap();

    let store = EventStore::open_or_create(dir.join(".gcode/sessions/s1.jsonl")).unwrap();
    let mut runtime = AgentRuntime::new(
        &dir,
        Arc::new(EndlessToolProvider {
            step: AtomicUsize::new(0),
        }),
        ModelProfile::for_model(ModelFamily::DeepSeek, "deepseek-chat"),
        default_core_registry(),
        store,
        Arc::new(AutoApproveHandler),
        "你是 gcode 编程助手。",
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    runtime
        .run_turn(1, "列出目录".to_string(), CancellationToken::new(), &tx)
        .await
        .unwrap();

    // 第 3、4 步注入警告，第 5 步直接熔断
    let events = runtime.store.events();
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::ToolResult { output, .. } if output.contains("系统警告：检测到你已连续")
    )));
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::Error { message } if message.contains("熔断")
    )));
    // 确认每一个 AssistantMessage.tool_calls 都有配对的 ToolResult（不留孤立 call_id）
    let call_count: usize = events
        .iter()
        .map(|e| match &e.kind {
            EventKind::AssistantMessage { tool_calls, .. } => tool_calls.len(),
            _ => 0,
        })
        .sum();
    let result_count = events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::ToolResult { .. }))
        .count();
    assert_eq!(call_count, result_count);

    let _ = std::fs::remove_dir_all(&dir);
}

struct TruncateThenFinishProvider {
    step: AtomicUsize,
}

#[async_trait]
impl ModelProvider for TruncateThenFinishProvider {
    async fn stream_chat(&self, _req: ModelRequest) -> Result<ModelStream, ModelError> {
        let n = self.step.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Ok(Box::pin(futures::stream::iter(vec![
                Ok(StreamChunk::TextDelta("第一段输出...".to_string())),
                Ok(StreamChunk::Truncated("length".to_string())),
                Ok(StreamChunk::Done(TokenUsage::default())),
            ])))
        } else {
            Ok(Box::pin(futures::stream::iter(vec![
                Ok(StreamChunk::TextDelta("续写完成。".to_string())),
                Ok(StreamChunk::Done(TokenUsage::default())),
            ])))
        }
    }
}

#[tokio::test]
async fn runtime_auto_continues_on_truncated_output() {
    let dir = std::env::temp_dir().join(format!("gcode_trunc_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let store = EventStore::open_or_create(dir.join("session.jsonl")).unwrap();
    let mut runtime = AgentRuntime::new(
        &dir,
        Arc::new(TruncateThenFinishProvider {
            step: AtomicUsize::new(0),
        }),
        ModelProfile::for_model(ModelFamily::DeepSeek, "deepseek-chat"),
        default_core_registry(),
        store,
        Arc::new(AutoApproveHandler),
        "你是 gcode 编程助手。",
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    runtime
        .run_turn(1, "写一段长总结".to_string(), CancellationToken::new(), &tx)
        .await
        .unwrap();

    let msgs: Vec<String> = runtime
        .store
        .events()
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::AssistantMessage { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(msgs, vec!["第一段输出...", "续写完成。"]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn default_system_prompt_includes_os_shell_guidance() {
    let prompt = build_default_system_prompt(Path::new("."));
    if cfg!(windows) {
        assert!(prompt.contains("Windows PowerShell"));
        assert!(prompt.contains("严禁使用 `&&`"));
    } else {
        assert!(prompt.contains("POSIX `sh`"));
    }
}

#[test]
fn doom_loop_detector_allows_progressing_polls_and_catches_ab_oscillation() {
    let mut det = DoomLoopDetector::default();
    // 模拟 bg_task output 正常轮询：调用参数相同但每次结果哈希不同，连续 6 次不误杀
    for i in 0..6 {
        let state = det.record(format!("bg_task::{{\"action\":\"output\"}}==>{i:016x}"));
        assert!(matches!(state, DoomLoopState::Normal));
    }

    // 模拟 A/B 交替死循环：第 4 步告警，第 6 步熔断
    let mut ab = DoomLoopDetector::default();
    assert!(matches!(ab.record("A==>1".into()), DoomLoopState::Normal));
    assert!(matches!(ab.record("B==>2".into()), DoomLoopState::Normal));
    assert!(matches!(ab.record("A==>1".into()), DoomLoopState::Normal));
    assert!(matches!(ab.record("B==>2".into()), DoomLoopState::Warn(_)));
    assert!(matches!(ab.record("A==>1".into()), DoomLoopState::Warn(_)));
    assert!(matches!(ab.record("B==>2".into()), DoomLoopState::Abort(_)));
}

struct ReasoningOnlyTruncateProvider {
    step: AtomicUsize,
}

#[async_trait]
impl ModelProvider for ReasoningOnlyTruncateProvider {
    async fn stream_chat(&self, _req: ModelRequest) -> Result<ModelStream, ModelError> {
        let n = self.step.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Ok(Box::pin(futures::stream::iter(vec![
                Ok(StreamChunk::ReasoningDelta("思考太长被截断...".to_string())),
                Ok(StreamChunk::Truncated("length".to_string())),
                Ok(StreamChunk::Done(TokenUsage::default())),
            ])))
        } else {
            Ok(Box::pin(futures::stream::iter(vec![
                Ok(StreamChunk::TextDelta("精简后已完成。".to_string())),
                Ok(StreamChunk::Done(TokenUsage::default())),
            ])))
        }
    }
}

#[tokio::test]
async fn truncation_logs_system_nudge_and_avoids_empty_assistant_content() {
    let dir = std::env::temp_dir().join(format!("gcode_nudge_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".gcode")).unwrap();
    // 同时验证从项目 .gcode/config.toml 读取 max_steps_per_turn
    std::fs::write(
        dir.join(".gcode").join("config.toml"),
        "max_steps_per_turn = 77\n",
    )
    .unwrap();

    let store = EventStore::open_or_create(dir.join("session.jsonl")).unwrap();
    let mut runtime = AgentRuntime::new(
        &dir,
        Arc::new(ReasoningOnlyTruncateProvider {
            step: AtomicUsize::new(0),
        }),
        ModelProfile::for_model(ModelFamily::DeepSeek, "deepseek-reasoner"),
        default_core_registry(),
        store,
        Arc::new(AutoApproveHandler),
        "你是 gcode 编程助手。",
    );
    assert_eq!(runtime.max_steps_per_turn, 77);

    let (tx, _rx) = mpsc::unbounded_channel();
    runtime
        .run_turn(1, "分析架构".to_string(), CancellationToken::new(), &tx)
        .await
        .unwrap();

    let events = runtime.store.events();
    // 确认 SystemNudge 已持久化写入事件流
    assert!(
        events
            .iter()
            .any(|e| matches!(e.kind, EventKind::SystemNudge { .. }))
    );
    // 确认没有空 content 的 AssistantMessage
    for ev in events {
        if let EventKind::AssistantMessage { content, .. } = &ev.kind {
            assert!(!content.trim().is_empty(), "截断时不应落盘空正文");
        }
    }
    // 确认事件投影中包含 SystemNudge（User 角色）且不增加 Turn 计数
    assert_eq!(runtime.store.active_turns().len(), 1);
    let projected = runtime.store.project_messages();
    assert!(
        projected
            .iter()
            .any(|m| m.role == Role::User && m.content.contains("触及长度上限被截断"))
    );

    let _ = std::fs::remove_dir_all(&dir);
}
