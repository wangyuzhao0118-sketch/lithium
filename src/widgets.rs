//! 各页面共用的界面小部件：按钮、进度条、走势图、卡片等

use crate::*;

/// 不区分大小写的子串匹配
pub(crate) fn matches(q: &str, fields: &[&str]) -> bool {
    q.is_empty() || fields.iter().any(|f| f.to_lowercase().contains(q))
}

pub(crate) fn pct(used: u64, total: u64) -> f32 {
    if total == 0 { 0.0 } else { used as f32 / total as f32 * 100.0 }
}

pub(crate) fn label(text: impl Into<SharedString>) -> gpui::Div {
    div().text_xs().text_color(theme::faint()).child(text.into())
}

pub(crate) fn button(id: impl Into<gpui::ElementId>, text: impl Into<SharedString>, enabled: bool) -> Stateful<gpui::Div> {
    let text: SharedString = text.into();
    if theme::tty() {
        // 「终端」风格：写成 [ 确定 ]，悬停时反色，像终端里的对话框按钮
        let d = div().id(id).px_0p5().py_1().text_xs().child(format!("[ {text} ]"));
        return if enabled {
            d.text_color(theme::text()).cursor_pointer().hover(|s| s.bg(theme::accent()).text_color(theme::on_accent()))
        } else {
            d.text_color(theme::faint())
        };
    }
    let d = div()
        .id(id)
        .px_2p5()
        .py_1()
        .corner_md()
        .border_1()
        .border_color(theme::border())
        .text_xs()
        .child(text);
    if enabled {
        d.text_color(theme::text()).cursor_pointer().hover(|s| s.bg(theme::hover()))
    } else {
        d.text_color(theme::faint())
    }
}

/// 进度条；`key` 相同的进度条在数值变化时平滑过渡
pub(crate) fn bar(key: &str, pct_v: f32, color: Hsla) -> gpui::Div {
    let frac = anim::smooth(key, pct_v.clamp(0.0, 100.0)) / 100.0;
    if theme::tty() {
        return theme::meter(frac, color);
    }
    div()
        .h(px(5.))
        .w_full()
        .corner_full()
        .bg(theme::track())
        .child(div().h_full().corner_full().bg(color).w(gpui::relative(frac.clamp(0.0, 1.0))))
}

pub(crate) fn history(values: &VecDeque<f32>, color: Hsla) -> gpui::Div {
    let pad = HIST.saturating_sub(values.len());
    div()
        .h(px(44.))
        .mt_3()
        .flex()
        .items_end()
        .gap(px(2.))
        .children((0..pad).map(|_| div().flex_1().h(px(1.)).bg(theme::track())))
        .children(values.iter().map(move |v| {
            div().flex_1().corner_t(px(1.)).bg(color.opacity(0.75)).h(gpui::relative((v / 100.0).clamp(0.02, 1.0)))
        }))
}

/// 把绝对数值按窗口内最大值缩放成百分比，用于网速图
pub(crate) fn scaled(values: &VecDeque<f32>, max: f32) -> VecDeque<f32> {
    let max = max.max(1.0);
    values.iter().map(|v| v / max * 100.0).collect()
}

pub(crate) fn card() -> gpui::Div {
    div().p_4().corner_lg().bg(theme::card()).border_1().border_color(theme::border()).flex().flex_col()
}

pub(crate) fn mono() -> gpui::Div {
    div().font_family(theme::mono_font()).text_xs()
}

pub(crate) fn cell(w: f32) -> gpui::Div {
    div().w(px(w)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
}
