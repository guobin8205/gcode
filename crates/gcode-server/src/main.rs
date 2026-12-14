use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "gcode-server",
    about = "gcode 本地 Agent 服务端（HTTP + WebSocket）"
)]
struct Args {
    /// 监听端口
    #[arg(short, long, default_value_t = 18420)]
    port: u16,

    /// 工作区目录
    #[arg(short, long, default_value = ".")]
    workspace: PathBuf,

    /// 指定模型 profile（如 zhipu、deepseek、kimi）
    #[arg(long)]
    profile: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let _diagnostics = gcode_server::init_diagnostics();
    let bind: SocketAddr = format!("127.0.0.1:{}", args.port).parse()?;
    let token = std::env::var("GCODE_SERVER_TOKEN").map_err(|_| {
        anyhow::anyhow!(
            "Set GCODE_SERVER_TOKEN to a random hexadecimal token (at least 32 characters)"
        )
    })?;
    let (addr, handle) =
        gcode_server::start_server(args.workspace, args.profile, bind, token).await?;
    println!("gcode-server listening on http://{addr}");
    handle.await?;
    Ok(())
}
