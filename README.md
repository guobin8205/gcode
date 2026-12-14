# gcode

gcode 是基于 Rust 的编码 Agent，提供终端界面、单次命令行执行、本地 HTTP / WebSocket 服务和 Windows 桌面客户端。模型接口支持 OpenAI 兼容 Chat Completions、OpenAI Responses 和 Anthropic Messages。

## 运行终端客户端

在仓库根目录运行。通过 rustup 安装的 Cargo 会读取 `rust-toolchain.toml`，选择 Rust 1.94.1。

```sh
cargo run --locked -p gcode-cli -- --help
cargo run --locked -p gcode-cli -- --workspace .
```

默认使用 DeepSeek 兼容接口和 `deepseek-reasoner`，从 `GCODE_API_KEY` 或 `DEEPSEEK_API_KEY` 读取密钥。也可用 `--profile` 选择模型配置，或使用 `--model`、`--base-url` 和 `--protocol` 指定接口。全局模型配置在 `~/.gcode/config.toml`，只有受信任项目可以通过 `.gcode/config.toml` 覆盖模型提供商、角色与凭据引用。

`--continue` 恢复最近会话，`--resume <id>` 恢复指定会话。`--prompt` 用于无头单次执行，默认拒绝需要交互审批的工具调用。

确认工作区可信后，可以用 CLI 的 `--trust-project` 或桌面端项目名旁的「⋯ → 信任项目」，允许加载项目级 Hooks、MCP 和验证命令。工作区未信任时，定时任务页也提供「查看并信任」入口。CLI 使用 `--revoke-project-trust` 撤销授权。桌面端在已开始的任务退出后刷新项目配置。

自动化任务只在已信任的工作区运行。任务执行期间使用免审批权限，支持运行脚本和写入产物。无头 CLI 默认拒绝需要交互审批的工具，显式使用 `--yolo` 时启用全量放行。运行诊断保存到 gcode 用户目录的 `logs/`，保留最近 7 个日志文件。

## 本地服务与桌面端

```sh
cargo run --locked -p gcode-server -- --help
```

独立服务默认监听 `127.0.0.1:18420`。启动前，把至少 32 个十六进制字符的随机令牌设为 `GCODE_SERVER_TOKEN`。通过 `npm run dev` 在浏览器中调试时，给 Vite 设置同值的 `VITE_GCODE_SERVER_TOKEN`。浏览器开发环境使用这个值连接独立服务。

桌面端通过 Tauri v2 在同一应用中启动本地服务，并在 Windows 上使用 WebView2。构建桌面端需要 Node.js 24、npm、MSVC 构建工具和 WebView2 Runtime。

```sh
cd apps/gcode-desktop
npm ci
npm run build
cargo check --manifest-path src-tauri/Cargo.toml --locked
cargo run --manifest-path src-tauri/Cargo.toml --locked
```

## 开发验证

```sh
cargo test --workspace --locked
```

CI 在 Linux 和 Windows 上测试根 Rust workspace，并在 Windows 上构建桌面前端、检查独立的 Tauri workspace。两个 Rust workspace 各自维护 `Cargo.lock`，桌面前端使用 `package-lock.json`。

模块职责、会话数据位置及运行时约定见 [ARCHITECTURE.md](ARCHITECTURE.md)。
