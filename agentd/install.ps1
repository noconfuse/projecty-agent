#Requires -Version 5.1
<#
  Projecty Agent（Projecty 桌面端）Windows 原生一键安装 / 升级。

  用法（Windows PowerShell 5.1+ / PowerShell 7）：
      irm https://<your-server>/api/v1/agent-skills/projecty/install.ps1 | iex

  与 Unix 那份 install.sh 同源同逻辑，差别只在入口：
    - 不依赖 sh / Git Bash，Windows 自带 PowerShell 就能跑
    - 平台固定 windows-amd64
    - 二进制统一装到 %USERPROFILE%\.projecty\bin（MCP 配置里写的就是这条路径）

  两种模式（由服务端按请求 URL 注入，本文件里不要写出那两个标记的字面量）：
    all —— 运行器 + MCP 插件 + WebView2Loader.dll + WebView2 运行时（缺则装）+ 桌面快捷方式
    mcp —— 只装 MCP 插件

  若把本脚本保存到文件再执行，请存成 UTF-8 with BOM；推荐直接 irm | iex，不涉及编码。
#>

$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false) } catch { }
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$Base = $env:PROJECTY_BASE
if (-not $Base) { $Base = '__PROJECTY_BASE__' }
# 助手本体与 DLL 一律从 GitHub Releases 拉；$Base 只用于 MCP 插件和写进配置的服务器地址。
$ClientBase = $env:PROJECTY_CLIENT_BASE
if (-not $ClientBase) { $ClientBase = 'https://github.com/noconfuse/projecty-agent/releases/latest/download' }
$ClientBase = $ClientBase.TrimEnd('/')
$Mode = '__PROJECTY_MODE__'
$McpOnly = ($Mode -eq 'mcp')

function Step($msg) { Write-Host ''; Write-Host "==> $msg" -ForegroundColor Cyan }
function Info($msg) { Write-Host "    $msg" }
function Warn($msg) { Write-Host "    [警告] $msg" -ForegroundColor Yellow }
function Die($msg) { Write-Host ''; Write-Host "x $msg" -ForegroundColor Red; exit 1 }

# WebView2 运行时检测：官方判据是这两个注册表位置下有 pv（版本）值。
# 安装脚本能写 HKCU（当前用户），所以**不需要管理员**（bootstrapper 也会按用户装）。
function Test-WebView2 {
  $guid = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
  foreach ($key in @(
    "HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$guid",
    "HKCU:\Software\Microsoft\EdgeUpdate\Clients\$guid"
  )) {
    try {
      if ((Get-ItemProperty -LiteralPath $key -Name pv -ErrorAction Stop).pv) { return $true }
    } catch { }
  }
  return $false
}

# 地址必须带协议头。判据只认 ://，不能拿服务端会替换的那个标记做比较。
if ($Base -notmatch '://') {
  Die "没有服务器地址。助手二进制从 GitHub Releases 下载，但 MCP 插件和配置仍需知道服务器地址：`n`n    `$env:PROJECTY_BASE='http://example.com:28080'; irm https://github.com/noconfuse/projecty-agent/releases/latest/download/install.ps1 | iex"
}

$HomeDir = $env:USERPROFILE
if (-not $HomeDir) { $HomeDir = $HOME }
if (-not $HomeDir) { Die '拿不到用户目录（USERPROFILE / HOME 都为空）。' }
$BinDir = Join-Path $HomeDir '.projecty\bin'

Step '检查运行环境'
Info '平台：windows-amd64'
if ($McpOnly) { Info '只装 MCP 插件（不装本机运行器）' }
Info "安装目录：$BinDir"

# 快照依赖 git（每轮 git add -A + write-tree）—— 安装本身不需要，但缺了要当场说清。
$gitCmd = Get-Command git -ErrorAction SilentlyContinue
if (-not $gitCmd) {
  Warn '没检测到 git。Projecty Agent每轮快照依赖 git，请先安装 Git for Windows：https://git-scm.com/download/win'
}

try { New-Item -ItemType Directory -Path $BinDir -Force | Out-Null }
catch { Die "创建 $BinDir 失败：$($_.Exception.Message)" }

function Fetch($url, $dst) {
  $tmp = "$dst.part"
  try {
    Invoke-WebRequest -Uri $url -OutFile $tmp -UseBasicParsing -ErrorAction Stop
    if (-not (Test-Path -LiteralPath $tmp) -or (Get-Item -LiteralPath $tmp).Length -eq 0) {
      throw '下载到的文件是空的'
    }
    Move-Item -LiteralPath $tmp -Destination $dst -Force -ErrorAction Stop
  } catch {
    Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
    throw "下载失败：$url`n    $($_.Exception.Message)"
  }
}

function Install-Binary($url, $target) {
  # 先删再下：就地覆盖正被占用的 exe 会失败，而且旧文件的扩展属性会留下来。
  if (Test-Path -LiteralPath $target) {
    try { Remove-Item -LiteralPath $target -Force -ErrorAction Stop }
    catch { Die "无法覆盖 $target —— 可能Projecty Agent还在运行，退出后再试。`n    $($_.Exception.Message)" }
  }
  try { Fetch $url $target }
  catch { Die $_.Exception.Message }
  Info "已安装 $target"
}

Step "连接服务器 $Base"
try {
  Invoke-WebRequest -Uri "$Base/healthz" -UseBasicParsing -TimeoutSec 10 -ErrorAction Stop | Out-Null
} catch {
  Warn '健康检查没通过 —— 仍会尝试下载（服务器可能只是没开 /healthz）'
}

# ── 1. 运行器 + WebView2Loader.dll（只装插件时跳过）─────────────────
if (-not $McpOnly) {
  Step '安装Projecty Agent'
  Install-Binary "$ClientBase/projecty-windows-amd64.exe" (Join-Path $BinDir 'projecty.exe')

  # exe 动态导入这个 DLL，缺了双击没反应（Windows 弹「找不到 WebView2Loader.dll」）。
  Install-Binary "$ClientBase/WebView2Loader.dll" (Join-Path $BinDir 'WebView2Loader.dll')

  # 运行时（不是上面那个 DLL）：Win11 自带，老 Win10 常缺。缺了双击只会弹浏览器、没有窗口。
  # 官方做法：检测到缺失就下 Evergreen Bootstrapper 静默装；非提权进程 ⇒ 按用户安装，
  # 不弹 UAC。装不上只警告、不中断安装（二进制和 MCP 都已经装好了）。
  if (-not (Test-WebView2)) {
    Step '安装 WebView2 运行时（桌面窗口需要；Win11 通常已自带）'
    $setup = Join-Path $env:TEMP 'MicrosoftEdgeWebview2Setup.exe'
    try {
      Invoke-WebRequest -Uri 'https://go.microsoft.com/fwlink/p/?LinkId=2124703' -OutFile $setup -UseBasicParsing -ErrorAction Stop
      $proc = Start-Process -FilePath $setup -ArgumentList '/silent', '/install' -Wait -PassThru -ErrorAction Stop
      if (Test-WebView2) {
        Info '已安装 WebView2 运行时'
      } else {
        Warn "静默安装没成功（退出码 $($proc.ExitCode)）。手动装一次：https://developer.microsoft.com/microsoft-edge/webview2/"
      }
    } catch {
      Warn "自动安装 WebView2 失败：$($_.Exception.Message)。手动装一次：https://developer.microsoft.com/microsoft-edge/webview2/"
    }
  } else {
    Info '已检测到 WebView2 运行时'
  }
}

# ── 2. MCP 插件（无条件覆盖）────────────────────────────────────────
Step '安装 MCP 插件（覆盖已有版本）'
Install-Binary "$Base/api/v1/agent-skills/mcp-adapter?platform=windows-amd64" (Join-Path $BinDir 'projecty-mcp.exe')

# ── 3. 预填服务器地址（首次安装）───────────────────────────────────
if (-not $McpOnly) {
  $ConfigDir = Join-Path $HomeDir '.projecty'
  $Config = Join-Path $ConfigDir 'projecty.toml'
  if (-not (Test-Path -LiteralPath $Config)) {
    Step '预填服务器地址到首次配置'
    try { New-Item -ItemType Directory -Path $ConfigDir -Force | Out-Null } catch { Die "创建 $ConfigDir 失败：$($_.Exception.Message)" }
    # 不用 Set-Content -Encoding UTF8：PS 5.1 会写 BOM，Rust toml 解析会报错。
    $text = "# Projecty Agent（projecty）配置`n# 安装脚本已预填 api_url，打开 projecty 界面按提示填好 Key 即可。`napi_url = `"$Base`"`n"
    try {
      [IO.File]::WriteAllText($Config, $text, [System.Text.UTF8Encoding]::new($false))
    } catch { Die "写入 $Config 失败：$($_.Exception.Message)" }
    Info "已写入 $Config"
  } else {
    Info "$Config 已存在，跳过预填（升级不碰已有配置）"
  }
}

# ── 4. 桌面快捷方式 ─────────────────────────────────────────────────
# 只在桌面放一枚：Win11 开始菜单的「全部」按类别折叠、又刷新慢，用户找不到；桌面一眼可见。
# 图标不用设 —— 快捷方式默认就用目标 exe 自己的图标。
if (-not $McpOnly) {
  Step '创建桌面快捷方式'
  try {
    $ws = New-Object -ComObject WScript.Shell
    $desktop = [Environment]::GetFolderPath('Desktop')
    if (-not $desktop) { throw '拿不到桌面目录' }
    # 旧名先清掉，免得升级后桌面上同时挂着几枚。
    foreach ($old in @('Projecty Agent')) {
      $stale = Join-Path $desktop ($old + '.lnk')
      if (Test-Path -LiteralPath $stale) { Remove-Item -LiteralPath $stale -Force -ErrorAction SilentlyContinue }
    }
    $path = Join-Path $desktop 'Projecty Agent.lnk'
    $lnk = $ws.CreateShortcut($path)
    $lnk.TargetPath = Join-Path $BinDir 'projecty.exe'
    $lnk.WorkingDirectory = $BinDir
    $lnk.Description = 'Projecty Agent：任务轮到你了就自动把 Agent 跑起来'
    $lnk.Save()
    if (Test-Path -LiteralPath $path) { Info "已创建 $path" }
  } catch {
    Warn "桌面快捷方式没建成 —— 手动也行：右键 $(Join-Path $BinDir 'projecty.exe') → 发送到 → 桌面快捷方式"
  }
}

# ── 5. 收尾 ─────────────────────────────────────────────────────────
Write-Host ''
Write-Host '────────────────────────────────────────────────────────────'
Write-Host ' 安装完成'
Write-Host ''
if ($McpOnly) {
  Write-Host "  MCP 插件 $BinDir\projecty-mcp.exe"
  Write-Host ''
  Write-Host ' 下一步：把这一条填进你的 AI 客户端配置：'
  Write-Host ''
  Write-Host "   command = `"$BinDir\projecty-mcp.exe`""
  Write-Host "   env     = PROJECTY_API_URL=$Base  PROJECTY_API_KEY=proj_你的Key"
} else {
  Write-Host "  运行器   $BinDir\projecty.exe"
  Write-Host "  MCP 插件 $BinDir\projecty-mcp.exe"
  Write-Host '  日志     %USERPROFILE%\.projecty\projecty.log'
  Write-Host ''
  Write-Host ' 下一步：打开桌面的「Projecty Agent」，按窗口提示填好 Key。'
  Write-Host ' 想让它自动干活：顶栏的「无人值守」开关打开即可（默认关着）。'
}
Write-Host '────────────────────────────────────────────────────────────'
