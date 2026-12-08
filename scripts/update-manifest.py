#!/usr/bin/env python3
"""生成 / 更新 Projecty Agent 的签名更新清单（`client-updates.json`）。

客户端只认**签名过的**清单：更新源被改就能把用户指到一个内容被替换的包。
签名把「谁能发版」钉回发行方私钥。

用法：

    # 1. 一次性生成签名密钥（私钥不进仓库，公钥经 PROJECTY_UPDATE_PUBKEY 编进安装包）
    ./scripts/update-manifest.py keygen --key ~/.projecty/updates-signing.pem

    # 2. release.sh 会为每个平台调用 client-add（一般不用手跑）
    ./scripts/update-manifest.py client-add \
      --key ~/.projecty/updates-signing.pem \
      --manifest dist/client-updates.json \
      --version v2026.11.20 \
      --platform darwin-arm64 \
      --url https://example.com/projecty-darwin-arm64 \
      --sha256 0123abcd

依赖：python3（标准库）+ OpenSSL 3（`openssl pkeyutl` 支持 Ed25519）。
macOS 自带的 LibreSSL 不支持 Ed25519 —— `brew install openssl@3` 后：
    OPENSSL=$(brew --prefix openssl@3)/bin/openssl ./scripts/update-manifest.py ...

清单规范见网站端的 system/manifest.rs（不在本仓库）：
  · 签名对象 = 去掉 `signature` 后的 canonical JSON（key 递归排序、无空白、UTF-8 原样）；
  · 签名算法 = Ed25519，`signature.sig` 为 base64（标准字母表）。
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

DEFAULT_KEY_ID = "update-2026"


def openssl_bin() -> str:
    return os.environ.get("OPENSSL", "openssl")


def run_openssl(args: list[str], stdin: bytes | None = None) -> bytes:
    try:
        result = subprocess.run([openssl_bin(), *args], input=stdin, capture_output=True, check=False)
    except FileNotFoundError:
        sys.exit("找不到 openssl，请先安装 OpenSSL 3（macOS: brew install openssl@3）")
    if result.returncode != 0:
        sys.exit(f"openssl {' '.join(args)} 失败：{result.stderr.decode(errors='replace').strip()}")
    return result.stdout


def canonical_bytes(manifest: dict) -> bytes:
    unsigned = {key: value for key, value in manifest.items() if key != "signature"}
    # 与 Rust 侧 serde_json::Map(BTreeMap) 的 to_string 对齐：
    # 递归 key 排序、无空白、非 ASCII 原样输出（不转 \uXXXX）。
    return json.dumps(unsigned, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")


def public_key_b64(private_key: Path) -> str:
    der = run_openssl(["pkey", "-in", str(private_key), "-pubout", "-outform", "DER"])
    # Ed25519 SubjectPublicKeyInfo 的最后一层就是 32 字节裸公钥。
    return base64.b64encode(der[-32:]).decode("ascii")


def command_keygen(args: argparse.Namespace) -> None:
    key = Path(args.key).expanduser()
    if key.exists() and not args.force:
        sys.exit(f"{key} 已存在。换路径，或加 --force 覆盖（覆盖后所有已发布清单都会验签失败）。")
    key.parent.mkdir(parents=True, exist_ok=True)
    run_openssl(["genpkey", "-algorithm", "ed25519", "-out", str(key)])
    key.chmod(0o600)
    print(f"私钥已写入 {key}（权限 600，不要提交、不要发给客户）")
    print()
    print("把下面这行公钥编进后端（release.sh 的 build arg 或运行期环境变量）：")
    print()
    print(f"PROJECTY_UPDATE_PUBKEY={public_key_b64(key)}")


def command_client_add(args: argparse.Namespace) -> None:
    """客户端清单（agentd 二进制）：单版本 + 各平台条目。

    同一版本反复调用 = 合并平台条目（分平台多次上传，最后一步签出来才是完整的）；
    换了版本号 = 整个 platforms 重写（客户端清单永远只指「当前最新版」，不留历史）。
    """
    key = Path(args.key).expanduser()
    if not key.exists():
        sys.exit(f"签名私钥不存在：{key}。先跑 `{sys.argv[0]} keygen --key {key}`")

    manifest_path = Path(args.manifest)
    if manifest_path.exists():
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    else:
        manifest = {}

    platforms = manifest.get("platforms") or {}
    if manifest.get("version") != args.version:
        # 换版本发布：旧版本的平台条目全部作废，从空表开始攒。
        platforms = {}
        if platforms is None:
            platforms = {}

    entry = {"url": args.url, "sha256": args.sha256}
    if args.size:
        entry["size"] = args.size
    platforms[args.platform] = entry
    manifest["platforms"] = platforms
    manifest["version"] = args.version
    if args.requires_full_install:
        manifest["requires_full_install"] = True
    elif "requires_full_install" in manifest:
        manifest.pop("requires_full_install", None)
    if args.notes:
        manifest["notes"] = args.notes
    manifest["published_at"] = datetime.now(timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z")

    canonical_path = manifest_path.with_suffix(manifest_path.suffix + ".canonical")
    canonical_path.write_bytes(canonical_bytes(manifest))
    try:
        signature = run_openssl(["pkeyutl", "-sign", "-rawin", "-inkey", str(key), "-in", str(canonical_path)])
    finally:
        canonical_path.unlink(missing_ok=True)
    manifest["signature"] = {
        "key_id": args.key_id,
        "sig": base64.b64encode(signature).decode("ascii"),
    }

    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    print(f"已写入 {manifest_path}：{args.version}（{len(manifest['platforms'])} 个平台）")
    for plat, item in sorted(manifest["platforms"].items()):
        print(f"  {plat:16} {item['url']}")
    print()
    print("下一步：把这个文件上传到厂商清单地址（助手 [update] manifest_url 指向的地方）。")


def command_verify(args: argparse.Namespace) -> None:
    manifest = json.loads(Path(args.manifest).read_text(encoding="utf-8"))
    signature = manifest.get("signature") or {}
    if not signature.get("sig"):
        sys.exit("清单没有 signature")
    pubkey = public_key_b64(Path(args.key).expanduser())
    pem = Path(args.manifest + ".pub.pem")
    # 从裸公钥拼回 DER SubjectPublicKeyInfo（固定前缀），交给 openssl 验签。
    der = bytes.fromhex("302a300506032b6570032100") + base64.b64decode(pubkey)
    pem.write_bytes(b"-----BEGIN PUBLIC KEY-----\n" + base64.encodebytes(der) + b"-----END PUBLIC KEY-----\n")
    sig_path = Path(args.manifest + ".sig")
    sig_path.write_bytes(base64.b64decode(signature["sig"]))
    canonical_path = Path(args.manifest + ".canonical")
    canonical_path.write_bytes(canonical_bytes(manifest))
    try:
        run_openssl(
            [
                "pkeyutl",
                "-verify",
                "-rawin",
                "-pubin",
                "-inkey",
                str(pem),
                "-in",
                str(canonical_path),
                "-sigfile",
                str(sig_path),
            ]
        )
    finally:
        pem.unlink(missing_ok=True)
        sig_path.unlink(missing_ok=True)
        canonical_path.unlink(missing_ok=True)
    print("验签通过")


def main() -> None:
    parser = argparse.ArgumentParser(description="生成 / 更新签名更新清单")
    sub = parser.add_subparsers(dest="command", required=True)

    keygen = sub.add_parser("keygen", help="生成 Ed25519 签名密钥并打印公钥")
    keygen.add_argument("--key", default="~/.projecty/updates-signing.pem")
    keygen.add_argument("--force", action="store_true")
    keygen.set_defaults(func=command_keygen)

    verify = sub.add_parser("verify", help="用私钥推导的公钥验一遍清单（自检）")
    verify.add_argument("--key", default="~/.projecty/updates-signing.pem")
    verify.add_argument("--manifest", default="dist/client-updates.json")
    verify.set_defaults(func=command_verify)

    client_add = sub.add_parser("client-add", help="向客户端清单（助手二进制）添加 / 更新一个平台条目")
    client_add.add_argument("--key", default="~/.projecty/updates-signing.pem")
    client_add.add_argument("--manifest", default="dist/client-updates.json")
    client_add.add_argument("--version", required=True, help="助手版本号，如 v2026.11.18")
    client_add.add_argument("--platform", required=True, help="如 darwin-arm64 / windows-amd64")
    client_add.add_argument("--url", required=True, help="该平台二进制的公开下载直链")
    client_add.add_argument("--sha256", required=True, help="该平台二进制的 sha256")
    client_add.add_argument("--size", type=int, help="字节数（可选，仅展示用）")
    client_add.add_argument("--notes", default="")
    client_add.add_argument("--requires-full-install", action="store_true",
                            help="标记该版本必须完整安装（如 Windows WebView2Loader.dll 变更），客户端只提示不自动换")
    client_add.add_argument("--key-id", default=DEFAULT_KEY_ID)
    client_add.set_defaults(func=command_client_add)

    args = parser.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
