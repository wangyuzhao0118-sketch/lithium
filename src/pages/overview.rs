//! 「概览」页：CPU、内存、网速、磁盘、显卡等状态卡片和走势图

use crate::*;
use crate::widgets::*;

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) raw: remote::RawStats,
    pub(crate) cpu_pct: f32,
    pub(crate) rx_rate: f64,
    pub(crate) tx_rate: f64,
}

/// 「概览」页的状态：最近一次读数和各项走势
#[derive(Default)]
pub(crate) struct Overview {
    pub(crate) stats: Option<Stats>,
    pub(crate) prev: Option<(Instant, remote::RawStats)>,
    pub(crate) cpu_hist: VecDeque<f32>,
    pub(crate) mem_hist: VecDeque<f32>,
    pub(crate) rx_hist: VecDeque<f32>,
    pub(crate) tx_hist: VecDeque<f32>,
    pub(crate) gpu_hist: HashMap<u32, VecDeque<f32>>,
}

impl Overview {
    /// 记下新的读数：算出 CPU 占用和网速，追加到走势里
    pub(crate) fn update(&mut self, raw: remote::RawStats) {
        let now = Instant::now();
        let mut st = Stats { raw: raw.clone(), ..Default::default() };
        if let Some((t, prev)) = &self.prev {
            let dt = now.duration_since(*t).as_secs_f64().max(0.001);
            let dtotal = raw.cpu_total.saturating_sub(prev.cpu_total) as f32;
            let didle = raw.cpu_idle.saturating_sub(prev.cpu_idle) as f32;
            st.cpu_pct = if dtotal > 0.0 { (1.0 - didle / dtotal) * 100.0 } else { 0.0 };
            st.rx_rate = raw.rx.saturating_sub(prev.rx) as f64 / dt;
            st.tx_rate = raw.tx.saturating_sub(prev.tx) as f64 / dt;
            push(&mut self.cpu_hist, st.cpu_pct);
            push(&mut self.rx_hist, st.rx_rate as f32);
            push(&mut self.tx_hist, st.tx_rate as f32);
        } else if let Some(old) = &self.stats {
            st.cpu_pct = old.cpu_pct;
        }
        let mem_pct = pct(raw.mem_total.saturating_sub(raw.mem_avail), raw.mem_total);
        push(&mut self.mem_hist, mem_pct);
        for g in &raw.gpus {
            push(self.gpu_hist.entry(g.index).or_default(), g.util.unwrap_or(0.0));
        }
        self.prev = Some((now, raw));
        self.stats = Some(st);
    }
}

pub(crate) fn push(q: &mut VecDeque<f32>, v: f32) {
    q.push_back(v);
    while q.len() > HIST {
        q.pop_front();
    }
}

impl Lithium {
    pub(crate) fn render_overview(&self) -> AnyElement {
        let s = self.session().unwrap();
        let Some(st) = &s.overview.stats else {
            return div().p_6().text_sm().text_color(theme::muted()).child("正在获取数据…").into_any_element();
        };
        let r = &st.raw;
        let mem_used = r.mem_total.saturating_sub(r.mem_avail);
        let mem_pct = pct(mem_used, r.mem_total);
        let big = |t: String| div().mt_1().text_2xl().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(t);
        let sub = |t: String| div().mt_1().text_xs().text_color(theme::muted()).child(t);

        div()
            .id("overview")
            .size_full()
            .overflow_y_scroll()
            .p_6()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div().flex().flex_wrap().gap_4()
                    .child(card().flex_1().min_w(px(220.))
                        .child(label("CPU"))
                        .child(big(format!("{:.1}%", st.cpu_pct)))
                        .child(div().mt_2().child(bar("cpu", st.cpu_pct, theme::level(st.cpu_pct))))
                        .child(sub(format!("{} 核 · 负载 {:.2} / {:.2} / {:.2}", r.cores, r.load[0], r.load[1], r.load[2])))
                        .child(history(&s.overview.cpu_hist, theme::accent())))
                    .child(card().flex_1().min_w(px(220.))
                        .child(label("内存"))
                        .child(big(format!("{mem_pct:.1}%")))
                        .child(div().mt_2().child(bar("mem", mem_pct, theme::level(mem_pct))))
                        .child(sub(format!(
                            "{} / {}{}",
                            fmt_bytes(mem_used as f64),
                            fmt_bytes(r.mem_total as f64),
                            if r.swap_total > 0 {
                                format!(" · Swap {} / {}", fmt_bytes((r.swap_total - r.swap_free) as f64), fmt_bytes(r.swap_total as f64))
                            } else {
                                String::new()
                            }
                        )))
                        .child(history(&s.overview.mem_hist, theme::ok()))),
            )
            .when(!r.gpus.is_empty(), |d| {
                d.child(div().flex().flex_wrap().gap_4().children(r.gpus.iter().map(|g| {
                    let util = g.util.unwrap_or(0.0);
                    let mem_pct = match (g.mem_used, g.mem_total) {
                        (Some(u), Some(t)) => pct(u, t),
                        _ => 0.0,
                    };
                    let mut info = vec![];
                    if let (Some(u), Some(t)) = (g.mem_used, g.mem_total) {
                        info.push(format!("显存 {} / {}", fmt_bytes(u as f64), fmt_bytes(t as f64)));
                    }
                    if let Some(t) = g.temp {
                        info.push(format!("{t:.0}°C"));
                    }
                    match (g.power, g.power_limit) {
                        (Some(p), Some(l)) => info.push(format!("{p:.0} / {l:.0} W")),
                        (Some(p), None) => info.push(format!("{p:.0} W")),
                        _ => {}
                    }
                    if let Some(f) = g.fan {
                        info.push(format!("风扇 {f:.0}%"));
                    }
                    let procs: Vec<&remote::GpuProc> = r.gpu_procs.iter().filter(|p| p.uuid == g.uuid).collect();
                    let empty = VecDeque::new();
                    let hist = s.overview.gpu_hist.get(&g.index).unwrap_or(&empty);
                    card().flex_1().min_w(px(320.))
                        .child(label(format!("GPU {} · {}", g.index, g.name)))
                        .child(div().flex().items_end().gap_4()
                            .child(big(match g.util { Some(u) => format!("{u:.0}%"), None => "—".into() }))
                            .child(div().pb_1().text_xs().text_color(theme::muted()).child(format!("显存 {mem_pct:.0}%")))
                            .when_some(g.temp, |d, t| d.child(div().pb_1().text_xs()
                                .text_color(if t >= 85.0 { theme::bad() } else if t >= 75.0 { theme::warn() } else { theme::muted() })
                                .child(format!("{t:.0}°C")))))
                        .child(div().mt_2().child(bar(&format!("gpu{}", g.index), util, theme::level(util))))
                        .child(div().mt_1p5().child(bar(&format!("gpumem{}", g.index), mem_pct, theme::level(mem_pct)).when(!theme::tty(), |b| b.h(px(3.)))))
                        .child(sub(info.join(" · ")))
                        .child(history(hist, theme::warn()))
                        .when(!procs.is_empty(), |d| {
                            d.child(div().mt_3().flex().flex_col().gap_1()
                                .child(label("占用显卡的进程"))
                                .children(procs.into_iter().map(|p| {
                                    // 能在进程列表里找到的话显示完整命令行
                                    let args = s.procs.list.iter().find(|x| x.pid == p.pid).map(|x| x.args.clone()).unwrap_or_default();
                                    div().flex().gap_3().text_xs()
                                        .child(cell(70.).font_family(theme::mono_font()).text_color(theme::muted()).child(p.pid.to_string()))
                                        .child(cell(120.).text_color(theme::text()).child(p.name.clone()))
                                        .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis()
                                            .font_family(theme::mono_font()).text_color(theme::faint()).child(args))
                                        .child(div().flex_shrink_0().font_family(theme::mono_font()).text_color(theme::text()).child(fmt_bytes(p.mem as f64)))
                                })))
                        })
                })))
            })
            .child(
                div().flex().flex_wrap().gap_4()
                    .child(card().flex_1().min_w(px(220.))
                        .child(label("网络"))
                        .child(div().mt_1().flex().gap_4().text_lg().font_weight(FontWeight::SEMIBOLD)
                            .child(div().text_color(theme::ok()).child(format!("↓ {}/s", fmt_bytes(st.rx_rate))))
                            .child(div().text_color(theme::accent()).child(format!("↑ {}/s", fmt_bytes(st.tx_rate)))))
                        .child(sub(format!("累计接收 {} · 发送 {}", fmt_bytes(r.rx as f64), fmt_bytes(r.tx as f64))))
                        .child({
                            // 上下行共用同一刻度，便于比较
                            let max = s.overview.rx_hist.iter().chain(s.overview.tx_hist.iter()).copied().fold(0.0, f32::max);
                            div().flex().flex_col()
                                .child(history(&scaled(&s.overview.rx_hist, max), theme::ok()).h(px(22.)))
                                .child(history(&scaled(&s.overview.tx_hist, max), theme::accent()).h(px(22.)).mt_1())
                        }))
                    .child(card().flex_1().min_w(px(220.))
                        .child(label("系统"))
                        .child(big(fmt_duration(r.uptime)))
                        .child(sub(format!("{} · {}", r.hostname, r.kernel)))),
            )
            .child(
                card()
                    .child(label("磁盘"))
                    .children(r.disks.iter().map(|d| {
                        let p = pct(d.used, d.total);
                        div().mt_3().flex().flex_col().gap_1()
                            .child(div().flex().justify_between()
                                .child(mono().text_color(theme::text()).child(d.mount.clone()))
                                .child(div().text_xs().text_color(theme::muted())
                                    .child(format!("{} / {} · {:.0}%", fmt_bytes(d.used as f64), fmt_bytes(d.total as f64), p))))
                            .child(bar(&format!("disk{}", d.mount), p, theme::level(p)))
                    })),
            )
            .into_any_element()
    }
}
