//! 长连接事件去重：断线重投的事件带同一个 id，见过了直接丢。
//!
//! 三家共用这一份。以前是三个 `bot.rs` 各写一遍，已经漂过：企微 / 钉钉的卡片事件
//! 各自补了「空 id 换键」的兜底，飞书没有 —— 平台某天不给 id 时，空键一旦入表，
//! **之后所有**空键事件都会被当成重投吞掉，群里就是「@ 了没反应」（2026-10-29 审计）。

use std::collections::VecDeque;
use std::sync::Mutex;

/// 记多少条。512 条 ≈ 十几分钟的群消息，足够覆盖一次断线重投。
pub const CAP: usize = 512;

#[derive(Default)]
pub struct Seen(Mutex<VecDeque<String>>);

impl Seen {
    pub fn new() -> Self {
        Self::default()
    }

    /// 第一次见 = true（该处理）；见过 = false（重投，丢）。
    ///
    /// ⚠️ **空键不参与去重**：平台没给 id 时一律放行、不写表 —— 写进去等于拿空串当
    /// 一条事件的身份，之后每条空键事件都会被判成它的重投。
    pub fn first(&self, key: &str) -> bool {
        if key.is_empty() {
            return true;
        }
        let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if q.iter().any(|x| x == key) {
            return false;
        }
        q.push_back(key.to_owned());
        while q.len() > CAP {
            q.pop_front();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedups_and_evicts_the_oldest() {
        let seen = Seen::new();
        assert!(seen.first("e1"), "第一次见该处理");
        assert!(!seen.first("e1"), "重投的得丢");
        for i in 0..CAP - 1 {
            seen.first(&format!("x{i}"));
        }
        assert!(!seen.first("e1"), "容量内还得记得");
        seen.first("overflow");
        assert!(seen.first("e1"), "被挤出去了就当是新的");
    }

    /// 空键不能当「一条事件的身份」：入表之后所有空键事件都会被吞掉。
    #[test]
    fn an_empty_key_never_swallows_later_events() {
        let seen = Seen::new();
        assert!(seen.first(""), "空键第一次见也得放行");
        assert!(seen.first(""), "第二次空键不能被当成重投");
        assert!(seen.first("e1"), "有键的事件照常去重");
        assert!(!seen.first("e1"));
    }
}
