//! 终端字体设置（字体、字号、行距）和缺字回退。
//!
//! 设置是全局的，所有终端共用；改动后调用 `cx.refresh_windows()` 让终端重新排版。
//! 缺字回退：主字体里没有的字符（Nerd Font 图标、中文、emoji）依次到回退字体里找。
#![allow(unexpected_cfgs)] // objc 0.2 的宏会触发这个警告

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{OnceLock, RwLock};

use gpui::{Font, FontFallbacks, FontFeatures, FontStyle, FontWeight, SharedString};

pub const DEFAULT_FAMILY: &str = "Menlo";
pub const DEFAULT_SIZE: f32 = 13.0;
pub const DEFAULT_LINE: f32 = 1.32;
/// 行距档位
pub const LINE_PRESETS: [(&str, f32); 3] = [("紧凑", 1.2), ("标准", DEFAULT_LINE), ("宽松", 1.5)];

static FAMILY: RwLock<Option<SharedString>> = RwLock::new(None);
static SIZE: AtomicU32 = AtomicU32::new(DEFAULT_SIZE.to_bits());
static LINE: AtomicU32 = AtomicU32::new(DEFAULT_LINE.to_bits());

pub fn family() -> SharedString {
    FAMILY.read().ok().and_then(|f| f.clone()).unwrap_or_else(|| DEFAULT_FAMILY.into())
}
pub fn set_family(name: &str) {
    if let Ok(mut f) = FAMILY.write() {
        *f = (!name.is_empty() && name != DEFAULT_FAMILY).then(|| SharedString::from(name.to_string()));
    }
}

pub fn font_size() -> f32 {
    f32::from_bits(SIZE.load(Ordering::Relaxed))
}
pub fn set_font_size(v: f32) {
    SIZE.store(v.clamp(9.0, 28.0).to_bits(), Ordering::Relaxed);
}

pub fn line_factor() -> f32 {
    f32::from_bits(LINE.load(Ordering::Relaxed))
}
pub fn set_line_factor(v: f32) {
    LINE.store(v.clamp(1.0, 2.0).to_bits(), Ordering::Relaxed);
}

/// 行高（像素，取整，避免逐行累积出半像素缝）
pub fn line_height() -> f32 {
    (font_size() * line_factor()).round()
}

/// 终端用的字体：关闭连字（保证一个字符占一格），带上回退字体
pub fn font(bold: bool, italic: bool) -> Font {
    Font {
        family: family(),
        features: FEATURES.get_or_init(|| FontFeatures(std::sync::Arc::new(vec![("calt".into(), 0), ("liga".into(), 0)]))).clone(),
        fallbacks: Some(FALLBACK_FONTS.get_or_init(|| FontFallbacks::from_fonts(fallbacks().to_vec())).clone()),
        weight: if bold { FontWeight::BOLD } else { FontWeight::NORMAL },
        style: if italic { FontStyle::Italic } else { FontStyle::Normal },
    }
}

static FEATURES: OnceLock<FontFeatures> = OnceLock::new();
static FALLBACK_FONTS: OnceLock<FontFallbacks> = OnceLock::new();

/// 回退字体：装了 Nerd Font 时先用它补图标，再用苹方补中文，最后是 emoji
pub fn fallbacks() -> &'static [String] {
    FALLBACKS.get_or_init(|| {
        let fams = families();
        let nerd = ["Symbols Nerd Font Mono", "Symbols Nerd Font"]
            .iter()
            .map(|s| s.to_string())
            .find(|n| fams.iter().any(|f| &f.name == n))
            .or_else(|| fams.iter().find(|f| f.fixed && f.name.contains("Nerd Font Mono")).map(|f| f.name.clone()))
            .or_else(|| fams.iter().find(|f| f.name.contains("Nerd Font")).map(|f| f.name.clone()));
        nerd.into_iter()
            .chain(["PingFang SC".to_string(), "Apple Color Emoji".to_string()])
            .filter(|n| fams.is_empty() || fams.iter().any(|f| &f.name == n))
            .collect()
    })
}
static FALLBACKS: OnceLock<Vec<String>> = OnceLock::new();

/// 系统里的等宽字体（设置面板里列出来供选择）
pub fn monospace_families() -> Vec<String> {
    families().iter().filter(|f| f.fixed).map(|f| f.name.clone()).collect()
}

struct Family {
    name: String,
    fixed: bool,
}

fn families() -> &'static [Family] {
    static ALL: OnceLock<Vec<Family>> = OnceLock::new();
    ALL.get_or_init(list_families)
}

#[cfg(target_os = "macos")]
fn list_families() -> Vec<Family> {
    use objc::runtime::{BOOL, NO, Object};
    use objc::{class, msg_send, sel, sel_impl};
    use std::ffi::CStr;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSSize {
        w: f64,
        h: f64,
    }
    type Id = *mut Object;
    let mut out = Vec::new();
    unsafe {
        let pool: Id = msg_send![class!(NSAutoreleasePool), new];
        let fm: Id = msg_send![class!(NSFontManager), sharedFontManager];
        let names: Id = msg_send![fm, availableFontFamilies];
        let n: usize = msg_send![names, count];
        for i in 0..n {
            let s: Id = msg_send![names, objectAtIndex: i];
            let p: *const std::ffi::c_char = msg_send![s, UTF8String];
            if p.is_null() {
                continue;
            }
            let name = CStr::from_ptr(p).to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let f: Id = msg_send![fm, fontWithFamily: s traits: 0usize weight: 5isize size: 13.0f64];
            // 等宽且半角宽度（排除全角等宽的中文字体）
            let fixed = !f.is_null() && {
                let fp: BOOL = msg_send![f, isFixedPitch];
                let adv: NSSize = msg_send![f, maximumAdvancement];
                fp != NO && adv.w > 0.0 && adv.w <= 13.0 * 0.8
            };
            out.push(Family { name, fixed });
        }
        let _: () = msg_send![pool, drain];
    }
    out
}

#[cfg(not(target_os = "macos"))]
fn list_families() -> Vec<Family> {
    vec![]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_clamp() {
        set_font_size(100.0);
        assert_eq!(font_size(), 28.0);
        set_font_size(DEFAULT_SIZE);
        set_line_factor(1.5);
        assert_eq!(line_height(), (13.0f32 * 1.5).round());
        set_line_factor(DEFAULT_LINE);
        set_family("Menlo");
        assert_eq!(family().as_ref(), "Menlo");
    }
}
