//! 右侧栏「磁盘」面板：当前目录所在磁盘、所有磁盘、文件夹占用（du）

use crate::*;
use crate::widgets::*;

/// 右侧栏「磁盘」面板的状态
#[derive(Default)]
pub(crate) struct DiskPanel {
    /// 当前目录所在的磁盘
    pub(crate) info: Option<remote::DiskInfo>,
    pub(crate) all: Vec<remote::Disk>,
    /// 上次读取的时间和目录
    pub(crate) at: Option<(Instant, String)>,
    pub(crate) busy: bool,
    /// 文件夹占用（du）的结果，以及正在统计的目录
    pub(crate) du: Option<remote::DuResult>,
    pub(crate) du_busy: Option<String>,
}

impl Lithium {
    /// 读取「文件」页当前目录所在的磁盘；目录没变时最多 10 秒刷新一次
    pub(crate) fn refresh_disk(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(s) = self.session_mut() else { return };
        if !s.connected || s.disk.busy {
            return;
        }
        let cwd = s.files.cwd.clone();
        let fresh = s.disk.at.as_ref().is_some_and(|(t, dir)| dir == &cwd && t.elapsed() < Duration::from_secs(10));
        if fresh && !force {
            return;
        }
        s.disk.busy = true;
        self.run_limited(remote::disk_panel_cmd(&cwd), cx, Box::new(move |app, host, res, _| {
            let Some(s) = app.sessions.get_mut(host) else { return };
            s.disk.busy = false;
            s.disk.at = Some((Instant::now(), cwd));
            if let Ok(out) = res {
                let (cur, all) = remote::parse_disk_panel(&out);
                s.disk.info = cur;
                s.disk.all = all;
            }
        }));
    }

    /// 统计文件夹里每一项的大小
    pub(crate) fn run_du(&mut self, dir: String, cx: &mut Context<Self>) {
        let Some(s) = self.session_mut() else { return };
        if s.disk.du_busy.is_some() {
            return;
        }
        s.disk.du_busy = Some(dir.clone());
        self.run(false, remote::du_cmd(&dir), cx, Box::new(|app, host, res, _| {
            let Some(s) = app.sessions.get_mut(host) else { return };
            s.disk.du_busy = None;
            match res {
                Ok(out) => s.disk.du = Some(remote::parse_du(&out)),
                Err(e) => app.notify_user(format!("统计失败：{e}"), true),
            }
        }));
    }

    pub(crate) fn render_disk(&self, s: &Session, cx: &mut Context<Self>) -> impl IntoElement {
        let cwd = s.files.cwd.clone();
        let cur_mount = s.disk.info.as_ref().map(|d| d.mount.clone());
        let section = |t: &'static str| div().mt_5().mb_2().text_xs().text_color(theme::faint()).child(t);

        // 当前目录所在磁盘
        let current = match &s.disk.info {
            None => card().child(div().text_xs().text_color(theme::muted()).child(if s.connected { "正在读取…" } else { "等待连接…" })),
            Some(d) => {
                let p = pct(d.used, d.total);
                card()
                    .child(label("当前目录所在磁盘"))
                    .child(div().mt_1().flex().items_end().gap_3()
                        .child(div().flex_1().min_w(px(0.)).font_family(theme::mono_font()).text_lg().font_weight(FontWeight::SEMIBOLD).text_color(theme::text())
                            .overflow_hidden().whitespace_nowrap().text_ellipsis().child(d.mount.clone()))
                        .child(div().text_2xl().font_weight(FontWeight::SEMIBOLD).text_color(theme::level(p)).child(format!("{p:.1}%"))))
                    .child({
                        let frac = anim::smooth(&format!("panel{}", d.mount), p.clamp(0.0, 100.0)) / 100.0;
                        if theme::tty() {
                            div().mt_2().child(theme::meter(frac, theme::level(p)))
                        } else {
                            div().mt_2().h(px(10.)).w_full().corner_full().bg(theme::track())
                                .child(div().h_full().corner_full().bg(theme::level(p)).w(gpui::relative(frac)))
                        }
                    })
                    .child(div().mt_2().flex().gap_4().text_xs()
                        .child(div().text_color(theme::text()).child(format!("已用 {}", fmt_bytes(d.used as f64))))
                        .child(div().text_color(theme::ok()).child(format!("可用 {}", fmt_bytes(d.avail as f64))))
                        .child(div().text_color(theme::muted()).child(format!("共 {}", fmt_bytes(d.total as f64)))))
                    .child(mono().mt_2().text_color(theme::faint()).overflow_hidden().whitespace_nowrap().text_ellipsis()
                        .child(format!("{} · 目录 {}", d.device, d.dir)))
            }
        };

        // 所有磁盘，点击跳到「文件」页对应位置
        let all = s.disk.all.iter().enumerate().map(|(i, d)| {
            let p = pct(d.used, d.total);
            let active = cur_mount.as_deref() == Some(d.mount.as_str());
            let mount = d.mount.clone();
            div()
                .id(("disk", i))
                .px_3()
                .py_2()
                .corner_md()
                .cursor_pointer()
                .flex()
                .flex_col()
                .gap_1()
                .when(active, |e| e.bg(theme::selected()))
                .when(!active, |e| e.hover(|st| st.bg(theme::hover())))
                .child(div().flex().justify_between().gap_2()
                    .child(mono().text_color(theme::text()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(d.mount.clone()))
                    .child(div().flex_shrink_0().text_xs().text_color(theme::muted())
                        .child(format!("{} / {} · {p:.0}%", fmt_bytes(d.used as f64), fmt_bytes(d.total as f64)))))
                .child(bar(&format!("alldisk{}", d.mount), p, theme::level(p)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_tab(Tab::Files, cx);
                    this.load_dir(mount.clone(), cx);
                }))
        });

        // 文件夹占用
        let busy = s.disk.du_busy.clone();
        let du = s.disk.du.clone();
        let target = du.as_ref().map(|r| r.dir.clone()).unwrap_or_else(|| cwd.clone());
        let disk_used = s.disk.info.as_ref().map(|d| d.used).unwrap_or(0);
        let analyze_dir = cwd.clone();
        let du_view = match (&busy, &du) {
            (Some(dir), _) => div().p_3().text_xs().text_color(theme::muted()).child(format!("正在统计 {dir} …（最多 60 秒）")),
            (None, None) => div().p_3().text_xs().text_color(theme::faint())
                .child("统计当前文件夹里每个文件和子文件夹占用的空间（du，只统计本磁盘，最多 60 秒）。点击子文件夹可以继续往下看。"),
            (None, Some(r)) => {
                let max = r.items.first().map(|x| x.size).unwrap_or(0);
                let shown = 30;
                let rest: u64 = r.items.iter().skip(shown).map(|x| x.size).sum();
                let dir = r.dir.clone();
                div().flex().flex_col()
                    .child(div().px_3().pb_2().text_xs().text_color(theme::muted()).child(format!(
                        "共 {}{}{}",
                        fmt_bytes(r.total as f64),
                        if disk_used > 0 { format!("，占磁盘已用空间的 {:.1}%", pct(r.total, disk_used)) } else { String::new() },
                        if r.partial { " · 超时或部分无权限，结果可能不完整" } else { "" },
                    )))
                    .when(r.items.is_empty(), |d| d.child(div().px_3().text_xs().text_color(theme::faint()).child("空文件夹")))
                    .children(r.items.iter().take(shown).enumerate().map(|(i, it)| {
                        let share = pct(it.size, r.total);
                        let path = remote::join(&dir, &it.name);
                        let is_dir = it.is_dir;
                        div()
                            .id(("du", i))
                            .px_3()
                            .py(px(4.))
                            .corner_md()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .when(is_dir, |d| d.cursor_pointer().hover(|st| st.bg(theme::hover())))
                            .child(div().w(px(12.)).flex_shrink_0().text_color(if is_dir { theme::accent() } else { theme::faint() }).child(if is_dir { "▸" } else { "·" }))
                            .child(div().w(px(150.)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
                                .text_color(if is_dir { theme::text() } else { theme::muted() }).child(it.name.clone()))
                            .child({
                                let frac = anim::smooth(&format!("du{}", it.name), if max > 0 { it.size as f32 / max as f32 } else { 0.0 });
                                let color = if is_dir { theme::accent() } else { theme::muted() };
                                if theme::tty() {
                                    div().flex_1().min_w(px(40.)).child(theme::meter(frac, color))
                                } else {
                                    div().flex_1().min_w(px(40.)).h(px(6.)).corner_full().bg(theme::track())
                                        .child(div().h_full().corner_full().bg(color).w(gpui::relative(frac)))
                                }
                            })
                            .child(div().w(px(70.)).flex_shrink_0().text_right().font_family(theme::mono_font()).text_color(theme::text()).child(fmt_bytes(it.size as f64)))
                            .child(div().w(px(44.)).flex_shrink_0().text_right().font_family(theme::mono_font()).text_color(theme::faint()).child(format!("{share:.1}%")))
                            .when(is_dir, |d| d.on_click(cx.listener(move |this, _, _, cx| {
                                this.load_dir(path.clone(), cx);
                                this.run_du(path.clone(), cx);
                            })))
                    }))
                    .when(rest > 0, |d| d.child(div().px_3().py_1().text_xs().text_color(theme::faint())
                        .child(format!("其余 {} 项共 {}", r.items.len() - shown, fmt_bytes(rest as f64)))))
            }
        };
        let can_up = du.as_ref().is_some_and(|r| r.dir != "/") && busy.is_none();
        let up_dir = remote::parent(&target);

        div()
            .id("disk-panel")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .child(current)
            .child(section("所有磁盘（点击在「文件」中打开）"))
            .children(all)
            .child(
                div().mt_5().mb_2().flex().items_center().gap_2()
                    .child(div().flex_shrink_0().text_xs().text_color(theme::faint()).child("文件夹占用"))
                    .child(mono().flex_1().min_w(px(0.)).text_color(theme::muted()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(target))
                    .child(button("du-up", "↑ 上一级", can_up).when(can_up, |b| b.on_click(cx.listener(move |this, _, _, cx| {
                        this.load_dir(up_dir.clone(), cx);
                        this.run_du(up_dir.clone(), cx);
                    }))))
                    .child(button("du-run", if du.is_some() { "分析当前目录" } else { "开始分析" }, busy.is_none()).when(busy.is_none(), |b| {
                        b.on_click(cx.listener(move |this, _, _, cx| this.run_du(analyze_dir.clone(), cx)))
                    })),
            )
            .child(du_view)
    }
}
