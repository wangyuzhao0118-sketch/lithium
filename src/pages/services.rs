//! 「服务」页：systemd 服务列表、筛选、启停和日志

use crate::*;
use crate::widgets::*;

#[derive(Clone, Copy, PartialEq, Default)]
pub(crate) enum SvcFilter {
    #[default]
    All,
    Running,
    Failed,
}

/// 「服务」页的状态
#[derive(Default)]
pub(crate) struct Services {
    /// None 表示还没读取
    pub(crate) list: Option<Vec<Service>>,
    pub(crate) filter: SvcFilter,
    pub(crate) sel: Option<String>,
    pub(crate) logs: Option<String>,
}

impl Lithium {
    pub(crate) fn load_services(&mut self, cx: &mut Context<Self>) {
        self.run(false, remote::SERVICES_CMD.into(), cx, Box::new(|app, host, res, _| {
            let Some(s) = app.sessions.get_mut(host) else { return };
            match res {
                Ok(out) => s.services.list = Some(remote::parse_services(&out).unwrap_or_default()),
                Err(e) => app.notify_user(format!("读取服务失败：{e}"), true),
            }
        }));
    }

    pub(crate) fn load_logs(&mut self, unit: String, cx: &mut Context<Self>) {
        if !remote::valid_unit(&unit) {
            return;
        }
        self.run(true, remote::journal_cmd(&unit), cx, Box::new(move |app, host, res, _| {
            if let Some(s) = app.sessions.get_mut(host) {
                if s.services.sel.as_deref() == Some(&unit) {
                    s.services.logs = Some(res.unwrap_or_else(|e| e));
                }
            }
        }));
    }

    pub(crate) fn service_action(&mut self, action: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(unit) = self.session().and_then(|s| s.services.sel.clone()) else { return };
        let Some(host) = self.current.clone() else { return };
        if !remote::valid_unit(&unit) {
            return;
        }
        let prompt = format!("确定在 {host} 上对 {unit} 执行 {action}？");
        let go = move |app: &mut Lithium, cx: &mut Context<Lithium>| {
            app.notify_user(format!("正在执行 {action} {unit}…"), false);
            let u = unit.clone();
            app.run_on(host, true, remote::systemctl_cmd(action, &unit), None, cx, Box::new(move |app, host, res, cx| {
                match res {
                    Ok(_) => app.notify_user(format!("{host} / {u}：{action} 完成"), false),
                    Err(e) => app.notify_user(format!("{host} / {u}：{e}"), true),
                }
                if app.current.as_deref() == Some(host) {
                    app.load_services(cx);
                    app.load_logs(u, cx);
                } else if let Some(s) = app.sessions.get_mut(host) {
                    s.services.list = None;
                }
            }));
        };
        if matches!(action, "stop" | "restart" | "disable") {
            let rx = window.prompt(PromptLevel::Warning, &prompt, None, &["确定", "取消"], cx);
            cx.spawn(async move |this, cx| {
                if rx.await == Ok(0) {
                    this.update(cx, |app, cx| go(app, cx)).ok();
                }
            })
            .detach();
        } else {
            go(self, cx);
        }
    }

    pub(crate) fn render_services(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.session().unwrap();
        let Some(list) = &s.services.list else {
            return div().p_6().text_sm().text_color(theme::muted()).child("正在读取服务列表…").into_any_element();
        };
        if list.is_empty() {
            return div().p_6().text_sm().text_color(theme::muted()).child("这台服务器上没有 systemd，或没有可显示的服务。").into_any_element();
        }
        let filter = s.services.filter;
        let q = self.query(&self.search.services, cx);
        let sel = s.services.sel.clone();
        let selected = sel.as_ref().and_then(|u| list.iter().find(|x| &x.unit == u)).cloned();
        let rows: Vec<usize> = list
            .iter()
            .enumerate()
            .filter(|(_, x)| match filter {
                SvcFilter::All => true,
                SvcFilter::Running => x.active == "active",
                SvcFilter::Failed => x.active == "failed",
            })
            .filter(|(_, x)| matches(&q, &[&x.unit, &x.desc]))
            .map(|(i, _)| i)
            .collect();
        let count = rows.len();
        let chip = |id: &'static str, text: &'static str, f: SvcFilter| {
            let active = filter == f;
            div().id(id).px_2p5().py(px(3.)).corner_full().text_xs().cursor_pointer()
                .text_color(if active { theme::text() } else { theme::muted() })
                .when(active, |d| d.bg(theme::selected()))
                .when(!active, |d| d.hover(|s| s.bg(theme::hover())))
                .child(text)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(s) = this.session_mut() { s.services.filter = f; }
                    cx.notify();
                }))
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().px_6().py_3().flex().items_center().gap_1()
                    .child(chip("f-all", "全部", SvcFilter::All))
                    .child(chip("f-run", "运行中", SvcFilter::Running))
                    .child(chip("f-fail", "失败", SvcFilter::Failed))
                    .child(div().ml_2().w(px(200.)).flex_shrink_0().child(self.search.services.clone()))
                    .child(div().flex_1().pl_2().text_xs().text_color(theme::faint()).child(format!("{count} 个服务")))
                    .child(button("svc-refresh", "刷新", true).on_click(cx.listener(|this, _, _, cx| this.load_services(cx)))),
            )
            .child(
                div().flex_1().min_h(px(0.)).flex().flex_col().px_6().pb_2()
                    .when(rows.is_empty(), |d| d.child(div().p_3().text_xs().text_color(theme::faint()).child("没有匹配的服务")))
                    .when(!rows.is_empty(), |d| {
                        d.child(
                            uniform_list("svc-list", rows.len(), cx.processor(move |this, range: Range<usize>, _, cx| {
                                let Some(list) = this.session().and_then(|s| s.services.list.as_ref()) else { return vec![] };
                                let sel = this.session().and_then(|s| s.services.sel.clone());
                                let items: Vec<(usize, Service)> =
                                    range.filter_map(|i| rows.get(i).and_then(|&j| list.get(j)).map(|x| (i, x.clone()))).collect();
                                items.into_iter().map(|(i, x)| Self::svc_row(i, x, sel.as_deref(), cx)).collect()
                            }))
                            .track_scroll(self.svc_scroll.clone())
                            .flex_1(),
                        )
                    }),
            )
            .when_some(selected, |d, svc| {
                let running = svc.active == "active";
                let logs = s.services.logs.clone();
                d.child(
                    div().h(px(280.)).flex_shrink_0().border_t_1().border_color(theme::border()).flex().flex_col()
                        .child(
                            div().px_6().py_2().flex().items_center().gap_2()
                                .child(div().flex_1().font_family(theme::mono_font()).text_sm().text_color(theme::text()).child(svc.unit.clone()))
                                .when(running, |d| d
                                    .child(button("a-restart", "重启", true).on_click(cx.listener(|this, _, w, cx| this.service_action("restart", w, cx))))
                                    .child(button("a-stop", "停止", true).text_color(theme::bad()).on_click(cx.listener(|this, _, w, cx| this.service_action("stop", w, cx)))))
                                .when(!running, |d| d
                                    .child(button("a-start", "启动", true).on_click(cx.listener(|this, _, w, cx| this.service_action("start", w, cx)))))
                                .when(svc.enabled == "enabled", |d| d
                                    .child(button("a-disable", "取消自启", true).on_click(cx.listener(|this, _, w, cx| this.service_action("disable", w, cx)))))
                                .when(svc.enabled == "disabled", |d| d
                                    .child(button("a-enable", "设为自启", true).on_click(cx.listener(|this, _, w, cx| this.service_action("enable", w, cx))))),
                        )
                        .child(
                            div().id("svc-logs").flex_1().overflow_y_scroll().mx_6().mb_4().p_3().corner_md().bg(theme::term_bg())
                                .child(match logs {
                                    None => mono().text_color(theme::faint()).child("正在读取日志…"),
                                    Some(text) => mono().text_color(theme::muted()).flex().flex_col()
                                        .children(text.lines().rev().take(200).collect::<Vec<_>>().into_iter().rev().map(|l| div().whitespace_nowrap().child(l.to_string()))),
                                }),
                        ),
                )
            })
            .into_any_element()
    }

    pub(crate) fn svc_row(i: usize, x: Service, sel: Option<&str>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let unit = x.unit.clone();
        let active = sel == Some(x.unit.as_str());
        let color = match x.active.as_str() { "active" => theme::ok(), "failed" => theme::bad(), _ => theme::faint() };
        div()
            .id(("svc", i))
            .w_full()
            .h(px(26.))
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .text_xs()
            .corner_md()
            .cursor_pointer()
            .when(active, |d| d.bg(theme::selected()))
            .when(!active, |d| d.hover(|s| s.bg(theme::hover())))
            .child(div().size(px(7.)).corner_full().flex_shrink_0().bg(color))
            .child(cell(240.).font_family(theme::mono_font()).text_color(theme::text()).child(x.unit))
            .child(cell(120.).text_color(theme::muted()).child(format!("{} · {}", x.active, x.sub)))
            .child(cell(70.).text_color(theme::faint()).child(x.enabled))
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme::faint()).child(x.desc))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(s) = this.session_mut() {
                    s.services.sel = Some(unit.clone());
                    s.services.logs = None;
                }
                this.load_logs(unit.clone(), cx);
                cx.notify();
            }))
    }
}
