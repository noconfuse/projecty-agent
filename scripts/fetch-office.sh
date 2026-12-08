#!/usr/bin/env bash
# 把 OfficeCLI 拉到 `agentd/vendor/`，`build.rs` 会 include_bytes! 嵌进 agentd。
#
# 为什么是**构建期下载**而不是进 git：34MB × 4 个平台 ≈ 136MB，塞仓库没意义。
# 为什么是**内置**而不是运行期下载：用户 2026-10-27「直接内置，还要装什么装」——
#   设置页里不该出现「安装 Office 能力」这个动作。
#
# 用法：
#   scripts/fetch-office.sh                # 只下当前平台（日常开发够用）
#   scripts/fetch-office.sh --all          # 下 release.sh 交叉编译要的那几个
#   scripts/fetch-office.sh mac-arm64      # 指定某一个
#
# 版本用 `OFFICE_VERSION` 覆盖（默认钉死一个，保证构建可复现；`latest` 会漂）。
set -euo pipefail

VERSION="${OFFICE_VERSION:-v1.0.158}"
BASE="${OFFICE_BASE_URL:-https://github.com/iOfficeAI/OfficeCLI/releases/download/${VERSION}}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="$ROOT/agentd/vendor"

# release.sh 交叉编的平台（mac arm64 / mac x64 / win x64 / linux x64）
ALL=(officecli-mac-arm64 officecli-mac-x64 officecli-win-x64.exe officecli-linux-x64)

host_asset() {
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64)   echo officecli-mac-arm64 ;;
    Darwin-x86_64)  echo officecli-mac-x64 ;;
    Linux-x86_64)   echo officecli-linux-x64 ;;
    Linux-aarch64)  echo officecli-linux-arm64 ;;
    MINGW*|MSYS*|CYGWIN*) echo officecli-win-x64.exe ;;
    *) echo "" ;;
  esac
}

# 把 `mac-arm64` 这类简写补成完整资产名
normalize() {
  case "$1" in
    mac-arm64|mac-x64|linux-x64|linux-arm64) echo "officecli-$1" ;;
    win-x64)  echo officecli-win-x64.exe ;;
    win-arm64) echo officecli-win-arm64.exe ;;
    officecli-*) echo "$1" ;;
    *) echo "" ;;
  esac
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

case "${1:-}" in
  --all)  targets=("${ALL[@]}") ;;
  "")     a="$(host_asset)"
          [ -n "$a" ] || { echo "✗ 认不出这个平台（$(uname -s)-$(uname -m)）"; exit 1; }
          targets=("$a") ;;
  *)      a="$(normalize "$1")"
          [ -n "$a" ] || { echo "✗ 不认识的平台：$1（可用 mac-arm64 / mac-x64 / linux-x64 / linux-arm64 / win-x64）"; exit 1; }
          targets=("$a") ;;
esac

mkdir -p "$DEST"

# 网络重试封装：GitHub Releases 走 CDN，偶发 `curl (16) Error in the HTTP2
# framing layer`（代理/CDN 抖动）。这个错误码默认不在 curl 的重试列表里，
# 必须显式 --retry-all-errors 才会重拨 —— 否则几百字节的校验清单挂一次，
# 整个 release.sh 就 set -e 退出了（2026-11-17 踩到）。
fetch_retry() {
  curl -fsSL --connect-timeout 10 --max-time 60 \
    --retry 3 --retry-delay 2 --retry-all-errors "$@"
}

# 校验清单先拉一次（几个字节，省得每个文件都单独请求）。
# 拉不到但本地已有一份完整清单时继续用本地的 —— 四个二进制都在本地且哈希
# 匹配时，构建根本不需要网络，不该被 GitHub CDN 的一次抖动整个打挂（
# 2026-11-17 踩到：curl (16) 让 release.sh 在第一步就 set -e 退出）。
# 清单本身不参与安全校验，它只是「本地文件对不对」的比对基准；本地清单
# 若被破坏，下面的 sha256 比对会失败，不会让坏二进制蒙混过关。
SUMS="$DEST/.SHA256SUMS"
echo "→ 校验清单 $VERSION"
SUMS_TMP="$SUMS.part"
if fetch_retry "$BASE/SHA256SUMS" -o "$SUMS_TMP"; then
  mv "$SUMS_TMP" "$SUMS"
elif [ -s "$SUMS" ]; then
  rm -f "$SUMS_TMP"
  echo "  ⚠ 拉取失败（网络抖动），沿用本地已有清单：$(wc -l < "$SUMS" | tr -d ' ') 条"
else
  rm -f "$SUMS_TMP"
  echo "✗ 校验清单拉取失败，本地也没有缓存。检查网络后重试。"
  exit 1
fi

for asset in "${targets[@]}"; do
  out="$DEST/$asset"
  if [ -f "$out" ]; then
    want="$(awk -v n="$asset" '{ sub(/^\*/, "", $2) } $2 == n { print $1 }' "$SUMS")"
    if [ -n "$want" ] && [ "$(sha256_of "$out")" = "$want" ]; then
      echo "✓ $asset 已是最新（跳过下载）"
      continue
    fi
  fi
  echo "→ 下载 $asset"
  # ⚠️ 下到 .part 再 mv：中断时别留一个半截文件被下次的「已存在」判断当成完整件
  fetch_retry -o "$out.part" "$BASE/$asset"
  want="$(awk -v n="$asset" '{ sub(/^\*/, "", $2) } $2 == n { print $1 }' "$SUMS")"
  got="$(sha256_of "$out.part")"
  if [ -z "$want" ]; then
    echo "✗ 校验清单里没有 $asset —— 上游可能改了打包方式，先不装"; rm -f "$out.part"; exit 1
  fi
  if [ "$want" != "$got" ]; then
    echo "✗ $asset 校验失败（期望 ${want}，实际 ${got}）"; rm -f "$out.part"; exit 1
  fi
  chmod +x "$out.part"
  mv "$out.part" "$out"
  echo "✓ $asset  $(du -h "$out" | awk '{print $1}')"
done

echo
echo "搞定。现在 cargo build 会把它们嵌进 agentd（改过 vendor/ 会自动重编）。"
