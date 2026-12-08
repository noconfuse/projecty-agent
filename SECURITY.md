# 安全策略

## 报告漏洞

请**不要**开公开 issue。通过 GitHub 仓库的「Security → Report a vulnerability」
提交私密报告（Private Vulnerability Reporting），或直接联系仓库维护者。

报告请包含：受影响版本、复现步骤、影响范围。确认后会在修复版本中致谢。

## 支持范围

只处理最新 release 版本的问题。源码构建（`cargo run`）不在支持范围内。

## 设计前提

- Projecty Agent 是本地常驻进程，HTTP 服务默认只监听 `127.0.0.1`。
- 除自更新检查外，不会主动把本地数据上传到官方服务器。
- 审批、云端写门阀、操作审计是**本地策略**，用于约束 agent 行为，
  不等于系统级沙箱。高敏环境请配合操作系统权限与网络隔离使用。
