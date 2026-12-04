//! 「文件」页：目录浏览、选择和键盘操作、上传下载、删除、打开、预览和播放

use crate::*;
use crate::widgets::*;

/// 「文件」页的状态
pub(crate) struct Files {
    pub(crate) cwd: String,
    pub(crate) list: Vec<FileEntry>,
    pub(crate) sel: Option<String>,
    /// 读过目录了（第一次进入「文件」页时才读）
    pub(crate) loaded: bool,
    request: u64,
    pending_dir: Option<String>,
}

impl Default for Files {
    fn default() -> Self {
        Files { cwd: "~".into(), list: vec![], sel: None, loaded: false, request: 0, pending_dir: None }
    }
}

impl Files {
    fn begin_load(&mut self, path: String) -> u64 {
        self.request += 1;
        self.pending_dir = Some(path);
        self.request
    }

    fn finish_load(&mut self, request: u64) -> bool {
        if self.request != request {
            return false;
        }
        self.pending_dir.take().is_some()
    }
}

impl Lithium {
    pub(crate) fn load_dir(&mut self, path: String, cx: &mut Context<Self>) {
        self.load_dir_select(path, None, cx);
    }

    /// 读取目录；`select` 为读取完成后要选中的文件名
    pub(crate) fn load_dir_select(&mut self, path: String, select: Option<String>, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut() else { return };
        let cmd = remote::list_cmd(&path);
        let request = session.files.begin_load(path);
        self.run(false, cmd, cx, Box::new(move |app, host, res, cx| {
            let Some(s) = app.sessions.get_mut(host) else { return };
            if !s.files.finish_load(request) {
                return;
            }
            match res {
                Ok(out) => {
                    let (cwd, files) = remote::parse_ls(&out);
                    let moved = s.files.cwd != cwd;
                    s.files.cwd = cwd;
                    s.files.sel = select.filter(|n| files.iter().any(|f| &f.name == n));
                    s.files.list = files;
                    s.files.loaded = true;
                    // 换了目录就清空过滤条件，磁盘面板跟着刷新
                    if moved && app.current.as_deref() == Some(host) {
                        app.files_scroll.scroll_to_item(0, ScrollStrategy::Top);
                        app.search.files.update(cx, |i, cx| i.set_text("", None, cx));
                        if app.show_right && app.right_mode == RightMode::Disk {
                            app.refresh_disk(true, cx);
                        }
                    }
                }
                Err(e) => app.notify_user(format!("无法打开目录：{e}"), true),
            }
            if app.current.as_deref() == Some(host) {
                // 指定了要选中的文件时，把它滚到列表中间
                let sel = app.session().and_then(|s| s.files.sel.clone());
                if let Some(name) = sel {
                    let vis = app.visible_files(cx);
                    if let Some(ix) = app.session().and_then(|s| vis.iter().position(|&i| s.files.list[i].name == name)) {
                        app.files_scroll.scroll_to_item(ix, ScrollStrategy::Center);
                    }
                }
                app.sync_preview(cx);
            }
        }));
    }

    pub(crate) fn refresh_files_at(&mut self, host: &str, cwd: &str, select: Option<String>, cx: &mut Context<Self>) {
        let Some(s) = self.sessions.get_mut(host) else { return };
        if s.files.cwd != cwd || s.files.pending_dir.as_deref().is_some_and(|p| p != cwd) {
            return;
        }
        if self.current.as_deref() == Some(host) {
            self.load_dir_select(cwd.to_string(), select, cx);
        } else {
            s.files.loaded = false;
        }
    }

    pub(crate) fn selected_path(&self) -> Option<(String, bool)> {
        let s = self.session()?;
        let name = s.files.sel.as_ref()?;
        let f = s.files.list.iter().find(|f| &f.name == name)?;
        Some((remote::join(&s.files.cwd, name), f.is_dir))
    }

    pub(crate) fn download_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(host), Some((path, _))) = (self.current.clone(), self.selected_path()) else { return };
        let dir = dirs::download_dir().unwrap_or_else(|| PathBuf::from("."));
        self.transfers.update(cx, |t, cx| t.download(&host, &path, dir, cx));
        self.set_right_mode(RightMode::Transfer, window, cx);
    }

    pub(crate) fn upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cwd) = self.session().map(|s| s.files.cwd.clone()) else { return };
        let Some(host) = self.current.clone() else { return };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some("上传".into()),
        });
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            window_handle
                .update(cx, |_, window, cx| {
                    this.update(cx, |app, cx| {
                        app.transfers.update(cx, |t, cx| t.upload(&host, paths, &cwd, cx));
                        if app.current.as_deref() == Some(&host) {
                            app.set_right_mode(RightMode::Transfer, window, cx);
                        }
                    }).ok();
                })
                .ok();
        })
        .detach();
    }

    /// 把本地文件加入上传队列（「上传…」按钮和从 Finder 拖入都走这里）
    pub(crate) fn enqueue_upload(&mut self, paths: Vec<PathBuf>, dir: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.current.clone() else { return };
        if paths.is_empty() {
            return;
        }
        self.transfers.update(cx, |t, cx| t.upload(&host, paths, &dir, cx));
        self.set_right_mode(RightMode::Transfer, window, cx);
    }

    pub(crate) fn on_transfer_done(&mut self, ev: &TransferDone, cx: &mut Context<Self>) {
        match (&ev.result, ev.kind) {
            (Ok(_), transfer::Kind::Upload) => self.notify_user(format!("「{}」上传完成", ev.name), false),
            (Ok(Some(p)), transfer::Kind::Download) => self.notify_user(format!("已下载到 {}", p.display()), false),
            (Ok(None), _) => {}
            (Err(e), _) => self.notify_user(format!("「{}」传输失败：{e}", ev.name), true),
        }
        // 上传到当前正在看的目录时刷新文件列表
        if ev.kind == transfer::Kind::Upload {
            self.refresh_files_at(&ev.host, &ev.remote_dir, Some(ev.name.clone()), cx);
        }
        cx.notify();
    }

    pub(crate) fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, is_dir)) = self.selected_path() else { return };
        let Some(host) = self.current.clone() else { return };
        let dir = remote::parent(&path);
        let detail = if is_dir { "将删除该文件夹及其中所有内容，此操作不可恢复。" } else { "此操作不可恢复。" };
        let rx = window.prompt(PromptLevel::Critical, &format!("删除 {host}:{path}？"), Some(detail), &["删除", "取消"], cx);
        cx.spawn(async move |this, cx| {
            if rx.await != Ok(0) {
                return;
            }
            this.update(cx, |app, cx| {
                let cmd = format!("rm -rf -- {}", remote::sh_quote(&path));
                app.run_on(host, false, cmd, None, cx, Box::new(move |app, host, res, cx| {
                    match res {
                        Ok(_) => app.notify_user(format!("{host}：已删除"), false),
                        Err(e) => app.notify_user(format!("{host}：删除失败：{e}"), true),
                    }
                    app.refresh_files_at(host, &dir, None, cx);
                }));
            })
            .ok();
        })
        .detach();
    }

    /// 当前显示（过滤后）的文件在 `files` 里的下标
    pub(crate) fn visible_files(&self, cx: &App) -> Vec<usize> {
        let Some(s) = self.session() else { return vec![] };
        let q = self.query(&self.search.files, cx);
        s.files.list
            .iter()
            .enumerate()
            .filter(|(_, f)| self.show_hidden || !f.name.starts_with('.'))
            .filter(|(_, f)| matches(&q, &[&f.name]))
            .map(|(i, _)| i)
            .collect()
    }

    pub(crate) fn select_file(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        if let Some(s) = self.session_mut() {
            s.files.sel = name;
        }
        self.sync_preview(cx);
        cx.notify();
    }

    /// 上下键在文件列表里移动选择
    pub(crate) fn move_file_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let vis = self.visible_files(cx);
        let Some(s) = self.session() else { return };
        if vis.is_empty() {
            return;
        }
        let cur = s.files.sel.as_ref().and_then(|n| vis.iter().position(|&i| &s.files.list[i].name == n));
        let next = match cur {
            None if delta > 0 => 0,
            None => vis.len() - 1,
            Some(c) => (c as isize + delta).clamp(0, vis.len() as isize - 1) as usize,
        };
        let name = s.files.list[vis[next]].name.clone();
        self.files_scroll.scroll_to_item(next, ScrollStrategy::Center);
        self.select_file(Some(name), cx);
    }

    /// 打开文件：文件夹进入，音视频播放，其他文件预览
    pub(crate) fn open_file(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.session() else { return };
        let Some(f) = s.files.list.iter().find(|f| f.name == name) else { return };
        let path = remote::join(&s.files.cwd, &name);
        if f.is_dir {
            self.load_dir(path, cx);
        } else if media::mime_for(&name).is_some() || media::is_unsupported_video(&name) {
            let size = f.size;
            self.play_remote(path, size, window, cx);
        } else {
            self.select_file(Some(name), cx);
            self.show_preview(window, cx);
        }
    }

    /// 打开预览但不抢走文件列表的焦点
    pub(crate) fn show_preview(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.right_mode = RightMode::Preview;
        self.show_right = true;
        self.sync_preview(cx);
        cx.notify();
    }

    /// 在右侧播放器里播放服务器上的文件（边读边播）
    pub(crate) fn play_remote(&mut self, path: String, size: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.current.clone() else { return };
        let name = path.rsplit('/').next().unwrap_or("").to_string();
        if media::is_unsupported_video(&name) {
            self.notify_user("macOS 自带解码器不支持这种格式（mkv / webm / avi 等），可以下载后用 IINA 或 VLC 打开", true);
            cx.notify();
            return;
        }
        match media::register(&host, &path, size) {
            Ok(url) => {
                let audio = media::mime_for(&name).is_some_and(|m| m.starts_with("audio/"));
                self.video.update(cx, |v, cx| v.open(&url, false, name, format!("{host}:{path}"), audio, cx));
                self.set_right_mode(RightMode::Video, window, cx);
            }
            Err(e) => {
                self.notify_user(e, true);
                cx.notify();
            }
        }
    }

    pub(crate) fn render_files(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.session().unwrap();
        let cwd = s.files.cwd.clone();
        let sel = s.files.sel.clone();
        let sel_entry = sel.as_ref().and_then(|n| s.files.list.iter().find(|f| &f.name == n)).cloned();
        let has_sel = sel_entry.is_some();
        let sel_is_file = sel_entry.as_ref().is_some_and(|f| !f.is_dir);
        let show_hidden = self.show_hidden;
        let rows = self.visible_files(cx);
        let hidden_count = s.files.list.iter().filter(|f| f.name.starts_with('.')).count();
        let summary = if rows.len() == s.files.list.len() {
            format!("{} 项", s.files.list.len())
        } else {
            format!("显示 {} / {} 项", rows.len(), s.files.list.len())
        };

        // 面包屑
        let mut crumbs: Vec<(String, String)> = vec![("/".into(), "/".into())];
        let mut acc = String::new();
        for part in cwd.split('/').filter(|p| !p.is_empty()) {
            acc.push('/');
            acc.push_str(part);
            crumbs.push((part.to_string(), acc.clone()));
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().px_6().py_3().flex().items_center().gap_2()
                    .child(button("up", "↑ 上一级", cwd != "/").on_click(cx.listener(|this, _, _, cx| {
                        if let Some(c) = this.session().map(|s| s.files.cwd.clone()) {
                            this.load_dir(remote::parent(&c), cx);
                        }
                    })))
                    .child(
                        div().flex_1().min_w(px(0.)).overflow_hidden().flex().items_center().font_family(theme::mono_font()).text_xs()
                            .children(crumbs.into_iter().enumerate().map(|(i, (name, path))| {
                                div().flex().items_center()
                                    .when(i > 1, |d| d.child(div().text_color(theme::faint()).child("/")))
                                    .child(div().id(("crumb", i)).px_1().corner_sm().cursor_pointer().text_color(theme::muted())
                                        .hover(|s| s.text_color(theme::text()).bg(theme::hover()))
                                        .child(name)
                                        .on_click(cx.listener(move |this, _, _, cx| this.load_dir(path.clone(), cx))))
                            })),
                    )
                    .child(button("home", "主目录", true).on_click(cx.listener(|this, _, _, cx| this.load_dir("~".into(), cx))))
                    .child(button("refresh-files", "刷新", true).on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))),
            )
            .child(
                div().px_6().pb_2().flex().items_center().gap_2()
                    .child(div().w(px(220.)).flex_shrink_0().child(self.search.files.clone()))
                    .child(
                        div().id("toggle-hidden").flex().items_center().gap_1p5().px_2().py_1().corner_md().text_xs().cursor_pointer()
                            .text_color(theme::muted())
                            .hover(|s| s.bg(theme::hover()))
                            .child(div().size(px(12.)).flex().items_center().justify_center().corner_sm().border_1()
                                .border_color(if show_hidden { theme::accent() } else { theme::border() })
                                .when(show_hidden, |d| d.bg(theme::accent()).text_color(theme::on_accent()).child(div().text_size(px(9.)).child("✓"))))
                            .child(format!("隐藏文件（{hidden_count}）"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_hidden = !this.show_hidden;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1().text_xs().text_color(theme::faint()).whitespace_nowrap().overflow_hidden().text_ellipsis().child(summary))
                    .child(button("mkdir", "新建文件夹", true).on_click(cx.listener(|this, _, w, cx| this.open_dialog(DialogKind::NewFolder, w, cx))))
                    .child(button("upload", "上传…", true).on_click(cx.listener(|this, _, w, cx| this.upload(w, cx)))),
            )
            .child(
                div().mx_6().px_3().py_2().flex().gap_3().text_xs().text_color(theme::faint()).border_b_1().border_color(theme::border())
                    .child(div().flex_1().child("名称"))
                    .child(cell(80.).child("大小"))
                    .child(cell(90.).child("权限"))
                    .child(cell(120.).child("修改时间")),
            )
            .child(
                div().id("file-list").flex_1().min_h(px(0.)).flex().flex_col().px_6().pb_2()
                    .track_focus(&self.files_focus)
                    .key_context("FileList")
                    // 从 Finder 拖进来：放到空白处上传到当前目录
                    .drag_over::<ExternalPaths>(|st, _, _, _| st.bg(theme::accent().opacity(0.08)))
                    .on_drop(cx.listener({
                        let cwd = cwd.clone();
                        move |this, paths: &ExternalPaths, window, cx| this.enqueue_upload(paths.paths().to_vec(), cwd.clone(), window, cx)
                    }))
                    .when(rows.is_empty(), |d| d.child(div().p_3().text_xs().text_color(theme::faint()).child(
                        if !s.files.loaded { "正在读取…" } else if s.files.list.is_empty() { "空目录" } else { "没有匹配的文件" })))
                    .when(!rows.is_empty(), |d| {
                        // 虚拟列表：只渲染看得见的行，上万个文件也不卡
                        d.child(
                            uniform_list("file-rows", rows.len(), cx.processor(move |this, range: Range<usize>, _, cx| {
                                let Some(s) = this.session() else { return vec![] };
                                let items: Vec<(usize, FileEntry)> =
                                    range.filter_map(|i| rows.get(i).and_then(|&j| s.files.list.get(j)).map(|f| (i, f.clone()))).collect();
                                let (cwd, sel) = (s.files.cwd.clone(), s.files.sel.clone());
                                items.into_iter().map(|(i, f)| Self::file_row(i, f, &cwd, sel.as_deref(), &this.files_focus, cx)).collect()
                            }))
                            .track_scroll(self.files_scroll.clone())
                            .flex_1(),
                        )
                    }),
            )
            .child(
                div().h(px(FOOTER_H)).flex_shrink_0().px_6().flex().items_center().gap_2().border_t_1().border_color(theme::border())
                    .child(div().flex_1().min_w(px(0.)).text_xs().text_color(theme::faint()).whitespace_nowrap().overflow_hidden().text_ellipsis().child(match &sel_entry {
                        Some(f) => format!("已选择：{}", f.name),
                        None => "双击文件夹进入，双击视频 / 音频播放，双击其他文件预览；↑↓ 选择 · 回车打开 · 空格预览 · ⌫ 上一级；可从 Finder 拖入文件上传".into(),
                    }))
                    .child(button("f-cd", "在终端中打开", true).on_click(cx.listener(|this, _, window, cx| {
                        let target = match this.selected_path() {
                            Some((p, true)) => Some(p),
                            _ => this.session().map(|s| s.files.cwd.clone()),
                        };
                        if let Some(p) = target {
                            this.send_to_terminal(format!("cd {}", remote::sh_quote(&p)), window, cx);
                        }
                    })))
                    .child(button("f-preview", "预览", sel_is_file).when(sel_is_file, |b| b.on_click(cx.listener(|this, _, window, cx| this.show_preview(window, cx)))))
                    .child(button("f-edit", "编辑", sel_is_file).when(sel_is_file, |b| b.on_click(cx.listener(|this, _, window, cx| {
                        if let Some((p, _)) = this.selected_path() {
                            this.send_to_terminal(format!("${{EDITOR:-vi}} {}", remote::sh_quote(&p)), window, cx);
                        }
                    }))))
                    .when_some(sel_entry.as_ref().filter(|f| !f.is_dir && media::mime_for(&f.name).is_some()).map(|f| f.size), |d, size| {
                        d.child(button("f-play", "播放", true).text_color(theme::accent()).on_click(cx.listener(move |this, _, window, cx| {
                            if let Some((p, _)) = this.selected_path() {
                                this.play_remote(p, size, window, cx);
                            }
                        })))
                    })
                    .child(button("f-rename", "重命名", has_sel).when(has_sel, |b| b.on_click(cx.listener(|this, _, w, cx| {
                        if let Some(name) = this.session().and_then(|s| s.files.sel.clone()) {
                            this.open_dialog(DialogKind::Rename(name), w, cx);
                        }
                    }))))
                    .child(button("f-dl", "下载", has_sel).when(has_sel, |b| b.on_click(cx.listener(|this, _, w, cx| this.download_selected(w, cx)))))
                    .child(button("f-del", "删除", has_sel).when(has_sel, |b| b.text_color(theme::bad()).on_click(cx.listener(|this, _, w, cx| this.delete_selected(w, cx))))),
            )
    }

    pub(crate) fn file_row(i: usize, f: FileEntry, cwd: &str, sel: Option<&str>, focus: &FocusHandle, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let name = f.name.clone();
        let is_dir = f.is_dir;
        let active = sel == Some(f.name.as_str());
        let drop_dir = remote::join(cwd, &f.name);
        let focus = focus.clone();
        div()
            .id(("file", i))
            .w_full()
            // 拖到文件夹上：上传进该文件夹
            .when(is_dir, |d| {
                d.drag_over::<ExternalPaths>(|st, _, _, _| st.bg(theme::accent().opacity(0.25)))
                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                        this.enqueue_upload(paths.paths().to_vec(), drop_dir.clone(), window, cx)
                    }))
            })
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
            .child(
                div().flex_1().min_w(px(0.)).flex().items_center().gap_2()
                    .child(div().w(px(14.)).text_color(if is_dir { theme::accent() } else { theme::faint() })
                        .child(if is_dir { "▸" } else if f.kind == 'l' { "↪" } else { "·" }))
                    .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis()
                        .text_color(if is_dir { theme::text() } else { theme::muted() })
                        .child(if is_dir { format!("{}/", f.name) } else { f.name.clone() })),
            )
            .child(cell(80.).font_family(theme::mono_font()).text_color(theme::faint()).child(if is_dir { String::new() } else { fmt_bytes(f.size as f64) }))
            .child(cell(90.).font_family(theme::mono_font()).text_color(theme::faint()).child(f.mode.clone()))
            .child(cell(120.).text_color(theme::faint()).child(fmt_time(f.mtime)))
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                window.focus(&focus);
                if ev.click_count() >= 2 {
                    this.open_file(name.clone(), window, cx);
                } else {
                    this.select_file(Some(name.clone()), cx);
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_replies_only_apply_to_the_latest_request() {
        let mut files = Files::default();
        let first = files.begin_load("/a".into());
        let second = files.begin_load("/b".into());
        let latest = files.begin_load("/a".into());
        assert!(!files.finish_load(first));
        assert_eq!(files.pending_dir.as_deref(), Some("/a"));
        assert!(files.finish_load(latest));
        assert!(!files.finish_load(second));
        assert!(files.pending_dir.is_none());
    }
}
