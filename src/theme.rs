//! 配色：参考 Claude / Codex 桌面端的暖色深色主题。
use gpui::{Hsla, rgb};

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn bg() -> Hsla { c(0x262624) }
pub fn sidebar() -> Hsla { c(0x1f1e1d) }
pub fn term_bg() -> Hsla { c(0x1a1918) }
pub fn card() -> Hsla { c(0x2c2b28) }
pub fn border() -> Hsla { c(0x3a3935) }
pub fn hover() -> Hsla { c(0x32312e) }
pub fn selected() -> Hsla { c(0x3b3a36) }
pub fn text() -> Hsla { c(0xececea) }
pub fn muted() -> Hsla { c(0xa3a29c) }
pub fn faint() -> Hsla { c(0x74736e) }
pub fn accent() -> Hsla { c(0xd97757) }
pub fn ok() -> Hsla { c(0x7cc48a) }
pub fn warn() -> Hsla { c(0xe3b55b) }
pub fn bad() -> Hsla { c(0xe5675f) }
pub fn track() -> Hsla { c(0x3a3935) }

/// 根据使用率选颜色
pub fn level(pct: f32) -> Hsla {
    if pct >= 90.0 { bad() } else if pct >= 75.0 { warn() } else { accent() }
}
