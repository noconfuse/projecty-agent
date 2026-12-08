#!/bin/sh
# Projecty Agent / MCP 插件 —— 卸载。
#
#   curl -fsSL http://<你的服务器>/api/v1/agent-skills/uninstall.sh | sh
#
#   只预览、不真删：PROJECTY_DRY_RUN=1 ... | sh
#
# ⚠️ 只删 install.sh 装下来的东西 + 配置 / 日志 / 更新暂存。**用户数据不删**：
#   · ~/.projecty/projecty/   历史、记忆、会话、定时任务、IM 记录（重装后接着用）
#   · ~/.projecty/skills/     用户技能
#   · ~/.projecty/bin/officecli[.exe]   另一个产品，不是我们的
#   · WebView2 运行时          Edge 的系统组件，别的程序也在用
# 要连这些一起清，卸载成功后自己 `rm -rf ~/.projecty`（先确认里面没有上面那些还要的数据）。
#
# 各 AI 客户端配置文件里的 projecty 条目不擅自改（那是用户自己的文件，且可能有手改）。
# 脚本末尾会列出还挂着条目的文件，照着删即可。

set -u

step() { printf '\n==> %s\n' "$*"; }
info() { printf '    %s\n' "$*"; }
warn() { printf '    ⚠️  %s\n' "$*"; }

DRY=0
[ "${PROJECTY_DRY_RUN:-0}" = "1" ] && DRY=1
[ "$DRY" = "1" ] && warn 'dry-run：只列出会删什么，不动文件'

# ---- 0. 平台与目录 ----
os="$(uname -s)"
arch="$(uname -m)"
EXE=""
case "$os" in
  Darwin) : ;;
  Linux)  : ;;
  MINGW*|MSYS*|CYGWIN*) EXE=".exe" ;;
  *) printf '✗ 不支持的系统：%s\n' "$os" >&2; exit 1 ;;
esac

home="${HOME:-}"
[ -z "$home" ] && home="${USERPROFILE:-}"
if [ -z "$home" ] || [ "$home" = "." ]; then
  printf '✗ 拿不到用户主目录（HOME / USERPROFILE 都为空），拒绝卸载。\n' >&2
  exit 1
fi
BIN_DIR="${PROJECTY_BIN_DIR:-$home/.projecty/bin}"
BASE_DIR="$(dirname "$BIN_DIR")"

step "检查安装位置"
info "平台：$os / $arch"
info "二进制目录：$BIN_DIR"

# ---- 删除助手函数 ----
# 只接受明确路径；调用方不许把目录整个传进来（除了下面白名单里的 .app / update / tmp）。
rm_file() {
  [ -e "$1" ] || [ -L "$1" ] || return 0
  if [ "$DRY" = "1" ]; then info "[dry-run] 删除 $1"; return 0; fi
  if rm -f -- "$1" 2>/dev/null; then info "已删除 $1"; else warn "删不掉 $1（被占用或没权限），退出助手后重试"; fi
}
rm_dir() {
  [ -e "$1" ] || [ -L "$1" ] || return 0
  if [ "$DRY" = "1" ]; then info "[dry-run] 删除目录 $1"; return 0; fi
  if rm -rf -- "$1" 2>/dev/null; then info "已删除 $1"; else warn "删不掉 $1（被占用或没权限）"; fi
}

# ---- 1. 先让正在跑的那个退出 ----
# ⚠️ Windows 上 exe 被占用就删不掉；macOS / Linux 上不退出的话它会继续轮询、还会自更新写回来。
step "停止正在运行的Projecty Agent"
if [ "$DRY" = "0" ]; then
  if [ -x "$BIN_DIR/projecty$EXE" ]; then
    "$BIN_DIR/projecty$EXE" --quit >/dev/null 2>&1 \
      && info '已通知运行中的助手退出' \
      || info '没有运行中的实例（或 --quit 没连上），继续'
  fi
  if command -v pkill >/dev/null 2>&1; then
    pkill -f "$BIN_DIR/projecty" 2>/dev/null || true
  fi
  sleep 1
else
  info '[dry-run] 跳过停止进程'
fi

# ---- 2. 二进制（逐文件删，绝不删整个 bin 目录：里面有 OfficeCLI）----
step "删除程序文件"
rm_file "$BIN_DIR/projecty"
rm_file "$BIN_DIR/projecty.exe"
rm_file "$BIN_DIR/projecty-mcp"
rm_file "$BIN_DIR/projecty-mcp.exe"
rm_file "$BIN_DIR/WebView2Loader.dll"
# MCP 自更新临时文件 / macOS 目录选择 helper 缓存
for f in "$BIN_DIR"/.projecty-mcp.new.* "$BIN_DIR"/dirpicker-helper-*.app; do
  [ -e "$f" ] || [ -L "$f" ] || continue
  rm_file "$f"
done
# Windows 老版本装在 ~/bin 的那份（install.sh 升级时也会清）
if [ "$EXE" = ".exe" ]; then
  rm_file "$home/bin/projecty"
  rm_file "$home/bin/projecty.exe"
  rm_file "$home/bin/WebView2Loader.dll"
fi

# ---- 3. 桌面入口 ----
step "删除桌面入口"
if [ "$os" = "Darwin" ]; then
  app_root="${PROJECTY_APP_DIR:-$home/Applications}"
  rm_dir "$app_root/Projecty Agent.app"
elif [ "$os" = "Linux" ]; then
  rm_file "${PROJECTY_DESKTOP_DIR:-$home/.local/share/applications}/projecty-app.desktop"
  rm_file "$home/.local/share/icons/hicolor/scalable/apps/projecty-app.svg"
else
  # Windows（Git Bash）：桌面快捷方式由 PowerShell 建，也交给它删 —— 桌面可能在 OneDrive 重定向的位置。
  if command -v powershell.exe >/dev/null 2>&1 && command -v iconv >/dev/null 2>&1 \
     && command -v base64 >/dev/null 2>&1; then
    ps_script="[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new(\$false)
\$desk = [Environment]::GetFolderPath('Desktop')
if (\$desk) {
  foreach (\$old in @('Projecty Agent')) {
    \$p = Join-Path \$desk (\$old + '.lnk')
    if (Test-Path -LiteralPath \$p) {
      if ('$(printf '%s' "$DRY")' -eq '1') { Write-Output \"[dry-run] 删除 \$p\" }
      else { Remove-Item -LiteralPath \$p -Force; Write-Output \"已删除 \$p\" }
    }
  }
}"
    enc="$(printf '%s' "$ps_script" | iconv -f UTF-8 -t UTF-16LE | base64 | tr -d '\n')"
    out="$(powershell.exe -NoProfile -NonInteractive -EncodedCommand "$enc" 2>/dev/null)" || true
    printf '%s\n' "$out" | while IFS= read -r line; do [ -n "$line" ] && info "$line"; done
  else
    warn "本机没有 powershell / iconv / base64，桌面快捷方式没删 —— 自己删一下 ~/Desktop/Projecty Agent.lnk"
  fi
fi

# ---- 4. 配置、日志、更新暂存（都在 ~/.projecty 根下，逐项删；用户数据留着）----
step "删除配置与运行痕迹"
rm_file "$BASE_DIR/projecty.toml"
rm_file "$BASE_DIR/agentd-ingest.json"
for f in "$BASE_DIR"/projecty.log "$BASE_DIR"/projecty.log.*; do
  [ -e "$f" ] || continue
  rm_file "$f"
done
rm_dir "$BASE_DIR/update"
rm_dir "$BASE_DIR/tmp"
rm_dir "$BASE_DIR/projecty-state"

# ---- 5. 还挂着 projecty 条目的客户端配置：只报告，不擅自改 ----
step "检查 AI 客户端配置"
found=0
for f in \
  "$home/.claude.json" \
  "$home/.codex/config.toml" \
  "$home/.cursor/mcp.json" \
  "$home/.cursor/cli-config.json" \
  "$home/.pi/agent/mcp.json" \
  "$home/.qwen/settings.json" \
  "$home/.kimi-code/mcp.json" \
  "$home/.codeium/windsurf/mcp_config.json" \
  "$home/.workbuddy-ai/mcp.json" \
  "$home/.config/Claude/claude_desktop_config.json" \
  "$home/Library/Application Support/Claude/claude_desktop_config.json"
do
  if [ -f "$f" ] && grep -qi 'projecty' "$f" 2>/dev/null; then
    info "还有 projecty 条目：$f（自行删掉那一条；原文件备份在 $f.bak）"
    found=1
  fi
done
if [ -n "${APPDATA:-}" ]; then
  f="$APPDATA/Claude/claude_desktop_config.json"
  if [ -f "$f" ] && grep -qi 'projecty' "$f" 2>/dev/null; then
    info "还有 projecty 条目：$f（自行删掉那一条；原文件备份在 $f.bak）"
    found=1
  fi
fi
[ "$found" = "0" ] && info '没发现还挂着 projecty 的客户端配置'

# ---- 6. 收尾 ----
step "卸载完成"
cat <<EOF
  已删：程序文件 / 桌面入口 / 配置 / 日志 / 更新暂存
  保留：
    $BASE_DIR/projecty/    历史、记忆、会话、技能开关、定时任务
    $BASE_DIR/skills/      用户技能
    $BASE_DIR/bin/officecli$EXE   （另一个产品）
    WebView2 运行时（Edge 系统组件，别的程序也在用）

  想把用户数据也清掉：确认里面没有要留的东西后，手动 rm -rf $BASE_DIR
EOF
