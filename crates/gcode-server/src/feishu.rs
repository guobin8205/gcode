use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, RwLock, oneshot};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;

use crate::{
    ServerState, SessionMetaEntry, SessionTask, automation_permission, broadcast_global_status,
    clean_canonical_path, get_or_create_actor, is_no_project_path, load_session_meta,
    register_known_workspace, save_session_meta,
};

/// 飞书官方长连接 PBBP2 Protobuf 协议定义（纯 Rust 零外部依赖编解码，与官方 Go/Node SDK 字段编号严格对齐）。
pub mod pbbp2 {
    use anyhow::{Result, bail};

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct Header {
        pub key: String,
        pub value: String,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct Frame {
        pub seq_id: u64,
        pub log_id: u64,
        pub service: i32,
        /// `0` = Control (ping/pong), `1` = Data (event/card)
        pub method: i32,
        pub headers: Vec<Header>,
        pub payload_encoding: String,
        pub payload_type: String,
        pub payload: Vec<u8>,
        pub log_id_new: String,
    }

    fn write_varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push(((v as u8) & 0x7f) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64> {
        let mut result = 0u64;
        let mut shift = 0u32;
        while *pos < buf.len() {
            let b = buf[*pos];
            *pos += 1;
            result |= ((b & 0x7f) as u64) << shift;
            if b & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
            if shift >= 64 {
                bail!("invalid protobuf varint");
            }
        }
        bail!("unexpected EOF reading varint")
    }

    fn read_bytes<'a>(buf: &'a [u8], pos: &mut usize) -> Result<&'a [u8]> {
        let len = read_varint(buf, pos)? as usize;
        if *pos + len > buf.len() {
            bail!("unexpected EOF reading length-delimited field");
        }
        let slice = &buf[*pos..*pos + len];
        *pos += len;
        Ok(slice)
    }

    fn skip_field(wire_type: u64, buf: &[u8], pos: &mut usize) -> Result<()> {
        match wire_type {
            0 => {
                let _ = read_varint(buf, pos)?;
            }
            1 => {
                if *pos + 8 > buf.len() {
                    bail!("unexpected EOF skipping 64-bit");
                }
                *pos += 8;
            }
            2 => {
                let _ = read_bytes(buf, pos)?;
            }
            5 => {
                if *pos + 4 > buf.len() {
                    bail!("unexpected EOF skipping 32-bit");
                }
                *pos += 4;
            }
            _ => bail!("unsupported protobuf wire type {wire_type}"),
        }
        Ok(())
    }

    fn write_bytes_field(tag: u32, data: &[u8], out: &mut Vec<u8>) {
        if data.is_empty() {
            return;
        }
        write_varint(((tag as u64) << 3) | 2, out);
        write_varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }

    impl Header {
        pub fn encode_to_vec(&self) -> Vec<u8> {
            let mut out = Vec::new();
            write_bytes_field(1, self.key.as_bytes(), &mut out);
            write_bytes_field(2, self.value.as_bytes(), &mut out);
            out
        }

        pub fn decode(buf: &[u8]) -> Result<Self> {
            let mut h = Self::default();
            let mut pos = 0;
            while pos < buf.len() {
                let key = read_varint(buf, &mut pos)?;
                let field = key >> 3;
                let wt = key & 7;
                match (field, wt) {
                    (1, 2) => h.key = String::from_utf8(read_bytes(buf, &mut pos)?.to_vec())?,
                    (2, 2) => h.value = String::from_utf8(read_bytes(buf, &mut pos)?.to_vec())?,
                    _ => skip_field(wt, buf, &mut pos)?,
                }
            }
            Ok(h)
        }
    }

    impl Frame {
        pub fn encode_to_vec(&self) -> Vec<u8> {
            let mut out = Vec::new();
            if self.seq_id != 0 {
                write_varint(1 << 3, &mut out);
                write_varint(self.seq_id, &mut out);
            }
            if self.log_id != 0 {
                write_varint(2 << 3, &mut out);
                write_varint(self.log_id, &mut out);
            }
            if self.service != 0 {
                write_varint(3 << 3, &mut out);
                write_varint(self.service as i64 as u64, &mut out);
            }
            if self.method != 0 {
                write_varint(4 << 3, &mut out);
                write_varint(self.method as i64 as u64, &mut out);
            }
            for h in &self.headers {
                let hb = h.encode_to_vec();
                write_varint((5 << 3) | 2, &mut out);
                write_varint(hb.len() as u64, &mut out);
                out.extend_from_slice(&hb);
            }
            write_bytes_field(6, self.payload_encoding.as_bytes(), &mut out);
            write_bytes_field(7, self.payload_type.as_bytes(), &mut out);
            write_bytes_field(8, &self.payload, &mut out);
            write_bytes_field(9, self.log_id_new.as_bytes(), &mut out);
            out
        }

        pub fn decode(buf: &[u8]) -> Result<Self> {
            let mut f = Self::default();
            let mut pos = 0;
            while pos < buf.len() {
                let key = read_varint(buf, &mut pos)?;
                let field = key >> 3;
                let wt = key & 7;
                match (field, wt) {
                    (1, 0) => f.seq_id = read_varint(buf, &mut pos)?,
                    (2, 0) => f.log_id = read_varint(buf, &mut pos)?,
                    (3, 0) => f.service = read_varint(buf, &mut pos)? as i32,
                    (4, 0) => f.method = read_varint(buf, &mut pos)? as i32,
                    (5, 2) => f.headers.push(Header::decode(read_bytes(buf, &mut pos)?)?),
                    (6, 2) => {
                        f.payload_encoding =
                            String::from_utf8(read_bytes(buf, &mut pos)?.to_vec())?;
                    }
                    (7, 2) => {
                        f.payload_type = String::from_utf8(read_bytes(buf, &mut pos)?.to_vec())?;
                    }
                    (8, 2) => f.payload = read_bytes(buf, &mut pos)?.to_vec(),
                    (9, 2) => {
                        f.log_id_new = String::from_utf8(read_bytes(buf, &mut pos)?.to_vec())?;
                    }
                    _ => skip_field(wt, buf, &mut pos)?,
                }
            }
            Ok(f)
        }
    }
}

const FRAME_METHOD_CONTROL: i32 = 0;
const FRAME_METHOD_DATA: i32 = 1;

/// 持久化于 `~/.gcode/feishu.json` 的飞书双向管道配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuConfig {
    #[serde(default)]
    pub enabled: bool,
    /// `"feishu"` (`https://open.feishu.cn`) 或 `"lark"` (`https://open.larksuite.com`)
    #[serde(default = "default_domain")]
    pub domain: String,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub app_secret: String,
    #[serde(default)]
    pub default_workspace: String,
    /// 定时任务完成/失败时自动推送的目标 chat_id；留空时收到首条合法私聊消息后自动记住
    #[serde(default)]
    pub notify_chat_id: String,
    #[serde(default = "default_true")]
    pub notify_automations: bool,
    /// 可选安全白名单（飞书用户 open_id）；留空表示不限制
    #[serde(default)]
    pub allowed_open_ids: Vec<String>,
}

fn default_domain() -> String {
    "feishu".to_string()
}

fn default_true() -> bool {
    true
}

impl Default for FeishuConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            domain: default_domain(),
            app_id: String::new(),
            app_secret: String::new(),
            default_workspace: String::new(),
            notify_chat_id: String::new(),
            notify_automations: true,
            allowed_open_ids: Vec::new(),
        }
    }
}

impl FeishuConfig {
    pub fn api_base(&self) -> &'static str {
        if self.domain.eq_ignore_ascii_case("lark") {
            "https://open.larksuite.com"
        } else {
            "https://open.feishu.cn"
        }
    }
}

/// 返回给前端设置页的脱敏配置与运行态。
#[derive(Debug, Clone, Serialize)]
pub struct FeishuStatusDto {
    pub enabled: bool,
    pub domain: String,
    pub app_id: String,
    pub has_secret: bool,
    pub default_workspace: String,
    pub notify_chat_id: String,
    pub notify_automations: bool,
    pub allowed_open_ids: Vec<String>,
    pub connected: bool,
    pub status_text: String,
    pub last_error: Option<String>,
    pub last_event_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateFeishuReq {
    pub enabled: bool,
    #[serde(default = "default_domain")]
    pub domain: String,
    #[serde(default)]
    pub app_id: String,
    /// 为空字符串时保留原已保存的 app_secret（避免前端回传明文）
    #[serde(default)]
    pub app_secret: Option<String>,
    #[serde(default)]
    pub default_workspace: String,
    #[serde(default)]
    pub notify_chat_id: String,
    #[serde(default = "default_true")]
    pub notify_automations: bool,
    #[serde(default)]
    pub allowed_open_ids: Vec<String>,
}

#[derive(Debug, Clone)]
struct RuntimeStatus {
    connected: bool,
    status_text: String,
    last_error: Option<String>,
    last_event_at_ms: Option<u64>,
}

impl Default for RuntimeStatus {
    fn default() -> Self {
        Self {
            connected: false,
            status_text: "未启用".to_string(),
            last_error: None,
            last_event_at_ms: None,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedToken {
    token: String,
    expires_at: Instant,
}

#[derive(Debug, Clone)]
struct ChatBinding {
    workspace: PathBuf,
    session_id: String,
}

pub struct FeishuBridge {
    config: RwLock<FeishuConfig>,
    status: RwLock<RuntimeStatus>,
    client: reqwest::Client,
    token_cache: Mutex<Option<CachedToken>>,
    worker_cancel: Mutex<Option<CancellationToken>>,
    /// 每个飞书 chat_id 对应的 gcode 工作区与会话 ID
    chat_bindings: Mutex<HashMap<String, ChatBinding>>,
    /// 消息去重队列（防止飞书断线重连后重复投递同一条消息）
    seen_ids: Mutex<(VecDeque<String>, HashSet<String>)>,
}

impl FeishuBridge {
    pub fn new() -> Arc<Self> {
        let cfg = load_feishu_config();
        let initial_status = if cfg.enabled {
            RuntimeStatus {
                connected: false,
                status_text: "等待启动…".to_string(),
                last_error: None,
                last_event_at_ms: None,
            }
        } else {
            RuntimeStatus::default()
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_default();
        Arc::new(Self {
            config: RwLock::new(cfg),
            status: RwLock::new(initial_status),
            client,
            token_cache: Mutex::new(None),
            worker_cancel: Mutex::new(None),
            chat_bindings: Mutex::new(HashMap::new()),
            seen_ids: Mutex::new((VecDeque::new(), HashSet::new())),
        })
    }

    pub async fn status_dto(&self) -> FeishuStatusDto {
        let cfg = self.config.read().await.clone();
        let st = self.status.read().await.clone();
        FeishuStatusDto {
            enabled: cfg.enabled,
            domain: cfg.domain,
            app_id: cfg.app_id,
            has_secret: !cfg.app_secret.trim().is_empty(),
            default_workspace: cfg.default_workspace,
            notify_chat_id: cfg.notify_chat_id,
            notify_automations: cfg.notify_automations,
            allowed_open_ids: cfg.allowed_open_ids,
            connected: st.connected,
            status_text: st.status_text,
            last_error: st.last_error,
            last_event_at_ms: st.last_event_at_ms,
        }
    }

    /// 如果配置中已启用，则在服务启动时自动拉起后台长连接循环。
    pub(crate) async fn start_if_enabled(self: &Arc<Self>, state: Arc<ServerState>) {
        let enabled = self.config.read().await.enabled;
        if enabled {
            self.restart_worker(state).await;
        }
    }

    pub(crate) async fn update_config(
        self: &Arc<Self>,
        req: UpdateFeishuReq,
        state: Arc<ServerState>,
    ) -> Result<FeishuStatusDto> {
        let mut next = self.config.read().await.clone();
        next.enabled = req.enabled;
        next.domain = if req.domain.eq_ignore_ascii_case("lark") {
            "lark".to_string()
        } else {
            "feishu".to_string()
        };
        next.app_id = req.app_id.trim().to_string();
        if let Some(secret) = req.app_secret
            && !secret.trim().is_empty()
        {
            next.app_secret = secret.trim().to_string();
        }
        next.default_workspace = req.default_workspace.trim().to_string();
        next.notify_chat_id = req.notify_chat_id.trim().to_string();
        next.notify_automations = req.notify_automations;
        next.allowed_open_ids = req
            .allowed_open_ids
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        save_feishu_config(&next)?;
        *self.config.write().await = next.clone();
        *self.token_cache.lock().await = None;

        if next.enabled {
            self.restart_worker(state).await;
        } else {
            self.stop_worker().await;
            *self.status.write().await = RuntimeStatus::default();
        }
        Ok(self.status_dto().await)
    }

    /// 测试凭据有效性；若配置了 `notify_chat_id` 则顺便发一条测试消息。
    pub async fn test_connection(&self) -> Result<String> {
        let cfg = self.config.read().await.clone();
        if cfg.app_id.is_empty() || cfg.app_secret.is_empty() {
            bail!("请先填写 App ID 和 App Secret");
        }
        let token = self.get_tenant_access_token(&cfg).await?;
        if !cfg.notify_chat_id.trim().is_empty() {
            self.send_text_message(
                &cfg,
                &token,
                cfg.notify_chat_id.trim(),
                "gcode 飞书双向管道测试成功！你可以在这里直接发消息给我执行任务。",
            )
            .await?;
            Ok(format!(
                "凭据校验成功，已向 {} 发送测试消息",
                cfg.notify_chat_id.trim()
            ))
        } else {
            Ok(
                "凭据校验成功（未填写推送 chat_id，启用后在飞书给机器人发第一条消息会自动记住）"
                    .to_string(),
            )
        }
    }

    /// 定时任务完成/失败时自动推送飞书摘要（静默容错，不影响主流程）。
    pub async fn notify_automation_finished(&self, task_name: &str, ok: bool, detail: &str) {
        let cfg = self.config.read().await.clone();
        if !cfg.enabled || !cfg.notify_automations || cfg.notify_chat_id.trim().is_empty() {
            return;
        }
        let Ok(token) = self.get_tenant_access_token(&cfg).await else {
            return;
        };
        let status_label = if ok {
            "✅ 执行完成"
        } else {
            "❌ 执行失败"
        };
        let preview: String = detail.chars().take(1800).collect();
        let msg = format!("[gcode 定时任务] {task_name} · {status_label}\n\n{preview}");
        let _ = self
            .send_text_message(&cfg, &token, cfg.notify_chat_id.trim(), &msg)
            .await;
    }

    async fn stop_worker(&self) {
        if let Some(cancel) = self.worker_cancel.lock().await.take() {
            cancel.cancel();
        }
    }

    async fn restart_worker(self: &Arc<Self>, state: Arc<ServerState>) {
        self.stop_worker().await;
        let cancel = CancellationToken::new();
        *self.worker_cancel.lock().await = Some(cancel.clone());
        let bridge = Arc::clone(self);
        tokio::spawn(async move {
            bridge.run_ws_loop(state, cancel).await;
        });
    }

    async fn set_status(&self, connected: bool, text: impl Into<String>, err: Option<String>) {
        let mut st = self.status.write().await;
        st.connected = connected;
        st.status_text = text.into();
        st.last_error = err;
    }

    async fn run_ws_loop(self: Arc<Self>, state: Arc<ServerState>, cancel: CancellationToken) {
        let mut backoff_secs = 2u64;
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let cfg = self.config.read().await.clone();
            if !cfg.enabled {
                self.set_status(false, "未启用", None).await;
                break;
            }
            if cfg.app_id.is_empty() || cfg.app_secret.is_empty() {
                self.set_status(
                    false,
                    "缺少 App ID / App Secret",
                    Some("请先填写飞书应用凭据".into()),
                )
                .await;
                break;
            }

            self.set_status(false, "正在获取飞书长连接地址…", None)
                .await;
            let ep = match self.fetch_ws_endpoint(&cfg).await {
                Ok(e) => e,
                Err(err) => {
                    self.set_status(
                        false,
                        format!("获取长连接失败，{backoff_secs}s 后重试"),
                        Some(format!("{err:#}")),
                    )
                    .await;
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    }
                    backoff_secs = (backoff_secs * 2).min(60);
                    continue;
                }
            };

            self.set_status(false, "正在建立 WebSocket 长连接…", None)
                .await;
            let tls_connector = build_ws_tls_connector();
            let conn = tokio::select! {
                _ = cancel.cancelled() => break,
                res = tokio_tungstenite::connect_async_tls_with_config(
                    &ep.url,
                    None,
                    false,
                    Some(tls_connector),
                ) => res,
            };
            let (ws_stream, _) = match conn {
                Ok(pair) => pair,
                Err(err) => {
                    self.set_status(
                        false,
                        format!("长连接断开，{backoff_secs}s 后重试"),
                        Some(err.to_string()),
                    )
                    .await;
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    }
                    backoff_secs = (backoff_secs * 2).min(60);
                    continue;
                }
            };

            backoff_secs = 2;
            self.set_status(true, "已连接（飞书长连接在线）", None)
                .await;
            broadcast_global_status(&state.broadcast_tx, "飞书双向管道已连接".to_string());

            let (mut write, mut read) = ws_stream.split();
            let mut ping_interval =
                tokio::time::interval(Duration::from_secs(ep.ping_interval_secs));
            ping_interval.tick().await;
            let mut ping_seq: u64 = 1;

            loop {
                tokio::select! {
                    _ = cancel.cancelled() => {
                        let _ = write.close().await;
                        return;
                    }
                    _ = ping_interval.tick() => {
                        let ping = pbbp2::Frame {
                            seq_id: ping_seq,
                            log_id: ping_seq,
                            service: ep.service_id,
                            method: FRAME_METHOD_CONTROL,
                            headers: vec![pbbp2::Header {
                                key: "type".to_string(),
                                value: "ping".to_string(),
                            }],
                            payload_encoding: String::new(),
                            payload_type: String::new(),
                            payload: Vec::new(),
                            log_id_new: String::new(),
                        };
                        ping_seq += 1;
                        if write.send(WsMessage::Binary(ping.encode_to_vec().into())).await.is_err() {
                            break;
                        }
                    }
                    incoming = read.next() => {
                        let Some(msg_res) = incoming else {
                            break;
                        };
                        let Ok(msg) = msg_res else {
                            break;
                        };
                        match msg {
                            WsMessage::Binary(bin) => {
                                if let Ok(frame) = pbbp2::Frame::decode(bin.as_ref())
                                    && let Some(ack) = self.handle_pbbp2_frame(&state, frame).await
                                    && write
                                        .send(WsMessage::Binary(ack.encode_to_vec().into()))
                                        .await
                                        .is_err()
                                {
                                    break;
                                }
                            }
                            WsMessage::Ping(data) => {
                                let _ = write.send(WsMessage::Pong(data)).await;
                            }
                            WsMessage::Close(_) => break,
                            _ => {}
                        }
                    }
                }
            }

            if cancel.is_cancelled() {
                break;
            }
            self.set_status(false, "连接已断开，准备重连…", None).await;
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
            }
            backoff_secs = (backoff_secs * 2).min(60);
        }
    }

    async fn handle_pbbp2_frame(
        self: &Arc<Self>,
        state: &Arc<ServerState>,
        frame: pbbp2::Frame,
    ) -> Option<pbbp2::Frame> {
        let msg_type = header_value(&frame.headers, "type").unwrap_or("");
        if frame.method == FRAME_METHOD_CONTROL {
            // pong / 心跳回包无需回复
            return None;
        }
        if frame.method != FRAME_METHOD_DATA {
            return None;
        }

        // 立刻构造 200 ACK，避免飞书 3 秒超时重投
        let ack = build_ack_frame(&frame, 200);

        if msg_type == "event"
            && !frame.payload.is_empty()
            && let Ok(text) = String::from_utf8(frame.payload.clone())
        {
            let bridge = Arc::clone(self);
            let st = Arc::clone(state);
            tokio::spawn(async move {
                bridge.handle_event_json(st, &text).await;
            });
        }
        Some(ack)
    }

    async fn handle_event_json(self: Arc<Self>, state: Arc<ServerState>, raw_json: &str) {
        let Some(inbound) = parse_feishu_text_message(raw_json) else {
            return;
        };

        // 1. 消息去重
        if !self.mark_seen(&inbound.message_id).await {
            return;
        }

        // 2. 更新最近事件时间
        self.status.write().await.last_event_at_ms = Some(gcode_tools::automation::now_ms());

        // 3. 白名单校验
        let cfg = self.config.read().await.clone();
        if !cfg.allowed_open_ids.is_empty()
            && !cfg
                .allowed_open_ids
                .iter()
                .any(|id| id == &inbound.sender_open_id)
        {
            return;
        }

        // 4. 若未配置 notify_chat_id，首次收到合法消息时自动记住（用于定时日报推送）
        if cfg.notify_chat_id.trim().is_empty() {
            let mut next = self.config.write().await;
            if next.notify_chat_id.trim().is_empty() {
                next.notify_chat_id = inbound.chat_id.clone();
                let _ = save_feishu_config(&next);
            }
        }

        let cfg = self.config.read().await.clone();
        let Ok(token) = self.get_tenant_access_token(&cfg).await else {
            return;
        };

        let text = inbound.text.trim();
        if text.is_empty() {
            return;
        }

        // 5. 内置飞书快捷命令
        if text == "/help" {
            let help = "gcode 飞书管道可用命令：\n• 直接发消息：向当前绑定的 gcode 会话下发任务\n• /new：开启新会话\n• /ws <目录路径>：切换绑定工作区\n• /status：查看当前工作区与会话状态";
            let _ = self
                .send_text_message(&cfg, &token, &inbound.chat_id, help)
                .await;
            return;
        }

        if text == "/new" {
            let mut map = self.chat_bindings.lock().await;
            let ws = map
                .get(&inbound.chat_id)
                .map(|b| b.workspace.clone())
                .unwrap_or_else(|| resolve_default_workspace(&cfg, &state));
            let sid = new_feishu_session_id();
            map.insert(
                inbound.chat_id.clone(),
                ChatBinding {
                    workspace: ws.clone(),
                    session_id: sid.clone(),
                },
            );
            let _ = self
                .send_text_message(
                    &cfg,
                    &token,
                    &inbound.chat_id,
                    &format!("已开启新会话（工作区：{}）", ws.display()),
                )
                .await;
            return;
        }

        if let Some(rest) = text.strip_prefix("/ws ") {
            let target = clean_canonical_path(Path::new(rest.trim().trim_matches('"')));
            if !target.is_dir() {
                let _ = self
                    .send_text_message(
                        &cfg,
                        &token,
                        &inbound.chat_id,
                        &format!("目录不存在：{}", target.display()),
                    )
                    .await;
                return;
            }
            let sid = new_feishu_session_id();
            self.chat_bindings.lock().await.insert(
                inbound.chat_id.clone(),
                ChatBinding {
                    workspace: target.clone(),
                    session_id: sid,
                },
            );
            let _ = self
                .send_text_message(
                    &cfg,
                    &token,
                    &inbound.chat_id,
                    &format!("已切换工作区到：{}", target.display()),
                )
                .await;
            return;
        }

        if text == "/status" {
            let binding = self
                .get_or_init_binding(&inbound.chat_id, &cfg, &state)
                .await;
            let _ = self
                .send_text_message(
                    &cfg,
                    &token,
                    &inbound.chat_id,
                    &format!(
                        "当前绑定工作区：{}\n会话 ID：{}\n你的 open_id：{}",
                        binding.workspace.display(),
                        binding.session_id,
                        inbound.sender_open_id
                    ),
                )
                .await;
            return;
        }

        // 6. 普通任务：路由到对应 SessionActor 执行并回传最终回复
        let binding = self
            .get_or_init_binding(&inbound.chat_id, &cfg, &state)
            .await;
        if !is_no_project_path(&binding.workspace) {
            register_known_workspace(&binding.workspace);
        }

        // 写会话标题，方便桌面端侧边栏识别
        let mut meta = load_session_meta(&binding.workspace);
        meta.entry(binding.session_id.clone())
            .or_insert_with(|| SessionMetaEntry {
                title: Some(format!(
                    "[飞书] {}",
                    text.chars().take(24).collect::<String>()
                )),
                pinned: false,
            });
        save_session_meta(&binding.workspace, &meta);

        let mode = automation_permission(&binding.workspace, gcode_core::is_project_trusted)
            .unwrap_or(gcode_core::PermissionMode::Auto);

        let actor = match get_or_create_actor(
            &state,
            &binding.workspace,
            &binding.session_id,
            None,
            Some(mode),
        )
        .await
        {
            Ok(a) => a,
            Err(err) => {
                let _ = self
                    .send_text_message(
                        &cfg,
                        &token,
                        &inbound.chat_id,
                        &format!("创建 gcode 会话失败：{err:#}"),
                    )
                    .await;
                return;
            }
        };

        let _ = self
            .send_text_message(&cfg, &token, &inbound.chat_id, "收到，正在处理…")
            .await;

        let cancel = CancellationToken::new();
        let (done_tx, done_rx) = oneshot::channel();
        let prompt_owned = text.to_string();
        let _ = actor
            .enqueue(cancel.clone(), false, |turn| {
                *turn += 1;
                SessionTask::Prompt {
                    turn_id: *turn,
                    prompt: prompt_owned.clone(),
                    images: Vec::new(),
                    cancel: cancel.clone(),
                    done_tx: Some(done_tx),
                }
            })
            .await;

        let timeout = tokio::time::sleep(Duration::from_secs(10 * 60));
        tokio::pin!(timeout);
        tokio::pin!(done_rx);

        let reply_text = tokio::select! {
            res = &mut done_rx => match res {
                Ok(Ok(Some(summary))) if !summary.trim().is_empty() => summary,
                Ok(Ok(_)) => "任务已执行完成（无文本输出）。".to_string(),
                Ok(Err(err)) => format!("执行失败：{err}"),
                Err(_) => "会话执行通道意外关闭。".to_string(),
            },
            _ = &mut timeout => {
                cancel.cancel();
                "任务执行超过 10 分钟，已自动中止。".to_string()
            }
        };

        if let Ok(fresh_token) = self.get_tenant_access_token(&cfg).await {
            let _ = self
                .send_text_message(&cfg, &fresh_token, &inbound.chat_id, &reply_text)
                .await;
        }
    }

    async fn get_or_init_binding(
        &self,
        chat_id: &str,
        cfg: &FeishuConfig,
        state: &ServerState,
    ) -> ChatBinding {
        let mut map = self.chat_bindings.lock().await;
        if let Some(existing) = map.get(chat_id) {
            return existing.clone();
        }
        let ws = resolve_default_workspace(cfg, state);
        let binding = ChatBinding {
            workspace: ws,
            session_id: new_feishu_session_id(),
        };
        map.insert(chat_id.to_string(), binding.clone());
        binding
    }

    async fn mark_seen(&self, id: &str) -> bool {
        if id.is_empty() {
            return true;
        }
        let mut guard = self.seen_ids.lock().await;
        if guard.1.contains(id) {
            return false;
        }
        guard.0.push_back(id.to_string());
        guard.1.insert(id.to_string());
        while guard.0.len() > 512 {
            if let Some(old) = guard.0.pop_front() {
                guard.1.remove(&old);
            }
        }
        true
    }

    async fn get_tenant_access_token(&self, cfg: &FeishuConfig) -> Result<String> {
        {
            let guard = self.token_cache.lock().await;
            if let Some(cached) = guard.as_ref()
                && Instant::now() < cached.expires_at
            {
                return Ok(cached.token.clone());
            }
        }
        let url = format!(
            "{}/open-apis/auth/v3/tenant_access_token/internal",
            cfg.api_base()
        );
        let resp = self
            .client
            .post(&url)
            .json(&json!({
                "app_id": cfg.app_id,
                "app_secret": cfg.app_secret,
            }))
            .send()
            .await
            .context("请求飞书 tenant_access_token 失败")?;
        let val: Value = resp.json().await.context("解析飞书 token 响应失败")?;
        let code = val.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let msg = val.get("msg").and_then(Value::as_str).unwrap_or("unknown");
            bail!("飞书认证失败 (code={code}): {msg}");
        }
        let token = val
            .get("tenant_access_token")
            .and_then(Value::as_str)
            .context("响应缺少 tenant_access_token")?
            .to_string();
        let expire = val.get("expire").and_then(Value::as_u64).unwrap_or(7200);
        let ttl = expire.saturating_sub(300).max(60);
        *self.token_cache.lock().await = Some(CachedToken {
            token: token.clone(),
            expires_at: Instant::now() + Duration::from_secs(ttl),
        });
        Ok(token)
    }

    async fn fetch_ws_endpoint(&self, cfg: &FeishuConfig) -> Result<WsEndpointInfo> {
        let url = format!("{}/callback/ws/endpoint", cfg.api_base());
        let resp = self
            .client
            .post(&url)
            .header("locale", "zh")
            .json(&json!({
                "AppID": cfg.app_id,
                "AppSecret": cfg.app_secret,
            }))
            .send()
            .await
            .context("请求飞书长连接入口失败")?;
        let val: Value = resp.json().await.context("解析飞书长连接响应失败")?;
        let code = val.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let msg = val.get("msg").and_then(Value::as_str).unwrap_or("unknown");
            bail!("获取飞书长连接失败 (code={code}): {msg}");
        }
        let data = val.get("data").context("响应缺少 data")?;
        let ws_url = data
            .get("URL")
            .and_then(Value::as_str)
            .context("响应缺少 URL")?
            .to_string();
        let ping_interval = data
            .get("ClientConfig")
            .and_then(|c| c.get("PingInterval"))
            .and_then(Value::as_u64)
            .unwrap_or(120)
            .clamp(15, 300);
        let service_id = extract_query_i32(&ws_url, "service_id").unwrap_or(0);
        Ok(WsEndpointInfo {
            url: ws_url,
            ping_interval_secs: ping_interval,
            service_id,
        })
    }

    async fn send_text_message(
        &self,
        cfg: &FeishuConfig,
        token: &str,
        chat_id: &str,
        text: &str,
    ) -> Result<()> {
        let url = format!(
            "{}/open-apis/im/v1/messages?receive_id_type=chat_id",
            cfg.api_base()
        );
        for chunk in split_feishu_chunks(text, 3500) {
            let content = serde_json::to_string(&json!({ "text": chunk }))?;
            let resp = self
                .client
                .post(&url)
                .bearer_auth(token)
                .json(&json!({
                    "receive_id": chat_id,
                    "msg_type": "text",
                    "content": content,
                }))
                .send()
                .await
                .context("发送飞书消息失败")?;
            let val: Value = resp.json().await.unwrap_or_default();
            let code = val.get("code").and_then(Value::as_i64).unwrap_or(-1);
            if code != 0 {
                let msg = val.get("msg").and_then(Value::as_str).unwrap_or("unknown");
                bail!("飞书发消息失败 (code={code}): {msg}");
            }
        }
        Ok(())
    }
}

struct WsEndpointInfo {
    url: String,
    ping_interval_secs: u64,
    service_id: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InboundFeishuMessage {
    message_id: String,
    chat_id: String,
    sender_open_id: String,
    text: String,
}

fn build_ws_tls_connector() -> tokio_tungstenite::Connector {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("valid TLS protocol versions")
    .with_root_certificates(root_store)
    .with_no_client_auth();
    tokio_tungstenite::Connector::Rustls(Arc::new(cfg))
}

fn feishu_config_path() -> Option<PathBuf> {
    gcode_protocol::gcode_home_dir().map(|h| h.join("feishu.json"))
}

pub fn load_feishu_config() -> FeishuConfig {
    let Some(path) = feishu_config_path() else {
        return FeishuConfig::default();
    };
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn save_feishu_config(cfg: &FeishuConfig) -> Result<()> {
    let path = feishu_config_path().context("无法确定 ~/.gcode 目录")?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(cfg)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, body)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

fn resolve_default_workspace(cfg: &FeishuConfig, state: &ServerState) -> PathBuf {
    if !cfg.default_workspace.trim().is_empty() {
        let p = clean_canonical_path(Path::new(cfg.default_workspace.trim()));
        if p.is_dir() {
            return p;
        }
    }
    if let Ok(av) = state.active_view.try_read() {
        return av.workspace.clone();
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn new_feishu_session_id() -> String {
    let now = chrono::Utc::now();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    format!("feishu_{}_{}", now.format("%Y%m%d_%H%M%S"), &suffix[..8])
}

fn header_value<'a>(headers: &'a [pbbp2::Header], key: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case(key))
        .map(|h| h.value.as_str())
}

fn build_ack_frame(req: &pbbp2::Frame, status_code: i32) -> pbbp2::Frame {
    let mut headers = req.headers.clone();
    headers.push(pbbp2::Header {
        key: "biz_rt".to_string(),
        value: "1".to_string(),
    });
    let payload = serde_json::to_vec(&json!({ "code": status_code })).unwrap_or_default();
    pbbp2::Frame {
        seq_id: req.seq_id,
        log_id: req.log_id,
        service: req.service,
        method: req.method,
        headers,
        payload_encoding: req.payload_encoding.clone(),
        payload_type: req.payload_type.clone(),
        payload,
        log_id_new: req.log_id_new.clone(),
    }
}

fn extract_query_i32(url: &str, key: &str) -> Option<i32> {
    let q = url.split_once('?')?.1;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return v.parse::<i32>().ok();
        }
    }
    None
}

fn parse_feishu_text_message(raw_json: &str) -> Option<InboundFeishuMessage> {
    let val: Value = serde_json::from_str(raw_json).ok()?;
    let event_type = val
        .get("header")
        .and_then(|h| h.get("event_type"))
        .and_then(Value::as_str)?;
    if event_type != "im.message.receive_v1" {
        return None;
    }
    let event = val.get("event")?;
    let sender_type = event
        .get("sender")
        .and_then(|s| s.get("sender_type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if sender_type == "app" {
        // 忽略机器人自己发出的消息，防止回环
        return None;
    }
    let sender_open_id = event
        .get("sender")
        .and_then(|s| s.get("sender_id"))
        .and_then(|id| id.get("open_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let message = event.get("message")?;
    let message_type = message
        .get("message_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    if message_type != "text" {
        return None;
    }
    let message_id = message
        .get("message_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let chat_id = message.get("chat_id").and_then(Value::as_str)?.to_string();
    let content_raw = message.get("content").and_then(Value::as_str)?;
    let content_json: Value = serde_json::from_str(content_raw).ok()?;
    let mut text = content_json
        .get("text")
        .and_then(Value::as_str)?
        .to_string();

    // 去除群聊里飞书自动插入的 `@_user_1` 占位符
    if let Some(mentions) = message.get("mentions").and_then(Value::as_array) {
        for m in mentions {
            if let Some(key) = m.get("key").and_then(Value::as_str) {
                text = text.replace(key, "");
            }
        }
    }
    let text = text.trim().to_string();
    if text.is_empty() {
        return None;
    }

    Some(InboundFeishuMessage {
        message_id,
        chat_id,
        sender_open_id,
        text,
    })
}

fn split_feishu_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let total = text.chars().count();
    if total <= max_chars {
        return vec![text.to_string()];
    }
    let mut chunks = Vec::new();
    let mut cur = String::new();
    let mut cur_len = 0usize;
    for line in text.split_inclusive('\n') {
        let line_len = line.chars().count();
        if cur_len + line_len > max_chars && !cur.is_empty() {
            chunks.push(std::mem::take(&mut cur));
            cur_len = 0;
        }
        if line_len > max_chars {
            for ch in line.chars() {
                cur.push(ch);
                cur_len += 1;
                if cur_len >= max_chars {
                    chunks.push(std::mem::take(&mut cur));
                    cur_len = 0;
                }
            }
        } else {
            cur.push_str(line);
            cur_len += line_len;
        }
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbbp2_frame_roundtrip_and_ack() {
        let frame = pbbp2::Frame {
            seq_id: 42,
            log_id: 1001,
            service: 7,
            method: FRAME_METHOD_DATA,
            headers: vec![pbbp2::Header {
                key: "type".into(),
                value: "event".into(),
            }],
            payload_encoding: "json".into(),
            payload_type: "event".into(),
            payload: br#"{"hello":"world"}"#.to_vec(),
            log_id_new: "log-xyz".into(),
        };
        let bytes = frame.encode_to_vec();
        let decoded = pbbp2::Frame::decode(bytes.as_slice()).expect("decode pbbp2");
        assert_eq!(decoded, frame);
        let ack = build_ack_frame(&decoded, 200);
        assert_eq!(ack.seq_id, 42);
        assert_eq!(header_value(&ack.headers, "biz_rt"), Some("1"));
        assert_eq!(String::from_utf8(ack.payload).unwrap(), r#"{"code":200}"#);
    }

    #[test]
    fn parses_im_message_and_strips_mentions() {
        let raw = r#"{
            "header": { "event_type": "im.message.receive_v1" },
            "event": {
                "sender": { "sender_type": "user", "sender_id": { "open_id": "ou_123" } },
                "message": {
                    "message_id": "om_abc",
                    "chat_id": "oc_xyz",
                    "message_type": "text",
                    "content": "{\"text\":\"@_user_1 帮我跑今日日报\"}",
                    "mentions": [{ "key": "@_user_1", "name": "gcode" }]
                }
            }
        }"#;
        let msg = parse_feishu_text_message(raw).expect("parsed message");
        assert_eq!(msg.message_id, "om_abc");
        assert_eq!(msg.chat_id, "oc_xyz");
        assert_eq!(msg.sender_open_id, "ou_123");
        assert_eq!(msg.text, "帮我跑今日日报");
    }

    #[test]
    fn splits_long_feishu_text_safely() {
        let long = "a\n".repeat(2500);
        let chunks = split_feishu_chunks(&long, 1000);
        assert!(chunks.len() >= 5);
        assert!(chunks.iter().all(|c| c.chars().count() <= 1000));
        assert_eq!(chunks.concat(), long);
    }
}
