//! 敏感文件判定。
//!
//! 用户 2026-10-17：「`.env` 的数据按理说默认是不让助手访问的」。查下来当时是
//! **零拦截**：`read_file` 直接给全文、`grep` 把匹配行（含值）贴进上下文、
//! `cat .env` 连确认都不弹。
//!
//! # 市面上怎么做的（2026-10-17 查证官方文档）
//!
//! - **Claude Code**：安全文档里**没有**默认的敏感文件黑名单，`cat` 属只读命令可直接跑；
//!   要拦只能自己写 `permissions.deny`。
//! - **Cursor**：`.cursorignore` 走 `.gitignore` 语法；**全局忽略列表默认是空的**，
//!   官方只是「建议」你加 `**/.env`。
//! - **aider**：只把 git 跟踪的文件放进上下文 ⇒ `.env` 被 `.gitignore` 挡住就天然进不去。
//! - 脱敏型工具（LocalGuard 这类代理）在请求出口把 key 打码、回复里再还原。
//!
//! ⇒ 主流其实**基本都能直接读**。我们比它们严一档：命中就问一次。
//!
//! # 三档（2026-10-23 收敛为「按 `Access` 分流」）
//!
//! - **默认权限**（`workdir_write`）：工作目录里**非敏感**文件直接读写；敏感文件要授权
//!   （命令本身只有碰到敏感文件、或带删除动作才问，见 `approval` 模块头）；目录外也要授权。
//! - **完全访问**（`full_access`）：敏感文件也不问，目录外也可读写。
//! - **只读**（`read_only`）：敏感文件直接拒，写类和命令都不给。
//!
//! **三种自动化（定时任务 / 群派活 / 无人值守）各自可配**（2026-10-23 用户）：
//! 定时任务 = `Job.access`、群机器人 = 机器人配置的 `access`、无人值守 = 承接会话的
//! `Thread.access`。它们没人守着 ⇒ 只要碰到「要授权」的一律**拒**
//! （`approval::ensure_allowed`），所以默认档下敏感文件天然进不来。
//! 人在工作台里的会话用输入框底栏那枚开关（默认「默认权限」档）。
//!
//! 曾经做过「允许 / 允许但打码 / 拒绝」三档，用户当天就要求砍掉打码那档
//! （「简单点处理吧」）—— 打码之后模型拿到的是 `***`，改文件会把真值写坏，
//! 中间档反而比两档更难说清楚。
//!
//! ⚠️ 判据只能是**文件名**。用户把 key 写在 `config.py` 里就抓不到；想靠内容正则
//!    （`sk-` / `AKIA` / `BEGIN PRIVATE KEY`）误报多，而且「先读才能判」——读完
//!    已经进上下文了。这里不假装能全拦住，只兜住**名字本身就说明问题**的那些。
//!
//! ⚠️ 这里是判定的**唯一出口**：`read_file` / `edit_file` / `write_file` / `grep` /
//!    `run_command` 全走它，别各写一份。

/// `.env.example` / `.env.sample` / `.env.template` / `.env.dist` 是**模板**，
/// 里面全是占位符 —— 而且是最常被读的文件。不排除的话每次都弹框，纯噪音。
fn is_env_template(name: &str) -> bool {
    [
        ".example",
        ".sample",
        ".template",
        ".dist",
        ".example.local",
    ]
    .iter()
    .any(|s| name.ends_with(s))
}

/// 文件名命中这些就按敏感处理 —— **只给真实路径用**。
///
/// `read_file` / `edit_file` / `write_file` 传进来的是确有其物的路径，按名字判既准又便宜。
/// 命令那条路（`run_command`）没有路径可传、只有命令原文，**不能**直接调这个 ——
/// 见 [`command_touches`]。
///
/// 一律先转小写再比 —— macOS 上 `.ENV` 和 `.env` 是同一个文件。
pub fn is_sensitive(rel: &str) -> bool {
    let p = rel.replace('\\', "/").to_ascii_lowercase();
    let name = p.rsplit('/').next().unwrap_or(p.as_str());

    let template = is_env_template(name);
    // `.env` / `.env.local` / `.env.production` …；`.envrc` 里也常放 token
    if !template && (name == ".env" || name.starts_with(".env.") || name == ".envrc") {
        return true;
    }
    // 各种「本地凭据」文件：包管理器 token、ftp、psql、git 明文凭据、basic auth
    if matches!(
        name,
        ".npmrc" | ".netrc" | ".pgpass" | ".git-credentials" | ".htpasswd"
    ) {
        return true;
    }
    // SSH 私钥（`.pub` 是公钥，不算敏感）
    let ssh_key = name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_ecdsa")
        || name.starts_with("id_dsa");
    if ssh_key && !name.ends_with(".pub") {
        return true;
    }
    // 常见的「凭据 / 机密」文件名
    if matches!(
        name,
        "credentials" | "credentials.json" | "secrets.json" | "secrets.yml" | "secrets.yaml"
    ) {
        return true;
    }
    // 扩展名：证书私钥 / 密钥库
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    if matches!(
        ext,
        "pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "ppk" | "kdbx"
    ) {
        return true;
    }
    // AWS 的凭据文件没有扩展名，只能靠路径认
    p.ends_with("/.aws/credentials")
}

/// 把一条命令切成 token —— **命令原文里「出现了什么」只能这么认**，两个判据共用：
/// [`command_touches`]（碰到哪个敏感文件）和 `assistant::approval::command_deletes`（有没有删除动作）。
///
/// 分分隔符 = 空白 + shell 元字符（`|` `;` `&` 括号 尖括号 `=`），引号剥掉：
/// `bash -c "rm -rf a"` 里的 `rm` 照样认得出来。反引号和 `{}` 不单独切（`{}` 留在
/// token 里不影响动词比对）。
///
/// ⚠️ 这是**文本级**判据，认的是「命令原文里写了什么」：动词没写在原文里就看不见
///    （命令是从别处传来的变量 `$CMD`、脚本里的 API `os.remove(...)`、`bash clean.sh`）。
///    别把它当安全边界用。
pub fn command_tokens(cmd: &str) -> impl Iterator<Item = &str> {
    cmd.split(|c: char| {
        c.is_whitespace() || matches!(c, '|' | ';' | '&' | '(' | ')' | '<' | '>' | '=')
    })
    .map(|raw| raw.trim_matches(|c| c == '"' || c == '\'' || c == '`'))
}

/// 读 / 碰文件的程序：**紧跟其后的位置参数**是在操作那个文件。
///
/// 只用来救歧义大的文件名（`cat server.key` 该拦），不参与无歧义那档。
/// ⚠️ 文本级：原文里没写出来的动词（`bash clean.sh`）看不见。
const FILE_PROGRAMS: &[&str] = &[
    "cat", "bat", "less", "more", "head", "tail", "strings", "xxd", "od", "base64", "openssl",
    "gpg", "cp", "mv", "rm", "scp", "rsync", "zip", "unzip", "tar", "vim", "vi", "nano", "code",
    "subl", "chmod", "chown", "stat", "file", "shasum", "sha256sum", "sed", "awk",
];

/// 这条命令会不会碰到敏感文件？（`cat .env` / `grep -i key .env` / `cp .env /tmp`）
///
/// 命中就返回那个路径，让确认框能说清「因为要读 `.env` 才问你」。
///
/// ⚠️ **别拿 [`is_sensitive`] 直接判命令原文里的 token**（2026-11-15 之前就是这么干的）：
/// 那条判据按扩展名认，`python` 里的 `e.key`、`grep` 的搜索词 `credentials` 全都被当成
/// 私钥 / 凭据文件，跑一次脚本弹一次框。误报一多，人就开始无脑点「允许」，
/// 真碰到 `.env` 时也不看了 —— 误报会把真拦截一起废掉。
///
/// 所以这里分两步：先剥掉**脚本正文**（heredoc 与 `-c`/`-e` 后面那段是代码，不是参数），
/// 再按「名字的歧义度」分两档判（见 [`is_sensitive_in_command`]）。
pub fn command_touches(cmd: &str) -> Option<String> {
    let text = strip_script_text(cmd);
    let mut prev: Option<&str> = None;
    for t in command_tokens(&text) {
        if t.is_empty() {
            continue;
        }
        // `-x` 是开关；`./a` / `../a` 是路径，别当开关跳掉
        if t.starts_with('-') && !t.starts_with("./") && !t.starts_with("../") {
            continue;
        }
        if is_sensitive_in_command(t, prev) {
            return Some(t.to_string());
        }
        prev = Some(t);
    }
    None
}

/// 命令里的一个 token 是不是在指向敏感文件。`prev` 是它前一个位置参数（用来认 `cat` 这类动词）。
///
/// 两档：
/// - **无歧义**：名字本身就说明问题（`.env` / `id_rsa` / `*.pem` / `.aws/credentials`…）⇒ 照判。
/// - **歧义大**：只靠「像不像路径」判 —— `*.key`、`*.jks`、裸词 `credentials` 这些在代码里满地都是
///   （`e.key`、`obj.key`、grep 的搜索词）。带目录分隔（`tls/server.key`）或紧跟 `cat` 这类动词
///   （`cat server.key`）才算；裸着出现（`grep "obj.key" src/`）放过。
fn is_sensitive_in_command(t: &str, prev: Option<&str>) -> bool {
    // 代码味字符：真文件名里几乎不出现，出现就说明这是表达式 / 字面量 / 字典键
    if t
        .chars()
        .any(|c| matches!(c, '[' | ']' | '{' | '}' | ':' | ',' | '"' | '\'' | '`'))
    {
        return false;
    }
    let p = t.replace('\\', "/").to_ascii_lowercase();
    let name = p.rsplit('/').next().unwrap_or(p.as_str());
    if name.is_empty() {
        return false;
    }

    // —— 无歧义：名字本身就是结论 ——
    if !is_env_template(name) && (name == ".env" || name.starts_with(".env.") || name == ".envrc") {
        return true;
    }
    if matches!(
        name,
        ".npmrc" | ".netrc" | ".pgpass" | ".git-credentials" | ".htpasswd"
    ) {
        return true;
    }
    let ssh_key = name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_ecdsa")
        || name.starts_with("id_dsa");
    if ssh_key && !name.ends_with(".pub") {
        return true;
    }
    if p.ends_with("/.aws/credentials") {
        return true;
    }
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    if matches!(ext, "pem" | "p12" | "pfx" | "ppk" | "kdbx") {
        return true;
    }

    // —— 歧义大：得像个路径才判 ——
    let ambiguous = matches!(ext, "key" | "jks" | "keystore")
        || matches!(
            name,
            "credentials" | "credentials.json" | "secrets.json" | "secrets.yml" | "secrets.yaml"
        );
    if !ambiguous {
        return false;
    }
    if p.contains('/') {
        return true;
    }
    prev.is_some_and(|v| {
        let v = v.to_ascii_lowercase();
        FILE_PROGRAMS.contains(&v.as_str())
    })
}

/// 把**脚本正文**从命令里剥掉：`python3 - <<'PY' … PY` 的正文、`-c`/`-e` 后面那段字符串。
///
/// 那些是代码，不是命令的位置参数 —— 里面的 `e.key`、`.env` 只是字面量。
/// 只服务于 [`command_touches`]；`command_deletes` 的动词识别照旧看原文（本来也看不见脚本里
/// 的 `os.remove`，行为不变）。
fn strip_script_text(cmd: &str) -> String {
    let mut out = String::with_capacity(cmd.len());
    let mut lines = cmd.lines();
    while let Some(line) = lines.next() {
        let rest = strip_text_quotes(&strip_inline_scripts(line));
        out.push_str(&rest);
        out.push('\n');
        let Some(tag) = heredoc_tag(&rest) else {
            continue;
        };
        // 正文整段跳过，直到结束标记那一行（含）
        for l in lines.by_ref() {
            if l.trim() == tag {
                break;
            }
        }
    }
    out
}

/// 这一行有没有起一段 heredoc（`<<EOF` / `<<'PY'` / `<<-SQL`），有就回它的结束标记。
///
/// 只认「标记是带引号的」或「至少两个字符、全是字母/数字/下划线」——
/// `x << 2` 这种位移表达式不会被误当成 heredoc 吞掉后面整段。
fn heredoc_tag(line: &str) -> Option<String> {
    let idx = line.find("<<")?;
    let rest = line[idx + 2..].strip_prefix('-').unwrap_or(&line[idx + 2..]);
    let rest = rest.trim_start();
    let first = rest.chars().next()?;
    let (tag, quoted) = if first == '\'' || first == '"' {
        let body = &rest[1..];
        (&body[..body.find(first)?], true)
    } else {
        let end = rest
            .find(|c: char| {
                c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | '(' | ')')
            })
            .unwrap_or(rest.len());
        (&rest[..end], false)
    };
    let ok = if quoted {
        !tag.is_empty()
    } else {
        tag.len() >= 2 && tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    ok.then(|| tag.to_owned())
}

/// 把 `-c` / `-e` / `--eval` 后面紧跟的那个引号参数整段删掉（`python3 -c "…"`、`sed -e 's/.env//'`）。
fn strip_inline_scripts(line: &str) -> String {
    let mut s = line.to_owned();
    for flag in ["-c", "-e", "--eval", "--command"] {
        let mut from = 0;
        while let Some(rel) = s[from..].find(flag) {
            let at = from + rel;
            let boundary = at == 0
                || s[..at]
                    .chars()
                    .last()
                    .is_some_and(|c| c.is_whitespace() || matches!(c, '|' | ';' | '&' | '(' | '='));
            let after = at + flag.len();
            let ws = s[after..].len() - s[after..].trim_start().len();
            let q_at = after + ws;
            let Some(q) = s[q_at..].chars().next() else {
                break;
            };
            if !boundary || (q != '"' && q != '\'') {
                from = after;
                continue;
            }
            let Some(end_rel) = close_quote(&s[q_at + 1..], q) else {
                break;
            };
            s.replace_range(q_at..q_at + 1 + end_rel + 1, "");
            from = q_at;
        }
    }
    s
}

/// 从 `rest` 里找配对的那个引号，回它相对 `rest` 的下标（双引号认 `\"` 转义）。
fn close_quote(rest: &str, q: char) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' && q == '"' {
            escaped = true;
            continue;
        }
        if c == q {
            return Some(i);
        }
    }
    None
}

/// 把**内部带空白**的引号串整段删掉：那是自然语言 / 代码片段（`git commit -m "顺手把 .env 补上"`、
/// `echo "要不要读 .env"`），不是路径。
///
/// 不带空白的引号串留着（`cat "server.key"` 得照样判）；带空格的路径（`cat "my server.key"`）
/// 在代码库里罕见，宁可漏这一个也不让提交信息每次弹框。
fn strip_text_quotes(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < line.len() {
        let c = line[i..].chars().next().unwrap();
        if c == '"' || c == '\'' {
            if let Some(rel) = close_quote(&line[i + 1..], c) {
                let body = &line[i + 1..i + 1 + rel];
                if body.chars().any(char::is_whitespace) {
                    out.push(' ');
                    i += 1 + rel + 1;
                    continue;
                }
            }
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_files_are_sensitive() {
        for p in [
            ".env",
            ".env.local",
            ".env.production",
            "config/.env",
            "a/b/.env.staging",
            ".envrc",
            ".ENV",
        ] {
            assert!(is_sensitive(p), "{p} 该算敏感");
        }
    }

    /// 模板文件不算敏感：`.env.example` 是最常被读的那个，每次都问就是纯噪音。
    #[test]
    fn env_templates_are_not_sensitive() {
        for p in [
            ".env.example",
            ".env.sample",
            ".env.template",
            ".env.dist",
            "config/.env.example",
        ] {
            assert!(!is_sensitive(p), "{p} 是模板，不该问");
        }
    }

    #[test]
    fn keys_and_credentials_are_sensitive() {
        for p in [
            "server.pem",
            "tls/server.key",
            "id_rsa",
            "~/.ssh/id_ed25519",
            ".npmrc",
            ".netrc",
            "credentials.json",
            "secrets.yml",
            ".aws/credentials",
            "store.jks",
        ] {
            assert!(is_sensitive(p), "{p} 该算敏感");
        }
    }

    #[test]
    fn ordinary_source_files_are_not_sensitive() {
        for p in [
            "src/main.rs",
            "README.md",
            "config.example.ts",
            "id_rsa.pub",
            "package.json",
            "notes.txt",
            "src/env.ts",
        ] {
            assert!(!is_sensitive(p), "{p} 不该算敏感");
        }
    }

    #[test]
    fn command_touches_finds_env_paths() {
        assert_eq!(command_touches("cat .env").as_deref(), Some(".env"));
        assert_eq!(
            command_touches("grep -i key config/.env").as_deref(),
            Some("config/.env")
        );
        assert_eq!(command_touches("ls -la"), None);
        assert_eq!(command_touches("cargo test -p projecty-agentd"), None);
    }

    /// 命令里的**代码片段 / 搜索词 / 提交信息**不是文件 —— 2026-11-15 用户报的 `e.key`。
    ///
    /// 这条是一类问题的守门：判据只看「是不是在指向一个文件」，不看「原文里出现过这串字符」。
    #[test]
    fn code_fragments_in_commands_are_not_files() {
        for cmd in [
            r#"python3 -c "for e in events: print(e.key)""#,
            "python3 - <<'PY'\nfor e in d:\n    k = e.key\nPY",
            "python3 - <<'PY' && echo ok\nimport os\nprint(x.key)\nPY",
            r#"grep -rn "credentials" agentd/src"#,
            r#"grep -rn "obj.key" src/"#,
            r#"git commit -m "顺手把 .env 说明补上""#,
            r#"echo "要不要读 .env""#,
        ] {
            assert_eq!(command_touches(cmd), None, "{cmd} 不该命中");
        }
    }

    /// 真在读敏感文件的命令照旧要问 —— 修误报不能把真拦截一起放过。
    #[test]
    fn real_sensitive_paths_in_commands_still_hit() {
        for (cmd, want) in [
            ("cat .env", ".env"),
            ("cp .env /tmp", ".env"),
            ("rm .env", ".env"),
            ("cat server.key", "server.key"),
            ("cat tls/server.key", "tls/server.key"),
            ("cat ~/.ssh/id_rsa", "~/.ssh/id_rsa"),
            ("openssl rsa -in server.pem", "server.pem"),
        ] {
            assert_eq!(command_touches(cmd).as_deref(), Some(want), "{cmd}");
        }
    }
}
