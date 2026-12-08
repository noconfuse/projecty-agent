//! 前后端字段契约的**后端锁**（Rust 侧）。
//!
//! `contracts/*.json` 是 agentd 后端 ↔ ui-app 前端共用的线格式样本：
//! 这里把 Rust 结构体序列化后与样本逐字段比对，前端的 `contracts.test.ts`
//! 把同一份样本喂给 TypeScript 接口（`satisfies`）并断言键集合。
//! 任一侧改了字段名 / 漏了字段，`cargo test contracts` 或 `npm test` 就会红 ——
//! 不必等界面上出现「字段静默丢失」。
//!
//! 覆盖范围刻意只挑**真实有 Rust 结构体**的两端：`files::Entry`（右栏文件树）
//! 与 `GenerativeEndpointSettings`（技能·工具配置写盘）。`/api/projects` 是
//! 上游 JSON 的透明代理，没有可锁的 Rust 类型。

#[cfg(test)]
mod tests {
    use crate::config::{GenProtocol, GenerativeEndpointSettings};
    use serde_json::{Value, json};

    fn parse(raw: &str, name: &str) -> Value {
        serde_json::from_str(raw).unwrap_or_else(|e| panic!("{name} 不是合法 JSON：{e}"))
    }

    #[test]
    fn fs_entry_wire_fields() {
        let e = crate::files::Entry {
            name: "notes.txt".to_owned(),
            path: "docs/notes.txt".to_owned(),
            dir: false,
            size: 123,
            mtime: Some(1_730_000_000),
        };
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            parse(include_str!("../contracts/fs_entry.json"), "fs_entry.json"),
            "文件树条目的线格式变了 —— 同步改 contracts/fs_entry.json 与前端 FsEntry"
        );
    }

    #[test]
    fn gen_settings_wire_fields() {
        let mut s = GenerativeEndpointSettings::default();
        s.protocol = GenProtocol::Ark;
        s.api_key = Some("sk-test".to_owned());
        s.host = Some("https://ark.cn-beijing.volces.com/api/v3".to_owned());
        s.models = vec!["doubao-seedance-2-0-260128".to_owned()];
        s.verified_models = s.models.clone();
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            parse(include_str!("../contracts/gen_settings.json"), "gen_settings.json"),
            "生成工具配置的线格式变了 —— 同步改 contracts/gen_settings.json 与前端 ImageGenSettings"
        );
    }

    /// 样本本身也要守住「所有字段都在」——防止有人为了让测试过把样本删成 `{}`。
    #[test]
    fn fixtures_keep_all_fields() {
        let fs = parse(include_str!("../contracts/fs_entry.json"), "fs_entry.json");
        assert_eq!(fs.as_object().unwrap().len(), 5, "FsEntry 应有 5 个字段");

        let settings = parse(include_str!("../contracts/gen_settings.json"), "gen_settings.json");
        assert_eq!(
            settings.as_object().unwrap().len(),
            6,
            "GenerativeEndpointSettings 应有 6 个字段（含 skip_serializing_if 的非空项）"
        );
        assert_eq!(settings["protocol"], json!("ark"));
    }
}
