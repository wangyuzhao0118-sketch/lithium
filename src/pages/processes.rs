//! 「进程」页：进程列表、排序、搜索、发送信号

use crate::*;
use crate::widgets::*;

#[derive(Clone, Copy, PartialEq, Default)]
pub(crate) enum ProcSort {
    #[default]
    Cpu,
    Mem,
    Pid,
    Name,
}

/// 进程表里可以按宽度省略的列
#[derive(Clone, Copy)]
pub(crate) struct ProcCols {
    pub(crate) user: bool,
    pub(crate) rss: bool,
    pub(crate) etime: bool,
}

impl ProcCols {
    /// 先保证命令列至少 100 宽，剩下的空间按 用户 → RSS → 运行时长 的顺序放
    pub(crate) fn fit(center_w: f32) -> ProcCols {
        let mut budget = center_w - 72.0 - (64.0 + 150.0 + 60.0 + 60.0) - 4.0 * 12.0 - 100.0;
        let mut take = |w: f32| {
            let ok = budget >= w + 12.0;
            if ok {
                budget -= w + 12.0;
            }
            ok
        };
        let user = take(90.0);
        let rss = take(70.0);
        let etime = take(90.0);
        ProcCols { user, rss, etime }
    }
}

pub(crate) fn sort_procs(p: &mut [Proc], by: ProcSort) {
    match by {
        ProcSort::Cpu => p.sort_by(|a, b| b.cpu.total_cmp(&a.cpu)),
        ProcSort::Mem => p.sort_by(|a, b| b.mem.total_cmp(&a.mem)),
        ProcSort::Pid => p.sort_by_key(|x| x.pid),
        ProcSort::Name => p.sort_by_cached_key(|p| p.name.to_lowercase()),
    }
}

/// 「进程」页的状态
#[derive(Default)]
pub(crate) struct Procs {
    pub(crate) list: Vec<Proc>,
    pub(crate) sort: ProcSort,
    pub(crate) sel: Option<u32>,
}

impl Lithium {
    pub(crate) fn kill_selected(&mut self, sig: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.session() else { return };
        let Some(host) = self.current.clone() else { return };
        let Some(pid) = s.procs.sel else { return };
        let name = s.procs.list.iter().find(|p| p.pid == pid).map(|p| p.name.clone()).unwrap_or_default();
        let rx = window.prompt(
            PromptLevel::Warning,
            &format!("向 {host} 上的进程 {pid}（{name}）发送 SIG{sig}？"),
            None,
            &["确定", "取消"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if rx.await != Ok(0) {
                return;
            }
            this.update(cx, |app, cx| {
                let cmd = format!("kill -{sig} {pid} 2>/dev/null || sudo -n kill -{sig} {pid}");
                app.run_on(host, false, cmd, None, cx, Box::new(move |app, host, res, cx| {
                    match res {
                        Ok(_) => app.notify_user(format!("{host}：已向 {pid} 发送 SIG{sig}"), false),
                        Err(e) => app.notify_user(format!("{host}：操作失败：{e}"), true),
                    }
                    if app.current.as_deref() == Some(host) {
                        app.tick(cx);
                    }
                }));
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn render_processes(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.session().unwrap();
        let sel = s.procs.sel;
        let has_sel = sel.is_some();
        let q = self.query(&self.search.procs, cx);
        let rows: Vec<usize> = s
            .procs.list
            .iter()
            .enumerate()
            .filter(|(_, p)| matches(&q, &[&p.name, &p.args, &p.user, &p.pid.to_string()]))
            .map(|(i, _)| i)
            .collect();
        let summary = if q.is_empty() {
            format!("共 {} 个进程 · 每 2 秒刷新", s.procs.list.len())
        } else {
            format!("匹配 {} / {}", rows.len(), s.procs.list.len())
        };
        let cols = ProcCols::fit(self.center_w);
        let header = |id: &'static str, text: &'static str, w: Option<f32>, sort: Option<ProcSort>| {
            let active = sort.is_some() && sort == Some(s.procs.sort);
            let mut d = div().id(id).whitespace_nowrap().text_color(if active { theme::accent() } else { theme::faint() });
            d = match w { Some(w) => d.w(px(w)).flex_shrink_0(), None => d.flex_1() };
            if let Some(sort) = sort {
                d = d.cursor_pointer().hover(|s| s.text_color(theme::text())).on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(s) = this.session_mut() {
                        s.procs.sort = sort;
                        sort_procs(&mut s.procs.list, sort);
                    }
                    cx.notify();
                }));
            }
            d.child(if active { format!("{text} ↓") } else { text.to_string() })
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().px_6().py_3().flex().items_center().gap_2()
                    .child(div().w(px(240.)).flex_shrink_0().child(self.search.procs.clone()))
                    .child(div().flex_1().pl_1().text_xs().text_color(theme::muted()).whitespace_nowrap().overflow_hidden().text_ellipsis().child(summary))
                    .child(button("term", "结束 (TERM)", has_sel).when(has_sel, |b| b.on_click(cx.listener(|this, _, w, cx| this.kill_selected("TERM", w, cx)))))
                    .child(button("kill", "强制结束 (KILL)", has_sel).when(has_sel, |b| b.text_color(theme::bad()).on_click(cx.listener(|this, _, w, cx| this.kill_selected("KILL", w, cx))))),
            )
            .child(
                div().mx_6().px_3().py_2().flex().gap_3().text_xs().border_b_1().border_color(theme::border())
                    .child(header("h-pid", "PID", Some(64.), Some(ProcSort::Pid)))
                    .child(header("h-name", "名称", Some(150.), Some(ProcSort::Name)))
                    .when(cols.user, |d| d.child(header("h-user", "用户", Some(90.), None)))
                    .child(header("h-cpu", "CPU %", Some(60.), Some(ProcSort::Cpu)))
                    .child(header("h-mem", "内存 %", Some(60.), Some(ProcSort::Mem)))
                    .when(cols.rss, |d| d.child(header("h-rss", "RSS", Some(70.), None)))
                    .when(cols.etime, |d| d.child(header("h-time", "运行时长", Some(90.), None)))
                    .child(header("h-cmd", "命令", None, None)),
            )
            .child(
                div().flex_1().min_h(px(0.)).flex().flex_col().px_6().pb_4()
                    .when(rows.is_empty() && !q.is_empty(), |d| d.child(div().p_3().text_xs().text_color(theme::faint()).child("没有匹配的进程（只在 CPU 占用前 400 的进程中搜索）")))
                    .when(!rows.is_empty(), |d| {
                        d.child(
                            uniform_list("proc-list", rows.len(), cx.processor(move |this, range: Range<usize>, _, cx| {
                                let Some(s) = this.session() else { return vec![] };
                                let sel = s.procs.sel;
                                let items: Vec<Proc> = range.filter_map(|i| rows.get(i).and_then(|&j| s.procs.list.get(j)).cloned()).collect();
                                items.into_iter().map(|p| Self::proc_row(p, sel, cols, cx)).collect()
                            }))
                            .track_scroll(self.procs_scroll.clone())
                            .flex_1(),
                        )
                    }),
            )
    }

    pub(crate) fn proc_row(p: Proc, sel: Option<u32>, cols: ProcCols, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let pid = p.pid;
        let active = sel == Some(pid);
        div()
            .id(("proc", pid as usize))
            .w_full()
            .h(px(26.))
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .text_xs()
            .corner_md()
            .cursor_pointer()
            .text_color(theme::text())
            .when(active, |d| d.bg(theme::selected()))
            .when(!active, |d| d.hover(|s| s.bg(theme::hover())))
            .child(cell(64.).font_family(theme::mono_font()).text_color(theme::muted()).child(pid.to_string()))
            .child(cell(150.).child(p.name))
            .when(cols.user, |d| d.child(cell(90.).text_color(theme::muted()).child(p.user)))
            .child(cell(60.).font_family(theme::mono_font()).text_color(if p.cpu > 50.0 { theme::warn() } else { theme::text() }).child(format!("{:.1}", p.cpu)))
            .child(cell(60.).font_family(theme::mono_font()).child(format!("{:.1}", p.mem)))
            .when(cols.rss, |d| d.child(cell(70.).font_family(theme::mono_font()).text_color(theme::muted()).child(fmt_bytes(p.rss as f64))))
            .when(cols.etime, |d| d.child(cell(90.).font_family(theme::mono_font()).text_color(theme::muted()).child(p.etime)))
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(theme::mono_font()).text_color(theme::faint()).child(p.args))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(s) = this.session_mut() {
                    s.procs.sel = if s.procs.sel == Some(pid) { None } else { Some(pid) };
                }
                cx.notify();
            }))
    }
}
