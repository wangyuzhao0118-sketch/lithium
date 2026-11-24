//! 配色主题。所有颜色都通过这里的函数读取当前主题。
//!
//! 新增主题：在 `THEMES` 里加一个 `Palette` 即可，「外观」面板里会自动出现。
//! 主题按 `key` 保存在界面状态里，下次启动恢复。
use std::cell::Cell;
use std::sync::LazyLock;

use gpui::{Div, Hsla, ParentElement, Pixels, SharedString, Styled, div, px, relative, rgb};

pub struct Palette {
    /// 保存用的标识，不要改动已有主题的 key
    pub key: &'static str,
    /// 菜单里显示的名称
    pub name: &'static str,
    pub is_dark: bool,
    /// ⌘⇧T / 顶栏 ☀☾ 切到的另一个主题（同系列的深 / 浅版本）
    pub pair: &'static str,
    pub bg: u32,
    pub sidebar: u32,
    pub term_bg: u32,
    pub card: u32,
    pub border: u32,
    pub hover: u32,
    pub selected: u32,
    pub text: u32,
    pub muted: u32,
    pub faint: u32,
    pub accent: u32,
    /// 强调色按钮上的文字颜色（强调色偏亮的主题用深色字）
    pub on_accent: u32,
    pub ok: u32,
    pub warn: u32,
    pub bad: u32,
    pub track: u32,
    /// 对话框背后的遮罩不透明度
    pub backdrop: f32,
    /// 「终端」风格：整个界面用终端字体、直角、没有阴影，按钮写成 `[ 确定 ]`，进度条用字符画
    pub tty: bool,
    /// 终端的 16 种基础色：黑 红 绿 黄 蓝 品红 青 白，然后是对应的亮色
    pub ansi: [u32; 16],
}

/// 深色：参考 Claude / Codex 桌面端的暖色深色主题
pub const DARK: Palette = Palette {
    key: "dark",
    name: "深色",
    is_dark: true,
    pair: "light",
    bg: 0x262624,
    sidebar: 0x1f1e1d,
    term_bg: 0x1a1918,
    card: 0x2c2b28,
    border: 0x3a3935,
    hover: 0x32312e,
    selected: 0x3b3a36,
    text: 0xececea,
    muted: 0xa3a29c,
    faint: 0x74736e,
    accent: 0xd97757,
    on_accent: 0xffffff,
    ok: 0x7cc48a,
    warn: 0xe3b55b,
    bad: 0xe5675f,
    track: 0x3a3935,
    backdrop: 0.45,
    tty: false,
    ansi: [
        0x2e2d2a, 0xe5675f, 0x8cc47c, 0xe3b55b, 0x6fa3e0, 0xc792ea, 0x6fc2c0, 0xd6d4cf,
        0x6c6b66, 0xff8a80, 0xa8e090, 0xf2d07a, 0x8dbbf5, 0xdbaaf5, 0x8ee0dd, 0xf6f5f2,
    ],
};

/// 浅色：米白底色，和深色主题同一套暖色调
pub const LIGHT: Palette = Palette {
    key: "light",
    name: "浅色",
    is_dark: false,
    pair: "dark",
    bg: 0xfaf9f5,
    sidebar: 0xf0eee6,
    term_bg: 0xfdfcf9,
    card: 0xffffff,
    border: 0xe2dfd5,
    hover: 0xebe8df,
    selected: 0xe3dfd3,
    text: 0x1f1e1d,
    muted: 0x5e5d59,
    faint: 0x8f8d86,
    accent: 0xc96442,
    on_accent: 0xffffff,
    ok: 0x3f9a55,
    warn: 0xb07d12,
    bad: 0xcf4339,
    track: 0xe6e3d9,
    backdrop: 0.22,
    tty: false,
    // 浅色底上「白色」要用深灰才看得见
    ansi: [
        0x1f1e1d, 0xc8443b, 0x3d8b40, 0x9a7400, 0x2f6fb7, 0x9a4fb5, 0x2a8a88, 0x6c6b66,
        0x8f8d86, 0xe0574d, 0x4ea851, 0xb38a14, 0x3f84d0, 0xb164cc, 0x35a3a0, 0x3a3935,
    ],
};

/// Solarized：经典低对比度配色
pub const SOLARIZED_DARK: Palette = Palette {
    key: "solarized-dark",
    name: "Solarized 深",
    is_dark: true,
    pair: "solarized-light",
    bg: 0x002b36,
    sidebar: 0x00222b,
    term_bg: 0x00252f,
    card: 0x073642,
    border: 0x0d4452,
    hover: 0x08313c,
    selected: 0x0e4654,
    text: 0xeee8d5,
    muted: 0x93a1a1,
    faint: 0x657b83,
    accent: 0x268bd2,
    on_accent: 0xffffff,
    ok: 0x859900,
    warn: 0xb58900,
    bad: 0xdc322f,
    track: 0x0d4452,
    backdrop: 0.45,
    tty: false,
    ansi: [
        0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5,
        0x586e75, 0xcb4b16, 0x9cb21a, 0xd3a516, 0x4aa3e6, 0x6c71c4, 0x45c1b6, 0xfdf6e3,
    ],
};

pub const SOLARIZED_LIGHT: Palette = Palette {
    key: "solarized-light",
    name: "Solarized 浅",
    is_dark: false,
    pair: "solarized-dark",
    bg: 0xfdf6e3,
    sidebar: 0xeee8d5,
    term_bg: 0xfdf6e3,
    card: 0xfffbf0,
    border: 0xddd6c1,
    hover: 0xf3ecd8,
    selected: 0xe6dfca,
    text: 0x073642,
    muted: 0x586e75,
    faint: 0x839496,
    accent: 0x268bd2,
    on_accent: 0xffffff,
    ok: 0x859900,
    warn: 0xb58900,
    bad: 0xdc322f,
    track: 0xe6dfca,
    backdrop: 0.22,
    tty: false,
    ansi: [
        0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0x586e75,
        0x93a1a1, 0xcb4b16, 0x6b7b00, 0x946f00, 0x1a6fb0, 0x6c71c4, 0x1f8278, 0x002b36,
    ],
};

/// Gruvbox：暖色复古风
pub const GRUVBOX_DARK: Palette = Palette {
    key: "gruvbox-dark",
    name: "Gruvbox 深",
    is_dark: true,
    pair: "gruvbox-light",
    bg: 0x282828,
    sidebar: 0x1d2021,
    term_bg: 0x1d2021,
    card: 0x32302f,
    border: 0x45403d,
    hover: 0x32302f,
    selected: 0x3c3836,
    text: 0xebdbb2,
    muted: 0xbdae93,
    faint: 0x928374,
    accent: 0xfe8019,
    on_accent: 0x282828,
    ok: 0xb8bb26,
    warn: 0xfabd2f,
    bad: 0xfb4934,
    track: 0x3c3836,
    backdrop: 0.45,
    tty: false,
    ansi: [
        0x3c3836, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984,
        0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
    ],
};

pub const GRUVBOX_LIGHT: Palette = Palette {
    key: "gruvbox-light",
    name: "Gruvbox 浅",
    is_dark: false,
    pair: "gruvbox-dark",
    bg: 0xfbf1c7,
    sidebar: 0xf2e5bc,
    term_bg: 0xf9f5d7,
    card: 0xf9f5d7,
    border: 0xe3d4ad,
    hover: 0xf2e5bc,
    selected: 0xebdbb2,
    text: 0x3c3836,
    muted: 0x665c54,
    faint: 0x928374,
    accent: 0xaf3a03,
    on_accent: 0xfbf1c7,
    ok: 0x79740e,
    warn: 0xb57614,
    bad: 0x9d0006,
    track: 0xebdbb2,
    backdrop: 0.22,
    tty: false,
    ansi: [
        0x3c3836, 0xcc241d, 0x98971a, 0xb57614, 0x458588, 0xb16286, 0x689d6a, 0x7c6f64,
        0x928374, 0x9d0006, 0x79740e, 0xa86d10, 0x076678, 0x8f3f71, 0x427b58, 0x282828,
    ],
};

/// Catppuccin：柔和粉彩风（Mocha 深、Latte 浅）
pub const CATPPUCCIN_MOCHA: Palette = Palette {
    key: "catppuccin-mocha",
    name: "Catppuccin Mocha",
    is_dark: true,
    pair: "catppuccin-latte",
    bg: 0x1e1e2e,
    sidebar: 0x181825,
    term_bg: 0x1b1b29,
    card: 0x24273a,
    border: 0x313244,
    hover: 0x282a3c,
    selected: 0x313244,
    text: 0xcdd6f4,
    muted: 0xa6adc8,
    faint: 0x7f849c,
    accent: 0xcba6f7,
    on_accent: 0x1e1e2e,
    ok: 0xa6e3a1,
    warn: 0xf9e2af,
    bad: 0xf38ba8,
    track: 0x313244,
    backdrop: 0.45,
    tty: false,
    ansi: [
        0x45475a, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xbac2de,
        0x585b70, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xa6adc8,
    ],
};

pub const CATPPUCCIN_LATTE: Palette = Palette {
    key: "catppuccin-latte",
    name: "Catppuccin Latte",
    is_dark: false,
    pair: "catppuccin-mocha",
    bg: 0xeff1f5,
    sidebar: 0xe6e9ef,
    term_bg: 0xf5f6f9,
    card: 0xffffff,
    border: 0xccd0da,
    hover: 0xe4e7ee,
    selected: 0xdce0e8,
    text: 0x4c4f69,
    muted: 0x5c5f77,
    faint: 0x8c8fa1,
    accent: 0x8839ef,
    on_accent: 0xffffff,
    ok: 0x40a02b,
    warn: 0xdf8e1d,
    bad: 0xd20f39,
    track: 0xdce0e8,
    backdrop: 0.22,
    tty: false,
    ansi: [
        0x5c5f77, 0xd20f39, 0x40a02b, 0xc87b12, 0x1e66f5, 0xd2549f, 0x179299, 0x7c7f93,
        0x8c8fa1, 0xd20f39, 0x40a02b, 0xc87b12, 0x1e66f5, 0xd2549f, 0x179299, 0x4c4f69,
    ],
};

/// Nord：北极蓝灰冷色调
pub const NORD: Palette = Palette {
    key: "nord",
    name: "Nord",
    is_dark: true,
    pair: "light",
    bg: 0x2e3440,
    sidebar: 0x292e39,
    term_bg: 0x2b303b,
    card: 0x3b4252,
    border: 0x434c5e,
    hover: 0x363c49,
    selected: 0x434c5e,
    text: 0xeceff4,
    muted: 0xc2c9d6,
    faint: 0x7b88a1,
    accent: 0x88c0d0,
    on_accent: 0x2e3440,
    ok: 0xa3be8c,
    warn: 0xebcb8b,
    bad: 0xbf616a,
    track: 0x434c5e,
    backdrop: 0.45,
    tty: false,
    ansi: [
        0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0,
        0x616e88, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
    ],
};

/// Tokyo Night：深蓝夜景
pub const TOKYO_NIGHT: Palette = Palette {
    key: "tokyo-night",
    name: "Tokyo Night",
    is_dark: true,
    pair: "light",
    bg: 0x1a1b26,
    sidebar: 0x16161e,
    term_bg: 0x15161e,
    card: 0x1f2335,
    border: 0x292e42,
    hover: 0x20222f,
    selected: 0x292e42,
    text: 0xc0caf5,
    muted: 0xa9b1d6,
    faint: 0x5f678f,
    accent: 0x7aa2f7,
    on_accent: 0x1a1b26,
    ok: 0x9ece6a,
    warn: 0xe0af68,
    bad: 0xf7768e,
    track: 0x292e42,
    backdrop: 0.45,
    tty: false,
    ansi: [
        0x32344a, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6,
        0x444b6a, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
    ],
};

/// Dracula：高饱和紫色调
pub const DRACULA: Palette = Palette {
    key: "dracula",
    name: "Dracula",
    is_dark: true,
    pair: "light",
    bg: 0x282a36,
    sidebar: 0x21222c,
    term_bg: 0x22232e,
    card: 0x2f3241,
    border: 0x3c3f52,
    hover: 0x343746,
    selected: 0x44475a,
    text: 0xf8f8f2,
    muted: 0xc3c6d6,
    faint: 0x6d7bb0,
    accent: 0xbd93f9,
    on_accent: 0x282a36,
    ok: 0x50fa7b,
    warn: 0xffb86c,
    bad: 0xff5555,
    track: 0x3c3f52,
    backdrop: 0.45,
    tty: false,
    ansi: [
        0x3c3f52, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xff79c6, 0x8be9fd, 0xf8f8f2,
        0x6272a4, 0xff6e6e, 0x69ff94, 0xffffa5, 0xd6acff, 0xff92df, 0xa4ffff, 0xffffff,
    ],
};

/// One Dark：编辑器经典深色
pub const ONE_DARK: Palette = Palette {
    key: "one-dark",
    name: "One Dark",
    is_dark: true,
    pair: "light",
    bg: 0x282c34,
    sidebar: 0x21252b,
    term_bg: 0x1e2227,
    card: 0x2c313a,
    border: 0x3a3f4b,
    hover: 0x2f343e,
    selected: 0x3a3f4b,
    text: 0xd7dae0,
    muted: 0xabb2bf,
    faint: 0x6b7280,
    accent: 0x61afef,
    on_accent: 0x1e2227,
    ok: 0x98c379,
    warn: 0xe5c07b,
    bad: 0xe06c75,
    track: 0x3a3f4b,
    backdrop: 0.45,
    tty: false,
    ansi: [
        0x3f4451, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xd7dae0,
        0x4f5666, 0xff7a85, 0xa5e075, 0xf0d197, 0x75c1ff, 0xd898eb, 0x6bd0dc, 0xffffff,
    ],
};

/// 终端：纯黑底、灰白字、绿色强调，配合 `tty` 风格，整个界面像是显示在终端里
pub const TERMINAL: Palette = Palette {
    key: "terminal",
    name: "终端",
    is_dark: true,
    pair: "light",
    bg: 0x000000,
    sidebar: 0x000000,
    term_bg: 0x000000,
    // 卡片不填色，只留边框，像终端里用线框画出来的区域
    card: 0x000000,
    border: 0x4e4e4e,
    hover: 0x1c1c1c,
    selected: 0x0f3d0f,
    text: 0xcccccc,
    muted: 0x9e9e9e,
    faint: 0x6c6c6c,
    accent: 0x23d18b,
    on_accent: 0x000000,
    ok: 0x0dbc79,
    warn: 0xe5e510,
    bad: 0xf14c4c,
    track: 0x262626,
    backdrop: 0.6,
    tty: true,
    ansi: [
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5,
        0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
    ],
};

/// 所有可选主题，顺序就是「外观」面板里的顺序
pub const THEMES: &[&Palette] = &[
    &DARK, &LIGHT, &SOLARIZED_DARK, &SOLARIZED_LIGHT, &GRUVBOX_DARK, &GRUVBOX_LIGHT,
    &CATPPUCCIN_MOCHA, &CATPPUCCIN_LATTE, &NORD, &TOKYO_NIGHT, &DRACULA, &ONE_DARK, &TERMINAL,
];

thread_local! {
    static CURRENT: Cell<usize> = const { Cell::new(0) };
}

pub fn current() -> &'static Palette {
    THEMES[CURRENT.with(|c| c.get()).min(THEMES.len() - 1)]
}

/// 按 key 切换主题；找不到时保持不变，返回是否切换成功
pub fn set(key: &str) -> bool {
    match THEMES.iter().position(|p| p.key == key) {
        Some(i) => {
            CURRENT.with(|c| c.set(i));
            true
        }
        None => false,
    }
}

/// 切到配对的主题（同系列的深 / 浅版本），返回切换后的主题
pub fn toggle() -> &'static Palette {
    set(current().pair);
    current()
}

/// 十六进制颜色转 Hsla（「外观」面板画主题色块时也用）
pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn bg() -> Hsla { c(current().bg) }
pub fn sidebar() -> Hsla { c(current().sidebar) }
pub fn term_bg() -> Hsla { c(current().term_bg) }
pub fn card() -> Hsla { c(current().card) }
pub fn border() -> Hsla { c(current().border) }
pub fn hover() -> Hsla { c(current().hover) }
pub fn selected() -> Hsla { c(current().selected) }
pub fn text() -> Hsla { c(current().text) }
pub fn muted() -> Hsla { c(current().muted) }
pub fn faint() -> Hsla { c(current().faint) }
pub fn accent() -> Hsla { c(current().accent) }
pub fn ok() -> Hsla { c(current().ok) }
pub fn warn() -> Hsla { c(current().warn) }
pub fn bad() -> Hsla { c(current().bad) }
pub fn track() -> Hsla { c(current().track) }
/// 强调色按钮上的文字
pub fn on_accent() -> Hsla { c(current().on_accent) }
/// 对话框遮罩
pub fn backdrop() -> Hsla { gpui::black().opacity(current().backdrop) }
pub fn ansi(i: usize) -> Hsla { c(current().ansi[i.min(15)]) }

/// 根据使用率选颜色
pub fn level(pct: f32) -> Hsla {
    if pct >= 90.0 { bad() } else if pct >= 75.0 { warn() } else { accent() }
}

// ------------------------------------------------------------------ 「终端」风格

/// 当前主题是不是「终端」风格
pub fn tty() -> bool {
    current().tty
}

/// 界面字体：「终端」风格用终端字体，其他主题用系统字体（None）
pub fn ui_font() -> Option<SharedString> {
    tty().then(crate::termfont::family)
}

/// 等宽数字、路径等用的字体：「终端」风格下和终端字体保持一致
pub fn mono_font() -> SharedString {
    if tty() { crate::termfont::family() } else { "Menlo".into() }
}

/// 圆角和阴影都通过这里设置：「终端」风格下一律直角、没有阴影
pub trait Shape: Styled + Sized {
    fn corner_sm(self) -> Self { if tty() { self } else { self.rounded_sm() } }
    fn corner_md(self) -> Self { if tty() { self } else { self.rounded_md() } }
    fn corner_lg(self) -> Self { if tty() { self } else { self.rounded_lg() } }
    fn corner_xl(self) -> Self { if tty() { self } else { self.rounded_xl() } }
    fn corner_full(self) -> Self { if tty() { self } else { self.rounded_full() } }
    fn corner_t_md(self) -> Self { if tty() { self } else { self.rounded_t_md() } }
    fn corner_t(self, r: Pixels) -> Self { if tty() { self } else { self.rounded_t(r) } }
    fn drop_shadow_md(self) -> Self { if tty() { self } else { self.shadow_md() } }
    fn drop_shadow_lg(self) -> Self { if tty() { self } else { self.shadow_lg() } }
}

impl<T: Styled> Shape for T {}

/// 「终端」风格的进度条：像 htop 那样用字符画 `[||||||      ]`。
/// 一长串 `|` 放进按比例变宽的容器里，超出的部分裁掉
pub fn meter(frac: f32, color: Hsla) -> Div {
    static FILL: LazyLock<SharedString> = LazyLock::new(|| "|".repeat(400).into());
    div()
        .w_full()
        .flex()
        .text_xs()
        .line_height(px(14.))
        .text_color(faint())
        .child("[")
        .child(
            div().flex_1().min_w(px(0.)).overflow_hidden().child(
                div().w(relative(frac.clamp(0.0, 1.0))).overflow_hidden().whitespace_nowrap().text_color(color).child(FILL.clone()),
            ),
        )
        .child("]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching() {
        assert_eq!(current().key, "dark");
        assert!(set("light"));
        assert!(!current().is_dark);
        assert!(!set("no-such-theme"));
        assert_eq!(current().key, "light");
        assert_eq!(toggle().key, "dark");
        assert!(set("nord"));
        assert_eq!(toggle().key, "light");
        for (i, a) in THEMES.iter().enumerate() {
            // key 不能重复
            assert!(THEMES[i + 1..].iter().all(|b| b.key != a.key));
            // 配对主题必须存在，且深浅相反
            let p = THEMES.iter().find(|b| b.key == a.pair).unwrap_or_else(|| panic!("{} 的配对主题不存在", a.key));
            assert_ne!(p.is_dark, a.is_dark, "{}", a.key);
        }
        set("dark");
    }

    /// 只有「终端」主题是终端风格：切过去后界面字体、等宽字体都和终端字体一致
    #[test]
    fn tty_style() {
        assert_eq!(THEMES.iter().filter(|p| p.tty).map(|p| p.key).collect::<Vec<_>>(), ["terminal"]);
        assert!(!tty() && ui_font().is_none());
        assert_eq!(mono_font().to_string(), "Menlo");
        assert!(set("terminal") && tty());
        assert_eq!(ui_font(), Some(crate::termfont::family()));
        assert_eq!(mono_font(), crate::termfont::family());
        set("dark");
    }

    /// WCAG 对比度
    fn contrast(a: u32, b: u32) -> f32 {
        let lum = |x: u32| {
            let ch = |v: u32| {
                let v = v as f32 / 255.0;
                if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * ch(x >> 16 & 0xff) + 0.7152 * ch(x >> 8 & 0xff) + 0.0722 * ch(x & 0xff)
        };
        let (l1, l2) = (lum(a), lum(b));
        (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
    }

    #[test]
    fn readable() {
        let mut bad = vec![];
        let mut check = |k: &str, what: String, fg: u32, bg: u32, min: f32| {
            let r = contrast(fg, bg);
            if r < min {
                bad.push(format!("{k} {what}: {r:.2} < {min}"));
            }
        };
        for p in THEMES {
            let k = p.key;
            check(k, "正文".into(), p.text, p.bg, 7.0);
            check(k, "次要文字".into(), p.muted, p.bg, 4.5);
            check(k, "淡色文字".into(), p.faint, p.bg, 2.5);
            check(k, "选中行文字".into(), p.text, p.selected, 5.0);
            check(k, "强调色按钮".into(), p.on_accent, p.accent, 2.5);
            check(k, "终端正文".into(), p.text, p.term_bg, 7.0);
            // 终端 1-6 号色和亮色（不含黑白）都要在终端背景上看得清
            for i in (1..7).chain(9..15) {
                check(k, format!("终端颜色 {i}"), p.ansi[i], p.term_bg, 2.5);
            }
        }
        assert!(bad.is_empty(), "\n{}", bad.join("\n"));
    }
}
