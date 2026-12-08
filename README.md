# Projecty Agent

Projecty的桌面助手：本地会话、文件 / 终端操作、无人值守与定时任务、群机器人、ACP 接入，以及需求拆解可视化、云端写门阀等助手侧能力。

官网与网站端：<https://github.com/noconfuse/projecty>。

![Projecty Agent 运行时架构](docs/images/architecture.svg)

## 本仓库包含什么

| 目录 | 内容 |
| --- | --- |
| `agentd/` | Rust 桌面端与内置 agent loop（`projecty` 二进制） |
| `agentd/ui-app/` | 助手界面（SvelteKit，构建产物由 `agentd/build.rs` 内嵌） |
| `docs/` | 产品与设计文档 |

## 本地开发

```bash
# 先构建界面，Rust 构建脚本会读取 agentd/ui-app/build
cd agentd/ui-app && npm install && npm run build && cd ../..

cargo check -p projecty-agentd
cargo test -p projecty-agentd
```

## 打包发布

推送 `v*` 版本标签会触发 `.github/workflows/release.yml`，在 macOS runner 上交叉编译四平台产物并发布到 GitHub Releases；日常 push / PR 不执行发布构建。

首次使用前，在仓库的 **Settings → Secrets and variables → Actions** 配置：

- Secret `UPDATE_SIGNING_KEY_PEM`：完整的 `updates-signing.pem` 私钥内容。
- Variable `PROJECTY_UPDATE_PUBKEY`：与该私钥匹配的 base64 公钥。

```bash
git tag v0.1.0
git push origin v0.1.0
```

也可以在本地运行同一个发布脚本：

```bash
./scripts/release.sh            # 版本号取当天日期
./scripts/release.sh v1.2.0     # 指定版本号
```

脚本会先构建 UI、拉取 OfficeCLI，再交叉编译四平台 `projecty`；本地发布需要 `PROJECTY_UPDATE_PUBKEY`、`~/.projecty/updates-signing.pem` 私钥，以及已登录的 `gh`。

Release 资产包括四平台二进制、`WebView2Loader.dll`、签名清单和安装 / 卸载脚本。安装命令示例：

```bash
curl -fsSL https://github.com/noconfuse/projecty-agent/releases/latest/download/install.sh | PROJECTY_BASE=http://你的服务器:8080 sh
```

## 与网站端共享的资产

拆仓后这些文件不再是软链接，而是本仓库内的实体副本，改动需同步回网站端：

- `agentd/ui-app/src/lib/styles/{tokens,globals,components}.css`
- `agentd/ui-app/src/lib/wiki-render/core.ts`（markdown → 安全 HTML 的唯一内核）
- `agentd/ui-app/src/lib/auditActions.ts`（审计动作中文映射）
- `shared/mcp-adapter/src/tools.rs`（网站端工具清单副本，供穷尽性测试读取）

## 授权

Apache-2.0，见 [LICENSE](LICENSE)。商标权保留，第三方组件见 [NOTICE](NOTICE)。

## 安全

本地常驻进程，HTTP 服务默认只监听 `127.0.0.1`。漏洞请走私密渠道，见 [SECURITY.md](SECURITY.md)。

## 贡献

欢迎 issue 与 PR。改动提交前请跑：

```bash
cargo test -p projecty-agentd
cd agentd/ui-app && npm run check && npm test
```
