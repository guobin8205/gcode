---
name: agy
description: 调用本机已登录的官方 Antigravity CLI（agy）作为外援专家，执行代码审查、深度架构分析、疑难排查或独立编码重构任务。
triggers: [agy, antigravity, 叫agy, 让agy, 用agy, 找agy]
---

# Skill：agy（本机官方 Antigravity CLI 外援）

当用户希望调用本机已登录的官方 **Antigravity CLI（`agy`）** 帮忙做代码审查、复杂排查、方案设计或独立开发任务时，按本技能执行。

## 0. 环境与前置规则

- 可执行文件：优先使用 `PATH` 中的 `agy`；Windows 下若当前进程 PATH 未刷新，回退检查 `$env:LOCALAPPDATA\agy\bin\agy.exe`：
  ```powershell
  $agy = (Get-Command agy -ErrorAction SilentlyContinue).Source
  if (-not $agy -and $env:LOCALAPPDATA) {
    $fallback = Join-Path $env:LOCALAPPDATA "agy\bin\agy.exe"
    if (Test-Path $fallback) { $agy = $fallback }
  }
  ```
- Windows PowerShell 下命令用 `;` 连接，禁止 `&&`；调用前设置 UTF-8 编码防乱码：
  ```powershell
  [Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false)
  [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
  ```
- **超时设置**：调用 `shell` 工具时显式传入 `timeout_secs: 300`（并配 `--print-timeout 280s`）；预计超过 4 分钟的大型任务使用 `background: true` 并通过 `bg_task` 查结果。
- **委派原则（直接、克制）**：
  - 只需简洁给清**目标、文件/目录范围、输出语言和只读/可写约束**，不要替外援模型做冗长前置分析或微管理。
- **权限最小化**：
  - 只读审查/分析：默认不加写权限（若需审查 `git diff` / `git log` 且无头模式拦截终端命令，可由主会话先将 diff 导出到临时文件或通过管道传入，让 `agy` 直接读文件审查）。
  - 仅在用户明确要求由 `agy` 修改代码时，使用 `--mode accept-edits`（或用户明确授权 `--mode auto`）。
  - 除非用户在个人配置中显式授权，否则不要使用 `--dangerously-skip-permissions`。

---

## 1. 常用场景

### 场景 A：只读分析 / 代码审查 / 架构评审
```powershell
$agy = (Get-Command agy -ErrorAction SilentlyContinue).Source
if (-not $agy -and $env:LOCALAPPDATA) { $agy = Join-Path $env:LOCALAPPDATA "agy\bin\agy.exe" }
[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$prompt = @'
请用中文回答。审查当前工作区（重点 `<文件/模块>`），按高/中/低列出有把握的真实 bug 与风险，给出 文件:行号 和最小修复，不要修改任何文件。
'@
& $agy --print-timeout 280s -p $prompt
```
> 若只需审查当前 Git 变更，可直接管道传入：`git diff | & $agy -p "请用中文做严格代码审查，指出真实 bug 和风险，不要修改任何文件"`。

### 场景 B：独立编码 / 重构任务（允许编辑文件）
```powershell
$agy = (Get-Command agy -ErrorAction SilentlyContinue).Source
if (-not $agy -and $env:LOCALAPPDATA) { $agy = Join-Path $env:LOCALAPPDATA "agy\bin\agy.exe" }
[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$prompt = @'
请用中文汇报结果。任务：<具体实现要求>。改动后请运行相关测试并总结修改的文件与验证结果。
'@
& $agy --mode accept-edits --print-timeout 280s -p $prompt
```
- 需要接着上次会话继续改：追加 `-c`（`--continue`）。

### 场景 C：常用可选参数
- 指定模型：`--model <model-id>`（可用 `& $agy models` 查看可用模型）
- 思考深度：`--effort low|medium|high|xhigh|max`
- 附加目录：`--add-dir "<目录路径>"`
- 查询额度：`& $agy usage`

---

## 2. 执行后必须做的事

1. **汇总提炼**：拿到 `agy -p` 输出后，用清晰简洁的中文向用户转述核心结论、风险点与建议。
2. **改动复核**：若执行了写文件操作，回到主会话后运行 `git status` / `git diff --stat` 核对改动范围并告知用户。
3. **异常排查**：若提示未安装，引导用户安装 Antigravity CLI；若登录失效，提示在终端运行 `agy login`。
