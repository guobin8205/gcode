# gcode 外部 CLI 技能模板（Examples）

本目录提供开箱即用的脱敏全局技能模板，可将你本机已安装并登录的外部 AI CLI（如 **Antigravity CLI (`agy`)**、**OpenAI Codex CLI (`codex`)**）作为按需外援接入 `gcode`，零代码侵入。

## 启用方式

将需要的技能文件夹复制到你的个人全局技能目录 `~/.gcode/skills/`：

### Windows PowerShell
```powershell
New-Item -ItemType Directory -Force "$env:USERPROFILE\.gcode\skills" | Out-Null
Copy-Item -Recurse -Force ".\examples\skills\agy" "$env:USERPROFILE\.gcode\skills\agy"
Copy-Item -Recurse -Force ".\examples\skills\codex" "$env:USERPROFILE\.gcode\skills\codex"
Copy-Item -Recurse -Force ".\examples\skills\orchestrate" "$env:USERPROFILE\.gcode\skills\orchestrate"
```

### macOS / Linux
```bash
mkdir -p ~/.gcode/skills
cp -r ./examples/skills/agy ~/.gcode/skills/agy
cp -r ./examples/skills/codex ~/.gcode/skills/codex
cp -r ./examples/skills/orchestrate ~/.gcode/skills/orchestrate
```

复制完成后无需重启 `gcode`，在输入框输入 `/` 即可看到 `/agy`、`/codex` 和 `/orchestrate` 自动补全。
