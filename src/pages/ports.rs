//! 「端口转发」页：服务器上正在监听的端口，以及转发到本机的管理

use crate::*;
use crate::widgets::*;

#[derive(Clone, PartialEq)]
pub(crate) enum FwdStatus {
    /// 等服务器连上后再建立
    Waiting,
    Starting,
    Active,
    Down(String),
}

pub(crate) struct FwdEntry {
    pub(crate) f: Forward,
    pub(crate) status: FwdStatus,
    pub(crate) last_try: Option<Instant>,
}

impl Lithium {
    pub(crate) fn load_listens(&mut self, cx: &mut Context<Self>) {
        self.run(false, forward::LISTEN_CMD.into(), cx, Box::new(|app, host, res, _| {
            let Some(s) = app.sessions.get_mut(host) else { return };
            match res {
                Ok(out) => s.listens = Some(forward::parse_ss(&out)),
                Err(e) => app.notify_user(format!("读取端口失败：{e}"), true),
            }
        }));
    }

    pub(crate) fn save_forwards(&self) {
        forward::save(&self.forwards.iter().map(|e| e.f.clone()).collect::<Vec<_>>());
    }

    pub(crate) fn add_forward(&mut self, f: Forward, cx: &mut Context<Self>) {
        if self.forwards.iter().any(|e| e.f.local == f.local) {
            self.notify_user(format!("本地端口 {} 已经用于其他转发", f.local), true);
            cx.notify();
            return;
        }
        self.forwards.push(FwdEntry { f: f.clone(), status: FwdStatus::Waiting, last_try: None });
        self.save_forwards();
        self.start_forward(f.local, false, cx);
    }

    /// 在后台建立转发（按本地端口识别）
    /// `quiet`：自动恢复时成功就不弹提示（失败原因在端口转发页里能看到）
    pub(crate) fn start_forward(&mut self, local: u16, quiet: bool, cx: &mut Context<Self>) {
        let Some(e) = self.forwards.iter_mut().find(|e| e.f.local == local) else { return };
        e.status = FwdStatus::Starting;
        e.last_try = Some(Instant::now());
        let f = e.f.clone();
        cx.spawn(async move |this, cx| {
            let ff = f.clone();
            let res = cx.background_executor().spawn(async move { forward::start(&ff) }).await;
            this.update(cx, |app, cx| {
                if let Some(e) = app.forwards.iter_mut().find(|e| e.f == f) {
                    e.status = match &res {
                        Ok(()) => FwdStatus::Active,
                        Err(err) => FwdStatus::Down(err.clone()),
                    };
                }
                match res {
                    Ok(()) if !quiet => app.notify_user(format!("已转发 {} → {}:{}", f.url(), f.host, f.remote), false),
                    Err(e) if !quiet => app.notify_user(format!("端口转发失败：{e}"), true),
                    _ => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn remove_forward(&mut self, local: u16, cx: &mut Context<Self>) {
        let Some(ix) = self.forwards.iter().position(|e| e.f.local == local) else { return };
        let e = self.forwards.remove(ix);
        self.save_forwards();
        cx.background_executor().spawn(async move { forward::stop(&e.f) }).detach();
        self.notify_user(format!("已停止转发 localhost:{local}"), false);
        cx.notify();
    }

    /// 定时检查：服务器连上后自动建立转发；转发断开（比如重新连接）后自动恢复
    pub(crate) fn check_forwards(&mut self, cx: &mut Context<Self>) {
        // 检查本地端口要连一下 socket，放到后台，不占用界面线程
        let active: Vec<u16> = self.forwards.iter().filter(|e| e.status == FwdStatus::Active).map(|e| e.f.local).collect();
        if !active.is_empty() && !self.fwd_checking {
            self.fwd_checking = true;
            cx.spawn(async move |this, cx| {
                let dead: Vec<u16> = cx
                    .background_executor()
                    .spawn(async move { active.into_iter().filter(|&p| !forward::alive(p)).collect() })
                    .await;
                this.update(cx, |app, cx| {
                    app.fwd_checking = false;
                    for e in app.forwards.iter_mut().filter(|e| e.status == FwdStatus::Active && dead.contains(&e.f.local)) {
                        e.status = FwdStatus::Down("连接已断开，正在恢复…".into());
                        e.last_try = None;
                    }
                    if !dead.is_empty() {
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        let mut retry = vec![];
        for e in &mut self.forwards {
            let connected = self.sessions.get(&e.f.host).is_some_and(|s| s.connected);
            match &e.status {
                FwdStatus::Starting | FwdStatus::Active => {}
                FwdStatus::Waiting | FwdStatus::Down(_) => {
                    let due = e.last_try.is_none_or(|t| t.elapsed() > Duration::from_secs(15));
                    if connected && due {
                        retry.push(e.f.local);
                    }
                }
            }
        }
        for local in retry {
            self.start_forward(local, true, cx);
        }
    }

    pub(crate) fn render_ports(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.session().unwrap();
        let host = self.current.clone().unwrap_or_default();
        let mine: Vec<&FwdEntry> = self.forwards.iter().filter(|e| e.f.host == host).collect();
        let listens = s.listens.clone();
        let proc_of = |port: u16| -> String {
            listens.as_ref().and_then(|l| l.as_ref()).and_then(|l| l.iter().find(|x| x.port == port)).map(|x| x.process.clone()).unwrap_or_default()
        };
        let forwarded: Vec<(u16, u16)> = mine.iter().map(|e| (e.f.remote, e.f.local)).collect();

        let fwd_rows = mine.iter().enumerate().map(|(i, e)| {
            let f = e.f.clone();
            let (dot, text) = match &e.status {
                FwdStatus::Active => (theme::ok(), "已转发".to_string()),
                FwdStatus::Starting => (theme::warn(), "正在建立…".to_string()),
                FwdStatus::Waiting => (theme::faint(), "等待连接服务器".to_string()),
                FwdStatus::Down(err) => (theme::bad(), err.clone()),
            };
            let process = proc_of(f.remote);
            let (url, url2, local) = (f.url(), f.url(), f.local);
            div()
                .id(("fwd", i))
                .px_3()
                .py_2()
                .corner_md()
                .flex()
                .items_center()
                .gap_3()
                .text_xs()
                .hover(|st| st.bg(theme::hover()))
                .child(div().size(px(7.)).corner_full().flex_shrink_0().bg(dot))
                .child(
                    div().flex_1().min_w(px(0.)).flex().flex_col().gap_0p5()
                        .child(div().flex().items_center().gap_2().font_family(theme::mono_font())
                            .child(div().text_color(theme::text()).child(format!("localhost:{}", f.local)))
                            .child(div().text_color(theme::faint()).child("→"))
                            .child(div().text_color(theme::muted()).overflow_hidden().whitespace_nowrap().text_ellipsis()
                                .child(format!("服务器 {}:{}", f.target, f.remote))))
                        .child(div().text_color(if matches!(e.status, FwdStatus::Down(_)) { theme::bad() } else { theme::faint() })
                            .overflow_hidden().whitespace_nowrap().text_ellipsis()
                            .child(if process.is_empty() { text } else { format!("{text} · {process}") })),
                )
                .child(button(("fwd-open", i), "在浏览器打开", true).on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url))))
                .child(button(("fwd-copy", i), "复制地址", true).on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(url2.clone()));
                    this.notify_user(format!("已复制 {url2}"), false);
                    cx.notify();
                })))
                .child(button(("fwd-stop", i), "停止", true).text_color(theme::bad())
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_forward(local, cx))))
        });

        let listen_view = match &listens {
            None => div().p_3().text_xs().text_color(theme::muted()).child("正在读取…").into_any_element(),
            Some(None) => div().p_3().text_xs().text_color(theme::faint()).child("服务器上没有 ss 命令，无法列出端口；可以用「添加转发…」手动输入。").into_any_element(),
            Some(Some(list)) => div().flex().flex_col()
                .child(
                    div().px_3().py_2().flex().gap_3().text_xs().text_color(theme::faint()).border_b_1().border_color(theme::border())
                        .child(cell(70.).child("端口"))
                        .child(cell(130.).child("监听地址"))
                        .child(div().flex_1().child("进程"))
                        .child(cell(150.).child("")),
                )
                .children(list.iter().enumerate().map(|(i, l)| {
                    let existing = forwarded.iter().find(|(r, _)| *r == l.port).map(|(_, loc)| *loc);
                    let (port, addr, host) = (l.port, l.addr.clone(), host.clone());
                    div()
                        .id(("listen", i))
                        .px_3()
                        .py(px(5.))
                        .corner_md()
                        .flex()
                        .items_center()
                        .gap_3()
                        .text_xs()
                        .hover(|st| st.bg(theme::hover()))
                        .child(cell(70.).font_family(theme::mono_font()).text_color(theme::text()).child(l.port.to_string()))
                        .child(cell(130.).font_family(theme::mono_font()).text_color(theme::muted()).child(l.addr.clone()))
                        .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis()
                            .text_color(if l.process.is_empty() { theme::faint() } else { theme::muted() })
                            .child(if l.process.is_empty() { "—".to_string() } else { l.process.clone() }))
                        .child(div().w(px(150.)).flex_shrink_0().flex().justify_end().child(match existing {
                            Some(loc) => button(("listen-open", i), format!("打开 localhost:{loc}"), true)
                                .text_color(theme::ok())
                                .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&format!("http://localhost:{loc}"))))
                                .into_any_element(),
                            None => button(("listen-fwd", i), "转发", true)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let f = Forward { host: host.clone(), local: forward::pick_local(port), target: forward::target_for(&addr), remote: port };
                                    this.add_forward(f, cx);
                                }))
                                .into_any_element(),
                        }))
                }))
                .into_any_element(),
        };

        div()
            .id("ports")
            .size_full()
            .overflow_y_scroll()
            .p_6()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                card()
                    .child(div().flex().items_center().gap_2()
                        .child(div().flex_1().child(label("已转发的端口")))
                        .child(button("fwd-add", "添加转发…", true).on_click(cx.listener(|this, _, w, cx| this.open_dialog(DialogKind::Forward, w, cx)))))
                    .child(div().mt_1().text_xs().text_color(theme::faint())
                        .child("通过已登录的 SSH 连接转发，只在本机 localhost 上可以访问。转发会被记住，下次连上服务器时自动恢复。"))
                    .child(div().mt_2().flex().flex_col()
                        .when(mine.is_empty(), |d| d.child(div().px_3().py_2().text_xs().text_color(theme::faint())
                            .child("还没有转发。在下面的列表里点「转发」，或者点「添加转发…」手动输入端口。")))
                        .children(fwd_rows)),
            )
            .child(
                card()
                    .child(div().flex().items_center().gap_2()
                        .child(div().flex_1().child(label(match &listens {
                            Some(Some(l)) => format!("服务器上正在监听的端口（{}）", l.len()),
                            _ => "服务器上正在监听的端口".to_string(),
                        })))
                        .child(button("listen-refresh", "刷新", true).on_click(cx.listener(|this, _, _, cx| this.load_listens(cx)))))
                    .child(div().mt_1().mb_2().text_xs().text_color(theme::faint())
                        .child("进程名只显示当前用户能看到的；root 进程的名字需要 root 权限才能看到。"))
                    .child(listen_view),
            )
    }
}
