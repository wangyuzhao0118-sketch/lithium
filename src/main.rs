mod anim;
mod boxdraw;
mod termfont;
mod docker;
mod forward;
mod input;
mod layout;
mod media;
mod pages;
mod player;
mod preview;
mod remote;
mod state;
mod terminal;
mod theme;
mod transfer;
mod widgets;

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, AnyElement, App, Application, Bounds, ClickEvent, ClipboardItem, Context, Entity, ExternalPaths, Focusable, FontWeight, Hsla, KeyBinding,
    FocusHandle, Menu, MenuItem, PathPromptOptions, PromptLevel, ScrollStrategy, SharedString, Stateful, Subscription, Task, TitlebarOptions,
    UniformListScrollHandle, Window, WindowBounds, WindowControlArea, WindowOptions, actions, div, point, prelude::*, px, size, uniform_list,
};

use input::{InputEvent, TextInput};
use docker::{Container, DockerList};
use forward::Forward;
use player::VideoView;
use preview::{PreviewEvent, PreviewView};
use transfer::{TransferDone, Transfers};
use remote::{FileEntry, Proc, Service, fmt_bytes, fmt_duration, fmt_time};
use terminal::{TerminalEvent, TerminalView};
use theme::Shape;
use pages::{Containers, DiskPanel, Files, FwdEntry, FwdStatus, Overview, Procs, Services, sort_procs};

actions!(lithium, [Quit, ToggleLeft, ToggleRight, Refresh, NewTerminal, CloseTerminal, NextTerminal, PrevTerminal, FocusSearch, ShowTerminal, ShowDisk, ShowVideo, ShowTransfers, ShowPreview, ToggleTheme, TermSettings]);
actions!(files, [FileUp, FileDown, FileOpen, FileParent, FilePreview]);

const TOPBAR_H: f32 = 40.0;
/// 左侧栏底部和「文件」页底部操作栏的高度（含上边框），两条分隔线齐平
const FOOTER_H: f32 = 46.0;
const HIST: usize = 60;
const LEFT_W: f32 = 232.0;
/// 定时刷新（概览、进程、容器、磁盘面板）最多等这么久，超时就结束 ssh 并报错，下一轮照常刷新。
/// 服务器上 df、nvidia-smi 自己有 5～10 秒的时限（见 remote::PRELUDE），这里是最后的兜底
const REFRESH_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Overview,
    Processes,
    Services,
    Docker,
    Files,
    Ports,
}

impl Tab {
    const ALL: [Tab; 6] = [Tab::Overview, Tab::Processes, Tab::Services, Tab::Docker, Tab::Files, Tab::Ports];
    fn label(self) -> &'static str {
        match self {
            Tab::Overview => "概览",
            Tab::Processes => "进程",
            Tab::Services => "服务",
            Tab::Docker => "容器",
            Tab::Files => "文件",
            Tab::Ports => "端口转发",
        }
    }
    fn icon(self) -> &'static str {
        match self {
            Tab::Overview => "◔",
            Tab::Processes => "≡",
            Tab::Services => "⚙",
            Tab::Docker => "◫",
            Tab::Files => "▤",
            Tab::Ports => "⇄",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Tab::Overview => "overview",
            Tab::Processes => "processes",
            Tab::Services => "services",
            Tab::Docker => "docker",
            Tab::Files => "files",
            Tab::Ports => "ports",
        }
    }
    fn from_key(k: &str) -> Tab {
        Tab::ALL.into_iter().find(|t| t.key() == k).unwrap_or(Tab::Overview)
    }
}

/// 右侧栏显示的内容
#[derive(Clone, Copy, PartialEq)]
enum RightMode {
    Terminal,
    Disk,
    Video,
    Transfer,
    Preview,
}

impl RightMode {
    const ALL: [RightMode; 5] = [RightMode::Terminal, RightMode::Preview, RightMode::Disk, RightMode::Video, RightMode::Transfer];
    fn label(self) -> &'static str {
        match self {
            RightMode::Terminal => "终端",
            RightMode::Disk => "磁盘",
            RightMode::Video => "播放",
            RightMode::Transfer => "传输",
            RightMode::Preview => "预览",
        }
    }
    fn key(self) -> &'static str {
        match self {
            RightMode::Terminal => "terminal",
            RightMode::Disk => "disk",
            RightMode::Video => "video",
            RightMode::Transfer => "transfer",
            RightMode::Preview => "preview",
        }
    }
    fn from_key(k: &str) -> RightMode {
        RightMode::ALL.into_iter().find(|m| m.key() == k).unwrap_or(RightMode::Terminal)
    }
}

enum DialogKind {
    NewFolder,
    Rename(String),
    Forward,
}

struct Dialog {
    kind: DialogKind,
    host: String,
    cwd: String,
    input: Entity<TextInput>,
    _sub: Subscription,
}

/// 搜索框：进程 / 服务 / 文件各一个
struct Searches {
    procs: Entity<TextInput>,
    services: Entity<TextInput>,
    docker: Entity<TextInput>,
    files: Entity<TextInput>,
}

/// 定时刷新执行的是哪种命令
#[derive(Clone, Copy, PartialEq)]
enum Poll {
    Stats,
    Ps,
    Docker,
}

struct Session {
    terminals: Vec<Entity<TerminalView>>,
    active_term: usize,
    connected: bool,
    error: Option<String>,
    busy: bool,
    /// 没连上时，什么时候可以自己再试连一次（BatchMode）；None 表示等终端登录，不自己连
    retry_at: Option<Instant>,
    /// 连续连不上的次数，用来拉长重试间隔
    fails: u32,
    overview: Overview,
    procs: Procs,
    services: Services,
    files: Files,
    /// 右侧栏「磁盘」面板
    disk: DiskPanel,
    /// 「端口转发」页：None 未读取；Some(None) 服务器上没有 ss
    listens: Option<Option<Vec<forward::Listen>>>,
    docker: Containers,
}

impl Session {
    fn terminal(&self) -> &Entity<TerminalView> {
        &self.terminals[self.active_term.min(self.terminals.len() - 1)]
    }
}

struct Notice {
    id: u64,
    text: String,
    is_error: bool,
    at: Instant,
}

impl Notice {
    /// 显示多久（错误多留一会儿）
    fn life(&self) -> Duration {
        Duration::from_millis(if self.is_error { 6000 } else { 4000 })
    }
}

/// 提示淡出时长
const NOTICE_FADE: Duration = Duration::from_millis(300);

struct Lithium {
    hosts: Vec<String>,
    sessions: HashMap<String, Session>,
    current: Option<String>,
    tab: Tab,
    show_left: bool,
    show_right: bool,
    /// 侧栏展开程度 0~1，跟着 show_left / show_right 做动画
    left_t: anim::Tween,
    right_t: anim::Tween,
    notice_seq: u64,
    /// 已经为哪条提示安排了淡出计时
    notice_timer: u64,
    fwd_checking: bool,
    right_w: f32,
    right_mode: RightMode,
    video: Entity<VideoView>,
    transfers: Entity<Transfers>,
    preview: Entity<PreviewView>,
    forwards: Vec<FwdEntry>,
    /// 文件列表的焦点（上下键选择、回车打开、空格预览）
    files_focus: FocusHandle,
    procs_scroll: UniformListScrollHandle,
    svc_scroll: UniformListScrollHandle,
    files_scroll: UniformListScrollHandle,
    resizing: bool,
    /// 中间区域的宽度（上一次渲染时），用来决定表格显示哪些列
    center_w: f32,
    notice: Option<Notice>,
    show_hidden: bool,
    search: Searches,
    dialog: Option<Dialog>,
    /// 终端外观面板（字体、字号、行距）是否打开
    term_settings: bool,
    saved: state::UiState,
    _subs: Vec<Subscription>,
    _poller: Task<()>,
}

type Done = Box<dyn FnOnce(&mut Lithium, &str, Result<String, String>, &mut Context<Lithium>)>;

impl Lithium {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let poller = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(2000)).await;
                if this.update(cx, |app, cx| app.tick(cx)).is_err() {
                    break;
                }
            }
        });
        let search = Searches {
            procs: cx.new(|cx| TextInput::new("搜索名称 / 命令 / 用户 / PID", cx)),
            services: cx.new(|cx| TextInput::new("搜索服务", cx)),
            docker: cx.new(|cx| TextInput::new("搜索名称 / 镜像", cx)),
            files: cx.new(|cx| TextInput::new("过滤当前目录", cx)),
        };
        // 输入即过滤；Esc 先清空，再按一次回到终端
        let subs = [&search.procs, &search.services, &search.docker, &search.files]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(input, window, |this, input, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Changed => cx.notify(),
                    InputEvent::Submit => {}
                    InputEvent::Cancel => {
                        if input.read(cx).text().is_empty() {
                            this.focus_terminal(window, cx);
                        } else {
                            input.update(cx, |i, cx| i.set_text("", None, cx));
                        }
                    }
                })
            })
            .collect();
        let saved = state::UiState::load();
        theme::set(&saved.theme);
        termfont::set_family(&saved.term_font);
        termfont::set_font_size(saved.term_size);
        termfont::set_line_factor(saved.term_line);
        let transfers = cx.new(Transfers::new);
        let mut subs: Vec<Subscription> = subs;
        subs.push(cx.subscribe(&transfers, |this, _, ev: &TransferDone, cx| this.on_transfer_done(ev, cx)));
        let preview = cx.new(PreviewView::new);
        subs.push(cx.subscribe_in(&preview, window, |this, _, ev: &PreviewEvent, window, cx| match ev {
            PreviewEvent::Edit(p) => this.send_to_terminal(format!("${{EDITOR:-vi}} {}", remote::sh_quote(p)), window, cx),
            PreviewEvent::Download(p) => {
                let Some(host) = this.current.clone() else { return };
                let dir = dirs::download_dir().unwrap_or_else(|| PathBuf::from("."));
                this.transfers.update(cx, |t, cx| t.download(&host, p, dir, cx));
                this.set_right_mode(RightMode::Transfer, window, cx);
            }
        }));
        Self {
            hosts: remote::load_hosts(),
            sessions: HashMap::new(),
            current: None,
            tab: Tab::from_key(&saved.tab),
            show_left: saved.show_left,
            show_right: saved.show_right,
            left_t: anim::Tween::new(if saved.show_left { 1.0 } else { 0.0 }, anim::panel()).with_ease(anim::ease_in_out),
            right_t: anim::Tween::new(if saved.show_right { 1.0 } else { 0.0 }, anim::panel()).with_ease(anim::ease_in_out),
            notice_seq: 0,
            notice_timer: 0,
            fwd_checking: false,
            right_w: saved.right_w.clamp(320.0, 1600.0),
            // 播放器不会自动恢复，所以不把右侧栏停在空的播放页上
            right_mode: match RightMode::from_key(&saved.right_mode) {
                RightMode::Video => RightMode::Terminal,
                m => m,
            },
            video: cx.new(VideoView::new),
            transfers,
            preview,
            files_focus: cx.focus_handle(),
            procs_scroll: UniformListScrollHandle::new(),
            svc_scroll: UniformListScrollHandle::new(),
            files_scroll: UniformListScrollHandle::new(),
            forwards: forward::load()
                .into_iter()
                .map(|f| FwdEntry { f, status: FwdStatus::Waiting, last_try: None })
                .collect(),
            resizing: false,
            center_w: 1000.0,
            notice: None,
            show_hidden: saved.show_hidden,
            search,
            dialog: None,
            term_settings: false,
            saved,
            _subs: subs,
            _poller: poller,
        }
    }

    fn ui_state(&self) -> state::UiState {
        state::UiState {
            host: self.current.clone(),
            tab: self.tab.key().into(),
            show_left: self.show_left,
            show_right: self.show_right,
            right_w: self.right_w,
            show_hidden: self.show_hidden,
            right_mode: self.right_mode.key().into(),
            theme: theme::current().key.into(),
            term_font: termfont::family().to_string(),
            term_size: termfont::font_size(),
            term_line: termfont::line_factor(),
        }
    }

    /// 状态有变化时写盘（在定时器里调用，代价很小）
    fn save_state(&mut self) {
        let st = self.ui_state();
        if st != self.saved {
            st.save();
            self.saved = st;
        }
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = match self.tab {
            Tab::Processes => &self.search.procs,
            Tab::Services => &self.search.services,
            Tab::Files => &self.search.files,
            Tab::Docker => &self.search.docker,
            Tab::Overview | Tab::Ports => return,
        };
        if self.session().is_some() {
            window.focus(&input.read(cx).focus_handle(cx));
        }
    }

    fn query(&self, input: &Entity<TextInput>, cx: &App) -> String {
        input.read(cx).text().trim().to_lowercase()
    }

    fn session(&self) -> Option<&Session> {
        self.current.as_ref().and_then(|h| self.sessions.get(h))
    }

    fn session_mut(&mut self) -> Option<&mut Session> {
        let h = self.current.clone()?;
        self.sessions.get_mut(&h)
    }

    fn notify_user(&mut self, text: impl Into<String>, is_error: bool) {
        self.notice_seq += 1;
        self.notice = Some(Notice { id: self.notice_seq, text: text.into(), is_error, at: Instant::now() });
    }

    // ---------------------------------------------------------------- 远程调用

    fn run(&mut self, privileged: bool, cmd: String, cx: &mut Context<Self>, done: Done) {
        if let Some(host) = self.current.clone() {
            self.run_on(host, privileged, cmd, None, cx, done);
        }
    }

    /// 定时刷新用：最多等 REFRESH_TIMEOUT。否则服务器上一条卡住的命令会让刷新永远停在「进行中」
    fn run_limited(&mut self, cmd: String, cx: &mut Context<Self>, done: Done) {
        if let Some(host) = self.current.clone() {
            self.run_on(host, false, cmd, Some(REFRESH_TIMEOUT), cx, done);
        }
    }

    fn run_on(&mut self, host: String, privileged: bool, cmd: String, limit: Option<Duration>, cx: &mut Context<Self>, done: Done) {
        cx.spawn(async move |this, cx| {
            let h = host.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    if privileged { remote::run_privileged(&h, &cmd) } else { remote::run_within(&h, &cmd, limit) }
                })
                .await;
            this.update(cx, |app, cx| {
                done(app, &host, res, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn select_host(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sessions.contains_key(&host) {
            let terminal = self.make_terminal(&host, None, cx);
            self.sessions.insert(
                host.clone(),
                Session {
                    terminals: vec![terminal],
                    active_term: 0,
                    connected: false,
                    error: None,
                    busy: false,
                    retry_at: Some(Instant::now()),
                    fails: 0,
                    overview: Overview::default(),
                    procs: Procs::default(),
                    services: Services::default(),
                    files: Files::default(),
                    disk: DiskPanel::default(),
                    listens: None,
                    docker: Containers::default(),
                },
            );
        }
        if self.current.as_ref() != Some(&host) {
            self.preview.update(cx, |p, cx| p.clear(cx));
        }
        self.current = Some(host.clone());
        self.focus_terminal(window, cx);
        self.sync_preview(cx);
        self.tick(cx);
        self.on_tab_enter(cx);
        cx.notify();
    }

    // ---------------------------------------------------------------- 终端标签

    /// `run` 不为 None 时，新标签连上后直接执行这条命令（会话结束后按 Enter 重连时不再执行）
    fn make_terminal(&mut self, host: &str, run: Option<&str>, cx: &mut Context<Self>) -> Entity<TerminalView> {
        let mut args = remote::mux_args();
        args.push(host.to_string());
        let first = run.map(|cmd| {
            let mut a = remote::mux_args();
            a.extend(["-t".to_string(), host.to_string(), "--".to_string(), remote::tab_command(cmd)]);
            a
        });
        let terminal = cx.new(|cx| TerminalView::new("ssh", args, first, cx));
        // 标题变化或会话结束时刷新标签栏；终端里 ⌘+点击服务器上的文件链接时在「文件」页打开
        cx.subscribe(&terminal, |this, _, ev: &TerminalEvent, cx| {
            if let TerminalEvent::OpenPath(p) = ev {
                this.open_remote_path(p.clone(), cx);
            }
            cx.notify()
        })
        .detach();
        terminal
    }

    /// 打开服务器上的路径：文件夹在「文件」页进入，文件选中并在右侧预览
    fn open_remote_path(&mut self, path: String, cx: &mut Context<Self>) {
        let q = remote::sh_quote(&path);
        self.run(false, format!("if [ -d {q} ]; then echo d; elif [ -e {q} ]; then echo f; fi"), cx, Box::new(move |app, host, res, cx| {
            if app.current.as_deref() != Some(host) {
                return;
            }
            // 直接切页面，不走 on_tab_enter，避免默认目录的读取覆盖这里的结果
            match res.as_deref().map(str::trim) {
                Ok("d") => {
                    app.tab = Tab::Files;
                    app.load_dir(path, cx);
                }
                Ok("f") => {
                    app.tab = Tab::Files;
                    let name = path.rsplit('/').next().unwrap_or_default().to_string();
                    app.right_mode = RightMode::Preview;
                    app.show_right = true;
                    app.load_dir_select(remote::parent(&path), Some(name), cx);
                }
                _ => app.notify_user(format!("服务器上找不到 {path}"), true),
            }
        }));
    }

    fn focus_terminal(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = self.session() {
            let fh = s.terminal().read(cx).focus_handle(cx);
            window.focus(&fh);
        }
    }

    fn new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_terminal(None, window, cx);
    }

    /// 新建终端标签；`run` 不为 None 时连上后直接执行这条命令
    fn open_terminal(&mut self, run: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.current.clone() else { return };
        let t = self.make_terminal(&host, run, cx);
        if let Some(s) = self.sessions.get_mut(&host) {
            s.terminals.push(t);
            s.active_term = s.terminals.len() - 1;
        }
        self.show_right = true;
        self.right_mode = RightMode::Terminal;
        self.focus_terminal(window, cx);
        cx.notify();
    }

    fn close_terminal(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.session_mut() else { return };
        if s.terminals.len() <= 1 {
            // 最后一个标签：重新连接而不是关闭
            s.terminals[0].update(cx, |t, cx| t.restart(cx));
        } else {
            s.terminals.remove(ix);
            if s.active_term >= ix && s.active_term > 0 {
                s.active_term -= 1;
            }
        }
        self.focus_terminal(window, cx);
        cx.notify();
    }

    fn switch_terminal(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.session_mut() else { return };
        let n = s.terminals.len() as isize;
        s.active_term = ((s.active_term as isize + delta).rem_euclid(n)) as usize;
        self.focus_terminal(window, cx);
        cx.notify();
    }

    // ---------------------------------------------------------------- 切换页面、定时刷新

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.on_tab_enter(cx);
        self.tick(cx);
        cx.notify();
    }

    fn on_tab_enter(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.session() else { return };
        match self.tab {
            Tab::Services if s.services.list.is_none() => self.load_services(cx),
            Tab::Ports => self.load_listens(cx),
            Tab::Files if !s.files.loaded => {
                let cwd = s.files.cwd.clone();
                self.load_dir(cwd, cx)
            }
            _ => {}
        }
    }

    /// 定时刷新：概览和进程页
    fn tick(&mut self, cx: &mut Context<Self>) {
        self.save_state();
        if self.show_right && self.right_mode == RightMode::Disk {
            self.refresh_disk(false, cx);
        }
        self.check_forwards(cx);
        if let Some(n) = &self.notice {
            if n.at.elapsed() > n.life() {
                self.notice = None;
                cx.notify();
            }
        }
        let tab = self.tab;
        let Some(host) = self.current.clone() else { return };
        let Some(s) = self.sessions.get_mut(&host) else { return };
        if s.busy {
            return;
        }
        if !s.connected {
            // 没连上：先在本机看终端登录后有没有留下复用连接（ssh -O check，不发网络请求），有就直接用；
            // 没有时只在到了重试时间才自己试连（见 on_poll），免得每 2 秒向服务器发起一次登录
            let direct = s.retry_at.is_some_and(|t| Instant::now() >= t);
            s.busy = true;
            cx.spawn(async move |this, cx| {
                let h = host.clone();
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        if direct || remote::master_running(&h) {
                            remote::run_within(&h, remote::STATS_CMD, Some(REFRESH_TIMEOUT)).map(Some)
                        } else {
                            Ok(None)
                        }
                    })
                    .await;
                this.update(cx, |app, cx| match res {
                    Ok(Some(out)) => app.on_poll(&host, Poll::Stats, Ok(out), cx),
                    Err(e) => app.on_poll(&host, Poll::Stats, Err(e), cx),
                    // 还在等终端登录；刷新一下界面上的重试倒计时
                    Ok(None) => {
                        if let Some(s) = app.sessions.get_mut(&host) {
                            s.busy = false;
                        }
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
            return;
        }
        let (kind, cmd) = match tab {
            Tab::Processes => (Poll::Ps, remote::PS_CMD.to_string()),
            Tab::Docker => (Poll::Docker, docker::list_cmd()),
            Tab::Overview => (Poll::Stats, remote::STATS_CMD.to_string()),
            _ => return,
        };
        s.busy = true;
        self.run_limited(cmd, cx, Box::new(move |app, host, res, cx| app.on_poll(host, kind, res, cx)));
    }

    /// 定时刷新的结果
    fn on_poll(&mut self, host: &str, kind: Poll, res: Result<String, String>, cx: &mut Context<Self>) {
        let Some(s) = self.sessions.get_mut(host) else { return };
        s.busy = false;
        match res {
            Ok(out) => {
                let was = s.connected;
                s.connected = true;
                s.error = None;
                s.fails = 0;
                match kind {
                    Poll::Ps => {
                        s.procs.list = remote::parse_ps(&out);
                        sort_procs(&mut s.procs.list, s.procs.sort);
                    }
                    Poll::Docker => s.docker.list = Some(docker::parse_list(&out)),
                    Poll::Stats => match remote::parse_stats(&out) {
                        Ok(raw) => s.overview.update(raw),
                        Err(e) => s.error = Some(e),
                    },
                }
                if !was && self.current.as_deref() == Some(host) {
                    self.on_tab_enter(cx);
                }
            }
            Err(e) => {
                s.connected = false;
                // 要用户自己登录才能解决的（输密码、确认主机指纹），等终端登录后复用那条连接，不再自己试连：
                // 只能用密码登录的服务器不会收到一连串失败的登录，也不会因此触发 fail2ban、ufw limit 的封禁。
                // 网络问题则逐渐拉长间隔再试
                s.retry_at = if remote::needs_login(&e) {
                    None
                } else {
                    s.fails += 1;
                    Some(Instant::now() + remote::retry_delay(s.fails))
                };
                s.error = Some(e);
            }
        }
        cx.notify();
    }

    // ---------------------------------------------------------------- 对话框

    fn open_dialog(&mut self, kind: DialogKind, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(host), Some(session)) = (self.current.clone(), self.session()) else { return };
        let cwd = session.files.cwd.clone();
        let input = cx.new(|cx| {
            let placeholder = match kind {
                DialogKind::Forward => "例如 8188，或 9000:8188，或 9000:10.0.0.5:80",
                _ => "名称",
            };
            let mut i = TextInput::new(placeholder, cx);
            if let DialogKind::Rename(name) = &kind {
                // 默认只选中扩展名之前的部分，和 Finder 一样
                let stem = match name.rfind('.') {
                    Some(ix) if ix > 0 => ix,
                    _ => name.len(),
                };
                i.set_text(name.clone(), Some(0..stem), cx);
            }
            i
        });
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Submit => this.submit_dialog(window, cx),
            InputEvent::Cancel => this.close_dialog(window, cx),
            InputEvent::Changed => {}
        });
        window.focus(&input.read(cx).focus_handle(cx));
        self.dialog = Some(Dialog { kind, host, cwd, input, _sub: sub });
        cx.notify();
    }

    fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        self.focus_terminal(window, cx);
        cx.notify();
    }

    fn submit_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &self.dialog else { return };
        let name = d.input.read(cx).text().trim().to_string();
        if matches!(d.kind, DialogKind::Forward) {
            match forward::parse_input(&d.host, &name) {
                Ok(f) => {
                    self.close_dialog(window, cx);
                    self.add_forward(f, cx);
                }
                Err(e) => {
                    self.notify_user(e, true);
                    cx.notify();
                }
            }
            return;
        }
        if let Err(e) = remote::valid_name(&name) {
            self.notify_user(e, true);
            cx.notify();
            return;
        }
        let host = d.host.clone();
        let cwd = d.cwd.clone();
        let target = remote::join(&cwd, &name);
        let (cmd, ok_msg) = match &d.kind {
            DialogKind::NewFolder => (format!("mkdir -- {}", remote::sh_quote(&target)), format!("已创建文件夹 {name}")),
            DialogKind::Rename(old) if old == &name => {
                self.close_dialog(window, cx);
                return;
            }
            DialogKind::Rename(old) => (remote::rename_cmd(&remote::join(&cwd, old), &target), format!("已重命名为 {name}")),
            DialogKind::Forward => return,
        };
        self.close_dialog(window, cx);
        self.run_on(host, false, cmd, None, cx, Box::new(move |app, host, res, cx| {
            match res {
                Ok(_) => app.notify_user(format!("{host}：{ok_msg}"), false),
                Err(e) => app.notify_user(format!("{host}：操作失败：{e}"), true),
            }
            app.refresh_files_at(host, &cwd, Some(name), cx);
        }));
    }

    // ---------------------------------------------------------------- 在终端里执行命令

    /// 在右侧终端执行一条命令（cd 到目录 / 用 vim 打开文件）
    fn send_to_terminal(&mut self, line: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.session() else { return };
        let term = s.terminal().clone();
        let (fullscreen, exited) = {
            let t = term.read(cx);
            (t.in_fullscreen_app(), t.exited)
        };
        if fullscreen || exited {
            // 终端里开着 vim、htop 这类全屏程序时，敲进去的字符会被当成按键命令（vim 里会改动文件）；
            // 会话已结束时也收不到。改在新标签里执行
            self.open_terminal(Some(&line), window, cx);
            if fullscreen {
                self.notify_user("终端里正在运行全屏程序，已在新标签中执行", false);
            }
            return;
        }
        self.show_right = true;
        self.right_mode = RightMode::Terminal;
        term.update(cx, |t, cx| t.send_line(&line, cx));
        let fh = term.read(cx).focus_handle(cx);
        window.focus(&fh);
        cx.notify();
    }

    // ---------------------------------------------------------------- 右侧栏

    fn set_right_mode(&mut self, mode: RightMode, window: &mut Window, cx: &mut Context<Self>) {
        self.right_mode = mode;
        self.show_right = true;
        match mode {
            RightMode::Terminal => self.focus_terminal(window, cx),
            RightMode::Disk => self.refresh_disk(true, cx),
            RightMode::Video => window.focus(&self.video.read(cx).focus_handle(cx)),
            RightMode::Transfer => {}
            RightMode::Preview => self.sync_preview(cx),
        }
        cx.notify();
    }

    /// 右侧栏在「预览」时，显示「文件」页选中的文件
    fn sync_preview(&mut self, cx: &mut Context<Self>) {
        if !self.show_right || self.right_mode != RightMode::Preview {
            return;
        }
        let (Some(host), Some(s)) = (self.current.clone(), self.session()) else { return };
        let Some(f) = s.files.sel.as_ref().and_then(|n| s.files.list.iter().find(|f| &f.name == n)) else { return };
        let t = preview::Target { host, path: remote::join(&s.files.cwd, &f.name), size: f.size, mtime: f.mtime, is_dir: f.is_dir };
        self.preview.update(cx, |p, cx| p.open(t, cx));
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.hosts = remote::load_hosts();
        // 没连上时 ⌘R 立即重新试连
        if let Some(s) = self.session_mut()
            && !s.connected
        {
            s.retry_at = Some(Instant::now());
            s.fails = 0;
        }
        match self.tab {
            Tab::Services => self.load_services(cx),
            Tab::Ports => self.load_listens(cx),
            Tab::Docker => self.tick(cx),
            Tab::Files => {
                if let Some(cwd) = self.session().map(|s| s.files.cwd.clone()) {
                    self.load_dir(cwd, cx);
                }
            }
            _ => self.tick(cx),
        }
        cx.notify();
    }
}

// ==================================================================== 命令行自检

fn selftest(host: &str) {
    let t = Instant::now();
    match remote::run(host, remote::STATS_CMD).and_then(|o| remote::parse_stats(&o)) {
        Ok(r) => println!("stats ok ({:?}): host={} kernel={} cores={} mem={}/{} load={:?} disks={} rx={} up={}",
            t.elapsed(), r.hostname, r.kernel, r.cores, r.mem_avail, r.mem_total, r.load, r.disks.len(), r.rx, r.uptime),
        Err(e) => println!("stats err: {e}"),
    }
    match remote::run(host, remote::STATS_CMD).and_then(|o| remote::parse_stats(&o)) {
        Ok(r) => {
            for g in &r.gpus {
                println!("gpu {}: {} util={:?} mem={:?}/{:?} temp={:?} power={:?}/{:?} fan={:?}", g.index, g.name, g.util, g.mem_used, g.mem_total, g.temp, g.power, g.power_limit, g.fan);
            }
            println!("gpu procs: {:?}", r.gpu_procs.iter().map(|p| (p.pid, &p.name, p.mem)).collect::<Vec<_>>());
        }
        Err(e) => println!("gpu err: {e}"),
    }
    let t2 = Instant::now();
    match remote::run(host, &docker::list_cmd()) {
        Ok(o) => println!("docker ({:?}): {:?}", t2.elapsed(), docker::parse_list(&o)),
        Err(e) => println!("docker err: {e}"),
    }
    match remote::run(host, remote::PS_CMD) {
        Ok(o) => { let p = remote::parse_ps(&o); println!("ps ok: {} procs; first: {:?}", p.len(), p.first().map(|x| (&x.name, x.cpu, &x.args))); }
        Err(e) => println!("ps err: {e}"),
    }
    match remote::run(host, remote::SERVICES_CMD) {
        Ok(o) => { let s = remote::parse_services(&o); println!("services: {:?}", s.map(|v| (v.len(), v.first().map(|x| (x.unit.clone(), x.active.clone(), x.enabled.clone()))))); }
        Err(e) => println!("svc err: {e}"),
    }
    match remote::run(host, &remote::list_cmd("~")) {
        Ok(o) => { let (cwd, f) = remote::parse_ls(&o); println!("ls ok: {cwd} {} entries; {:?}", f.len(), f.iter().take(3).map(|x| (&x.name, x.is_dir, x.size)).collect::<Vec<_>>()); }
        Err(e) => println!("ls err: {e}"),
    }
    println!("total {:?}", t.elapsed());
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "--selftest" {
        return selftest(&args[2]);
    }
    if args.len() == 4 && args[1] == "--selftest-forward" {
        return forward::selftest(&args[2], args[3].parse().unwrap_or(80));
    }
    if args.len() == 4 && args[1] == "--selftest-preview" {
        return preview::selftest(&args[2], &args[3]);
    }
    if args.len() == 3 && args[1] == "--selftest-transfer" {
        return transfer::selftest(&args[2]);
    }
    if args.len() == 4 && args[1] == "--selftest-player" {
        let (host, path) = (&args[2], &args[3]);
        let size = remote::run(host, &format!("stat -Lc %s -- {}", remote::sh_quote(path)))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        match media::register(host, path, size) {
            Ok(url) => player::selftest(&url, false),
            Err(e) => println!("{e}"),
        }
        return;
    }
    Application::new().run(|cx: &mut App| {
        input::bind_keys(cx);
        termfont::register(cx);
        cx.bind_keys([
            KeyBinding::new("cmd-f", FocusSearch, None),
            KeyBinding::new("cmd-alt-1", ShowTerminal, None),
            KeyBinding::new("cmd-alt-2", ShowDisk, None),
            KeyBinding::new("cmd-alt-3", ShowVideo, None),
            KeyBinding::new("cmd-alt-4", ShowTransfers, None),
            KeyBinding::new("cmd-alt-5", ShowPreview, None),
            KeyBinding::new("cmd-shift-t", ToggleTheme, None),
            KeyBinding::new("cmd-,", TermSettings, None),
            KeyBinding::new("up", FileUp, Some("FileList")),
            KeyBinding::new("down", FileDown, Some("FileList")),
            KeyBinding::new("enter", FileOpen, Some("FileList")),
            KeyBinding::new("cmd-down", FileOpen, Some("FileList")),
            KeyBinding::new("backspace", FileParent, Some("FileList")),
            KeyBinding::new("cmd-up", FileParent, Some("FileList")),
            KeyBinding::new("space", FilePreview, Some("FileList")),
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-b", ToggleLeft, None),
            KeyBinding::new("cmd-j", ToggleRight, None),
            KeyBinding::new("cmd-r", Refresh, None),
            KeyBinding::new("cmd-t", NewTerminal, None),
            KeyBinding::new("cmd-w", CloseTerminal, None),
            KeyBinding::new("cmd-shift-]", NextTerminal, None),
            KeyBinding::new("cmd-shift-[", PrevTerminal, None),
            KeyBinding::new("ctrl-tab", NextTerminal, None),
            KeyBinding::new("ctrl-shift-tab", PrevTerminal, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.set_menus(vec![
            Menu { name: "Lithium".into(), items: vec![MenuItem::action("退出 Lithium", Quit)] },
            Menu {
                name: "显示".into(),
                items: vec![
                    MenuItem::action("切换左侧栏", ToggleLeft),
                    MenuItem::action("切换终端栏", ToggleRight),
                    MenuItem::action("刷新", Refresh),
                    MenuItem::action("搜索", FocusSearch),
                    MenuItem::separator(),
                    MenuItem::action("新建终端标签", NewTerminal),
                    MenuItem::action("关闭终端标签", CloseTerminal),
                    MenuItem::action("下一个标签", NextTerminal),
                    MenuItem::action("上一个标签", PrevTerminal),
                    MenuItem::separator(),
                    MenuItem::action("右侧栏：终端", ShowTerminal),
                    MenuItem::action("右侧栏：磁盘", ShowDisk),
                    MenuItem::action("右侧栏：播放器", ShowVideo),
                    MenuItem::action("右侧栏：传输", ShowTransfers),
                    MenuItem::action("右侧栏：预览", ShowPreview),
                    MenuItem::separator(),
                    MenuItem::action("切换深色 / 浅色主题", ToggleTheme),
                    MenuItem::action("外观（主题 / 终端字体）…", TermSettings),
                ],
            },
        ]);
        let bounds = Bounds::centered(None, size(px(1440.), px(880.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Lithium".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(14.), px(13.))),
                }),
                window_min_size: Some(size(px(900.), px(560.))),
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| {
                    let mut app = Lithium::new(window, cx);
                    // 命令行参数：lithium [主机] [--tab overview|processes|services|files]
                    let args: Vec<String> = std::env::args().skip(1).collect();
                    let mut it = args.iter();
                    let mut host = None;
                    let mut play = None;
                    // 调试用：直接打开到某个状态，方便截图检查界面
                    let (mut right, mut cd, mut select, mut dialog, mut notice) = (None, None, None, None, None);
                    let mut demo: Option<f32> = None;
                    let mut term_cmd: Option<String> = None;
                    let mut term_hover: Option<String> = None;
                    let mut open_path: Option<String> = None;
                    let next = |it: &mut std::slice::Iter<String>| it.next().cloned();
                    while let Some(a) = it.next() {
                        match a.as_str() {
                            "--tab" => app.tab = Tab::from_key(next(&mut it).as_deref().unwrap_or("")),
                            "--play" => play = next(&mut it),
                            "--right" => right = next(&mut it),
                            "--cd" => cd = next(&mut it),
                            "--select" => select = next(&mut it),
                            "--dialog" => dialog = next(&mut it),
                            "--notice" => notice = next(&mut it),
                            "--hide-left" => app.show_left = false,
                            "--hide-right" => app.show_right = false,
                            "--theme" => {
                                theme::set(&next(&mut it).unwrap_or_default());
                            }
                            "--demo" => demo = next(&mut it).and_then(|v| v.parse().ok()),
                            "--term-cmd" => term_cmd = next(&mut it),
                            "--term-hover" => term_hover = next(&mut it),
                            "--open-path" => open_path = next(&mut it),
                            _ => host = Some(a.clone()),
                        }
                    }
                    // 没有指定主机时，恢复上次打开的服务器
                    let host = host.or_else(|| app.saved.host.clone().filter(|h| app.hosts.contains(h)));
                    if let Some(h) = host {
                        // 指定了目录时先不进「文件」页，避免和默认目录的读取互相覆盖
                        let tab = app.tab;
                        if cd.is_some() {
                            app.tab = Tab::Overview;
                        }
                        app.select_host(h.clone(), window, cx);
                        if let Some(dir) = cd {
                            app.tab = tab;
                            app.load_dir_select(dir, select, cx);
                        }
                        // --play 远程路径：启动后直接在右侧播放（调试用）
                        if let Some(p) = play {
                            let size = remote::run(&h, &format!("stat -Lc %s -- {}", remote::sh_quote(&p)))
                                .ok()
                                .and_then(|s| s.trim().parse().ok())
                                .unwrap_or(0);
                            app.play_remote(p, size, window, cx);
                        }
                    }
                    if let Some(m) = right {
                        app.set_right_mode(RightMode::from_key(&m), window, cx);
                    }
                    match dialog.as_deref() {
                        Some("forward") => app.open_dialog(DialogKind::Forward, window, cx),
                        Some("mkdir") => app.open_dialog(DialogKind::NewFolder, window, cx),
                        Some("termfont") => app.term_settings = true,
                        _ => {}
                    }
                    if let Some(n) = notice {
                        app.notify_user(n, false);
                    }
                    // --open-path 远程路径：和终端里 ⌘+点击 file:// 链接的效果一样
                    if let Some(p) = open_path {
                        app.open_remote_path(p, cx);
                    }
                    // --term-cmd 命令：启动 6 秒后在右侧终端执行，用来检查终端渲染
                    if let Some(cmd) = term_cmd {
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(Duration::from_secs(6)).await;
                            this.update(cx, |app, cx| {
                                if let Some(s) = app.session() {
                                    s.terminal().clone().update(cx, |t, cx| t.send_line(&cmd, cx));
                                }
                            })
                            .ok();
                            // --term-hover 行,列：再过 2 秒模拟按住 ⌘ 悬停在该位置，检查链接高亮
                            let Some((r, c)) = term_hover.as_deref().and_then(|v| v.split_once(',')) else { return };
                            let (r, c) = (r.parse().unwrap_or(0), c.parse().unwrap_or(0));
                            cx.background_executor().timer(Duration::from_secs(2)).await;
                            this.update(cx, |app, cx| {
                                if let Some(s) = app.session() {
                                    s.terminal().clone().update(cx, |t, cx| t.debug_hover(r, c, cx));
                                }
                            })
                            .ok();
                        })
                        .detach();
                    }
                    // --demo 秒数：到时间后同时收起两侧栏、切到进程页并弹出提示，用来检查动画
                    if let Some(secs) = demo {
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(Duration::from_secs_f32(secs)).await;
                            this.update(cx, |app, cx| {
                                app.show_left = !app.show_left;
                                app.show_right = !app.show_right;
                                app.set_tab(Tab::Processes, cx);
                                app.notify_user("动画演示", false);
                                cx.notify();
                            })
                            .ok();
                        })
                        .detach();
                    }
                    app
                })
            },
        )
        .unwrap();
        cx.activate(true);
    });
}
