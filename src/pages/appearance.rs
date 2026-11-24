//! 「外观」面板：主题、终端字体、字号和行距

use crate::*;
use crate::widgets::*;

impl Lithium {
    /// 切到下一个主题，所有窗口和终端立即重绘
    pub(crate) fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let p = theme::toggle();
        self.notify_user(format!("已切换到{}主题", p.name), false);
        self.save_state();
        cx.refresh_windows();
    }

    pub(crate) fn set_theme(&mut self, key: &str, cx: &mut Context<Self>) {
        if theme::set(key) {
            self.save_state();
            cx.refresh_windows();
        }
    }

    pub(crate) fn set_term_font(&mut self, change: impl FnOnce(), cx: &mut Context<Self>) {
        change();
        self.save_state();
        cx.refresh_windows();
    }

    pub(crate) fn render_term_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = termfont::family();
        let size = termfont::font_size();
        let line = termfont::line_factor();
        let families = termfont::monospace_families();
        let fallbacks = termfont::fallbacks().join(" → ");
        let cur_theme = theme::current().key;
        let label = |t: &'static str| div().text_xs().text_color(theme::faint()).child(t);
        let seg = |id: gpui::ElementId, text: SharedString, active: bool| {
            div().id(id).px_2p5().py(px(3.)).corner_sm().text_xs().cursor_pointer()
                .when(active, |d| d.bg(theme::selected()).text_color(theme::text()))
                .when(!active, |d| d.text_color(theme::muted()).hover(|s| s.text_color(theme::text())))
                .child(text)
        };
        div()
            .id("term-settings-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _, w, cx| {
                this.term_settings = false;
                this.focus_terminal(w, cx);
                cx.notify();
            }))
            // 外层占满顶栏以下的高度，面板内容太多时在面板里滚动，不会超出窗口
            .child(div().absolute().top(px(TOPBAR_H + 6.)).bottom(px(10.)).right(px(10.)).w(px(330.)).flex().flex_col().child(
                div()
                    .id("term-settings")
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .corner_xl()
                    .bg(theme::card())
                    .border_1()
                    .border_color(theme::border())
                    .drop_shadow_lg()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(div().p_4().flex().flex_col().gap_2()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("外观"))
                    .child(label("主题"))
                    .child(
                        // 每行两个
                        div().flex().flex_col().gap_1().children(theme::THEMES.chunks(2).enumerate().map(|(r, row)| {
                        div().flex().gap_1()
                            .children(row.iter().enumerate().map(|(j, p)| {
                                let i = r * 2 + j;
                                let active = p.key == cur_theme;
                                let key = p.key;
                                // 色块：用该主题自己的底色、文字色、强调色和几种终端色
                                div().id(("theme", i)).flex_1().min_w(px(0.)).p(px(2.)).corner_lg().cursor_pointer()
                                    .border_2()
                                    .border_color(if active { theme::accent() } else { gpui::transparent_black() })
                                    .when(!active, |d| d.hover(|s| s.border_color(theme::border())))
                                    .child(
                                        div().px_2().py_1().corner_md().bg(theme::c(p.bg)).border_1().border_color(theme::c(p.border))
                                            .flex().flex_col().gap_1()
                                            .child(div().flex().items_center().gap_1()
                                                .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis()
                                                    .text_xs().text_color(theme::c(p.text)).child(p.name))
                                                .when(active, |d| d.child(div().text_xs().text_color(theme::c(p.accent)).child("✓"))))
                                            .child(div().flex().gap(px(3.))
                                                .child(div().w(px(14.)).h(px(6.)).corner_sm().bg(theme::c(p.accent)))
                                                .children([1usize, 2, 3, 4, 5, 6].map(|k| div().size(px(6.)).corner_full().bg(theme::c(p.ansi[k]))))),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| this.set_theme(key, cx)))
                            }))
                        })),
                    )
                    .child(div().mt_1().text_xs().text_color(theme::faint()).child("⌘⇧T 或顶栏 ☀ / ☾ 在同系列的深 / 浅版本间切换"))
                    .child(div().my_1().h(px(1.)).bg(theme::border()))
                    .child(label("终端字体"))
                    .child(
                        div().id("term-font-list").max_h(px(190.)).overflow_y_scroll().corner_md().border_1().border_color(theme::border()).p_1()
                            .children(families.into_iter().enumerate().map(|(i, name)| {
                                let active = name.as_str() == current.as_ref();
                                let n = name.clone();
                                div().id(("term-font", i)).px_2().py_1().corner_sm().flex().items_center().gap_2().cursor_pointer()
                                    .when(active, |d| d.bg(theme::selected()))
                                    .when(!active, |d| d.hover(|s| s.bg(theme::hover())))
                                    .child(div().w(px(12.)).text_xs().text_color(theme::accent()).child(if active { "✓" } else { "" }))
                                    .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis()
                                        .font_family(name.clone()).text_sm().child(name.clone()))
                                    .when(termfont::is_bundled(&name), |d| d.child(div().text_size(px(10.)).text_color(theme::faint()).child("内置")))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let n = n.clone();
                                        this.set_term_font(move || termfont::set_family(&n), cx);
                                    }))
                            })),
                    )
                    .child(
                        div().mt_1().flex().items_center().justify_between()
                            .child(label("字号"))
                            .child(div().flex().items_center().gap_2()
                                .child(button("term-size-down", "−", true).on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_term_font(move || termfont::set_font_size(size - 1.0), cx);
                                })))
                                .child(div().w(px(28.)).text_center().text_sm().child(format!("{size:.0}")))
                                .child(button("term-size-up", "+", true).on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_term_font(move || termfont::set_font_size(size + 1.0), cx);
                                })))),
                    )
                    .child(
                        div().flex().items_center().justify_between()
                            .child(label("行距"))
                            .child(div().flex().p(px(2.)).gap(px(2.)).corner_md().bg(theme::sidebar()).border_1().border_color(theme::border())
                                .children(termfont::LINE_PRESETS.iter().enumerate().map(|(i, (name, v))| {
                                    let v = *v;
                                    seg(("term-line", i).into(), (*name).into(), (line - v).abs() < 0.01)
                                        .on_click(cx.listener(move |this, _, _, cx| this.set_term_font(move || termfont::set_line_factor(v), cx)))
                                }))),
                    )
                    .child(div().mt_1().text_xs().text_color(theme::faint()).child(format!("缺字时依次使用：{fallbacks}")))
                    .child(
                        div().flex().justify_end().child(button("term-font-reset", "恢复默认", true).on_click(cx.listener(|this, _, _, cx| {
                            this.set_term_font(|| {
                                termfont::set_family(termfont::DEFAULT_FAMILY);
                                termfont::set_font_size(termfont::DEFAULT_SIZE);
                                termfont::set_line_factor(termfont::DEFAULT_LINE);
                            }, cx);
                        }))),
                    ))
                    .with_animation("term-settings-in", Animation::new(anim::fade()).with_easing(anim::ease_out), |d, t| d.opacity(t)),
            ))
    }
}
