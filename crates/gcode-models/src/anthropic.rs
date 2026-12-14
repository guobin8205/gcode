use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::StreamExt;
use gcode_protocol::{ImageAttachment, Message, Role, TokenUsage, ToolCall, read_image_base64};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::config::ProviderConfig;
use crate::openai::tokio_stream_from_rx;
use crate::provider::{
    ModelError, ModelProvider, ModelRequest, ModelStream, StreamChunk, format_error_detail,
    parse_retry_after_secs,
};
use crate::sse::SseParser;

/// Anthropic Messages 协议适配器，兼容 DeepSeek / GLM / Kimi 的 `/anthropic` 兼容端点。
pub struct AnthropicProvider {
    client: Client,
    config: ProviderConfig,
}

impl AnthropicProvider {
    pub fn new(config: ProviderConfig) -> Self {
        Self {
            client: Client::new(),
            config,
        }
    }

    fn endpoint(&self) -> String {
        let base = self.config.base_url.trim_end_matches('/');
        if base.ends_with("/v1/messages") {
            base.to_string()
        } else if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        }
    }

    pub fn build_payload(&self, request: &ModelRequest) -> Value {
        let native_anthropic = self.config.family == crate::adapter::ModelFamily::Anthropic;
        let current_turn = request
            .messages
            .iter()
            .rposition(|msg| msg.role == Role::User)
            .map_or(0, |index| index + 1);
        let continuation = request
            .messages
            .last()
            .filter(|msg| msg.role == Role::Tool)
            .and_then(|_| {
                request
                    .messages
                    .iter()
                    .rev()
                    .find(|msg| msg.role == Role::Assistant)
            });
        let signed_continuation = native_anthropic && continuation.is_some_and(replayable_blocks);
        let legacy_continuation =
            native_anthropic && continuation.is_some() && !signed_continuation;
        let mut system_parts = Vec::new();
        let mut anthropic_messages: Vec<Value> = Vec::new();
        let mut pending_tool_results: Vec<Value> = Vec::new();

        let flush_tool_results = |pending: &mut Vec<Value>, out: &mut Vec<Value>| {
            if !pending.is_empty() {
                out.push(json!({
                    "role": "user",
                    "content": std::mem::take(pending),
                }));
            }
        };

        for (index, msg) in request.messages.iter().enumerate() {
            if msg.role == Role::Tool {
                let content = if msg.images.is_empty() {
                    Value::String(msg.content.clone())
                } else {
                    build_anthropic_multimodal_content(&msg.content, &msg.images)
                };
                pending_tool_results.push(json!({
                    "type": "tool_result",
                    "tool_use_id": msg.tool_call_id.clone().unwrap_or_default(),
                    "content": content,
                }));
                continue;
            }

            flush_tool_results(&mut pending_tool_results, &mut anthropic_messages);

            match msg.role {
                Role::System => {
                    if !msg.content.is_empty() {
                        system_parts.push(msg.content.clone());
                    }
                }
                Role::User => {
                    let content = if msg.images.is_empty() {
                        Value::String(msg.content.clone())
                    } else {
                        build_anthropic_multimodal_content(&msg.content, &msg.images)
                    };
                    anthropic_messages.push(json!({
                        "role": "user",
                        "content": content,
                    }));
                }
                Role::Assistant => {
                    if signed_continuation && index >= current_turn && replayable_blocks(msg) {
                        anthropic_messages.push(json!({
                            "role": "assistant",
                            "content": msg.anthropic_blocks,
                        }));
                        continue;
                    }
                    let mut blocks = Vec::new();
                    if !native_anthropic
                        && let Some(thinking) = &msg.reasoning_content
                        && !thinking.is_empty()
                    {
                        blocks.push(json!({ "type": "thinking", "thinking": thinking }));
                    }
                    if !msg.content.is_empty() {
                        blocks.push(json!({ "type": "text", "text": msg.content }));
                    }
                    for tc in &msg.tool_calls {
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": tc.id,
                            "name": tc.name,
                            "input": tc.arguments,
                        }));
                    }
                    if !blocks.is_empty() {
                        anthropic_messages.push(json!({
                            "role": "assistant",
                            "content": blocks,
                        }));
                    }
                }
                Role::Tool => unreachable!(),
            }
        }
        flush_tool_results(&mut pending_tool_results, &mut anthropic_messages);

        let mut body = json!({
            "model": request.model_id,
            "max_tokens": 32768,
            "stream": true,
            "messages": anthropic_messages,
        });

        if !legacy_continuation {
            use crate::provider::ReasoningEffort;
            let effort = request.reasoning_effort.unwrap_or(ReasoningEffort::Auto);
            let budget = match effort {
                ReasoningEffort::Auto | ReasoningEffort::Off => signed_continuation.then_some(8192),
                ReasoningEffort::Low => Some(2048u64),
                ReasoningEffort::Medium => Some(8192u64),
                ReasoningEffort::High => Some(16384u64),
            };
            if let Some(budget_tokens) = budget {
                body["thinking"] = json!({
                    "type": "enabled",
                    "budget_tokens": budget_tokens,
                });
            }
        }

        if !system_parts.is_empty() {
            body["system"] = json!([{
                "type": "text",
                "text": system_parts.join("\n\n"),
                "cache_control": { "type": "ephemeral" }
            }]);
        }

        if !request.tools.is_empty() {
            let last_idx = request.tools.len() - 1;
            let tools: Vec<Value> = request
                .tools
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let mut obj = json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.parameters,
                    });
                    if i == last_idx {
                        obj["cache_control"] = json!({ "type": "ephemeral" });
                    }
                    obj
                })
                .collect();
            body["tools"] = Value::Array(tools);
        }

        body
    }
}

fn replayable_blocks(message: &Message) -> bool {
    message.anthropic_blocks.iter().any(|block| {
        matches!(
            block["type"].as_str(),
            Some("thinking" | "redacted_thinking")
        )
    }) && message
        .anthropic_blocks
        .iter()
        .filter(|block| block["type"] == "tool_use")
        .map(|block| block["id"].as_str())
        .eq(message.tool_calls.iter().map(|call| Some(call.id.as_str())))
}

fn build_anthropic_multimodal_content(text: &str, images: &[ImageAttachment]) -> Value {
    let mut parts: Vec<Value> = Vec::with_capacity(images.len() + 1);
    let mut notes = String::new();
    for img in images {
        if !img.mime_type.starts_with("image/") {
            continue;
        }
        match read_image_base64(&img.path, &img.mime_type) {
            Ok((b64, _data_url)) => {
                parts.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": img.mime_type,
                        "data": b64,
                    },
                }));
            }
            Err(err) => {
                notes.push_str(&format!("\n[图片不可用: {err}]"));
            }
        }
    }
    let full_text = if notes.is_empty() {
        text.to_string()
    } else {
        format!("{text}{notes}")
    };
    if parts.is_empty() {
        return Value::String(full_text);
    }
    let mut out = Vec::with_capacity(parts.len() + 1);
    if !full_text.is_empty() {
        out.push(json!({ "type": "text", "text": full_text }));
    }
    out.extend(parts);
    Value::Array(out)
}

struct ActiveToolBlock {
    id: String,
    name: String,
    input_json: String,
    initial_input: Value,
}

#[derive(Default)]
pub struct AnthropicStreamAccumulator {
    active_tools: BTreeMap<usize, ActiveToolBlock>,
    native_blocks: Option<BTreeMap<usize, Value>>,
    usage: TokenUsage,
}

impl AnthropicStreamAccumulator {
    pub fn feed_event(
        &mut self,
        event_name: Option<&str>,
        data: &str,
    ) -> Result<Vec<StreamChunk>, ModelError> {
        let val: Value = serde_json::from_str(data)
            .map_err(|e| ModelError::Protocol(format!("Anthropic SSE 解析失败: {e}")))?;
        let kind = event_name
            .or_else(|| val.get("type").and_then(Value::as_str))
            .unwrap_or_default();

        let mut out = Vec::new();
        match kind {
            "message_start" => {
                if let Some(u) = val.pointer("/message/usage") {
                    self.update_usage(u);
                }
            }
            "content_block_start" => {
                let index = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(blocks) = &mut self.native_blocks
                    && let Some(block) = val.get("content_block")
                    && matches!(
                        block["type"].as_str(),
                        Some("thinking" | "redacted_thinking" | "text")
                    )
                {
                    blocks.insert(index, block.clone());
                }
                if let Some(block) = val.get("content_block")
                    && block.get("type").and_then(Value::as_str) == Some("tool_use")
                {
                    self.active_tools.insert(
                        index,
                        ActiveToolBlock {
                            id: block
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            name: block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            input_json: String::new(),
                            initial_input: block.get("input").cloned().unwrap_or_else(|| json!({})),
                        },
                    );
                }
            }
            "content_block_delta" => {
                let index = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(delta) = val.get("delta") {
                    let field = match delta["type"].as_str() {
                        Some("thinking_delta") => Some("thinking"),
                        Some("signature_delta") => Some("signature"),
                        Some("text_delta") => Some("text"),
                        _ => None,
                    };
                    if let Some(field) = field
                        && let Some(value) = delta[field].as_str()
                        && let Some(block) = self
                            .native_blocks
                            .as_mut()
                            .and_then(|blocks| blocks.get_mut(&index))
                    {
                        let mut combined = block[field].as_str().unwrap_or_default().to_owned();
                        combined.push_str(value);
                        block[field] = Value::String(combined);
                    }
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(text) = delta.get("text").and_then(Value::as_str)
                                && !text.is_empty()
                            {
                                out.push(StreamChunk::TextDelta(text.to_string()));
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(thinking) = delta.get("thinking").and_then(Value::as_str)
                                && !thinking.is_empty()
                            {
                                out.push(StreamChunk::ReasoningDelta(thinking.to_string()));
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(partial) = delta.get("partial_json").and_then(Value::as_str)
                                && let Some(tool) = self.active_tools.get_mut(&index)
                            {
                                tool.input_json.push_str(partial);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "content_block_stop" => {
                let index = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(tool) = self.active_tools.remove(&index) {
                    let arguments = if tool.input_json.is_empty() {
                        tool.initial_input
                    } else if self.native_blocks.is_some() {
                        serde_json::from_str(&tool.input_json).map_err(|err| {
                            ModelError::Protocol(format!("Anthropic tool input is invalid: {err}"))
                        })?
                    } else {
                        crate::json_repair::parse_tool_arguments(&tool.input_json)
                    };
                    if let Some(blocks) = &mut self.native_blocks {
                        blocks.insert(index, json!({
                            "type": "tool_use", "id": tool.id, "name": tool.name, "input": arguments,
                        }));
                    }
                    out.push(StreamChunk::ToolCallCompleted(ToolCall {
                        id: tool.id,
                        name: tool.name,
                        arguments,
                    }));
                }
            }
            "message_delta" => {
                if let Some(u) = val.get("usage") {
                    self.update_usage(u);
                }
                if val.pointer("/delta/stop_reason").and_then(Value::as_str) == Some("max_tokens") {
                    self.active_tools.clear();
                    if let Some(blocks) = &mut self.native_blocks {
                        blocks.clear();
                    }
                    out.push(StreamChunk::Truncated("max_tokens".to_string()));
                }
            }
            "message_stop" => {
                if let Some(blocks) = &mut self.native_blocks {
                    let blocks = std::mem::take(blocks);
                    if blocks.values().any(|block| {
                        block["type"] == "thinking"
                            && block["signature"].as_str().is_none_or(str::is_empty)
                    }) {
                        return Err(ModelError::Protocol(
                            "Anthropic thinking block is missing its signature".into(),
                        ));
                    }
                    if blocks.values().any(|block| {
                        matches!(
                            block["type"].as_str(),
                            Some("thinking" | "redacted_thinking")
                        )
                    }) {
                        out.push(StreamChunk::AnthropicBlocks(blocks.into_values().collect()));
                    }
                }
                out.push(StreamChunk::Done(self.usage.clone()));
            }
            _ => {}
        }

        Ok(out)
    }

    fn update_usage(&mut self, val: &Value) {
        if let Ok(u) = serde_json::from_value::<AnthropicUsage>(val.clone()) {
            if u.input_tokens > 0 {
                self.usage.prompt_tokens = u.input_tokens;
                self.usage.cache_miss_tokens = u.input_tokens;
            }
            if u.output_tokens > 0 {
                self.usage.completion_tokens = u.output_tokens;
            }
            if let Some(hit) = u.cache_read_input_tokens {
                self.usage.cache_hit_tokens = hit;
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct AnthropicUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    cache_read_input_tokens: Option<u64>,
}

#[async_trait]
impl ModelProvider for AnthropicProvider {
    async fn stream_chat(&self, request: ModelRequest) -> Result<ModelStream, ModelError> {
        let payload = self.build_payload(&request);
        let resp = self
            .client
            .post(self.endpoint())
            .header("x-api-key", &self.config.api_key)
            .bearer_auth(&self.config.api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&payload)
            .send()
            .await
            .map_err(|e| ModelError::Transport(e.to_string()))?;

        let status = resp.status();
        if status.as_u16() == 429 {
            let retry_after_secs = parse_retry_after_secs(resp.headers());
            let body = resp.text().await.unwrap_or_default();
            return Err(ModelError::RateLimited {
                retry_after_secs,
                detail: format_error_detail(&body),
            });
        }
        if matches!(status.as_u16(), 500 | 502 | 503 | 504 | 529) {
            let body = resp.text().await.unwrap_or_default();
            return Err(ModelError::ServerOverloaded {
                status: status.as_u16(),
                detail: format_error_detail(&body),
            });
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(ModelError::Protocol(format!("HTTP {status}: {body}")));
        }

        let (tx, rx) = mpsc::unbounded_channel();
        let mut byte_stream = resp.bytes_stream();
        let native = self.config.family == crate::adapter::ModelFamily::Anthropic;

        tokio::spawn(async move {
            let mut parser = SseParser::default();
            let mut acc = AnthropicStreamAccumulator {
                native_blocks: native.then(BTreeMap::new),
                ..Default::default()
            };
            while let Some(item) = byte_stream.next().await {
                match item {
                    Ok(bytes) => {
                        for sse in parser.push(&bytes) {
                            match acc.feed_event(sse.event.as_deref(), &sse.data) {
                                Ok(chunks) => {
                                    for c in chunks {
                                        let done = matches!(c, StreamChunk::Done(_));
                                        if tx.send(Ok(c)).is_err() || done {
                                            return;
                                        }
                                    }
                                }
                                Err(e) => {
                                    let _ = tx.send(Err(e));
                                    return;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(ModelError::Transport(e.to_string())));
                        return;
                    }
                }
            }

            for sse in parser.finish() {
                match acc.feed_event(sse.event.as_deref(), &sse.data) {
                    Ok(chunks) => {
                        for chunk in chunks {
                            let done = matches!(chunk, StreamChunk::Done(_));
                            if tx.send(Ok(chunk)).is_err() || done {
                                return;
                            }
                        }
                    }
                    Err(error) => {
                        let _ = tx.send(Err(error));
                        return;
                    }
                }
            }
            let result = if native {
                Err(ModelError::Protocol(
                    "Anthropic stream ended before message_stop".into(),
                ))
            } else {
                Ok(StreamChunk::Done(acc.usage))
            };
            let _ = tx.send(result);
        });

        Ok(Box::pin(tokio_stream_from_rx(rx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_stream_keeps_signed_and_redacted_blocks_in_provider_order() {
        let mut acc = AnthropicStreamAccumulator {
            native_blocks: Some(BTreeMap::new()),
            ..Default::default()
        };
        for event in [
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "exact text"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "a/signature="}}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "redacted_thinking", "data": "opaque/data=="}}),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "c1", "name": "lookup", "input": {"query": "test"}}}),
            json!({"type": "content_block_stop", "index": 2}),
        ] {
            acc.feed_event(None, &event.to_string()).unwrap();
        }
        let out = acc.feed_event(None, r#"{"type":"message_stop"}"#).unwrap();
        let [StreamChunk::AnthropicBlocks(blocks), StreamChunk::Done(_)] = out.as_slice() else {
            panic!("expected replay blocks and completion");
        };
        assert_eq!(
            json!(blocks),
            json!([
                {"type": "thinking", "thinking": "exact text", "signature": "a/signature="},
                {"type": "redacted_thinking", "data": "opaque/data=="},
                {"type": "tool_use", "id": "c1", "name": "lookup", "input": {"query": "test"}}
            ])
        );
    }

    #[test]
    fn native_tool_request_does_not_replay_unsigned_thinking() {
        use crate::{ApiProtocol, ModelFamily, ReasoningEffort};
        use gcode_protocol::{Message, ToolDefinition};
        let provider = AnthropicProvider::new(ProviderConfig {
            base_url: "https://api.anthropic.com".into(),
            api_key: "test-key".into(),
            model_id: "claude-test".into(),
            family: ModelFamily::Anthropic,
            protocol: ApiProtocol::Anthropic,
        });
        let request = ModelRequest {
            model_id: "claude-test".into(),
            reasoning_effort: Some(ReasoningEffort::High),
            tools: vec![ToolDefinition {
                name: "lookup".into(),
                description: "Look up an entry".into(),
                parameters: BTreeMap::from([("type".into(), json!("object"))]),
            }],
            messages: vec![
                Message {
                    role: Role::Assistant,
                    content: String::new(),
                    reasoning_content: Some("display text".into()),
                    anthropic_blocks: Vec::new(),
                    tool_calls: vec![ToolCall {
                        id: "tool_1".into(),
                        name: "lookup".into(),
                        arguments: json!({}),
                    }],
                    tool_call_id: None,
                    images: vec![],
                },
                Message {
                    role: Role::Tool,
                    content: "result".into(),
                    reasoning_content: None,
                    anthropic_blocks: Vec::new(),
                    tool_calls: vec![],
                    tool_call_id: Some("tool_1".into()),
                    images: vec![],
                },
            ],
        };
        let payload = provider.build_payload(&request);
        assert!(payload.get("thinking").is_none());
        assert_eq!(
            payload["messages"][0]["content"],
            json!([
                { "type": "tool_use", "id": "tool_1", "name": "lookup", "input": {} }
            ])
        );
        assert_eq!(
            payload["messages"][1]["content"][0]["tool_use_id"],
            "tool_1"
        );
        let initial = ModelRequest {
            messages: Vec::new(),
            ..request
        };
        assert_eq!(
            provider.build_payload(&initial)["thinking"]["type"],
            "enabled"
        );
    }

    #[test]
    fn parses_anthropic_thinking_tool_use_and_cache() {
        let mut acc = AnthropicStreamAccumulator::default();
        let events = [
            (
                "message_start",
                r#"{"type":"message_start","message":{"usage":{"input_tokens":120,"cache_read_input_tokens":800}}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"分析中"}}"#,
            ),
            (
                "content_block_start",
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu_1","name":"grep"}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"pattern\":\"main\"}"}}"#,
            ),
            (
                "content_block_stop",
                r#"{"type":"content_block_stop","index":1}"#,
            ),
            (
                "message_delta",
                r#"{"type":"message_delta","usage":{"output_tokens":42}}"#,
            ),
            ("message_stop", r#"{"type":"message_stop"}"#),
        ];

        let mut chunks = Vec::new();
        for (ev, data) in events {
            chunks.extend(acc.feed_event(Some(ev), data).unwrap());
        }

        assert!(matches!(&chunks[0], StreamChunk::ReasoningDelta(s) if s == "分析中"));
        assert!(matches!(
            &chunks[1],
            StreamChunk::ToolCallCompleted(tc) if tc.id == "tu_1" && tc.name == "grep" && tc.arguments["pattern"] == "main"
        ));
        assert!(matches!(
            &chunks[2],
            StreamChunk::Done(u) if u.cache_hit_tokens == 800 && u.completion_tokens == 42
        ));
    }
}
