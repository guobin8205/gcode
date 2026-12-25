use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use clap::{Parser, Subcommand, ValueEnum};
use futures::StreamExt;
use gcode_core::{
    AgentRuntime, ApprovalHandler, ChannelApprovalHandler, ChannelQuestionHandler, EventStore,
    PermissionMode, QuestionHandler, build_default_system_prompt,
};
use gcode_models::{
    ApiProtocol, ModelProfile, ProviderConfig, build_provider, infer_model_family,
    load_gcode_config, resolve_profile,
};
use gcode_protocol::EventKind;
use gcode_tools::default_core_registry;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ProtocolArg {
    Openai,
    Responses,
    Anthropic,
    Gemini,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// 启动常驻无头服务端（HTTP + WebSocket + 定时任务 + 飞书长连接 + 多 Agent 编排）
    Serve {
        /// 监听端口（默认 18420）
        #[arg(long, default_value_t = 18420)]
        port: u16,
        /// 访问令牌（不传则优先读取环境变量 GCODE_SERVER_TOKEN，否则自动生成随机令牌并打印）
        #[arg(long)]
        token: Option<String>,
    },
    /// 查看所有已配置模型提供商与外援 CLI（agy / codex）的剩余额度
    Quota {
        /// 以 JSON 格式输出
        #[arg(long)]
        json: bool,
    },
    /// 检查 GitHub Releases 新版本（Windows 桌面端支持应用内一键热升级）
    Update {
        /// 以 JSON 格式输出
        #[arg(long)]
        json: bool,
    },
    /// 查看当前工作区的多 Agent 编排任务单（Run）与子 Worker 进度
    Runs {
        /// 以 JSON 格式输出
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Parser)]
#[command(
    name = "gcode",
    about = "gcode 无头/终端客户端（与 gcode-desktop 共享同一套 gcode-server 能力内核）"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// 读取 ~/.claude/settings_<profile>.json 或 config.toml 中的模型配置（如 deepseek、zhipu、kimi、gemini）
    #[arg(short, long)]
    profile: Option<String>,

    /// 模型标识（未指定 --profile 且在 TUI 模式下生效）
    #[arg(short, long, default_value = "deepseek-reasoner")]
    model: String,

    /// 自定义 API Base URL（未指定 --profile 时生效）
    #[arg(long)]
    base_url: Option<String>,

    /// API Key（也可通过环境变量 GCODE_API_KEY / DEEPSEEK_API_KEY 提供）
    #[arg(long)]
    api_key: Option<String>,

    /// 接口协议类型（openai / responses / anthropic / gemini）
    #[arg(long, value_enum, default_value = "openai")]
    protocol: ProtocolArg,

    /// 工作区根目录
    #[arg(short, long, default_value = ".")]
    workspace: PathBuf,

    /// 明确信任此工作区的项目级 Hooks、MCP 和验证命令
    #[arg(long, conflicts_with = "revoke_project_trust")]
    trust_project: bool,

    /// 撤销此工作区的项目级执行信任
    #[arg(long)]
    revoke_project_trust: bool,

    /// 自动放行所有工具调用（YOLO 模式）
    #[arg(long)]
    yolo: bool,

    /// 自动恢复当前工作区最近一次会话
    #[arg(short = 'c', long = "continue")]
    continue_latest: bool,

    /// 按会话 ID 恢复历史会话（对应 .gcode/sessions/<id>.jsonl）
    #[arg(short = 'r', long)]
    resume: Option<String>,

    /// 无头执行模式（基于内嵌 gcode-server，完整支持 /orchestrate 主控与并行 Worker、技能、MCP）
    #[arg(long)]
    prompt: Option<String>,

    /// 无头模式下以 NDJSON 事件流格式输出到 stdout
    #[arg(long)]
    json: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let _diagnostics = gcode_core::init_diagnostics();
    let workspace = clean_canonical_path(&cli.workspace);

    if cli.trust_project || cli.revoke_project_trust {
        gcode_core::set_project_trusted(&workspace, cli.trust_project)?;
        if cli.prompt.is_none() && cli.command.is_none() {
            println!(
                "{} {}",
                if cli.trust_project {
                    "已信任"
                } else {
                    "已撤销信任"
                },
                workspace.display()
            );
            return Ok(());
        }
    }

    // 1. 统一服务端能力子命令（与 gcode-desktop 100% 同源）
    if let Some(cmd) = cli.command {
        return match cmd {
            Commands::Serve { port, token } => {
                run_serve_command(workspace, cli.profile, port, token).await
            }
            Commands::Quota { json } => run_quota_command(&workspace, json).await,
            Commands::Update { json } => run_update_command(json).await,
            Commands::Runs { json } => run_runs_command(&workspace, json),
        };
    }

    // 2. 无头单次/编排执行模式：内嵌 gcode-server（与 gcode-desktop 共享同一套能力内核）
    if let Some(prompt) = cli.prompt {
        return run_headless_via_server(
            workspace,
            cli.profile,
            cli.yolo,
            cli.continue_latest,
            cli.resume,
            prompt,
            cli.json,
        )
        .await;
    }

    // 3. 交互式终端 TUI 模式
    run_interactive_tui(cli, workspace).await
}

async fn run_serve_command(
    workspace: PathBuf,
    profile: Option<String>,
    port: u16,
    token_arg: Option<String>,
) -> Result<()> {
    let token = token_arg
        .or_else(|| std::env::var("GCODE_SERVER_TOKEN").ok())
        .filter(|t| t.len() >= 32)
        .unwrap_or_else(gcode_server::new_token);
    let bind: SocketAddr = format!("127.0.0.1:{port}").parse()?;
    let (addr, handle) =
        gcode_server::start_server(workspace, profile, bind, token.clone()).await?;
    println!("gcode-server listening on http://{addr}");
    println!("access token: {token}");
    handle.await?;
    Ok(())
}

async fn run_quota_command(workspace: &Path, as_json: bool) -> Result<()> {
    let cache = gcode_server::quota::QuotaCache::new();
    let items = cache.get_or_refresh(workspace, true).await;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }
    if items.is_empty() {
        println!("未检测到可查询额度的模型提供商或外援 CLI。");
        return Ok(());
    }
    for item in items {
        println!(
            "- {:<14} [{:<11}] {:<6} {}  ({})",
            item.profile, item.provider_kind, item.level, item.label, item.detail
        );
    }
    Ok(())
}

async fn run_update_command(as_json: bool) -> Result<()> {
    let info = gcode_server::updater::check_for_updates().await;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&info)?);
        return Ok(());
    }
    println!("当前版本: v{}", info.current_version);
    if let Some(err) = &info.error {
        println!("检查结果: {err}");
        println!("Releases: {}", info.release_url);
        return Ok(());
    }
    if let Some(latest) = &info.latest_version {
        println!("最新版本: v{latest}");
    }
    if info.has_update {
        println!("发现新版本！下载地址: {}", info.release_url);
        if let Some(notes) = &info.release_notes {
            println!("\n更新说明:\n{}", notes.trim());
        }
    } else {
        println!("当前已是最新版本。");
    }
    Ok(())
}

fn run_runs_command(workspace: &Path, as_json: bool) -> Result<()> {
    let (tx, _) = tokio::sync::broadcast::channel(16);
    let mgr = gcode_server::orchestration::OrchestratorManager::new(tx);
    let runs = mgr.list_runs(workspace);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&runs)?);
        return Ok(());
    }
    if runs.is_empty() {
        println!("当前工作区暂无编排任务单。可使用 `gcode -p \"/orchestrate <需求>\"` 启动。");
        return Ok(());
    }
    for run in runs {
        println!("\nRun: {}  目标: {}", run.run_id, run.goal);
        for t in run.tasks {
            let branch = t.branch.as_deref().unwrap_or("-");
            println!(
                "  - {:<6} [{:<5}] {:<12?} Turn {:<2} branch={}  {}",
                t.id,
                t.backend.label(),
                t.status,
                t.turns,
                branch,
                t.title
            );
        }
    }
    Ok(())
}

/// 无头执行模式：内嵌启动 `gcode-server`，与 `gcode-desktop` 共享 100% 同一套能力链路
/// （完整支持 `/orchestrate`、`agy`/`codex` 主控、并行 worktree Worker、自动等待子任务闭环）。
async fn run_headless_via_server(
    workspace: PathBuf,
    profile: Option<String>,
    yolo: bool,
    continue_latest: bool,
    resume: Option<String>,
    prompt: String,
    json_mode: bool,
) -> Result<()> {
    let token = gcode_server::new_token();
    let bind: SocketAddr = "127.0.0.1:0".parse()?;
    let (addr, server_handle) =
        gcode_server::start_server(workspace.clone(), profile, bind, token.clone()).await?;
    let base_url = format!("http://{addr}");
    let auth_header = format!("Bearer {token}");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;

    // 1. 按需切换权限模式（YOLO）或创建/恢复目标会话
    if yolo {
        let _ = client
            .post(format!("{base_url}/api/settings/mode"))
            .header("Authorization", &auth_header)
            .json(&serde_json::json!({ "mode": "yolo" }))
            .send()
            .await;
    }

    let active_sid = if let Some(sid) = resume {
        let resp = client
            .post(format!("{base_url}/api/sessions/open"))
            .header("Authorization", &auth_header)
            .json(&serde_json::json!({
                "workspace": workspace.display().to_string(),
                "session_id": sid,
            }))
            .send()
            .await?;
        if !resp.status().is_success() {
            anyhow::bail!("恢复会话失败: {}", resp.text().await.unwrap_or_default());
        }
        sid
    } else if !continue_latest {
        let resp: Value = client
            .post(format!("{base_url}/api/sessions/new"))
            .header("Authorization", &auth_header)
            .json(&serde_json::json!({}))
            .send()
            .await?
            .json()
            .await?;
        resp.get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    } else {
        let resp: Value = client
            .get(format!("{base_url}/api/state"))
            .header("Authorization", &auth_header)
            .send()
            .await?
            .json()
            .await?;
        resp.get("current_session_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };

    // 2. 先建立 WebSocket 监听实时事件流，再提交 Prompt，避免错过首帧事件
    let ws_url = format!("ws://{addr}/ws?access_token={token}");
    let (ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .context("连接内嵌 gcode-server WebSocket 失败")?;
    let (_, mut ws_read) = ws_stream.split();

    let prompt_resp = client
        .post(format!("{base_url}/api/prompt"))
        .header("Authorization", &auth_header)
        .json(&serde_json::json!({ "prompt": prompt }))
        .send()
        .await?;
    if !prompt_resp.status().is_success() {
        let err = prompt_resp.text().await.unwrap_or_default();
        server_handle.abort();
        return Err(anyhow!("提交指令失败: {err}"));
    }

    // 3. 消费实时事件：输出流式文本 / 工具状态 / 编排进度；若存在异步子 Worker 则等待全部完工唤醒收尾
    while let Some(Ok(msg)) = ws_read.next().await {
        let WsMessage::Text(raw) = msg else {
            continue;
        };
        if json_mode {
            println!("{raw}");
            let _ = io::stdout().flush();
        }
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let kind = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        match kind {
            "stream_delta" if !json_mode => {
                if let Some(t) = v.get("text_delta").and_then(|x| x.as_str()) {
                    print!("{t}");
                    let _ = io::stdout().flush();
                }
            }
            "tool_started" if !json_mode => {
                if let Some(action) = v.get("action").and_then(|x| x.as_str()) {
                    eprintln!("\n[→ {action}]");
                }
            }
            "event_appended" if !json_mode => {
                if v.pointer("/event/kind/type").and_then(|x| x.as_str()) == Some("tool_result") {
                    let tname = v
                        .pointer("/event/kind/tool_name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("tool");
                    let is_err = v
                        .pointer("/event/kind/is_error")
                        .and_then(|x| x.as_bool())
                        .unwrap_or(false);
                    let mark = if is_err { "✗" } else { "✓" };
                    eprintln!("[{mark} {tname}]");
                } else if v.pointer("/event/kind/type").and_then(|x| x.as_str()) == Some("error")
                    && let Some(em) = v.pointer("/event/kind/message").and_then(|x| x.as_str())
                {
                    eprintln!("\n[错误] {em}");
                }
            }
            "worker_output" if !json_mode => {
                if let (Some(tid), Some(line)) = (
                    v.get("task_id").and_then(|x| x.as_str()),
                    v.get("line").and_then(|x| x.as_str()),
                ) && (line.starts_with("===") || line.starts_with("[tool]"))
                {
                    eprintln!("[Worker {tid}] {line}");
                }
            }
            "approval_required" => {
                // 无头非 YOLO 模式下自动拒绝需要交互审批的高危工具，避免死锁
                if let Some(cid) = v.get("call_id").and_then(|x| x.as_str()) {
                    let tname = v.get("tool_name").and_then(|x| x.as_str()).unwrap_or("");
                    if !json_mode {
                        eprintln!("\n[无头模式拒绝未授权工具 {tname}，如需放行请加 --yolo]");
                    }
                    let _ = client
                        .post(format!("{base_url}/api/approval"))
                        .header("Authorization", &auth_header)
                        .json(&serde_json::json!({ "call_id": cid, "decision": "deny" }))
                        .send()
                        .await;
                }
            }
            "question_required" => {
                if let Some(cid) = v.get("call_id").and_then(|x| x.as_str()) {
                    let _ = client
                        .post(format!("{base_url}/api/question"))
                        .header("Authorization", &auth_header)
                        .json(&serde_json::json!({ "call_id": cid, "choice": Value::Null }))
                        .send()
                        .await;
                }
            }
            "task_finished" => {
                let msg_sid = v.get("session_id").and_then(|x| x.as_str()).unwrap_or("");
                if !active_sid.is_empty() && !msg_sid.is_empty() && msg_sid != active_sid {
                    continue;
                }
                if !json_mode {
                    println!();
                }
                // 检查是否有属于本会话的异步编排子 Worker 仍在运行；若有则继续等待它们完工并唤醒主控收尾
                tokio::time::sleep(Duration::from_millis(250)).await;
                let has_live_workers =
                    has_running_session_workers(&client, &base_url, &auth_header, &active_sid)
                        .await;
                if !has_live_workers {
                    // 再确认主会话队列是否为空
                    if let Ok(st_resp) = client
                        .get(format!("{base_url}/api/state"))
                        .header("Authorization", &auth_header)
                        .send()
                        .await
                        && let Ok(st_val) = st_resp.json::<Value>().await
                        && st_val
                            .get("is_running")
                            .and_then(|x| x.as_bool())
                            .unwrap_or(false)
                    {
                        continue;
                    }
                    break;
                }
                if !json_mode {
                    eprintln!("[编排] 后台子 Worker 运行中，等待全部完成并自动唤醒主控…");
                }
            }
            _ => {}
        }
    }

    server_handle.abort();
    Ok(())
}

async fn has_running_session_workers(
    client: &reqwest::Client,
    base_url: &str,
    auth_header: &str,
    session_id: &str,
) -> bool {
    let Ok(resp) = client
        .get(format!("{base_url}/api/runs"))
        .header("Authorization", auth_header)
        .send()
        .await
    else {
        return false;
    };
    let Ok(val) = resp.json::<Value>().await else {
        return false;
    };
    let Some(runs) = val.get("runs").and_then(|x| x.as_array()) else {
        return false;
    };
    runs.iter().any(|r| {
        let same_session = session_id.is_empty()
            || r.get("coordinator_session_id")
                .and_then(|x| x.as_str())
                .map(|s| s == session_id)
                .unwrap_or(false);
        same_session
            && r.get("tasks")
                .and_then(|x| x.as_array())
                .map(|tasks| {
                    tasks
                        .iter()
                        .any(|t| t.get("status").and_then(|s| s.as_str()) == Some("running"))
                })
                .unwrap_or(false)
    })
}

async fn run_interactive_tui(cli: Cli, workspace: PathBuf) -> Result<()> {
    let gcode_cfg = load_gcode_config(&workspace);
    let effective_profile = cli.profile.clone().or_else(|| {
        if cli.base_url.is_none() && cli.api_key.is_none() {
            gcode_models::load_provider_settings(&workspace).default_profile
        } else {
            None
        }
    });

    let config = if let Some(profile) = &effective_profile {
        resolve_profile(&workspace, profile)?
    } else {
        let base_url = cli
            .base_url
            .or_else(|| std::env::var("GCODE_BASE_URL").ok())
            .unwrap_or_else(|| "https://api.deepseek.com/v1".to_string());
        let api_key = cli
            .api_key
            .or_else(|| std::env::var("GCODE_API_KEY").ok())
            .or_else(|| std::env::var("DEEPSEEK_API_KEY").ok())
            .unwrap_or_default();
        let protocol = match cli.protocol {
            ProtocolArg::Openai => ApiProtocol::OpenAiCompatible,
            ProtocolArg::Responses => ApiProtocol::OpenAiResponses,
            ProtocolArg::Anthropic => ApiProtocol::Anthropic,
            ProtocolArg::Gemini => ApiProtocol::Gemini,
        };
        let family = infer_model_family(&cli.model, &base_url);
        ProviderConfig {
            base_url,
            api_key,
            model_id: cli.model.clone(),
            family,
            protocol,
        }
    };

    let sessions_dir = gcode_protocol::workspace_sessions_dir(&workspace);
    let (mut store, resumed) = if let Some(target_id) = &cli.resume {
        anyhow::ensure!(
            !target_id.is_empty()
                && target_id.len() <= 64
                && target_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            "无效的会话 ID"
        );
        let path = sessions_dir.join(format!("{target_id}.jsonl"));
        if !path.exists() {
            anyhow::bail!("未找到会话文件: {}", path.display());
        }
        (EventStore::open_or_create(&path)?, true)
    } else if cli.continue_latest {
        if let Some((_id, path)) = EventStore::find_latest_session_path(&workspace)? {
            (EventStore::open_or_create(&path)?, true)
        } else {
            let session_id = Utc::now().format("%Y%m%d_%H%M%S").to_string();
            let path = sessions_dir.join(format!("{session_id}.jsonl"));
            (EventStore::open_or_create(&path)?, false)
        }
    } else {
        let session_id = Utc::now().format("%Y%m%d_%H%M%S").to_string();
        let path = sessions_dir.join(format!("{session_id}.jsonl"));
        (EventStore::open_or_create(&path)?, false)
    };

    if !resumed {
        let session_id = Utc::now().format("%Y%m%d_%H%M%S").to_string();
        store.append(
            0,
            None,
            EventKind::SessionStarted {
                session_id,
                workspace: workspace.display().to_string(),
                model_id: config.model_id.clone(),
            },
        )?;
    }

    let provider = build_provider(&config);
    let profile = ModelProfile::for_model(config.family, &config.model_id);
    let system_prompt = build_default_system_prompt(&workspace);
    let (notif_tx, notif_rx) = mpsc::unbounded_channel();

    let broker = ChannelApprovalHandler::new(notif_tx.clone());
    let approval: Arc<dyn ApprovalHandler> = broker.clone();
    let question_broker = ChannelQuestionHandler::new(notif_tx.clone());
    let question_handler: Arc<dyn QuestionHandler> = question_broker.clone();

    let mut runtime = AgentRuntime::new(
        &workspace,
        provider,
        profile,
        default_core_registry(),
        store,
        approval,
        system_prompt,
    );
    if cli.yolo {
        runtime.policy.set_mode(PermissionMode::Yolo);
    } else if let Some(mode_str) = &gcode_models::load_global_gcode_config().default_mode
        && let Some(mode) = PermissionMode::parse(mode_str)
        && mode != PermissionMode::Yolo
    {
        runtime.policy.set_mode(mode);
    }
    if let Some(ctx_win) = gcode_cfg.context_window {
        runtime.context_window = ctx_win.max(16_000);
        runtime.auto_compact_threshold = (runtime.context_window * 80) / 100;
    }
    runtime.enable_subagent_tool();
    runtime.enable_ask_user_tool(question_handler);
    runtime.load_mcp_servers().await;

    gcode_tui::run_tui_with_runtime(
        runtime,
        Some(broker),
        Some(question_broker),
        notif_tx,
        notif_rx,
    )
    .await
}

/// 规范化路径并去除 Windows `std::fs::canonicalize` 附加的 `\\?\` 前缀，避免影响显示与 PowerShell 执行。
fn clean_canonical_path(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let s = resolved.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    resolved
}
