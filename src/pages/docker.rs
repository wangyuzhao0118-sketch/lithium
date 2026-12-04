//! 「容器」页：Docker / Podman 容器列表、筛选、启停和日志

use crate::*;
use crate::widgets::*;

#[derive(Clone, Copy, PartialEq, Default)]
pub(crate) enum DockerFilter {
    #[default]
    All,
    Running,
    Stopped,
}

/// 「容器」页的状态
#[derive(Default)]
pub(crate) struct Containers {
    /// None 表示还没读取
    pub(crate) list: Option<DockerList>,
    pub(crate) filter: DockerFilter,
    pub(crate) sel: Option<String>,
    pub(crate) logs: Option<String>,
}

impl Lithium {
    pub(crate) fn docker_cli(&self) -> Option<String> {
        match self.session()?.docker.list.as_ref()? {
            DockerList::Ok { cli, .. } => Some(cli.clone()),
            _ => None,
        }
    }

    pub(crate) fn selected_container(&self) -> Option<Container> {
        let s = self.session()?;
        let id = s.docker.sel.as_ref()?;
        match s.docker.list.as_ref()? {
            DockerList::Ok { containers, .. } => containers.iter().find(|c| &c.id == id).cloned(),
            _ => None,
        }
    }

    pub(crate) fn load_container_logs(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(cli) = self.docker_cli() else { return };
        if !docker::valid_ref(&id) {
            return;
        }
        self.run(false, docker::logs_cmd(&cli, &id), cx, Box::new(move |app, host, res, _| {
            if let Some(s) = app.sessions.get_mut(host) {
                if s.docker.sel.as_deref() == Some(&id) {
                    s.docker.logs = Some(res.unwrap_or_else(|e| e));
                }
            }
        }));
    }

    pub(crate) fn container_action(&mut self, action: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(cli), Some(c)) = (self.docker_cli(), self.selected_container()) else { return };
        let Some(host) = self.current.clone() else { return };
        if !docker::valid_ref(&c.id) {
            return;
        }
        let label = match action {
            "start" => "启动",
            "stop" => "停止",
            "restart" => "重启",
            "rm" => "删除",
            _ => action,
        };
        let prompt = format!("确定{label} {host} 上的容器「{}」？", c.name);
        let go = move |app: &mut Lithium, cx: &mut Context<Lithium>| {
            app.notify_user(format!("正在{label} {}…", c.name), false);
            let (id, name) = (c.id.clone(), c.name.clone());
            app.run_on(host, false, docker::action_cmd(&cli, action, &c.id), None, cx, Box::new(move |app, host, res, cx| {
                let removed = action == "rm" && res.is_ok();
                match res {
                    Ok(_) => app.notify_user(format!("{host} / {name}：已{label}"), false),
                    Err(e) => app.notify_user(format!("{host} / {name}：{e}"), true),
                }
                if removed && let Some(s) = app.sessions.get_mut(host) && s.docker.sel.as_ref() == Some(&id) {
                    s.docker.sel = None;
                    s.docker.logs = None;
                }
                if app.current.as_deref() == Some(host) {
                    if !removed && app.session().and_then(|s| s.docker.sel.as_ref()) == Some(&id) {
                        app.load_container_logs(id, cx);
                    }
                    app.tick(cx);
                }
            }));
        };
        if matches!(action, "stop" | "restart" | "rm") {
            let detail = (action == "rm").then_some("容器会被删除（镜像和数据卷保留），此操作不可恢复。");
            let rx = window.prompt(PromptLevel::Warning, &prompt, detail, &[label, "取消"], cx);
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

    pub(crate) fn render_docker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.session().unwrap();
        let msg = |t: String| div().p_6().text_sm().text_color(theme::muted()).max_w(px(640.)).child(t).into_any_element();
        let (cli, list) = match &s.docker.list {
            None => return msg("正在读取容器列表…".into()),
            Some(DockerList::NoDocker) => return msg("这台服务器上没有安装 Docker 或 Podman。".into()),
            Some(DockerList::NoPermission(err)) => {
                return div().p_6().flex().flex_col().gap_2().max_w(px(640.))
                    .child(div().text_sm().text_color(theme::text()).child("当前用户没有权限访问 Docker"))
                    .child(div().text_xs().text_color(theme::muted())
                        .child("不在 docker 组里，也没有免密 sudo。可以在终端执行下面的命令把自己加入 docker 组，重新登录后生效；或者在终端里用 sudo 查看。"))
                    .child(mono().p_2().corner_md().bg(theme::term_bg()).text_color(theme::text()).child("sudo usermod -aG docker $USER"))
                    .child(mono().text_color(theme::faint()).child(err.clone()))
                    .child(div().flex().gap_2()
                        .child(button("dk-group", "在终端中执行", true).on_click(cx.listener(|this, _, w, cx| {
                            this.send_to_terminal("sudo usermod -aG docker $USER".into(), w, cx)
                        })))
                        .child(button("dk-sudo", "用 sudo 查看容器", true).on_click(cx.listener(|this, _, w, cx| {
                            this.send_to_terminal("sudo docker ps -a".into(), w, cx)
                        }))))
                    .into_any_element();
            }
            Some(DockerList::Ok { cli, containers }) => (cli.clone(), containers),
        };
        let filter = s.docker.filter;
        let q = self.query(&self.search.docker, cx);
        let rows: Vec<&Container> = list
            .iter()
            .filter(|c| match filter {
                DockerFilter::All => true,
                DockerFilter::Running => c.state == "running",
                DockerFilter::Stopped => c.state != "running",
            })
            .filter(|c| matches(&q, &[&c.name, &c.image, &c.id]))
            .collect();
        let running = list.iter().filter(|c| c.state == "running").count();
        let selected = self.selected_container();
        let chip = |id: &'static str, text: String, f: DockerFilter| {
            let active = filter == f;
            div().id(id).px_2p5().py(px(3.)).corner_full().text_xs().cursor_pointer()
                .text_color(if active { theme::text() } else { theme::muted() })
                .when(active, |d| d.bg(theme::selected()))
                .when(!active, |d| d.hover(|s| s.bg(theme::hover())))
                .child(text)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(s) = this.session_mut() {
                        s.docker.filter = f;
                    }
                    cx.notify();
                }))
        };
        let state_color = |st: &str| match st {
            "running" => theme::ok(),
            "paused" | "restarting" => theme::warn(),
            "dead" => theme::bad(),
            _ => theme::faint(),
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().px_6().py_3().flex().items_center().gap_1()
                    .child(chip("dk-all", format!("全部 {}", list.len()), DockerFilter::All))
                    .child(chip("dk-run", format!("运行中 {running}"), DockerFilter::Running))
                    .child(chip("dk-stop", format!("已停止 {}", list.len() - running), DockerFilter::Stopped))
                    .child(div().ml_2().w(px(200.)).flex_shrink_0().child(self.search.docker.clone()))
                    .child(div().flex_1().pl_2().text_xs().text_color(theme::faint()).whitespace_nowrap().overflow_hidden().text_ellipsis()
                        .child(format!("通过 {} · 每 2 秒刷新", docker::terminal_cli(&cli))))
                    .child(button("dk-refresh", "刷新", true).on_click(cx.listener(|this, _, _, cx| this.tick(cx)))),
            )
            .child(
                div().mx_6().px_3().py_2().flex().gap_3().text_xs().text_color(theme::faint()).border_b_1().border_color(theme::border())
                    .child(cell(170.).child("名称"))
                    .child(cell(170.).child("镜像"))
                    .child(cell(130.).child("状态"))
                    .child(cell(60.).child("CPU"))
                    .child(cell(70.).child("内存"))
                    .child(div().flex_1().child("端口")),
            )
            .child(
                div().id("dk-list").flex_1().overflow_y_scroll().px_6().pb_2()
                    .when(rows.is_empty(), |d| d.child(div().p_3().text_xs().text_color(theme::faint())
                        .child(if list.is_empty() { "没有容器" } else { "没有匹配的容器" })))
                    .children(rows.into_iter().enumerate().map(|(i, c)| {
                        let id = c.id.clone();
                        let active = s.docker.sel.as_deref() == Some(c.id.as_str());
                        div()
                            .id(("dk", i))
                            .px_3()
                            .py(px(5.))
                            .flex()
                            .items_center()
                            .gap_3()
                            .text_xs()
                            .corner_md()
                            .cursor_pointer()
                            .when(active, |d| d.bg(theme::selected()))
                            .when(!active, |d| d.hover(|s| s.bg(theme::hover())))
                            .child(div().w(px(170.)).flex_shrink_0().flex().items_center().gap_2()
                                .child(div().size(px(7.)).corner_full().flex_shrink_0().bg(state_color(&c.state)))
                                .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme::text()).child(c.name.clone())))
                            .child(cell(170.).font_family(theme::mono_font()).text_color(theme::muted()).child(c.image.clone()))
                            .child(cell(130.).text_color(theme::muted()).child(c.status.clone()))
                            .child(cell(60.).font_family(theme::mono_font()).text_color(if c.cpu.unwrap_or(0.0) > 50.0 { theme::warn() } else { theme::text() })
                                .child(c.cpu.map(|v| format!("{v:.1}%")).unwrap_or_default()))
                            .child(cell(70.).font_family(theme::mono_font()).text_color(theme::muted())
                                .child(c.mem.split('/').next().unwrap_or("").trim().to_string()))
                            .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(theme::mono_font()).text_color(theme::faint())
                                .child(c.ports.clone()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(s) = this.session_mut() {
                                    s.docker.sel = Some(id.clone());
                                    s.docker.logs = None;
                                }
                                this.load_container_logs(id.clone(), cx);
                                cx.notify();
                            }))
                    })),
            )
            .when_some(selected, |d, c| {
                let running = c.state == "running";
                let logs = s.docker.logs.clone();
                let host = self.current.clone().unwrap_or_default();
                let forwards: Vec<(u16, u16)> = self.forwards.iter().filter(|e| e.f.host == host).map(|e| (e.f.remote, e.f.local)).collect();
                let (log_cmd, shell_cmd) = (
                    format!("{} logs -f --tail 200 {}", docker::terminal_cli(&cli), c.id),
                    docker::shell_cmd(&cli, &c.id),
                );
                d.child(
                    div().h(px(300.)).flex_shrink_0().border_t_1().border_color(theme::border()).flex().flex_col()
                        .child(
                            div().px_6().pt_2().flex().items_center().gap_2()
                                .child(div().flex_1().min_w(px(0.)).flex().flex_col()
                                    .child(div().font_family(theme::mono_font()).text_sm().text_color(theme::text()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(c.name.clone()))
                                    .child(div().text_xs().text_color(theme::faint()).overflow_hidden().whitespace_nowrap().text_ellipsis()
                                        .child(format!("{} · {} · {}{}", c.image, c.status, &c.id[..c.id.len().min(12)],
                                            if c.mem.is_empty() { String::new() } else { format!(" · 内存 {} · 网络 {} · 磁盘 {}", c.mem, c.net, c.block) }))))
                                .when(running, |d| d
                                    .child(button("dk-restart", "重启", true).on_click(cx.listener(|this, _, w, cx| this.container_action("restart", w, cx))))
                                    .child(button("dk-stop1", "停止", true).text_color(theme::bad()).on_click(cx.listener(|this, _, w, cx| this.container_action("stop", w, cx)))))
                                .when(!running, |d| d
                                    .child(button("dk-start", "启动", true).on_click(cx.listener(|this, _, w, cx| this.container_action("start", w, cx))))
                                    .child(button("dk-rm", "删除", true).text_color(theme::bad()).on_click(cx.listener(|this, _, w, cx| this.container_action("rm", w, cx))))),
                        )
                        .child(
                            div().px_6().py_2().flex().flex_wrap().items_center().gap_2()
                                .child(button("dk-logs", "在终端中跟踪日志", true).on_click(cx.listener(move |this, _, w, cx| this.send_to_terminal(log_cmd.clone(), w, cx))))
                                .when(running, |d| d.child(button("dk-shell", "进入容器", true).on_click(cx.listener(move |this, _, w, cx| this.send_to_terminal(shell_cmd.clone(), w, cx)))))
                                .child(button("dk-relog", "刷新日志", true).on_click(cx.listener({
                                    let id = c.id.clone();
                                    move |this, _, _, cx| this.load_container_logs(id.clone(), cx)
                                })))
                                // 发布到宿主机的端口可以直接转发到本机
                                .children(docker::host_ports(&c.ports).into_iter().map(|port| {
                                    let existing = forwards.iter().find(|(r, _)| *r == port).map(|(_, l)| *l);
                                    let host = host.clone();
                                    match existing {
                                        Some(loc) => button(("dk-open", port as usize), format!("打开 localhost:{loc}"), true).text_color(theme::ok())
                                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&format!("http://localhost:{loc}"))))
                                            .into_any_element(),
                                        None => button(("dk-fwd", port as usize), format!("转发 {port} 到本机"), true)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let f = Forward { host: host.clone(), local: forward::pick_local(port), target: "localhost".into(), remote: port };
                                                this.add_forward(f, cx);
                                            }))
                                            .into_any_element(),
                                    }
                                })),
                        )
                        .child(
                            div().id("dk-logs-view").flex_1().overflow_y_scroll().mx_6().mb_4().p_3().corner_md().bg(theme::term_bg())
                                .child(match logs {
                                    None => mono().text_color(theme::faint()).child("正在读取日志…"),
                                    Some(text) if text.trim().is_empty() => mono().text_color(theme::faint()).child("（没有日志）"),
                                    Some(text) => mono().text_color(theme::muted()).flex().flex_col()
                                        .children(text.lines().map(|l| div().whitespace_nowrap().child(l.to_string())).collect::<Vec<_>>()),
                                }),
                        ),
                )
            })
            .into_any_element()
    }
}
