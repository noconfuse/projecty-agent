#!/usr/bin/env bash
# 打「Projecty Agent」独立发行包 —— 只负责助手二进制，不碰网站端镜像。
#
# 产物（都在 dist/）：
#   dist/client-bin/projecty-<platform>[.exe]   四平台助手二进制
#   dist/client-bin/WebView2Loader.dll          Windows 桌面窗口必需
#   dist/client-updates.json                    签名后的更新清单
#
# 流程：
#   1. 构建 agentd/ui-app 的 SPA（build.rs 会把它编进二进制）
#   2. 拉取内置 OfficeCLI 到 agentd/vendor/
#   3. 交叉编译四平台 projecty
#   4. 签名清单，连同二进制一起发布到 GitHub Release
#
# 用法：
#   ./scripts/release.sh                 # 版本号取当天日期，如 v2026.11.25
#   ./scripts/release.sh v1.2.0          # 指定版本号
#   PROJECTY_RELEASE_REPO=owner/repo ./scripts/release.sh   # 覆盖发行仓库
#
# 依赖（一次性装，本脚本不负责自动安装）：
#   brew install zig mingw-w64
#   cargo install cargo-zigbuild
#   rustup target add aarch64-apple-darwin x86_64-apple-darwin x86_64-pc-windows-gnu x86_64-unknown-linux-gnu
#   npm install（在 agentd/ui-app/ 下）
#   gh auth login（发布 Release）
#   PROJECTY_UPDATE_PUBKEY=<keygen 打印的公钥>
#
# ⚠️ 签名私钥是发行方资产，不进仓库。默认从 ~/.projecty/updates-signing.pem 读。
set -euo pipefail

# bash 3.2（macOS 自带，CI macos-latest 默认 LANG=en_US.UTF-8）在 UTF-8 locale
# 下会把紧跟 `$var` 的多字节字符（如全角括号）吞进变量名，配合 set -u 直接报
# unbound variable 退出。强制 C locale 后标识符只按 ASCII 解析，中文输出不受影响。
export LC_ALL=C

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

VERSION="${1:-v$(date '+%Y.%m.%d')}"

UPDATE_RELEASE_ENV="${PROJECTY_UPDATE_RELEASE_ENV:-$HOME/.projecty/update-release.env}"
if [ -f "$UPDATE_RELEASE_ENV" ]; then
  # shellcheck disable=SC1090
  . "$UPDATE_RELEASE_ENV"
fi

# 官方通道 = GitHub Releases。清单与二进制挂在同一个 Release，
# releases/latest/download/<asset> 给安装脚本和客户端提供稳定地址。
RELEASE_REPO="${PROJECTY_RELEASE_REPO:-noconfuse/projecty-agent}"
RELEASE_BASE="https://github.com/$RELEASE_REPO/releases"
CLIENT_MANIFEST_URL="${PROJECTY_CLIENT_MANIFEST_URL:-$RELEASE_BASE/latest/download/client-updates.json}"
UPDATE_SIGNING_KEY="${UPDATE_SIGNING_KEY:-$HOME/.projecty/updates-signing.pem}"

DIST="$ROOT/dist"
BIN_DIR="$DIST/client-bin"
MANIFEST="$DIST/client-updates.json"

step() { printf '\n\033[1m==> %s\033[0m\n' "$*"; }
info() { printf '    %s\n' "$*"; }
warn() { printf '\033[33m    ⚠️  %s\033[0m\n' "$*" >&2; }
die()  { printf '\n\033[31m✗ %s\033[0m\n' "$*" >&2; exit 1; }

command -v cargo >/dev/null 2>&1 || die "未找到 cargo。"
command -v python3 >/dev/null 2>&1 || die "未找到 python3。"
command -v gh >/dev/null 2>&1 || die "未找到 gh（GitHub CLI）。"
gh auth status >/dev/null 2>&1 || die "gh 未登录：先跑 gh auth login。"
[ -n "${PROJECTY_UPDATE_PUBKEY:-}" ] || die "缺少 PROJECTY_UPDATE_PUBKEY（keygen 打印的公钥）。"
[ -f "$UPDATE_SIGNING_KEY" ] || die "缺少签名私钥：$UPDATE_SIGNING_KEY"
[ -d "$ROOT/agentd/ui-app/node_modules" ] || die "助手 UI 依赖未安装：先跑 cd agentd/ui-app && npm install"

rm -rf "$BIN_DIR"
mkdir -p "$BIN_DIR"

step "构建助手界面（agentd/ui-app）"
npm --prefix "$ROOT/agentd/ui-app" run build

step "拉取内置 OfficeCLI（agentd/vendor/）"
"$ROOT/scripts/fetch-office.sh" --all

cross_compile() {
  # ⚠️ 这里刻意不用 `local` 声明多个变量：部分 sh/bash 组合只会处理第一个赋值，
  #    其余变量保持 unset，配合 set -u 会在后续引用时直接中止（CI 上踩过）。
  tgt="$1"
  plat=""
  src=""
  dst=""
  strip_note=""
  case "$tgt" in
    aarch64-apple-darwin)       plat="darwin-arm64" ;;
    x86_64-apple-darwin)        plat="darwin-amd64" ;;
    x86_64-pc-windows-gnu)      plat="windows-amd64" ;;
    x86_64-unknown-linux-gnu)   plat="linux-amd64" ;;
    *) die "未知编译目标：$tgt" ;;
  esac

  step "交叉编译 projecty（${plat}）"
  if [ "$tgt" = "x86_64-unknown-linux-gnu" ]; then
    PROJECTY_VERSION="$VERSION" \
      PROJECTY_CLIENT_MANIFEST_URL="$CLIENT_MANIFEST_URL" \
      PROJECTY_UPDATE_PUBKEY="${PROJECTY_UPDATE_PUBKEY:-}" \
      cargo zigbuild --release --manifest-path "$ROOT/Cargo.toml" -p projecty-agentd --target "$tgt" \
      || { warn "$tgt 编译失败，跳过"; return 0; }
  else
    PROJECTY_VERSION="$VERSION" \
      PROJECTY_CLIENT_MANIFEST_URL="$CLIENT_MANIFEST_URL" \
      PROJECTY_UPDATE_PUBKEY="${PROJECTY_UPDATE_PUBKEY:-}" \
      cargo build --release --manifest-path "$ROOT/Cargo.toml" -p projecty-agentd --target "$tgt" \
      || { warn "$tgt 编译失败，跳过"; return 0; }
  fi

  src="$ROOT/target/$tgt/release/projecty"
  dst="$BIN_DIR/projecty-$plat"
  if [ "$tgt" = "x86_64-pc-windows-gnu" ]; then
    src="${src}.exe"
    dst="${dst}.exe"
  fi
  [ -f "$src" ] || { warn "$src 不存在，跳过"; return 0; }
  cp "$src" "$dst"
  chmod +x "$dst"

  # Windows 产物剥符号：省下来的十几 M 是每个 Windows 用户每次更新都要下的。
  if [ "$tgt" = "x86_64-pc-windows-gnu" ]; then
    local striper=""
    for c in x86_64-w64-mingw32-strip llvm-strip strip; do
      if command -v "$c" >/dev/null 2>&1; then striper="$c"; break; fi
    done
    if [ -n "$striper" ]; then
      src_size="$(du -h "$dst" | cut -f1 | tr -d ' ')"
      if "$striper" "$dst" 2>/dev/null; then
        strip_note="（${striper##*-} 剥符号 ${src_size} → $(du -h "$dst" | cut -f1 | tr -d ' ')）"
      else
        warn "$striper 失败，这份保留符号"
      fi
    else
      warn "本机没有 strip，Windows 产物保留符号"
    fi
  fi

  # macOS 上 ad-hoc 签名，避免从浏览器下载后被 Gatekeeper 拦。
  if [[ "$tgt" == *apple-darwin* ]] && command -v codesign >/dev/null 2>&1; then
    codesign --force --sign - "$dst" >/dev/null 2>&1 || true
  fi
  info "✓ $(basename "$dst")$strip_note"
}

step "带上 Windows 桌面窗口用的 WebView2Loader.dll"
cross_compile aarch64-apple-darwin
cross_compile x86_64-apple-darwin
cross_compile x86_64-pc-windows-gnu
cross_compile x86_64-unknown-linux-gnu

if [ -f "$BIN_DIR/projecty-windows-amd64.exe" ]; then
  loader_dll="$(find "$ROOT/target/x86_64-pc-windows-gnu/release/build" \
      -type f -name WebView2Loader.dll -path '*/out/x64/*' 2>/dev/null | head -n 1 || true)"
  [ -n "$loader_dll" ] || die "Windows 的 projecty.exe 编出来了，但没找到 WebView2Loader.dll。"
  cp "$loader_dll" "$BIN_DIR/WebView2Loader.dll"
  info "✓ WebView2Loader.dll"
else
  info "本次没有 windows-amd64 的 projecty，DLL 也不带"
fi

count="$(find "$BIN_DIR" -maxdepth 1 -name 'projecty-*' -type f | wc -l | tr -d ' ')"
[ "$count" -gt 0 ] || die "四平台助手二进制一个都没编出来。请检查 target/ 权限与 rustup target。"

# ── 签名清单 + GitHub Release ─────────────────────────────────────
step "创建 GitHub Release（${VERSION}，草稿）"
if gh release view "$VERSION" --repo "$RELEASE_REPO" >/dev/null 2>&1; then
  warn "Release $VERSION 已存在，同名资产将被覆盖"
else
  gh release create "$VERSION" --repo "$RELEASE_REPO" --draft \
    --title "$VERSION" --notes "Projecty Agent $VERSION" \
    || die "创建 Release 失败"
fi

rm -f "$MANIFEST"
for bin_file in "$BIN_DIR"/projecty-*; do
  name="$(basename "$bin_file")"
  plat="${name#projecty-}"; plat="${plat%.exe}"
  sha="$(shasum -a 256 "$bin_file" | awk '{print $1}')"
  size="$(stat -f%z "$bin_file" 2>/dev/null || stat -c%s "$bin_file")"
  python3 "$ROOT/scripts/update-manifest.py" client-add \
    --key "$UPDATE_SIGNING_KEY" \
    --manifest "$MANIFEST" \
    --version "$VERSION" \
    --platform "$plat" \
    --url "$RELEASE_BASE/download/$VERSION/$name" \
    --sha256 "$sha" \
    --size "$size" \
    ${PROJECTY_CLIENT_REQUIRES_FULL_INSTALL:+--requires-full-install} \
    || die "client-add 失败（${plat}）"
done

step "上传资产到 GitHub Release"
assets=("$BIN_DIR"/* "$MANIFEST")
for script_name in install.sh install.ps1 uninstall.sh uninstall.ps1; do
  assets+=("$ROOT/agentd/$script_name")
done
gh release upload "$VERSION" "${assets[@]}" --repo "$RELEASE_REPO" --clobber \
  || die "上传资产失败"

step "发布 Release"
is_draft="$(gh release view "$VERSION" --repo "$RELEASE_REPO" --json isDraft --jq .isDraft)"
if [ "$is_draft" = "true" ]; then
  gh release edit "$VERSION" --repo "$RELEASE_REPO" --draft=false \
    || die "发布 Release 失败"
fi

step "直链自检"
sleep 3
curl -fsSL --max-time 20 "$CLIENT_MANIFEST_URL" -o "$DIST/.client-checked.json" \
  && python3 "$ROOT/scripts/update-manifest.py" verify --key "$UPDATE_SIGNING_KEY" --manifest "$DIST/.client-checked.json" >/dev/null \
  && grep -q "\"$VERSION\"" "$DIST/.client-checked.json" \
  && info "✓ 清单已发布并验签通过：$CLIENT_MANIFEST_URL" \
  || warn "清单直链自检未通过（GitHub 可能有缓存延迟）：$CLIENT_MANIFEST_URL"
rm -f "$DIST/.client-checked.json"

printf '\n==> 完成：%s\n' "$VERSION"
printf '    二进制：%s\n' "$BIN_DIR"
[ -f "$MANIFEST" ] && printf '    清单：  %s\n' "$MANIFEST"
printf '    Release：%s/tag/%s\n' "$RELEASE_BASE" "$VERSION"
