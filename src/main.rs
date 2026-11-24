mod anim;
mod boxdraw;
mod termfont;
mod docker;
mod forward;
mod input;
mod media;
mod player;
mod preview;
mod remote;
mod state;
mod terminal;
mod theme;
mod transfer;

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

actions!(sshdesk, [Quit, ToggleLeft, ToggleRight, Refresh, NewTerminal, CloseTerminal, NextTerminal, PrevTerminal, FocusSearch, ShowTerminal, ShowDisk, ShowVideo, ShowTransfers, ShowPreview, ToggleTheme, TermSettings]);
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

#[derive(Clone, PartialEq)]
enum FwdStatus {
    /// 等服务器连上后再建立
    Waiting,
    Starting,
    Active,
    Down(String),
}

struct FwdEntry {
    f: Forward,
    status: FwdStatus,
    last_try: Option<Instant>,
}

struct Dialog {
    kind: DialogKind,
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

/// 不区分大小写的子串匹配
fn matches(q: &str, fields: &[&str]) -> bool {
    q.is_empty() || fields.iter().any(|f| f.to_lowercase().contains(q))
}

#[derive(Clone, Copy, PartialEq)]
enum ProcSort {
    Cpu,
    Mem,
    Pid,
    Name,
}

/// 进程表里可以按宽度省略的列
#[derive(Clone, Copy)]
struct ProcCols {
    user: bool,
    rss: bool,
    etime: bool,
}

impl ProcCols {
    /// 先保证命令列至少 100 宽，剩下的空间按 用户 → RSS → 运行时长 的顺序放
    fn fit(center_w: f32) -> ProcCols {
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

#[derive(Clone, Copy, PartialEq)]
enum SvcFilter {
    All,
    Running,
    Failed,
}

#[derive(Clone, Copy, PartialEq)]
enum DockerFilter {
    All,
    Running,
    Stopped,
}

/// 定时刷新执行的是哪种命令
#[derive(Clone, Copy, PartialEq)]
enum Poll {
    Stats,
    Ps,
    Docker,
}

#[derive(Default)]
struct Stats {
    raw: remote::RawStats,
    cpu_pct: f32,
    rx_rate: f64,
    tx_rate: f64,
}

struct Session {
    terminals: Vec<Entity<TerminalView>>,
    active_term: usize,
    connected: bool,
    error: Option<String>,
    busy: bool,
    stats: Option<Stats>,
    prev: Option<(Instant, remote::RawStats)>,
    cpu_hist: VecDeque<f32>,
    mem_hist: VecDeque<f32>,
    rx_hist: VecDeque<f32>,
    tx_hist: VecDeque<f32>,
    procs: Vec<Proc>,
    proc_sort: ProcSort,
    sel_pid: Option<u32>,
    services: Option<Vec<Service>>,
    svc_filter: SvcFilter,
    sel_unit: Option<String>,
    svc_logs: Option<String>,
    cwd: String,
    files: Vec<FileEntry>,
    sel_file: Option<String>,
    files_loaded: bool,
    disk: Option<remote::DiskInfo>,
    all_disks: Vec<remote::Disk>,
    disk_at: Option<(Instant, String)>,
    disk_busy: bool,
    du: Option<remote::DuResult>,
    du_busy: Option<String>,
    /// None 未读取；Some(None) 服务器上没有 ss
    listens: Option<Option<Vec<forward::Listen>>>,
    gpu_hist: HashMap<u32, VecDeque<f32>>,
    docker: Option<DockerList>,
    docker_filter: DockerFilter,
    sel_container: Option<String>,
    docker_logs: Option<String>,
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

struct SshDesk {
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

type Done = Box<dyn FnOnce(&mut SshDesk, &str, Result<String, String>, &mut Context<SshDesk>)>;

impl SshDesk {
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

    /// 切到下一个主题，所有窗口和终端立即重绘
    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let p = theme::toggle();
        self.notify_user(format!("已切换到{}主题", p.name), false);
        self.save_state();
        cx.refresh_windows();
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
        self.run_with(privileged, cmd, None, cx, done);
    }

    /// 定时刷新用：最多等 REFRESH_TIMEOUT。否则服务器上一条卡住的命令会让刷新永远停在「进行中」
    fn run_limited(&mut self, cmd: String, cx: &mut Context<Self>, done: Done) {
        self.run_with(false, cmd, Some(REFRESH_TIMEOUT), cx, done);
    }

    fn run_with(&mut self, privileged: bool, cmd: String, limit: Option<Duration>, cx: &mut Context<Self>, done: Done) {
        let Some(host) = self.current.clone() else { return };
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
                    stats: None,
                    prev: None,
                    cpu_hist: VecDeque::new(),
                    mem_hist: VecDeque::new(),
                    rx_hist: VecDeque::new(),
                    tx_hist: VecDeque::new(),
                    procs: vec![],
                    proc_sort: ProcSort::Cpu,
                    sel_pid: None,
                    services: None,
                    svc_filter: SvcFilter::All,
                    sel_unit: None,
                    svc_logs: None,
                    cwd: "~".into(),
                    files: vec![],
                    sel_file: None,
                    files_loaded: false,
                    disk: None,
                    all_disks: vec![],
                    disk_at: None,
                    disk_busy: false,
                    du: None,
                    du_busy: None,
                    listens: None,
                    gpu_hist: HashMap::new(),
                    docker: None,
                    docker_filter: DockerFilter::All,
                    sel_container: None,
                    docker_logs: None,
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

    // ---------------------------------------------------------------- 终端外观

    fn set_theme(&mut self, key: &str, cx: &mut Context<Self>) {
        if theme::set(key) {
            self.save_state();
            cx.refresh_windows();
        }
    }

    fn set_term_font(&mut self, change: impl FnOnce(), cx: &mut Context<Self>) {
        change();
        self.save_state();
        cx.refresh_windows();
    }

    fn render_term_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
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

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.on_tab_enter(cx);
        self.tick(cx);
        cx.notify();
    }

    fn on_tab_enter(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.session() else { return };
        match self.tab {
            Tab::Services if s.services.is_none() => self.load_services(cx),
            Tab::Ports => self.load_listens(cx),
            Tab::Files if !s.files_loaded => {
                let cwd = s.cwd.clone();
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
        let Some(s) = self.session_mut() else { return };
        if s.busy {
            return;
        }
        // 未连接时也要定期尝试，以便在终端登录完成后自动连上
        let (kind, cmd) = match tab {
            Tab::Processes if s.connected => (Poll::Ps, remote::PS_CMD.to_string()),
            Tab::Docker if s.connected => (Poll::Docker, docker::list_cmd()),
            Tab::Overview | Tab::Processes => (Poll::Stats, remote::STATS_CMD.to_string()),
            _ if !s.connected => (Poll::Stats, remote::STATS_CMD.to_string()),
            _ => return,
        };
        s.busy = true;
        self.run_limited(cmd, cx, Box::new(move |app, host, res, cx| {
            let Some(s) = app.sessions.get_mut(host) else { return };
            s.busy = false;
            match res {
                Ok(out) => {
                    let was = s.connected;
                    s.connected = true;
                    s.error = None;
                    match kind {
                        Poll::Ps => {
                            s.procs = remote::parse_ps(&out);
                            sort_procs(&mut s.procs, s.proc_sort);
                        }
                        Poll::Docker => s.docker = Some(docker::parse_list(&out)),
                        Poll::Stats => match remote::parse_stats(&out) {
                            Ok(raw) => update_stats(s, raw),
                            Err(e) => s.error = Some(e),
                        },
                    }
                    if !was && app.current.as_deref() == Some(host) {
                        app.on_tab_enter(cx);
                    }
                }
                Err(e) => {
                    s.connected = false;
                    s.error = Some(e);
                }
            }
        }));
    }

    // ---------------------------------------------------------------- 进程

    fn kill_selected(&mut self, sig: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.session() else { return };
        let Some(pid) = s.sel_pid else { return };
        let name = s.procs.iter().find(|p| p.pid == pid).map(|p| p.name.clone()).unwrap_or_default();
        let rx = window.prompt(
            PromptLevel::Warning,
            &format!("向进程 {pid}（{name}）发送 SIG{sig}？"),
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
                app.run(false, cmd, cx, Box::new(move |app, _, res, cx| {
                    match res {
                        Ok(_) => app.notify_user(format!("已向 {pid} 发送 SIG{sig}"), false),
                        Err(e) => app.notify_user(format!("操作失败：{e}"), true),
                    }
                    app.tick(cx);
                }));
            })
            .ok();
        })
        .detach();
    }

    // ---------------------------------------------------------------- 服务

    fn load_services(&mut self, cx: &mut Context<Self>) {
        self.run(false, remote::SERVICES_CMD.into(), cx, Box::new(|app, host, res, _| {
            let Some(s) = app.sessions.get_mut(host) else { return };
            match res {
                Ok(out) => s.services = Some(remote::parse_services(&out).unwrap_or_default()),
                Err(e) => app.notify_user(format!("读取服务失败：{e}"), true),
            }
        }));
    }

    fn load_logs(&mut self, unit: String, cx: &mut Context<Self>) {
        if !remote::valid_unit(&unit) {
            return;
        }
        self.run(true, remote::journal_cmd(&unit), cx, Box::new(move |app, host, res, _| {
            if let Some(s) = app.sessions.get_mut(host) {
                if s.sel_unit.as_deref() == Some(&unit) {
                    s.svc_logs = Some(res.unwrap_or_else(|e| e));
                }
            }
        }));
    }

    fn service_action(&mut self, action: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(unit) = self.session().and_then(|s| s.sel_unit.clone()) else { return };
        if !remote::valid_unit(&unit) {
            return;
        }
        let go = move |app: &mut SshDesk, cx: &mut Context<SshDesk>| {
            app.notify_user(format!("正在执行 {action} {unit}…"), false);
            let u = unit.clone();
            app.run(true, remote::systemctl_cmd(action, &unit), cx, Box::new(move |app, _, res, cx| {
                match res {
                    Ok(_) => app.notify_user(format!("{u}：{action} 完成"), false),
                    Err(e) => app.notify_user(format!("{u}：{e}"), true),
                }
                app.load_services(cx);
                app.load_logs(u, cx);
            }));
        };
        if matches!(action, "stop" | "restart" | "disable") {
            let rx = window.prompt(PromptLevel::Warning, &format!("确定对服务执行 {action}？"), None, &["确定", "取消"], cx);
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

    // ---------------------------------------------------------------- 文件

    fn load_dir(&mut self, path: String, cx: &mut Context<Self>) {
        self.load_dir_select(path, None, cx);
    }

    /// 读取目录；`select` 为读取完成后要选中的文件名
    fn load_dir_select(&mut self, path: String, select: Option<String>, cx: &mut Context<Self>) {
        self.run(false, remote::list_cmd(&path), cx, Box::new(move |app, host, res, cx| {
            let Some(s) = app.sessions.get_mut(host) else { return };
            match res {
                Ok(out) => {
                    let (cwd, files) = remote::parse_ls(&out);
                    let moved = s.cwd != cwd;
                    s.cwd = cwd;
                    s.sel_file = select.filter(|n| files.iter().any(|f| &f.name == n));
                    s.files = files;
                    s.files_loaded = true;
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
                let sel = app.session().and_then(|s| s.sel_file.clone());
                if let Some(name) = sel {
                    let vis = app.visible_files(cx);
                    if let Some(ix) = app.session().and_then(|s| vis.iter().position(|&i| s.files[i].name == name)) {
                        app.files_scroll.scroll_to_item(ix, ScrollStrategy::Center);
                    }
                }
                app.sync_preview(cx);
            }
        }));
    }

    fn open_dialog(&mut self, kind: DialogKind, window: &mut Window, cx: &mut Context<Self>) {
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
        self.dialog = Some(Dialog { kind, input, _sub: sub });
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
            let Some(host) = self.current.clone() else { return };
            match forward::parse_input(&host, &name) {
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
        let Some(cwd) = self.session().map(|s| s.cwd.clone()) else { return };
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
        self.run(false, cmd, cx, Box::new(move |app, _, res, cx| {
            match res {
                Ok(_) => app.notify_user(ok_msg, false),
                Err(e) => app.notify_user(format!("操作失败：{e}"), true),
            }
            app.load_dir_select(cwd, Some(name), cx);
        }));
    }

    fn selected_path(&self) -> Option<(String, bool)> {
        let s = self.session()?;
        let name = s.sel_file.as_ref()?;
        let f = s.files.iter().find(|f| &f.name == name)?;
        Some((remote::join(&s.cwd, name), f.is_dir))
    }

    fn download_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(host), Some((path, _))) = (self.current.clone(), self.selected_path()) else { return };
        let dir = dirs::download_dir().unwrap_or_else(|| PathBuf::from("."));
        self.transfers.update(cx, |t, cx| t.download(&host, &path, dir, cx));
        self.set_right_mode(RightMode::Transfer, window, cx);
    }

    fn upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cwd) = self.session().map(|s| s.cwd.clone()) else { return };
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
                    this.update(cx, |app, cx| app.enqueue_upload(paths, cwd, window, cx)).ok();
                })
                .ok();
        })
        .detach();
    }

    /// 把本地文件加入上传队列（「上传…」按钮和从 Finder 拖入都走这里）
    fn enqueue_upload(&mut self, paths: Vec<PathBuf>, dir: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.current.clone() else { return };
        if paths.is_empty() {
            return;
        }
        self.transfers.update(cx, |t, cx| t.upload(&host, paths, &dir, cx));
        self.set_right_mode(RightMode::Transfer, window, cx);
    }

    fn on_transfer_done(&mut self, ev: &TransferDone, cx: &mut Context<Self>) {
        match (&ev.result, ev.kind) {
            (Ok(_), transfer::Kind::Upload) => self.notify_user(format!("「{}」上传完成", ev.name), false),
            (Ok(Some(p)), transfer::Kind::Download) => self.notify_user(format!("已下载到 {}", p.display()), false),
            (Ok(None), _) => {}
            (Err(e), _) => self.notify_user(format!("「{}」传输失败：{e}", ev.name), true),
        }
        // 上传到当前正在看的目录时刷新文件列表
        if ev.kind == transfer::Kind::Upload && self.current.as_deref() == Some(ev.host.as_str()) {
            if let Some(cwd) = self.session().map(|s| s.cwd.clone()).filter(|c| *c == ev.remote_dir) {
                let name = ev.name.clone();
                self.load_dir_select(cwd, Some(name), cx);
            }
        }
        cx.notify();
    }

    // ---------------------------------------------------------------- 容器

    fn docker_cli(&self) -> Option<String> {
        match self.session()?.docker.as_ref()? {
            DockerList::Ok { cli, .. } => Some(cli.clone()),
            _ => None,
        }
    }

    fn selected_container(&self) -> Option<Container> {
        let s = self.session()?;
        let id = s.sel_container.as_ref()?;
        match s.docker.as_ref()? {
            DockerList::Ok { containers, .. } => containers.iter().find(|c| &c.id == id).cloned(),
            _ => None,
        }
    }

    fn load_container_logs(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(cli) = self.docker_cli() else { return };
        if !docker::valid_ref(&id) {
            return;
        }
        self.run(false, docker::logs_cmd(&cli, &id), cx, Box::new(move |app, host, res, _| {
            if let Some(s) = app.sessions.get_mut(host) {
                if s.sel_container.as_deref() == Some(&id) {
                    s.docker_logs = Some(res.unwrap_or_else(|e| e));
                }
            }
        }));
    }

    fn container_action(&mut self, action: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(cli), Some(c)) = (self.docker_cli(), self.selected_container()) else { return };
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
        let go = move |app: &mut SshDesk, cx: &mut Context<SshDesk>| {
            app.notify_user(format!("正在{label} {}…", c.name), false);
            let (id, name) = (c.id.clone(), c.name.clone());
            app.run(false, docker::action_cmd(&cli, action, &c.id), cx, Box::new(move |app, _, res, cx| {
                match res {
                    Ok(_) => app.notify_user(format!("{name}：已{label}"), false),
                    Err(e) => app.notify_user(format!("{name}：{e}"), true),
                }
                if action == "rm" {
                    if let Some(s) = app.session_mut() {
                        s.sel_container = None;
                    }
                } else {
                    app.load_container_logs(id, cx);
                }
                app.tick(cx);
            }));
        };
        if matches!(action, "stop" | "restart" | "rm") {
            let detail = (action == "rm").then_some("容器会被删除（镜像和数据卷保留），此操作不可恢复。");
            let rx = window.prompt(PromptLevel::Warning, &format!("确定{label}容器「{}」？", self.selected_container().map(|c| c.name).unwrap_or_default()), detail, &[label, "取消"], cx);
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

    // ---------------------------------------------------------------- 端口转发

    fn load_listens(&mut self, cx: &mut Context<Self>) {
        self.run(false, forward::LISTEN_CMD.into(), cx, Box::new(|app, host, res, _| {
            let Some(s) = app.sessions.get_mut(host) else { return };
            match res {
                Ok(out) => s.listens = Some(forward::parse_ss(&out)),
                Err(e) => app.notify_user(format!("读取端口失败：{e}"), true),
            }
        }));
    }

    fn save_forwards(&self) {
        forward::save(&self.forwards.iter().map(|e| e.f.clone()).collect::<Vec<_>>());
    }

    fn add_forward(&mut self, f: Forward, cx: &mut Context<Self>) {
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
    fn start_forward(&mut self, local: u16, quiet: bool, cx: &mut Context<Self>) {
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

    fn remove_forward(&mut self, local: u16, cx: &mut Context<Self>) {
        let Some(ix) = self.forwards.iter().position(|e| e.f.local == local) else { return };
        let e = self.forwards.remove(ix);
        self.save_forwards();
        cx.background_executor().spawn(async move { forward::stop(&e.f) }).detach();
        self.notify_user(format!("已停止转发 localhost:{local}"), false);
        cx.notify();
    }

    /// 定时检查：服务器连上后自动建立转发；转发断开（比如重新连接）后自动恢复
    fn check_forwards(&mut self, cx: &mut Context<Self>) {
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

    fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, is_dir)) = self.selected_path() else { return };
        let detail = if is_dir { "将删除该文件夹及其中所有内容，此操作不可恢复。" } else { "此操作不可恢复。" };
        let rx = window.prompt(PromptLevel::Critical, &format!("删除 {path}？"), Some(detail), &["删除", "取消"], cx);
        cx.spawn(async move |this, cx| {
            if rx.await != Ok(0) {
                return;
            }
            this.update(cx, |app, cx| {
                let cmd = format!("rm -rf -- {}", remote::sh_quote(&path));
                app.run(false, cmd, cx, Box::new(|app, _, res, cx| {
                    match res {
                        Ok(_) => app.notify_user("已删除", false),
                        Err(e) => app.notify_user(format!("删除失败：{e}"), true),
                    }
                    if let Some(cwd) = app.session().map(|s| s.cwd.clone()) {
                        app.load_dir(cwd, cx);
                    }
                }));
            })
            .ok();
        })
        .detach();
    }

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

    // ---------------------------------------------------------------- 右侧栏：磁盘 / 播放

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
        let Some(f) = s.sel_file.as_ref().and_then(|n| s.files.iter().find(|f| &f.name == n)) else { return };
        let t = preview::Target { host, path: remote::join(&s.cwd, &f.name), size: f.size, mtime: f.mtime, is_dir: f.is_dir };
        self.preview.update(cx, |p, cx| p.open(t, cx));
    }

    /// 当前显示（过滤后）的文件在 `files` 里的下标
    fn visible_files(&self, cx: &App) -> Vec<usize> {
        let Some(s) = self.session() else { return vec![] };
        let q = self.query(&self.search.files, cx);
        s.files
            .iter()
            .enumerate()
            .filter(|(_, f)| self.show_hidden || !f.name.starts_with('.'))
            .filter(|(_, f)| matches(&q, &[&f.name]))
            .map(|(i, _)| i)
            .collect()
    }

    fn select_file(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        if let Some(s) = self.session_mut() {
            s.sel_file = name;
        }
        self.sync_preview(cx);
        cx.notify();
    }

    /// 上下键在文件列表里移动选择
    fn move_file_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let vis = self.visible_files(cx);
        let Some(s) = self.session() else { return };
        if vis.is_empty() {
            return;
        }
        let cur = s.sel_file.as_ref().and_then(|n| vis.iter().position(|&i| &s.files[i].name == n));
        let next = match cur {
            None if delta > 0 => 0,
            None => vis.len() - 1,
            Some(c) => (c as isize + delta).clamp(0, vis.len() as isize - 1) as usize,
        };
        let name = s.files[vis[next]].name.clone();
        self.files_scroll.scroll_to_item(next, ScrollStrategy::Center);
        self.select_file(Some(name), cx);
    }

    /// 打开文件：文件夹进入，音视频播放，其他文件预览
    fn open_file(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.session() else { return };
        let Some(f) = s.files.iter().find(|f| f.name == name) else { return };
        let path = remote::join(&s.cwd, &name);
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
    fn show_preview(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.right_mode = RightMode::Preview;
        self.show_right = true;
        self.sync_preview(cx);
        cx.notify();
    }

    /// 读取「文件」页当前目录所在的磁盘；目录没变时最多 10 秒刷新一次
    fn refresh_disk(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(s) = self.session_mut() else { return };
        if !s.connected || s.disk_busy {
            return;
        }
        let cwd = s.cwd.clone();
        let fresh = s.disk_at.as_ref().is_some_and(|(t, dir)| dir == &cwd && t.elapsed() < Duration::from_secs(10));
        if fresh && !force {
            return;
        }
        s.disk_busy = true;
        self.run_limited(remote::disk_panel_cmd(&cwd), cx, Box::new(move |app, host, res, _| {
            let Some(s) = app.sessions.get_mut(host) else { return };
            s.disk_busy = false;
            s.disk_at = Some((Instant::now(), cwd));
            if let Ok(out) = res {
                let (cur, all) = remote::parse_disk_panel(&out);
                s.disk = cur;
                s.all_disks = all;
            }
        }));
    }

    /// 统计文件夹里每一项的大小
    fn run_du(&mut self, dir: String, cx: &mut Context<Self>) {
        let Some(s) = self.session_mut() else { return };
        if s.du_busy.is_some() {
            return;
        }
        s.du_busy = Some(dir.clone());
        self.run(false, remote::du_cmd(&dir), cx, Box::new(|app, host, res, _| {
            let Some(s) = app.sessions.get_mut(host) else { return };
            s.du_busy = None;
            match res {
                Ok(out) => s.du = Some(remote::parse_du(&out)),
                Err(e) => app.notify_user(format!("统计失败：{e}"), true),
            }
        }));
    }

    /// 在右侧播放器里播放服务器上的文件（边读边播）
    fn play_remote(&mut self, path: String, size: u64, window: &mut Window, cx: &mut Context<Self>) {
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

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.hosts = remote::load_hosts();
        match self.tab {
            Tab::Services => self.load_services(cx),
            Tab::Ports => self.load_listens(cx),
            Tab::Docker => self.tick(cx),
            Tab::Files => {
                if let Some(cwd) = self.session().map(|s| s.cwd.clone()) {
                    self.load_dir(cwd, cx);
                }
            }
            _ => self.tick(cx),
        }
        cx.notify();
    }
}

fn update_stats(s: &mut Session, raw: remote::RawStats) {
    let now = Instant::now();
    let mut st = Stats { raw: raw.clone(), ..Default::default() };
    if let Some((t, prev)) = &s.prev {
        let dt = now.duration_since(*t).as_secs_f64().max(0.001);
        let dtotal = raw.cpu_total.saturating_sub(prev.cpu_total) as f32;
        let didle = raw.cpu_idle.saturating_sub(prev.cpu_idle) as f32;
        st.cpu_pct = if dtotal > 0.0 { (1.0 - didle / dtotal) * 100.0 } else { 0.0 };
        st.rx_rate = raw.rx.saturating_sub(prev.rx) as f64 / dt;
        st.tx_rate = raw.tx.saturating_sub(prev.tx) as f64 / dt;
        push(&mut s.cpu_hist, st.cpu_pct);
        push(&mut s.rx_hist, st.rx_rate as f32);
        push(&mut s.tx_hist, st.tx_rate as f32);
    } else if let Some(old) = &s.stats {
        st.cpu_pct = old.cpu_pct;
    }
    let mem_pct = pct(raw.mem_total.saturating_sub(raw.mem_avail), raw.mem_total);
    push(&mut s.mem_hist, mem_pct);
    for g in &raw.gpus {
        push(s.gpu_hist.entry(g.index).or_default(), g.util.unwrap_or(0.0));
    }
    s.prev = Some((now, raw));
    s.stats = Some(st);
}

fn push(q: &mut VecDeque<f32>, v: f32) {
    q.push_back(v);
    while q.len() > HIST {
        q.pop_front();
    }
}

fn pct(used: u64, total: u64) -> f32 {
    if total == 0 { 0.0 } else { used as f32 / total as f32 * 100.0 }
}

fn sort_procs(p: &mut [Proc], by: ProcSort) {
    match by {
        ProcSort::Cpu => p.sort_by(|a, b| b.cpu.total_cmp(&a.cpu)),
        ProcSort::Mem => p.sort_by(|a, b| b.mem.total_cmp(&a.mem)),
        ProcSort::Pid => p.sort_by_key(|x| x.pid),
        ProcSort::Name => p.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
    }
}

// ==================================================================== UI 组件

fn label(text: impl Into<SharedString>) -> gpui::Div {
    div().text_xs().text_color(theme::faint()).child(text.into())
}

fn button(id: impl Into<gpui::ElementId>, text: impl Into<SharedString>, enabled: bool) -> Stateful<gpui::Div> {
    let text: SharedString = text.into();
    if theme::tty() {
        // 「终端」风格：写成 [ 确定 ]，悬停时反色，像终端里的对话框按钮
        let d = div().id(id).px_0p5().py_1().text_xs().child(format!("[ {text} ]"));
        return if enabled {
            d.text_color(theme::text()).cursor_pointer().hover(|s| s.bg(theme::accent()).text_color(theme::on_accent()))
        } else {
            d.text_color(theme::faint())
        };
    }
    let d = div()
        .id(id)
        .px_2p5()
        .py_1()
        .corner_md()
        .border_1()
        .border_color(theme::border())
        .text_xs()
        .child(text);
    if enabled {
        d.text_color(theme::text()).cursor_pointer().hover(|s| s.bg(theme::hover()))
    } else {
        d.text_color(theme::faint())
    }
}

/// 进度条；`key` 相同的进度条在数值变化时平滑过渡
fn bar(key: &str, pct_v: f32, color: Hsla) -> gpui::Div {
    let frac = anim::smooth(key, pct_v.clamp(0.0, 100.0)) / 100.0;
    if theme::tty() {
        return theme::meter(frac, color);
    }
    div()
        .h(px(5.))
        .w_full()
        .corner_full()
        .bg(theme::track())
        .child(div().h_full().corner_full().bg(color).w(gpui::relative(frac.clamp(0.0, 1.0))))
}

fn history(values: &VecDeque<f32>, color: Hsla) -> gpui::Div {
    let pad = HIST.saturating_sub(values.len());
    div()
        .h(px(44.))
        .mt_3()
        .flex()
        .items_end()
        .gap(px(2.))
        .children((0..pad).map(|_| div().flex_1().h(px(1.)).bg(theme::track())))
        .children(values.iter().map(move |v| {
            div().flex_1().corner_t(px(1.)).bg(color.opacity(0.75)).h(gpui::relative((v / 100.0).clamp(0.02, 1.0)))
        }))
}

/// 把绝对数值按窗口内最大值缩放成百分比，用于网速图
fn scaled(values: &VecDeque<f32>, max: f32) -> VecDeque<f32> {
    let max = max.max(1.0);
    values.iter().map(|v| v / max * 100.0).collect()
}

fn card() -> gpui::Div {
    div().p_4().corner_lg().bg(theme::card()).border_1().border_color(theme::border()).flex().flex_col()
}

fn mono() -> gpui::Div {
    div().font_family(theme::mono_font()).text_xs()
}

fn cell(w: f32) -> gpui::Div {
    div().w(px(w)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
}

// ==================================================================== 渲染

impl SshDesk {
    fn render_left(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
    fn render_topbar(&self, lt: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match &self.current {
            Some(h) => format!("{h}  ·  {}", self.tab.label()),
            None => "Lithium".into(),
        };
        let s = self.session();
        let status = s.map(|s| {
            if s.connected {
                ("已连接", theme::ok())
            } else if s.error.is_some() {
                ("等待认证", theme::warn())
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

    fn render_center(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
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
                let need_auth = err.contains("Permission denied") || err.contains("Host key") || err.contains("passphrase") || err.contains("verification");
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
                        .child(if need_auth { "输入密码或确认主机指纹后，面板会复用这条连接自动刷新。" } else { "正在重试…" }))
                    .child(mono().mt_2().text_color(theme::faint()).max_w(px(520.)).child(err.clone()))
                    .into_any_element();
            }
            if s.stats.is_none() {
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

    fn render_overview(&self) -> AnyElement {
        let s = self.session().unwrap();
        let Some(st) = &s.stats else {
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
                        .child(history(&s.cpu_hist, theme::accent())))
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
                        .child(history(&s.mem_hist, theme::ok()))),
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
                    let hist = s.gpu_hist.get(&g.index).unwrap_or(&empty);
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
                                    let args = s.procs.iter().find(|x| x.pid == p.pid).map(|x| x.args.clone()).unwrap_or_default();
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
                            let max = s.rx_hist.iter().chain(s.tx_hist.iter()).copied().fold(0.0, f32::max);
                            div().flex().flex_col()
                                .child(history(&scaled(&s.rx_hist, max), theme::ok()).h(px(22.)))
                                .child(history(&scaled(&s.tx_hist, max), theme::accent()).h(px(22.)).mt_1())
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

    fn render_processes(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.session().unwrap();
        let sel = s.sel_pid;
        let has_sel = sel.is_some();
        let q = self.query(&self.search.procs, cx);
        let rows: Vec<usize> = s
            .procs
            .iter()
            .enumerate()
            .filter(|(_, p)| matches(&q, &[&p.name, &p.args, &p.user, &p.pid.to_string()]))
            .map(|(i, _)| i)
            .collect();
        let summary = if q.is_empty() {
            format!("共 {} 个进程 · 每 2 秒刷新", s.procs.len())
        } else {
            format!("匹配 {} / {}", rows.len(), s.procs.len())
        };
        let cols = ProcCols::fit(self.center_w);
        let header = |id: &'static str, text: &'static str, w: Option<f32>, sort: Option<ProcSort>| {
            let active = sort.is_some() && sort == Some(s.proc_sort);
            let mut d = div().id(id).whitespace_nowrap().text_color(if active { theme::accent() } else { theme::faint() });
            d = match w { Some(w) => d.w(px(w)).flex_shrink_0(), None => d.flex_1() };
            if let Some(sort) = sort {
                d = d.cursor_pointer().hover(|s| s.text_color(theme::text())).on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(s) = this.session_mut() {
                        s.proc_sort = sort;
                        sort_procs(&mut s.procs, sort);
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
                                let sel = s.sel_pid;
                                let items: Vec<Proc> = range.filter_map(|i| rows.get(i).and_then(|&j| s.procs.get(j)).cloned()).collect();
                                items.into_iter().map(|p| Self::proc_row(p, sel, cols, cx)).collect()
                            }))
                            .track_scroll(self.procs_scroll.clone())
                            .flex_1(),
                        )
                    }),
            )
    }

    fn proc_row(p: Proc, sel: Option<u32>, cols: ProcCols, cx: &mut Context<Self>) -> impl IntoElement + use<> {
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
                    s.sel_pid = if s.sel_pid == Some(pid) { None } else { Some(pid) };
                }
                cx.notify();
            }))
    }

    fn render_services(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.session().unwrap();
        let Some(list) = &s.services else {
            return div().p_6().text_sm().text_color(theme::muted()).child("正在读取服务列表…").into_any_element();
        };
        if list.is_empty() {
            return div().p_6().text_sm().text_color(theme::muted()).child("这台服务器上没有 systemd，或没有可显示的服务。").into_any_element();
        }
        let filter = s.svc_filter;
        let q = self.query(&self.search.services, cx);
        let sel = s.sel_unit.clone();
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
                    if let Some(s) = this.session_mut() { s.svc_filter = f; }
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
                                let Some(list) = this.session().and_then(|s| s.services.as_ref()) else { return vec![] };
                                let sel = this.session().and_then(|s| s.sel_unit.clone());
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
                let logs = s.svc_logs.clone();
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

    fn svc_row(i: usize, x: Service, sel: Option<&str>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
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
                    s.sel_unit = Some(unit.clone());
                    s.svc_logs = None;
                }
                this.load_logs(unit.clone(), cx);
                cx.notify();
            }))
    }

    fn render_docker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.session().unwrap();
        let msg = |t: String| div().p_6().text_sm().text_color(theme::muted()).max_w(px(640.)).child(t).into_any_element();
        let (cli, list) = match &s.docker {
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
        let filter = s.docker_filter;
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
                        s.docker_filter = f;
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
                        let active = s.sel_container.as_deref() == Some(c.id.as_str());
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
                                    s.sel_container = Some(id.clone());
                                    s.docker_logs = None;
                                }
                                this.load_container_logs(id.clone(), cx);
                                cx.notify();
                            }))
                    })),
            )
            .when_some(selected, |d, c| {
                let running = c.state == "running";
                let logs = s.docker_logs.clone();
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

    fn render_files(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.session().unwrap();
        let cwd = s.cwd.clone();
        let sel = s.sel_file.clone();
        let sel_entry = sel.as_ref().and_then(|n| s.files.iter().find(|f| &f.name == n)).cloned();
        let has_sel = sel_entry.is_some();
        let sel_is_file = sel_entry.as_ref().is_some_and(|f| !f.is_dir);
        let show_hidden = self.show_hidden;
        let rows = self.visible_files(cx);
        let hidden_count = s.files.iter().filter(|f| f.name.starts_with('.')).count();
        let summary = if rows.len() == s.files.len() {
            format!("{} 项", s.files.len())
        } else {
            format!("显示 {} / {} 项", rows.len(), s.files.len())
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
                        if let Some(c) = this.session().map(|s| s.cwd.clone()) {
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
                        if !s.files_loaded { "正在读取…" } else if s.files.is_empty() { "空目录" } else { "没有匹配的文件" })))
                    .when(!rows.is_empty(), |d| {
                        // 虚拟列表：只渲染看得见的行，上万个文件也不卡
                        d.child(
                            uniform_list("file-rows", rows.len(), cx.processor(move |this, range: Range<usize>, _, cx| {
                                let Some(s) = this.session() else { return vec![] };
                                let items: Vec<(usize, FileEntry)> =
                                    range.filter_map(|i| rows.get(i).and_then(|&j| s.files.get(j)).map(|f| (i, f.clone()))).collect();
                                let (cwd, sel) = (s.cwd.clone(), s.sel_file.clone());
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
                            _ => this.session().map(|s| s.cwd.clone()),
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
                        if let Some(name) = this.session().and_then(|s| s.sel_file.clone()) {
                            this.open_dialog(DialogKind::Rename(name), w, cx);
                        }
                    }))))
                    .child(button("f-dl", "下载", has_sel).when(has_sel, |b| b.on_click(cx.listener(|this, _, w, cx| this.download_selected(w, cx)))))
                    .child(button("f-del", "删除", has_sel).when(has_sel, |b| b.text_color(theme::bad()).on_click(cx.listener(|this, _, w, cx| this.delete_selected(w, cx))))),
            )
    }

    fn file_row(i: usize, f: FileEntry, cwd: &str, sel: Option<&str>, focus: &FocusHandle, cx: &mut Context<Self>) -> impl IntoElement + use<> {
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

    fn render_ports(&self, cx: &mut Context<Self>) -> impl IntoElement {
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

    fn render_right(&self, cx: &mut Context<Self>) -> impl IntoElement {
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

    fn render_mode_switch(&self, cx: &mut Context<Self>) -> impl IntoElement {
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

    fn render_disk(&self, s: &Session, cx: &mut Context<Self>) -> impl IntoElement {
        let cwd = s.cwd.clone();
        let cur_mount = s.disk.as_ref().map(|d| d.mount.clone());
        let section = |t: &'static str| div().mt_5().mb_2().text_xs().text_color(theme::faint()).child(t);

        // 当前目录所在磁盘
        let current = match &s.disk {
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
        let all = s.all_disks.iter().enumerate().map(|(i, d)| {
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
        let busy = s.du_busy.clone();
        let du = s.du.clone();
        let target = du.as_ref().map(|r| r.dir.clone()).unwrap_or_else(|| cwd.clone());
        let disk_used = s.disk.as_ref().map(|d| d.used).unwrap_or(0);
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

impl SshDesk {
    /// 底部提示：浮上来淡入，到时间后淡出
    fn render_notice(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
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

    fn render_dialog(&self, d: &Dialog, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, ok) = match &d.kind {
            DialogKind::NewFolder => ("新建文件夹".to_string(), "创建"),
            DialogKind::Rename(old) => (format!("重命名「{old}」"), "重命名"),
            DialogKind::Forward => ("添加端口转发".to_string(), "转发"),
        };
        let cwd = self.session().map(|s| s.cwd.clone()).unwrap_or_default();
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

impl Render for SshDesk {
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
            .key_context("SshDesk")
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
                if let Some(n) = this.session().and_then(|s| s.sel_file.clone()) {
                    this.open_file(n, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FileParent, _, cx| {
                if let Some(c) = this.session().map(|s| s.cwd.clone()).filter(|c| c != "/") {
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
                    let mut app = SshDesk::new(window, cx);
                    // 命令行参数：sshdesk [主机] [--tab overview|processes|services|files]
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
