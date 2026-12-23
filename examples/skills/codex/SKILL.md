---
name: codex
description: 调用本机已登录的官方 Codex CLI（codex exec / codex review）作为外援专家，执行代码审查、复杂根因分析、架构评审或独立编码重构任务。
triggers: [codex, 叫codex, 让codex, 用codex, 找codex, codex审查, codex review]
---

# Skill：codex（本机官方 Codex CLI 外援）

当用户希望调用本机已登录的官方 **Codex CLI（`codex`）** 帮忙做深度分析、Code Review 或独立编码任务时，按本技能执行。

## 0. 环境与前置规则

- 可执行文件：优先使用 `PATH` 中的 `codex`；Windows 下若当前进程 PATH 未刷新，回退检查 `$env:LOCALAPPDATA\Programs\OpenAI\Codex\bin\codex.exe`：
  ```powershell
  $codex = (Get-Command codex -ErrorAction SilentlyContinue).Source
  if (-not $codex -and $env:LOCALAPPDATA) {
    $fallback = Join-Path $env:LOCALAPPDATA "Programs\OpenAI\Codex\bin\codex.exe"
    if (Test-Path $fallback) { $codex = $fallback }
  }
  ```
- Windows PowerShell 下命令用 `;` 连接，禁止 `&&`；调用前设置 UTF-8 编码防乱码：
  ```powershell
  [Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false)
  [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
  ```
- **超时设置**：调用 `shell` 工具时务必显式传入 `timeout_secs: 300`；若是大型多文件改造（预计超过 4 分钟），使用 `background: true` 并通过 `bg_task` 获取进度与结果。
- **委派原则（直接、克制）**：
  - 只需简洁给清**目标、文件/目录范围、语言（中文）和只读/可写约束**，不要替 Codex 做冗长前置分析或微管理。
  - 若用户要求 review 未提交改动但目标目录**不是 git 仓库**，直接走场景 A（`-s read-only --skip-git-repo-check`）做全量只读审查，并在汇报开头说明即可。
- **权限最小化**：
  - 分析、排查、问答、评审一律用 `-s read-only`（只读沙箱，绝不误改文件）。
  - 只有用户明确要求让 Codex 改代码时，才用 `-s workspace-write`（涉及高风险重构时可加 `--worktree` 在独立 git worktree 里改）。
  - 除非用户在个人配置中显式授权，否则不要使用 `--dangerously-bypass-approvals-and-sandbox`。

---

## 1. 四种标准用法

### 场景 A：只读分析 / 架构评审 / 复杂 Bug 排查
```powershell
$codex = (Get-Command codex -ErrorAction SilentlyContinue).Source
if (-not $codex -and $env:LOCALAPPDATA) { $codex = Join-Path $env:LOCALAPPDATA "Programs\OpenAI\Codex\bin\codex.exe" }
[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$out = Join-Path $env:TEMP ("codex_out_" + [guid]::NewGuid().ToString("N") + ".md")
@'
请用中文回答。审查当前目录（重点 `<文件/模块>`），按高/中/低列出有把握的真实 bug 与风险，给出 文件:行号 和最小修复，不要修改任何文件。
'@ | & $codex exec -s read-only --ephemeral --color never -o $out -
if ($LASTEXITCODE -eq 0 -and (Test-Path $out)) { Get-Content $out -Raw -Encoding UTF8; Remove-Item $out -Force }
```
> 若当前目录不是 Git 仓库，补充 `--skip-git-repo-check`。

### 场景 B：非交互式代码审查（`codex review`）
- 审查当前未提交改动（含 staged / unstaged / untracked）：
  ```powershell
  [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
  codex review --uncommitted
  ```
- 审查相对某分支或某个提交的改动：
  ```powershell
  codex review --base main
  codex review --commit <SHA>
  ```

### 场景 C：独立编码 / 重构任务（允许写工作区）
```powershell
$codex = (Get-Command codex -ErrorAction SilentlyContinue).Source
if (-not $codex -and $env:LOCALAPPDATA) { $codex = Join-Path $env:LOCALAPPDATA "Programs\OpenAI\Codex\bin\codex.exe" }
[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$out = Join-Path $env:TEMP ("codex_out_" + [guid]::NewGuid().ToString("N") + ".md")
@'
请用中文汇报结果。任务：<具体实现要求>。要求：改动后运行测试验证，并在最后总结修改的文件与验证结果。
'@ | & $codex exec -s workspace-write --color never -o $out -
if ($LASTEXITCODE -eq 0 -and (Test-Path $out)) { Get-Content $out -Raw -Encoding UTF8; Remove-Item $out -Force }
```
- 需要接着上次会话继续改：不要加 `--ephemeral`，下一轮执行 `codex exec resume --last "补充修改意见..."`。

### 场景 D：指定模型、推理深度或附带图片
- 指定模型与推理深度：`-m <model> -c model_reasoning_effort="medium"`（不传则使用 `~/.codex/config.toml` 默认配置）
- 附带截图/图片：`-i "<图片路径>"`

---

## 2. 执行后必须做的事

1. **汇总提炼**：拿到 Codex 输出后，用清晰简洁的中文向用户转述核心结论、风险点与建议，不要原样倾倒冗长日志。
2. **改动复核**：如果执行了 `-s workspace-write`，回到主会话后运行 `git status` / `git diff --stat` 确认改动范围并告知用户。
3. **异常排查**：如果报登录失效，提示用户在终端运行 `codex login` 重新登录。
