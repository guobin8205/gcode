use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use gcode_protocol::ToolDefinition;
use gcode_tools::{Tool, ToolContext, ToolOutput, ToolRegistry};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

const MCP_REQUEST_TIMEOUT_SECS: u64 = 30;

/// 兼容 Claude Code / Cursor 标准的 `.gcode/mcp.json` 配置格式。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct McpConfigFile {
    #[serde(default, rename = "mcpServers")]
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct McpServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub disabled: bool,
}

/// 加载并合并 `~/.gcode/mcp.json`（全局）与 `<workspace>/.gcode/mcp.json`（项目级覆盖）。
pub fn load_mcp_config(workspace_root: &Path) -> McpConfigFile {
    load_mcp_configs(workspace_root, crate::is_project_trusted(workspace_root)).0
}

fn load_mcp_configs(workspace_root: &Path, trusted: bool) -> (McpConfigFile, McpConfigFile) {
    let mut merged = McpConfigFile::default();
    if let Some(home) = gcode_protocol::gcode_home_dir() {
        merge_mcp_file(&home.join("mcp.json"), &mut merged);
    }
    let mut project = McpConfigFile::default();
    if trusted {
        merge_mcp_file(
            &workspace_root.join(".gcode").join("mcp.json"),
            &mut project,
        );
        merged.mcp_servers.extend(project.mcp_servers.clone());
    }
    (merged, project)
}

fn merge_mcp_file(path: &Path, target: &mut McpConfigFile) {
    if let Ok(raw) = fs::read_to_string(path)
        && let Ok(parsed) = serde_json::from_str::<McpConfigFile>(&raw)
    {
        for (name, cfg) in parsed.mcp_servers {
            target.mcp_servers.insert(name, cfg);
        }
    }
}

struct McpTransport {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// 标准 MCP (Model Context Protocol) JSON-RPC 2.0 over stdio 客户端。
pub struct McpClient {
    server_name: String,
    transport: Mutex<McpTransport>,
    next_id: AtomicU64,
}

impl McpClient {
    pub async fn connect(
        server_name: &str,
        cfg: &McpServerConfig,
        cwd: &Path,
    ) -> Result<Arc<Self>> {
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for (k, v) in &cfg.env {
            cmd.env(k, v);
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 MCP Server `{server_name}` ({}) 失败", cfg.command))?;
        let stdin = child.stdin.take().context("无法获取 MCP 子进程 stdin")?;
        let stdout = child.stdout.take().context("无法获取 MCP 子进程 stdout")?;

        let client = Arc::new(Self {
            server_name: server_name.to_string(),
            transport: Mutex::new(McpTransport {
                _child: child,
                stdin,
                stdout: BufReader::new(stdout),
            }),
            next_id: AtomicU64::new(1),
        });

        // 1. 标准 MCP initialize 握手
        let _ = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "gcode", "version": "0.1.0" }
                }),
            )
            .await?;

        // 2. 发送 initialized 通知
        client
            .notify("notifications/initialized", json!({}))
            .await?;

        Ok(client)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&msg)?;
        line.push('\n');
        let mut tr = self.transport.lock().await;
        tr.stdin.write_all(line.as_bytes()).await?;
        tr.stdin.flush().await?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&msg)?;
        line.push('\n');

        let mut tr = self.transport.lock().await;
        tr.stdin.write_all(line.as_bytes()).await?;
        tr.stdin.flush().await?;

        let read_fut = async {
            let mut buf = String::new();
            loop {
                buf.clear();
                let n = tr.stdout.read_line(&mut buf).await?;
                if n == 0 {
                    bail!("MCP Server `{}` 提前关闭了连接", self.server_name);
                }
                let trimmed = buf.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                // 跳过服务端发来的异步通知，只匹配当前 id 的响应
                if val.get("id").and_then(Value::as_u64) == Some(id) {
                    if let Some(err) = val.get("error") {
                        bail!("MCP 错误 ({}): {err}", self.server_name);
                    }
                    return Ok(val.get("result").cloned().unwrap_or(Value::Null));
                }
            }
        };

        tokio::time::timeout(Duration::from_secs(MCP_REQUEST_TIMEOUT_SECS), read_fut)
            .await
            .map_err(|_| anyhow::anyhow!("MCP 请求 `{method}` 超时"))?
    }

    /// 列出该 MCP Server 暴露的所有工具。
    pub async fn list_tools(&self) -> Result<Vec<McpRemoteToolInfo>> {
        let res = self.request("tools/list", json!({})).await?;
        let tools = res
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::new();
        for t in tools {
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            let description = t
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let input_schema = t
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            out.push(McpRemoteToolInfo {
                name: name.to_string(),
                description,
                input_schema,
            });
        }
        Ok(out)
    }

    /// 调用远端 MCP 工具并将返回内容渲染为纯文本。
    pub async fn call_tool(&self, tool_name: &str, arguments: Value) -> Result<(String, bool)> {
        let res = self
            .request(
                "tools/call",
                json!({
                    "name": tool_name,
                    "arguments": arguments,
                }),
            )
            .await?;
        let is_error = res.get("isError").and_then(Value::as_bool).unwrap_or(false);
        let mut texts = Vec::new();
        if let Some(items) = res.get("content").and_then(Value::as_array) {
            for item in items {
                if let Some(t) = item.get("text").and_then(Value::as_str) {
                    texts.push(t.to_string());
                } else {
                    texts.push(item.to_string());
                }
            }
        }
        let body = if texts.is_empty() {
            res.to_string()
        } else {
            texts.join("\n")
        };
        Ok((body, is_error))
    }
}

#[derive(Debug, Clone)]
pub struct McpRemoteToolInfo {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// 将单个远端 MCP 工具包装为 `gcode_tools::Tool`，命名为 `mcp__<server>__<tool>`。
pub struct McpProxyTool {
    qualified_name: String,
    remote_name: String,
    description: String,
    parameters: BTreeMap<String, Value>,
    client: Weak<McpClient>,
    project_root: Option<PathBuf>,
}

impl McpProxyTool {
    fn from_remote(
        server_name: &str,
        info: McpRemoteToolInfo,
        client: &Arc<McpClient>,
        project_root: Option<PathBuf>,
    ) -> Self {
        let qualified_name = format!("mcp__{server_name}__{}", info.name);
        let mut parameters = BTreeMap::new();
        if let Some(obj) = info.input_schema.as_object() {
            for (k, v) in obj {
                parameters.insert(k.clone(), v.clone());
            }
        } else {
            parameters.insert("type".to_string(), json!("object"));
            parameters.insert("properties".to_string(), json!({}));
        }
        Self {
            qualified_name,
            remote_name: info.name,
            description: format!("[MCP:{server_name}] {}", info.description),
            parameters,
            client: Arc::downgrade(client),
            project_root,
        }
    }
}

#[async_trait]
impl Tool for McpProxyTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.qualified_name.clone(),
            description: self.description.clone(),
            parameters: self.parameters.clone(),
        }
    }

    async fn execute(&self, _ctx: ToolContext, args: Value) -> ToolOutput {
        let available = self
            .project_root
            .as_deref()
            .is_none_or(crate::is_project_trusted);
        let Some(client) = self.client.upgrade().filter(|_| available) else {
            return ToolOutput {
                content: "MCP 连接已失效或工作区信任已撤销".into(),
                is_error: true,
                ..ToolOutput::default()
            };
        };
        match client.call_tool(&self.remote_name, args).await {
            Ok((content, is_error)) => ToolOutput {
                content,
                is_error,
                images: Vec::new(),
            },
            Err(e) => ToolOutput {
                content: format!("MCP 工具 `{}` 调用失败: {e}", self.qualified_name),
                is_error: true,
                images: Vec::new(),
            },
        }
    }
}

/// 单个 MCP Server 的连接状态摘要（供 `/mcp` 命令展示）。
#[derive(Debug, Clone)]
pub struct McpServerStatus {
    pub name: String,
    pub connected: bool,
    pub tool_names: Vec<String>,
    pub error: Option<String>,
}

/// 管理当前工作区已挂载的所有 MCP Server 连接与代理工具。
#[derive(Default)]
pub struct McpManager {
    pub statuses: Vec<McpServerStatus>,
    tools: Vec<Arc<dyn Tool>>,
    clients: Vec<Arc<McpClient>>,
}

impl McpManager {
    /// 加载 `.gcode/mcp.json` 与 `~/.gcode/mcp.json` 并连接所有启用的 MCP Server（单点失败不阻塞启动）。
    pub async fn connect_from_workspace(workspace_root: &Path) -> Self {
        let (cfg, project) =
            load_mcp_configs(workspace_root, crate::is_project_trusted(workspace_root));
        let mut manager = Self::default();

        for (name, server_cfg) in cfg.mcp_servers {
            if server_cfg.disabled {
                continue;
            }
            let project_root = project
                .mcp_servers
                .contains_key(&name)
                .then(|| workspace_root.to_path_buf());
            if project_root
                .as_deref()
                .is_some_and(|root| !crate::is_project_trusted(root))
            {
                continue;
            }
            match McpClient::connect(&name, &server_cfg, workspace_root).await {
                Ok(client) => match client.list_tools().await {
                    Ok(remote_tools) => {
                        let mut tool_names = Vec::new();
                        for rt in remote_tools {
                            let proxy = Arc::new(McpProxyTool::from_remote(
                                &name,
                                rt,
                                &client,
                                project_root.clone(),
                            ));
                            tool_names.push(proxy.qualified_name.clone());
                            manager.tools.push(proxy);
                        }
                        manager.clients.push(client);
                        manager.statuses.push(McpServerStatus {
                            name,
                            connected: true,
                            tool_names,
                            error: None,
                        });
                    }
                    Err(e) => {
                        manager.statuses.push(McpServerStatus {
                            name,
                            connected: false,
                            tool_names: Vec::new(),
                            error: Some(format!("拉取工具列表失败: {e}")),
                        });
                    }
                },
                Err(e) => {
                    manager.statuses.push(McpServerStatus {
                        name,
                        connected: false,
                        tool_names: Vec::new(),
                        error: Some(e.to_string()),
                    });
                }
            }
        }

        manager
    }

    pub(crate) fn remove_from(&self, registry: &mut ToolRegistry) {
        if self.tools.is_empty() {
            return;
        }
        let mut retained = ToolRegistry::default();
        for definition in registry.definitions() {
            if let Some(tool) = registry.get(&definition.name)
                && !self
                    .tools
                    .iter()
                    .any(|mcp_tool| Arc::ptr_eq(mcp_tool, &tool))
            {
                retained.register(tool);
            }
        }
        *registry = retained;
    }

    pub fn register_into(&self, registry: &mut ToolRegistry) {
        for t in &self.tools {
            registry.register(t.clone());
        }
    }

    pub fn format_status(&self) -> String {
        if self.statuses.is_empty() {
            return "当前未配置 MCP Server。可在 `.gcode/mcp.json` 或 `~/.gcode/mcp.json` 中添加 `mcpServers` 配置后重启生效。".to_string();
        }
        let mut lines = vec![format!(
            "── MCP Server 状态（共 {} 个）──",
            self.statuses.len()
        )];
        for s in &self.statuses {
            if s.connected {
                lines.push(format!(
                    "  [✓] {}（{} 个工具：{}）",
                    s.name,
                    s.tool_names.len(),
                    if s.tool_names.is_empty() {
                        "无".to_string()
                    } else {
                        s.tool_names.join(", ")
                    }
                ));
            } else {
                lines.push(format!(
                    "  [✗] {}（连接失败：{}）",
                    s.name,
                    s.error.as_deref().unwrap_or("未知错误")
                ));
            }
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_and_merges_workspace_mcp_json() {
        let dir = std::env::temp_dir().join(format!("gcode_mcp_cfg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".gcode")).unwrap();
        fs::write(
            dir.join(".gcode").join("mcp.json"),
            r#"{
                "mcpServers": {
                    "demo-server": {
                        "command": "npx",
                        "args": ["-y", "@modelcontextprotocol/server-memory"],
                        "env": { "DEMO": "1" }
                    }
                }
            }"#,
        )
        .unwrap();

        let (untrusted, untrusted_project) = load_mcp_configs(&dir, false);
        assert!(untrusted_project.mcp_servers.is_empty());
        assert!(!untrusted.mcp_servers.contains_key("demo-server"));
        let (cfg, _) = load_mcp_configs(&dir, true);
        let srv = cfg.mcp_servers.get("demo-server").unwrap();
        assert_eq!(srv.command, "npx");
        assert_eq!(srv.args.len(), 2);
        assert_eq!(srv.env.get("DEMO").map(String::as_str), Some("1"));

        let _ = fs::remove_dir_all(&dir);
    }
}
