// 把 SPA 的构建产物(`agentd/ui-app/build/`)**整个**编进二进制。
//
// 为什么不能只 `include_str!(index.html)` + `ServeDir(_app)`(2026-10-19 踩到):
//   - `include_str!` 是**编译期**,`ServeDir` 是**运行期读磁盘** —— 两者天然会脱节:
//     改了前端只 `npm run build` 没重编 Rust ⇒ 新 index.html 的 hash 引用,磁盘上
//     只有新 hash 文件,而二进制里还是**旧** index.html ⇒ 引用的旧 hash 全 404 ⇒ 白屏。
//   - `ServeDir::new(concat!(env!("CARGO_MANIFEST_DIR"), "/ui-app/build/_app"))` 里的
//     `CARGO_MANIFEST_DIR` 是**编译机的绝对路径** —— 二进制发到别的机器上必然 404。
//
// 这个脚本遍历 build/ 生成 `OUT_DIR/spa_assets.rs`,内容是
//   pub static SPA_ASSETS: &[(&str, &[u8])] = &[("index.html", include_bytes!("…")), …];
// 由 `ui.rs` `include!` 进来。二进制自包含,index.html 和 _app 永远同一个 build 目录。
//
// 内置技能同样**整个目录**编进来(`agentd/skills/**` → `OUT_DIR/builtin_skills.rs`)。
// 一个技能一个目录,目录里就是业界规范的技能包结构:
//   SKILL.md / scripts/ / references/ / assets/
// 运行期由 `assistant::skills` 落盘到 `~/.projecty/builtin-skills/<stamp>/`,和磁盘技能
// 走同一套扫描/预览代码。文件名里带内容哈希 ⇒ 换了内置技能,二进制一升级,落盘目录
// 就是一个新 stamp,旧的会被清掉。
//
// ⚠️ 构建顺序:必须先 `cd agentd/ui-app && npm run build`,再 `cargo build`。
//    build/ 不存在时这里直接 panic —— 宁愿编不过,也别发一个白屏的二进制。

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let build_dir = manifest.join("ui-app/build");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));

    if !build_dir.is_dir() {
        panic!(
            "\n\n找不到 SPA 构建产物：{}\n\
             先跑：cd agentd/ui-app && npm install && npm run build\n\n",
            build_dir.display()
        );
    }

    // build/ 下任何文件变了都要重跑。⚠️ 只盯目录不够:`rerun-if-changed=<dir>` 在
    // 文件**内容**变但文件名不变时不可靠(index.html 就是固定名)⇒ 逐个文件也发一条。
    println!("cargo:rerun-if-changed={}", build_dir.display());
    // build.rs 自己变了也要重跑
    println!("cargo:rerun-if-changed=build.rs");

    let mut files: Vec<(String, PathBuf)> = Vec::new();
    collect(&build_dir, &build_dir, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));

    for (_, abs) in &files {
        println!("cargo:rerun-if-changed={}", abs.display());
    }

    let mut src = String::new();
    src.push_str("// 由 build.rs 生成,别手改。SPA 构建产物清单(路径 → 内容)。\n");
    writeln!(src, "pub static SPA_ASSETS: &[(&str, &[u8])] = &[").unwrap();
    for (rel, abs) in &files {
        // 路径分隔符统一成 `/`(Windows 上 join 出的是 `\`)
        let rel = rel.replace('\\', "/");
        writeln!(
            src,
            "    ({rel:?}, include_bytes!({:?})),",
            abs.to_string_lossy()
        )
        .unwrap();
    }
    src.push_str("];\n");

    let dest = out_dir.join("spa_assets.rs");
    std::fs::write(&dest, src).unwrap_or_else(|e| panic!("写 {} 失败:{e}", dest.display()));

    build_builtin_skills(&manifest, &out_dir);
    build_office_bundle(&manifest, &out_dir);
    embed_windows_icon(&manifest, &out_dir);
}

/// Windows：把 `assets/app-icon.ico` 编进 exe 的图标资源段。
///
/// ⚠️ 这一步**不能省、也不能静默失败**：没有 `.rsrc` 的 exe 照样能跑，但 Explorer 里、
///    开始菜单快捷方式上、用户手动「固定到任务栏」那枚，全是系统那张默认「通用 exe」图标
///    —— 2026-11-07 用户 Windows 实测就是这个（当时 objdump 一看，连 `.rsrc` 段都没有）。
///    窗口标题栏和运行中的任务栏按钮是另一条路（`gui.rs` 运行期 `WM_SETICON`），两张都要。
///
/// 为什么自己调 windres 而不加 `winresource` 这类 crate：交叉编 Windows 的编译机本来就是
/// macOS + mingw（`scripts/release.sh` 的 strip 也来自同一个包），windres 一定在，
/// 不值得为十几行调用在离线构建里拉一个新依赖。
fn embed_windows_icon(manifest: &Path, out_dir: &Path) {
    let target = std::env::var("TARGET").unwrap_or_default();
    if !target.contains("windows") {
        return;
    }
    let ico = manifest.join("assets").join("app-icon.ico");
    if !ico.is_file() {
        panic!(
            "\n\n找不到 Windows 图标资源：{}\n\
             先跑：agentd/assets/make-win-icons.sh\n\
             （少了它编出来的 exe 能跑，但任务栏和快捷方式全是系统默认图标）\n\n",
            ico.display()
        );
    }
    println!("cargo:rerun-if-changed={}", ico.display());

    let rc = out_dir.join("app-icon.rc");
    // `{:?}` 顺带把路径里的 `\` 转义成 `\\` —— 原生 Windows 上编时 .rc 正需要这样写。
    let body = format!("1 ICON {:?}\n", ico.to_string_lossy());
    std::fs::write(&rc, &body).unwrap_or_else(|e| panic!("写 {} 失败:{e}", rc.display()));

    let obj = out_dir.join("app-icon.o");
    let mut tried = Vec::new();
    for tool in windres_tools(&target) {
        tried.push(tool.clone());
        let mut cmd = std::process::Command::new(&tool);
        cmd.arg("--input")
            .arg(&rc)
            .arg("--output")
            .arg(&obj)
            .arg("--output-format=coff");
        if target.starts_with("x86_64") {
            // mingw 的 windres 默认按**编译机**出格式，交叉时必须显式说要 PE64。
            cmd.arg("--target=pe-x86-64");
        }
        match cmd.output() {
            Ok(o) if o.status.success() => {
                println!("cargo:rustc-link-arg-bins={}", obj.display());
                return;
            }
            Ok(o) => panic!(
                "\n\nWindows 图标资源没编出来：{tool} 退出码 {:?}：{}\n\
                 少了它任务栏和快捷方式是系统默认图标\n\n",
                o.status.code(),
                String::from_utf8_lossy(&o.stderr).trim()
            ),
            // 起不来 = 这个工具名本机没有，换下一个候选。
            Err(_) => continue,
        }
    }
    panic!(
        "\n\nWindows 图标资源没编出来：{} 都不在 PATH 上。\n\
         brew install mingw-w64，或者用 WINDRES=/path/to/windres 指一个。\n\
         少了它 exe 照样能跑，但任务栏和快捷方式全是系统默认图标。\n\n",
        tried.join(" / ")
    );
}

/// 候选的 windres 名字：`WINDRES` 显式指定 > 这个 target 的 mingw 前缀 > PATH 上的裸名字。
///
/// ⚠️ 交叉编译时**不能只试 `windres`**：macOS 上 brew 装的是带前缀的
///    `x86_64-w64-mingw32-windres`，裸名字根本不存在（2026-11-07 第一次交叉编就这么撞了）。
fn windres_tools(target: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(v) = std::env::var("WINDRES") {
        if !v.trim().is_empty() {
            out.push(v);
        }
    }
    let prefixed = if target.starts_with("x86_64-pc-windows-gnu") {
        "x86_64-w64-mingw32-windres"
    } else if target.starts_with("i686-pc-windows-gnu") {
        "i686-w64-mingw32-windres"
    } else if target.starts_with("aarch64-pc-windows-gnullvm") {
        "aarch64-w64-windows-gnu-windres"
    } else {
        ""
    };
    if !prefixed.is_empty() {
        out.push(prefixed.to_owned());
    }
    out.push("windres".to_owned());
    out
}

/// `agentd/skills/**` → `OUT_DIR/builtin_skills.rs`
/// (`BUILTIN_SKILL_FILES` 相对路径 → 内容,外加 `BUILTIN_SKILLS_STAMP` 内容哈希)。
fn build_builtin_skills(manifest: &Path, out_dir: &Path) {
    let skills_dir = manifest.join("skills");
    if !skills_dir.is_dir() {
        panic!(
            "\n\n找不到内置技能目录：{}\n\
             内置技能是一个技能一个目录（里有 SKILL.md），别把它删了。\n\n",
            skills_dir.display()
        );
    }
    println!("cargo:rerun-if-changed={}", skills_dir.display());

    let mut files: Vec<(String, PathBuf)> = Vec::new();
    collect_skills(&skills_dir, &skills_dir, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if files.is_empty() {
        panic!("内置技能目录 {} 是空的", skills_dir.display());
    }

    for (_, abs) in &files {
        println!("cargo:rerun-if-changed={}", abs.display());
    }

    // stamp = 版本号 + 全部 (路径, 内容) 的 fnv1a-64。运行时靠它判断落盘的那一份是不是
    // 当前二进制里的 ⇒ 升级后自动重铺,不会用到旧版技能。
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (rel, abs) in &files {
        for b in rel.as_bytes() {
            hash ^= *b as u64;
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        let body = std::fs::read(abs).unwrap_or_else(|e| panic!("读 {} 失败:{e}", abs.display()));
        for b in &body {
            hash ^= *b as u64;
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
    }
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0".to_owned());
    let stamp = format!("{version}-{hash:016x}");

    let mut src = String::new();
    src.push_str("// 由 build.rs 生成,别手改。内置技能包清单(<技能目录>/<文件> → 内容)。\n");
    writeln!(src, "pub static BUILTIN_SKILL_FILES: &[(&str, &[u8])] = &[").unwrap();
    for (rel, abs) in &files {
        let rel = rel.replace('\\', "/");
        writeln!(
            src,
            "    ({rel:?}, include_bytes!({:?})),",
            abs.to_string_lossy()
        )
        .unwrap();
    }
    src.push_str("];\n");
    writeln!(src, "pub const BUILTIN_SKILLS_STAMP: &str = {stamp:?};").unwrap();

    let dest = out_dir.join("builtin_skills.rs");
    std::fs::write(&dest, src).unwrap_or_else(|e| panic!("写 {} 失败:{e}", dest.display()));
}

/// 技能目录树下的文件(相对 `base`);点文件/点目录一律不编(`.DS_Store` 这类)。
fn collect_skills(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        if ent.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let p = ent.path();
        if p.is_dir() {
            collect_skills(base, &p, out);
        } else if p.is_file() {
            let rel = p
                .strip_prefix(base)
                .unwrap_or(&p)
                .to_string_lossy()
                .to_string();
            out.push((rel, p));
        }
    }
}

/// 递归收集 `dir` 下所有文件,`rel` 是相对 `base` 的路径。
fn collect(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            collect(base, &p, out);
        } else if p.is_file() {
            let rel = p
                .strip_prefix(base)
                .unwrap_or(&p)
                .to_string_lossy()
                .to_string();
            out.push((rel, p));
        }
    }
}

/// `agentd/vendor/officecli-<asset>` → `OUT_DIR/office_bundle.rs`
///
/// 这是**内置**的那一份：34MB 跟着 agentd 走，用户第一次启动就静默解压到
/// `~/.projecty/bin/`，设置页里永远没有「安装」这一步。
///
/// ⚠️ 文件不在时**故意不 panic**（跟 SPA 产物不一样）：`vendor/` 是构建期下载的、
///    不进 git —— 开发者本机没跑 `scripts/fetch-office.sh` 就编不过的话太烦。
///    缺了就当「没内置」，运行时退回 `/api/office/install` 那条按需下载的路。
fn build_office_bundle(manifest: &Path, out_dir: &Path) {
    let target = std::env::var("TARGET").unwrap_or_default();
    let asset = office_asset_for(&target);
    let dest = out_dir.join("office_bundle.rs");

    let src = if asset.is_empty() {
        String::new()
    } else {
        let file = manifest.join("vendor").join(asset);
        if !file.is_file() {
            String::new()
        } else {
            println!("cargo:rerun-if-changed={}", file.display());
            format!(
                "// 由 build.rs 生成，别手改。内置的 OfficeCLI（{asset}）。\n\
                 pub static OFFICE_BUNDLE: Option<&[u8]> = Some(include_bytes!({:?}));\n",
                file.to_string_lossy()
            )
        }
    };

    let src = if src.is_empty() {
        "// 没有内置 OfficeCLI（vendor/ 里没这个平台的文件）⇒ 运行时可按需下载安装。\n\
         pub static OFFICE_BUNDLE: Option<&[u8]> = None;\n"
            .to_owned()
    } else {
        src
    };
    std::fs::write(&dest, src).unwrap_or_else(|e| panic!("写 {} 失败:{e}", dest.display()));
}

/// 编译目标 → OfficeCLI 的资产名（跟 `ui::office_asset()` **必须同一个口径**）。
///
/// ⚠️ 这里按 `TARGET`（交叉编译时的目标）判，不是 `cfg!` —— build.rs 跑在宿主上，
///    `cfg!(target_os = "macos")` 说的是**编译机**，交叉编 linux 时会选错文件。
fn office_asset_for(target: &str) -> &'static str {
    let arm = target.starts_with("aarch64");
    if target.contains("apple-darwin") {
        if arm {
            "officecli-mac-arm64"
        } else {
            "officecli-mac-x64"
        }
    } else if target.contains("windows") {
        if arm {
            "officecli-win-arm64.exe"
        } else {
            "officecli-win-x64.exe"
        }
    } else if target.contains("linux") {
        if arm {
            "officecli-linux-arm64"
        } else {
            "officecli-linux-x64"
        }
    } else {
        ""
    }
}
