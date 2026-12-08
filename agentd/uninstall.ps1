#Requires -Version 5.1
<#
  Projecty Agent / MCP 插件 —— Windows 原生卸载（PowerShell 5.1+）。

  用法：
      irm https://<your-server>/api/v1/agent-skills/uninstall.ps1 | iex

  只预览、不真删：
      $env:PROJECTY_DRY_RUN='1'; irm ... | iex

  ⚠️ 只删 install.ps1 装下来的东西 + 配置 / 日志 / 更新暂存。**用户数据不删**：
    · %USERPROFILE%\.projecty\projecty\   历史、记忆、会话、定时任务
    · %USERPROFILE%\.projecty\skills\     用户技能
    · %USERPROFILE%\.projecty\bin\officecli.exe   另一个产品
    · WebView2 运行时（Edge 系统组件）
  要连这些一起清，卸载成功后自己删掉 %USERPROFILE%\.projecty（先确认里面没有还要的数据）。

  各 AI 客户端配置里的 projecty 条目不擅自改（用户自己的文件，可能有手改）；末尾列出还挂着条目的文件。
#>

$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false) } catch { }
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)

function Step($msg) { Write-Host ''; Write-Host "==> $msg" -ForegroundColor Cyan }
function Info($msg) { Write-Host "    $msg" }
function Warn($msg) { Write-Host "    [警告] $msg" -ForegroundColor Yellow }

$Dry = ($env:PROJECTY_DRY_RUN -eq '1')
if ($Dry) { Warn 'dry-run：只列出会删什么，不动文件' }

$HomeDir = $env:USERPROFILE
if (-not $HomeDir) { $HomeDir = $HOME }
if (-not $HomeDir) { Write-Host 'x 拿不到用户主目录，拒绝卸载。' -ForegroundColor Red; exit 1 }
$BinDir = Join-Path $HomeDir '.projecty\bin'
$BaseDir = Split-Path $BinDir -Parent

Step '检查安装位置'
Info "二进制目录：$BinDir"

function Remove-One($path) {
  if (-not (Test-Path -LiteralPath $path)) { return }
  if ($Dry) { Info "[dry-run] 删除 $path"; return }
  try {
    Remove-Item -LiteralPath $path -Recurse -Force -ErrorAction Stop
    Info "已删除 $path"
  } catch {
    Warn "删不掉 $path（被占用或没权限）：$($_.Exception.Message)"
  }
}

# ── 1. 先停进程（Windows 上 exe 被占用就删不掉）───────────────────
Step '停止正在运行的Projecty Agent'
if (-not $Dry) {
  $exe = Join-Path $BinDir 'projecty.exe'
  if (Test-Path -LiteralPath $exe) {
    try {
      & $exe --quit 2>$null | Out-Null
      Info '已通知运行中的助手退出'
    } catch { Info '没有运行中的实例（或 --quit 没连上），继续' }
  }
  # 仅杀掉路径就在我们 bin 目录里的那个进程，不误伤同名程序。
  Get-Process -Name 'projecty' -ErrorAction SilentlyContinue | Where-Object {
    try { $_.Path -and (Split-Path $_.Path -Parent) -ieq $BinDir } catch { $false }
  } | ForEach-Object {
    try { Stop-Process -Id $_.Id -Force -ErrorAction Stop; Info "已结束进程 $($_.Id)" } catch { }
  }
  Start-Sleep -Milliseconds 800
} else { Info '[dry-run] 跳过停止进程' }

# ── 2. 二进制（逐文件删，绝不删整个 bin 目录：里面有 OfficeCLI）───
Step '删除程序文件'
foreach ($name in @('projecty', 'projecty.exe', 'projecty-mcp', 'projecty-mcp.exe', 'WebView2Loader.dll')) {
  Remove-One (Join-Path $BinDir $name)
}
# MCP 自更新临时文件 / 目录选择 helper 缓存
Get-ChildItem -LiteralPath $BinDir -Force -ErrorAction SilentlyContinue |
  Where-Object { $_.Name -like '.projecty-mcp.new.*' -or $_.Name -like 'dirpicker-helper-*.app' } |
  ForEach-Object { Remove-One $_.FullName }

# ── 3. 桌面快捷方式 ────────────────────────────────────────────────
Step '删除桌面快捷方式'
$desk = [Environment]::GetFolderPath('Desktop')
if ($desk) {
  foreach ($old in @('Projecty Agent')) {
    Remove-One (Join-Path $desk ($old + '.lnk'))
  }
} else { Warn '拿不到桌面目录，桌面快捷方式没删' }

# ── 4. 配置、日志、更新暂存（逐项删；用户数据留着）─────────────────
Step '删除配置与运行痕迹'
Remove-One (Join-Path $BaseDir 'projecty.toml')
Remove-One (Join-Path $BaseDir 'agentd-ingest.json')
Get-ChildItem -LiteralPath $BaseDir -File -Force -ErrorAction SilentlyContinue |
  Where-Object { $_.Name -eq 'projecty.log' -or $_.Name -like 'projecty.log.*' } |
  ForEach-Object { Remove-One $_.FullName }
foreach ($d in @('update', 'tmp', 'projecty-state')) {
  Remove-One (Join-Path $BaseDir $d)
}

# ── 5. 还挂着 projecty 条目的客户端配置：只报告，不擅自改 ──────────
Step '检查 AI 客户端配置'
$candidates = @(
  (Join-Path $HomeDir '.claude.json'),
  (Join-Path $HomeDir '.codex\config.toml'),
  (Join-Path $HomeDir '.cursor\mcp.json'),
  (Join-Path $HomeDir '.cursor\cli-config.json'),
  (Join-Path $HomeDir '.pi\agent\mcp.json'),
  (Join-Path $HomeDir '.qwen\settings.json'),
  (Join-Path $HomeDir '.kimi-code\mcp.json'),
  (Join-Path $HomeDir '.codeium\windsurf\mcp_config.json'),
  (Join-Path $HomeDir '.workbuddy-ai\mcp.json'),
  (Join-Path $env:APPDATA 'Claude\claude_desktop_config.json')
)
$found = $false
foreach ($f in $candidates) {
  if (-not $f -or -not (Test-Path -LiteralPath $f)) { continue }
  try {
    if (Select-String -LiteralPath $f -Pattern 'projecty' -Quiet -ErrorAction Stop) {
      Info "还有 projecty 条目：$f（自行删掉那一条；原文件备份在 $f.bak）"
      $found = $true
    }
  } catch { }
}
if (-not $found) { Info '没发现还挂着 projecty 的客户端配置' }

# ── 6. 收尾 ────────────────────────────────────────────────────────
Step '卸载完成'
Write-Host "  已删：程序文件 / 桌面快捷方式 / 配置 / 日志 / 更新暂存"
Write-Host "  保留："
Write-Host "    $BaseDir\projecty\   历史、记忆、会话、技能开关、定时任务"
Write-Host "    $BaseDir\skills\     用户技能"
Write-Host "    $BinDir\officecli.exe （另一个产品）"
Write-Host "    WebView2 运行时（Edge 系统组件，别的程序也在用）"
Write-Host ''
Write-Host "  想把用户数据也清掉：确认后手动删除 $BaseDir"
