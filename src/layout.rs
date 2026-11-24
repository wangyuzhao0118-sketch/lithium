//! 窗口框架：左侧服务器列表、顶栏、中间区域、右侧栏、底部提示和对话框

use crate::*;
use crate::widgets::*;

impl Render for Lithium {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 侧栏展开 / 收起
        self.left_t.set(if self.show_left { 1.0 } else { 0.0 });
        self.right_t.set(if self.show_right { 1.0 } else { 0.0 });
        if self.left_t.running() || self.right_t.running() {
            anim::keep_going();
        }
        let lt = self.left_t.value();
        let rt = self.right_t.value();
        self.center_w = f32::from(window.viewport_size().width) - LEFT_W * lt - self.right_w * rt;
        let center = self.render_center(window, cx);
        // 切换页面或服务器时内容淡入、轻微上浮
        let page = gpui::ElementId::Name(format!("page-{}-{}", self.current.as_deref().unwrap_or(""), self.tab.key()).into());
        let center = div()
            .relative()
            .size_full()
            .child(center)
            .with_animation(page, Animation::new(anim::fade()).with_easing(anim::ease_out), |d, t| d.opacity(t).top(px(6. * (1. - t))));

        let left = (lt > 0.001).then(|| {
            if lt >= 1.0 {
                self.render_left(cx).into_any_element()
            } else {
                // 动画中：外层宽度变化并裁剪，里面保持原宽度往左滑出，避免内容重新排版
                div().w(px(LEFT_W * lt)).h_full().flex_shrink_0().overflow_hidden()
                    .child(div().relative().left(px(-LEFT_W * (1. - lt))).h_full().child(self.render_left(cx)))
                    .into_any_element()
            }
        });
        let right = (rt > 0.001).then(|| {
            if rt >= 1.0 {
                self.render_right(cx).into_any_element()
            } else {
                // 终端保持原宽度，不会因为动画反复改变行列数
                div().w(px(self.right_w * rt)).h_full().flex_shrink_0().overflow_hidden()
                    .child(div().w(px(self.right_w)).h_full().child(self.render_right(cx)))
                    .into_any_element()
            }
        });
        let notice = self.render_notice(cx);
        let dialog = self.dialog.as_ref().map(|dlg| self.render_dialog(dlg, cx).into_any_element());
        let term_settings = (self.term_settings && self.show_right).then(|| self.render_term_settings(cx).into_any_element());
        if anim::frame_needed() {
            window.request_animation_frame();
        }
        div()
            .key_context("Lithium")
            .on_action(cx.listener(|this, _: &ToggleLeft, _, cx| { this.show_left = !this.show_left; cx.notify(); }))
            .on_action(cx.listener(|this, _: &ToggleRight, _, cx| { this.show_right = !this.show_right; cx.notify(); }))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.refresh(cx)))
            .on_action(cx.listener(|this, _: &NewTerminal, window, cx| this.new_terminal(window, cx)))
            .on_action(cx.listener(|this, _: &CloseTerminal, window, cx| {
                if let Some(ix) = this.session().map(|s| s.active_term) {
                    this.close_terminal(ix, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTerminal, window, cx| this.switch_terminal(1, window, cx)))
            .on_action(cx.listener(|this, _: &PrevTerminal, window, cx| this.switch_terminal(-1, window, cx)))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| this.focus_search(window, cx)))
            .on_action(cx.listener(|this, _: &ShowTerminal, window, cx| this.set_right_mode(RightMode::Terminal, window, cx)))
            .on_action(cx.listener(|this, _: &ShowDisk, window, cx| this.set_right_mode(RightMode::Disk, window, cx)))
            .on_action(cx.listener(|this, _: &ShowVideo, window, cx| this.set_right_mode(RightMode::Video, window, cx)))
            .on_action(cx.listener(|this, _: &ShowTransfers, window, cx| this.set_right_mode(RightMode::Transfer, window, cx)))
            .on_action(cx.listener(|this, _: &ShowPreview, window, cx| this.set_right_mode(RightMode::Preview, window, cx)))
            .on_action(cx.listener(|this, _: &ToggleTheme, _, cx| this.toggle_theme(cx)))
            .on_action(cx.listener(|this, _: &TermSettings, window, cx| {
                this.term_settings = !this.term_settings;
                if this.term_settings {
                    this.set_right_mode(RightMode::Terminal, window, cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &FileUp, _, cx| this.move_file_selection(-1, cx)))
            .on_action(cx.listener(|this, _: &FileDown, _, cx| this.move_file_selection(1, cx)))
            .on_action(cx.listener(|this, _: &FileOpen, window, cx| {
                if let Some(n) = this.session().and_then(|s| s.files.sel.clone()) {
                    this.open_file(n, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FileParent, _, cx| {
                if let Some(c) = this.session().map(|s| s.files.cwd.clone()).filter(|c| c != "/") {
                    // 回到上一级后选中刚才所在的文件夹
                    let name = c.trim_end_matches('/').rsplit('/').next().map(|s| s.to_string());
                    this.load_dir_select(remote::parent(&c), name, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FilePreview, window, cx| {
                if this.show_right && this.right_mode == RightMode::Preview {
                    this.set_right_mode(RightMode::Terminal, window, cx);
                    window.focus(&this.files_focus);
                } else {
                    this.show_preview(window, cx);
                }
            }))
            // 拖动终端栏宽度
            .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, window, cx| {
                if this.resizing {
                    if ev.pressed_button != Some(gpui::MouseButton::Left) {
                        this.resizing = false;
                    } else {
                        let w = f32::from(window.viewport_size().width);
                        let min_center = if this.show_left { LEFT_W + 380.0 } else { 380.0 };
                        this.right_w = (w - f32::from(ev.position.x)).clamp(320.0, (w - min_center).max(320.0));
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(|this, _, _, cx| {
                if this.resizing {
                    this.resizing = false;
                    cx.notify();
                }
            }))
            .when(self.resizing, |d| d.cursor_col_resize())
            .size_full()
            .relative()
            .flex()
            .bg(theme::bg())
            .text_color(theme::text())
            // 「终端」风格：整个界面都用终端字体
            .when_some(theme::ui_font(), |d, f| d.font_family(f))
            .children(left)
            .child(
                div().flex_1().min_w(px(0.)).h_full().flex().flex_col()
                    .child(self.render_topbar(lt, cx))
                    .child(div().flex_1().min_h(px(0.)).relative().child(center).children(notice)),
            )
            .children(right)
            .children(term_settings)
            .children(dialog)
    }
}

impl Lithium {
    pub(crate) fn render_left(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.current.clone();
        div()
            .w(px(LEFT_W))
            .flex_shrink_0()
            .h_full()
            .bg(theme::sidebar())
            .border_r_1()
            .border_color(theme::border())
            .flex()
            .flex_col()
            // 顶部留给红绿灯，可拖动窗口
            .child(div().h(px(TOPBAR_H)).flex_shrink_0().window_control_area(WindowControlArea::Drag))
            .child(
                div().px_4().pb_3().flex().items_center().gap_2().child(
                    div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child("Lithium"),
                ),
            )
            .child(
                div().px_2().child(
                    div().px_2().pb_1().flex().justify_between().items_center()
                        .child(label("服务器"))
                        .child(
                            div().id("refresh-hosts").text_xs().text_color(theme::faint()).cursor_pointer()
                                .hover(|s| s.text_color(theme::text()))
                                .child("刷新")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.hosts = remote::load_hosts();
                                    cx.notify();
                                })),
                        ),
                ),
            )
            .child(
                div()
                    .id("hosts")
                    .flex_1()
                    .overflow_y_scroll()
                    .px_2()
                    .when(self.hosts.is_empty(), |d| {
                        d.child(
                            div().px_2().py_2().text_xs().text_color(theme::faint())
                                .child("~/.ssh/config 中没有找到主机。点下方「编辑 SSH 配置」添加 Host 条目。"),
                        )
                    })
                    .children(self.hosts.iter().map(|h| {
                        let active = current.as_deref() == Some(h.as_str());
                        let status = self.sessions.get(h).map(|s| if s.connected { theme::ok() } else if s.error.is_some() { theme::warn() } else { theme::faint() });
                        let host = h.clone();
                        div()
                            .id(gpui::ElementId::Name(format!("host-{h}").into()))
                            .px_2()
                            .py(px(6.))
                            .mb(px(1.))
                            .corner_md()
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .text_sm()
                            .text_color(if active { theme::text() } else { theme::muted() })
                            .when(active, |d| d.bg(theme::selected()))
                            .when(!active, |d| d.hover(|s| s.bg(theme::hover())))
                            .child(div().size(px(7.)).corner_full().flex_shrink_0().bg(status.unwrap_or(theme::track())))
                            .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_ellipsis().child(h.clone()))
                            .on_click(cx.listener(move |this, _, window, cx| this.select_host(host.clone(), window, cx)))
                    })),
            )
            .when(current.is_some(), |d| {
                d.child(
                    div().px_2().pt_2().pb_1().border_t_1().border_color(theme::border())
                        .child(div().px_2().pb_1().child(label("功能")))
                        .children(Tab::ALL.iter().map(|&tab| {
                            let active = self.tab == tab;
                            div()
                                .id(gpui::ElementId::Name(format!("tab-{}", tab.label()).into()))
                                .px_2()
                                .py(px(6.))
                                .mb(px(1.))
                                .corner_md()
                                .flex()
                                .gap_2()
                                .cursor_pointer()
                                .text_sm()
                                .text_color(if active { theme::text() } else { theme::muted() })
                                .when(active, |d| d.bg(theme::selected()))
                                .when(!active, |d| d.hover(|s| s.bg(theme::hover())))
                                .child(div().w(px(16.)).text_color(if active { theme::accent() } else { theme::faint() }).child(tab.icon()))
                                .child(tab.label())
                                .on_click(cx.listener(move |this, _, _, cx| this.set_tab(tab, cx)))
                        })),
                )
            })
            .child(
                div().h(px(FOOTER_H)).flex_shrink_0().px_2().flex().flex_col().justify_center().border_t_1().border_color(theme::border()).child(
                    div()
                        .id("edit-config")
                        .px_2()
                        .py(px(6.))
                        .corner_md()
                        .text_xs()
                        .text_color(theme::muted())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::hover()))
                        .child("编辑 SSH 配置")
                        .on_click(cx.listener(|_, _, _, _| {
                            if let Some(home) = dirs::home_dir() {
                                let p = home.join(".ssh/config");
                                if !p.exists() {
                                    let _ = std::fs::create_dir_all(home.join(".ssh"));
                                    let _ = std::fs::write(&p, "# 示例：\n# Host myserver\n#     HostName 1.2.3.4\n#     User root\n#     Port 22\n");
                                }
                                let _ = std::process::Command::new("open").arg("-t").arg(&p).spawn();
                            }
                        })),
                ),
            )
    }

    /// `lt` 是左侧栏展开程度；收起时给红绿灯按钮让出位置
    pub(crate) fn render_topbar(&self, lt: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match &self.current {
            Some(h) => format!("{h}  ·  {}", self.tab.label()),
            None => "Lithium".into(),
        };
        let s = self.session();
        let status = s.map(|s| {
            if s.connected {
                ("已连接", theme::ok())
            } else if let Some(e) = &s.error {
                (if remote::needs_login(e) { "等待登录" } else { "连不上" }, theme::warn())
            } else {
                ("连接中", theme::faint())
            }
        });
        div()
            .h(px(TOPBAR_H))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .pl(px(16. + 68. * (1. - lt)))
            .border_b_1()
            .border_color(theme::border())
            .window_control_area(WindowControlArea::Drag)
            .child(
                div().id("toggle-left").text_sm().text_color(theme::faint()).cursor_pointer()
                    .hover(|s| s.text_color(theme::text()))
                    .child("◧")
                    .on_click(cx.listener(|this, _, _, cx| { this.show_left = !this.show_left; cx.notify(); })),
            )
            .child(div().flex_1().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme::text()).child(title))
            .when_some(status, |d, (text, color)| {
                d.child(div().flex().items_center().gap_1p5().text_xs().text_color(theme::muted())
                    .child(div().size(px(6.)).corner_full().bg(color)).child(text))
            })
            // 主题切换：深色时显示太阳（点了变浅色），浅色时显示月亮
            .child(
                div().id("toggle-theme").w(px(22.)).h(px(22.)).flex().items_center().justify_center().corner_md()
                    .text_sm().text_color(theme::faint()).cursor_pointer()
                    .hover(|s| s.text_color(theme::text()).bg(theme::hover()))
                    .child(if theme::current().is_dark { "☀" } else { "☾" })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx))),
            )
            .when(!self.show_right, |d| {
                d.child(
                    div().id("toggle-right").text_sm().text_color(theme::faint()).cursor_pointer()
                        .hover(|s| s.text_color(theme::text()))
                        .child("◨")
                        .on_click(cx.listener(|this, _, _, cx| { this.show_right = true; cx.notify(); })),
                )
            })
    }

    pub(crate) fn render_center(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(s) = self.session() else {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child("选择一台服务器"))
                .child(div().text_sm().text_color(theme::muted()).child("从左侧列表选择 ~/.ssh/config 中的主机，右侧终端会自动连接。"))
                .into_any_element();
        };
        if !s.connected && self.tab != Tab::Files {
            if let Some(err) = &s.error {
                let need_auth = remote::needs_login(err);
                let left = s.retry_at.map_or(0, |t| t.saturating_duration_since(Instant::now()).as_secs());
                let retry = if left > 0 { format!("{left} 秒后重试，⌘R 立即重试。") } else { "正在重试…".into() };
                return div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .px_8()
                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).text_color(theme::text())
                        .child(if need_auth { "请在右侧终端完成登录" } else { "暂时无法连接" }))
                    .child(div().text_sm().text_color(theme::muted()).max_w(px(460.))
                        .child(if need_auth { "输入密码或确认主机指纹后，面板会复用这条连接自动刷新。".into() } else { retry }))
                    .child(mono().mt_2().text_color(theme::faint()).max_w(px(520.)).child(err.clone()))
                    .into_any_element();
            }
            if s.overview.stats.is_none() {
                return div().size_full().flex().items_center().justify_center().text_sm().text_color(theme::muted())
                    .child("正在连接…").into_any_element();
            }
        }
        match self.tab {
            Tab::Overview => self.render_overview(),
            Tab::Processes => self.render_processes(cx).into_any_element(),
            Tab::Services => self.render_services(cx).into_any_element(),
            Tab::Docker => self.render_docker(cx).into_any_element(),
            Tab::Files => self.render_files(window, cx).into_any_element(),
            Tab::Ports => self.render_ports(cx).into_any_element(),
        }
    }

    pub(crate) fn render_right(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.session();
        let resizing = self.resizing;
        let mode = self.right_mode;
        // 标签栏：每个标签是一条独立的 SSH 会话（复用同一连接，无需重复登录）
        let tabs: Vec<(usize, String, bool, bool)> = s
            .map(|s| {
                s.terminals
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let t = t.read(cx);
                        let title = if t.title.trim().is_empty() { format!("终端 {}", i + 1) } else { t.title.clone() };
                        (i, title, i == s.active_term, t.exited)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let multi = tabs.len() > 1;
        div()
            .w(px(self.right_w))
            .flex_shrink_0()
            .h_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme::term_bg())
            .border_l_1()
            .border_color(if resizing { theme::accent() } else { theme::border() })
            // 左边缘拖动条：调整终端栏宽度
            .child(
                div()
                    .id("right-resize")
                    .absolute()
                    .left(px(-3.))
                    .top_0()
                    .bottom_0()
                    .w(px(6.))
                    .cursor_col_resize()
                    .hover(|s| s.bg(theme::accent().opacity(0.4)))
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _, _, cx| {
                        this.resizing = true;
                        cx.stop_propagation();
                        cx.notify();
                    })),
            )
            .child(
                div().h(px(TOPBAR_H)).flex_shrink_0().pl_2().pr_2().flex().items_end().gap_1().border_b_1().border_color(theme::border())
                    .window_control_area(WindowControlArea::Drag)
                    .child(self.render_mode_switch(cx))
                    .when(mode != RightMode::Terminal, |d| d.child(div().flex_1().mb(px(9.)).pl_1().text_xs().text_color(theme::faint())
                        .overflow_hidden().whitespace_nowrap().text_ellipsis()
                        .child(match (mode, &self.current) {
                            (RightMode::Disk, Some(h)) => h.clone(),
                            (RightMode::Video, _) => "空格 播放/暂停 · ← → 快退/快进 · M 静音".into(),
                            (RightMode::Transfer, _) => "上传 / 下载".into(),
                            (RightMode::Preview, _) => "↑↓ 切换文件 · 空格 预览".into(),
                            _ => String::new(),
                        })))
                    .when(mode == RightMode::Terminal, |d| d.child(
                        div().id("term-tabs").flex_1().min_w(px(0.)).h_full().flex().items_end().gap_1().overflow_x_scroll()
                            .children(tabs.into_iter().map(|(i, title, active, exited)| {
                                div()
                                    .id(("term-tab", i))
                                    .group("term-tab")
                                    .h(px(30.))
                                    .max_w(px(200.))
                                    .flex_shrink_0()
                                    .pl_3()
                                    .pr_1()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .corner_t_md()
                                    .text_xs()
                                    .cursor_pointer()
                                    .when(active, |d| d.bg(theme::selected()).text_color(theme::text()))
                                    .when(!active, |d| d.text_color(theme::muted()).hover(|s| s.bg(theme::hover())))
                                    .child(div().size(px(6.)).corner_full().flex_shrink_0().bg(if exited { theme::faint() } else { theme::ok() }))
                                    .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis().child(title))
                                    .child(
                                        div()
                                            .id(("term-close", i))
                                            .w(px(18.))
                                            .h(px(18.))
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .corner_sm()
                                            .text_color(theme::faint())
                                            .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
                                            .child(if multi { "×" } else { "↻" })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.close_terminal(i, window, cx);
                                            })),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(s) = this.session_mut() {
                                            s.active_term = i;
                                        }
                                        this.focus_terminal(window, cx);
                                        cx.notify();
                                    }))
                            }))
                            .when(s.is_some(), |d| {
                                d.child(
                                    div().id("term-new").mb_1().w(px(24.)).h(px(24.)).flex_shrink_0().flex().items_center().justify_center()
                                        .corner_md().text_sm().text_color(theme::faint()).cursor_pointer()
                                        .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
                                        .child("+")
                                        .on_click(cx.listener(|this, _, window, cx| this.new_terminal(window, cx))),
                                )
                            }),
                    ))
                    .when(mode == RightMode::Terminal, |d| d.child(
                        div().id("term-font-btn").mb_1().w(px(26.)).h(px(24.)).flex_shrink_0().flex().items_center().justify_center()
                            .corner_md().text_xs().cursor_pointer()
                            .when(self.term_settings, |d| d.bg(theme::selected()).text_color(theme::text()))
                            .when(!self.term_settings, |d| d.text_color(theme::faint()).hover(|s| s.bg(theme::hover()).text_color(theme::text())))
                            .child("Aa")
                            .on_click(cx.listener(|this, _, _, cx| { this.term_settings = !this.term_settings; cx.notify(); })),
                    ))
                    .child(div().id("hide-right").mb_1().w(px(24.)).h(px(24.)).flex().items_center().justify_center()
                        .corner_md().text_sm().text_color(theme::faint()).cursor_pointer()
                        .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
                        .child("⇥")
                        .on_click(cx.listener(|this, _, _, cx| { this.show_right = false; cx.notify(); }))),
            )
            .child({
                // 切换右侧栏内容或终端标签时淡入
                let key = format!("right-{}-{}-{}", mode.key(), self.current.as_deref().unwrap_or(""), s.map_or(0, |s| s.active_term));
                div().flex_1().min_h(px(0.)).flex().flex_col().child(match (mode, s) {
                (RightMode::Video, _) => div().flex_1().min_h(px(0.)).child(self.video.clone()),
                (RightMode::Transfer, _) => div().flex_1().min_h(px(0.)).child(self.transfers.clone()),
                (RightMode::Preview, _) => div().flex_1().min_h(px(0.)).child(self.preview.clone()),
                (RightMode::Disk, Some(s)) => div().flex_1().min_h(px(0.)).child(self.render_disk(s, cx)),
                (RightMode::Terminal, Some(s)) => div().flex_1().min_h(px(0.)).child(s.terminal().clone()),
                (_, None) => div().flex_1().flex().items_center().justify_center().text_sm().text_color(theme::faint())
                    .child(if mode == RightMode::Disk { "选择服务器后在这里查看磁盘占用" } else { "选择服务器后在这里打开 SSH 终端" }),
                })
                .with_animation(gpui::ElementId::Name(key.into()), Animation::new(anim::fade()).with_easing(anim::ease_out), |d, t| d.opacity(t))
            })
    }

    pub(crate) fn render_mode_switch(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let playing = self.video.read(cx).is_open();
        let following = self.preview.read(cx).is_following();
        let active_transfers = self.transfers.read(cx).active();
        div().mb(px(5.)).flex_shrink_0().flex().p(px(2.)).gap(px(2.)).corner_md().bg(theme::sidebar()).border_1().border_color(theme::border())
            .children(RightMode::ALL.into_iter().map(|m| {
                let active = self.right_mode == m;
                div()
                    .id(gpui::ElementId::Name(format!("mode-{}", m.key()).into()))
                    .px_2()
                    .py(px(2.))
                    .corner_sm()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme::selected()).text_color(theme::text()))
                    .when(!active, |d| d.text_color(theme::muted()).hover(|s| s.text_color(theme::text())))
                    .child(m.label())
                    // 后台有媒体在播放时给「播放」加个小圆点
                    .when(m == RightMode::Preview && following && !active, |d| d.child(div().size(px(5.)).corner_full().bg(theme::ok())))
                    .when(m == RightMode::Video && playing && !active, |d| d.child(div().size(px(5.)).corner_full().bg(theme::accent())))
                    .when(m == RightMode::Transfer && active_transfers > 0, |d| {
                        d.child(div().px_1().corner_full().bg(theme::accent()).text_color(theme::on_accent()).text_size(px(9.)).child(active_transfers.to_string()))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.set_right_mode(m, window, cx)))
            }))
    }

    /// 底部提示：浮上来淡入，到时间后淡出
    pub(crate) fn render_notice(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let n = self.notice.as_ref()?;
        let age = n.at.elapsed();
        let life = n.life();
        if age >= life {
            self.notice = None;
            return None;
        }
        let fade_at = life - NOTICE_FADE;
        let out = if age > fade_at {
            anim::keep_going();
            1.0 - (age - fade_at).as_secs_f32() / NOTICE_FADE.as_secs_f32()
        } else {
            // 到淡出时间时叫醒界面（这期间不需要每帧重绘）
            if self.notice_timer != n.id {
                self.notice_timer = n.id;
                let wait = fade_at - age;
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    this.update(cx, |_, cx| cx.notify()).ok();
                })
                .detach();
            }
            1.0
        };
        let id = n.id as usize;
        Some(
            div().absolute().bottom_4().left_6().right_6().flex().justify_center().child(
                div().relative().px_4().py_2().corner_lg().bg(theme::card()).border_1()
                    .border_color(if n.is_error { theme::bad() } else { theme::border() })
                    .text_xs().text_color(if n.is_error { theme::bad() } else { theme::text() })
                    .drop_shadow_lg()
                    .child(n.text.clone())
                    .with_animation(("notice", id), Animation::new(anim::panel()).with_easing(anim::ease_out), move |d, t| {
                        d.opacity(t.min(out)).top(px(10. * (1. - t) + 6. * (1. - out)))
                    }),
            )
            .into_any_element(),
        )
    }

    pub(crate) fn render_dialog(&self, d: &Dialog, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, ok) = match &d.kind {
            DialogKind::NewFolder => ("新建文件夹".to_string(), "创建"),
            DialogKind::Rename(old) => (format!("重命名「{old}」"), "重命名"),
            DialogKind::Forward => ("添加端口转发".to_string(), "转发"),
        };
        let cwd = self.session().map(|s| s.files.cwd.clone()).unwrap_or_default();
        // 每次打开对话框都是新的输入框，用它的 id 让动画重新开始
        let seq = d.input.entity_id().as_u64() as usize;
        div()
            .id("dialog-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(theme::backdrop())
            .flex()
            .items_center()
            .justify_center()
            // 用 mouse_down 而不是 click：在输入框里拖选文字拖到外面松开时不应关闭
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _, w, cx| this.close_dialog(w, cx)))
            .child(
                div()
                    .id("dialog")
                    .w(px(400.))
                    .p_5()
                    .corner_xl()
                    .bg(theme::card())
                    .border_1()
                    .border_color(theme::border())
                    .drop_shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_3()
                    // 点对话框本身不关闭
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(title))
                    .child(mono().text_color(theme::faint()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(match d.kind {
                        DialogKind::Forward => format!("服务器：{}　本地端口留空时自动选择", self.current.clone().unwrap_or_default()),
                        _ => format!("位置：{cwd}"),
                    }))
                    .child(d.input.clone())
                    .child(
                        div().flex().justify_end().gap_2()
                            .child(button("dlg-cancel", "取消", true).on_click(cx.listener(|this, _, w, cx| this.close_dialog(w, cx))))
                            .child(button("dlg-ok", ok, true).bg(theme::accent()).border_color(theme::accent()).text_color(theme::on_accent())
                                .on_click(cx.listener(|this, _, w, cx| this.submit_dialog(w, cx)))),
                    )
                    // 对话框从稍低的位置浮上来
                    .relative()
                    .with_animation(("dialog-card", seq), Animation::new(anim::panel()).with_easing(anim::ease_out), |d, t| d.top(px(14. * (1. - t)))),
            )
            .with_animation(("dialog-fade", seq), Animation::new(anim::fade()).with_easing(anim::ease_out), |d, t| d.opacity(t))
    }
}
