//! 基于 alacritty_terminal + portable-pty 的终端控件，用 GPUI 自绘。
//!
//! 支持：鼠标选择与复制（单击/双击选词/三击选行，⌘A 全选）、鼠标上报（vim / htop 的鼠标模式）、
//! 光标形状与闪烁、字号缩放、⌘+点击打开链接、滚动条与「回到底部」、中文输入法。
//!
//! 线程：读 pty 的线程只管读，解析线程把数据喂给终端状态（`FairMutex` 保护），
//! 界面线程每帧最多刷新一次，大量输出（cat 大文件、编译日志）不会卡住界面。
use std::cell::Cell as StdCell;
use std::io::{Read, Write};
use std::ops::{DerefMut, Range};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event as TermEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::{Flags, Hyperlink};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    App, Bounds, ClipboardItem, Context, DispatchPhase, ElementInputHandler, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, Hsla, KeyDownEvent, Keystroke, Modifiers, ModifiersChangedEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollDelta, ScrollWheelEvent,
    Task, TextRun, UTF16Selection, UnderlineStyle, Window, canvas, div, fill, point, prelude::*, px, rgb,
    size,
};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::termfont::{self, font_size, line_height};
use crate::{boxdraw, theme, theme::Shape};

const BLINK_INTERVAL: Duration = Duration::from_millis(530);

/// 终端产生的事件（标题、剪贴板、需要回写给程序的应答），由界面线程取走处理
#[derive(Clone)]
struct Listener(Arc<Mutex<Vec<TermEvent>>>);
impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        if let Ok(mut v) = self.0.lock() {
            v.push(event);
        }
    }
}

type SharedTerm = Arc<FairMutex<Term<Listener>>>;

/// 解析线程通知界面线程
enum Wake {
    Dirty,
    Exited,
}

/// 一次加锁最多解析这么多字节，之后放开锁让界面有机会绘制
const MAX_BATCH: usize = 1 << 20;

#[derive(Clone, Copy)]
struct TermSize {
    cols: usize,
    rows: usize,
}
impl Dimensions for TermSize {
    fn total_lines(&self) -> usize { self.rows }
    fn screen_lines(&self) -> usize { self.rows }
    fn columns(&self) -> usize { self.cols }
}

/// 上一帧的布局，用于把鼠标坐标换算成网格坐标
#[derive(Clone, Copy)]
struct Layout {
    origin: Point<Pixels>,
    cell_w: Pixels,
    line_h: Pixels,
}

pub enum TerminalEvent {
    TitleChanged,
    Exited,
    /// ⌘+点击了指向服务器上文件的链接（`ls --hyperlink`、`systemctl status` 输出的 file:// 链接）
    OpenPath(String),
}

/// ⌘ 悬停时的链接
#[derive(Clone, PartialEq)]
enum Hover {
    /// OSC 8 超链接：程序直接告诉终端这段文字链接到哪，同一个链接的所有格子一起高亮
    Osc8(Hyperlink),
    /// 从文字里识别出的网址：绝对行号、起止列（不含 end）
    Url { line: i32, start: usize, end: usize, url: String },
}

impl Hover {
    fn target(&self) -> &str {
        match self {
            Hover::Osc8(h) => h.uri(),
            Hover::Url { url, .. } => url,
        }
    }
}

pub struct TerminalView {
    focus: FocusHandle,
    term: SharedTerm,
    events: Arc<Mutex<Vec<TermEvent>>>,
    /// 解析线程已发出刷新通知、界面还没处理
    dirty: Arc<AtomicBool>,
    writer: Option<Box<dyn Write + Send>>,
    master: Option<Box<dyn MasterPty + Send>>,
    child: Option<Box<dyn Child + Send + Sync>>,
    size: TermSize,
    command: (String, Vec<String>),
    /// 只在第一次启动时用的参数（新标签里直接执行一条命令）；会话结束后按 Enter 重连时用 `command`
    first_args: Option<Vec<String>>,
    pub exited: bool,
    pub title: String,
    marked: Option<String>,
    scroll_acc: f32,
    layout: Rc<StdCell<Option<Layout>>>,
    selecting: bool,
    reporting_button: Option<u8>,
    last_report_cell: Option<(usize, usize)>,
    focused: bool,
    blink_on: bool,
    last_activity: Instant,
    hover: Option<Hover>,
    _reader: Option<Task<()>>,
    _blink: Task<()>,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl TerminalView {
    /// `first_args` 不为 None 时，第一次启动用它代替 `args`
    pub fn new(program: &str, args: Vec<String>, first_args: Option<Vec<String>>, cx: &mut Context<Self>) -> Self {
        let events = Arc::new(Mutex::new(Vec::new()));
        let size = TermSize { cols: 80, rows: 24 };
        let blink = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK_INTERVAL).await;
                let alive = this.update(cx, |t, cx| {
                    // 获得焦点且空闲 0.5 秒以上才闪烁，打字时保持常亮
                    let blinking = t.focused && !t.exited && t.last_activity.elapsed() > Duration::from_millis(500);
                    if blinking {
                        t.blink_on = !t.blink_on;
                        cx.notify();
                    } else if !t.blink_on {
                        t.blink_on = true;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let mut this = Self {
            focus: cx.focus_handle(),
            term: Arc::new(FairMutex::new(Term::new(term_config(), &size, Listener(events.clone())))),
            events,
            dirty: Arc::new(AtomicBool::new(false)),
            writer: None,
            master: None,
            child: None,
            size,
            command: (program.to_string(), args),
            first_args,
            exited: false,
            title: String::new(),
            marked: None,
            scroll_acc: 0.0,
            layout: Rc::new(StdCell::new(None)),
            selecting: false,
            reporting_button: None,
            last_report_cell: None,
            focused: false,
            blink_on: true,
            last_activity: Instant::now(),
            hover: None,
            _reader: None,
            _blink: blink,
        };
        this.spawn(cx);
        this
    }

    fn spawn(&mut self, cx: &mut Context<Self>) {
        let pair = match native_pty_system().openpty(PtySize {
            rows: self.size.rows as u16,
            cols: self.size.cols as u16,
            pixel_width: 0,
            pixel_height: 0,
        }) {
            Ok(p) => p,
            Err(e) => {
                self.feed(format!("无法创建终端：{e}\r\n").as_bytes(), cx);
                self.exited = true;
                return;
            }
        };
        let mut cmd = CommandBuilder::new(&self.command.0);
        cmd.args(self.first_args.take().as_ref().unwrap_or(&self.command.1));
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        if std::env::var("LANG").is_err() {
            cmd.env("LANG", "en_US.UTF-8");
        }
        if let Some(home) = dirs::home_dir() {
            cmd.cwd(home);
        }
        let child = match pair.slave.spawn_command(cmd) {
            Ok(c) => c,
            Err(e) => {
                self.feed(format!("无法启动 {}：{e}\r\n", self.command.0).as_bytes(), cx);
                self.exited = true;
                return;
            }
        };
        drop(pair.slave);
        let reader = pair.master.try_clone_reader().expect("pty reader");
        self.writer = pair.master.take_writer().ok();
        self.master = Some(pair.master);
        self.child = Some(child);
        self.exited = false;

        let (wake_tx, mut wake_rx) = mpsc::unbounded::<Wake>();
        let dirty = Arc::new(AtomicBool::new(false));
        self.dirty = dirty.clone();
        spawn_io(reader, self.term.clone(), wake_tx, dirty);
        self._reader = Some(cx.spawn(async move |this, cx| {
            while let Some(msg) = wake_rx.next().await {
                let exited = matches!(msg, Wake::Exited);
                if this.update(cx, |t, cx| t.on_wake(exited, cx)).is_err() || exited {
                    return;
                }
            }
        }));
    }

    pub fn restart(&mut self, cx: &mut Context<Self>) {
        self.kill();
        // 换一个新的终端状态，旧的解析线程即使还没退出也只会写进旧状态
        self.term = Arc::new(FairMutex::new(Term::new(term_config(), &self.size, Listener(self.events.clone()))));
        self.title.clear();
        self.spawn(cx);
        cx.emit(TerminalEvent::TitleChanged);
        cx.notify();
    }

    fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
        }
        self.writer = None;
        self.master = None;
        self._reader = None;
    }

    fn term(&self) -> impl DerefMut<Target = Term<Listener>> + '_ {
        self.term.lock()
    }

    /// 本地提示文字（如启动失败）直接写进终端
    fn feed(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let mut parser: Processor = Processor::new();
        parser.advance(&mut *self.term(), bytes);
        self.on_wake(false, cx);
    }

    /// 解析线程有新内容：处理终端事件并请求重绘
    fn on_wake(&mut self, exited: bool, cx: &mut Context<Self>) {
        self.dirty.store(false, Ordering::Release);
        let events: Vec<TermEvent> = self.events.lock().map(|mut v| v.drain(..).collect()).unwrap_or_default();
        for ev in events {
            match ev {
                TermEvent::PtyWrite(s) => self.write(s.as_bytes()),
                TermEvent::Title(t) => {
                    self.title = t;
                    cx.emit(TerminalEvent::TitleChanged);
                }
                TermEvent::ResetTitle => {
                    self.title.clear();
                    cx.emit(TerminalEvent::TitleChanged);
                }
                TermEvent::ClipboardStore(_, s) => cx.write_to_clipboard(ClipboardItem::new_string(s)),
                TermEvent::ColorRequest(index, format) => {
                    // 程序查询前景 / 背景色（如 neovim 判断深浅色），按当前主题回答
                    let set = self.term().colors()[index];
                    let rgb = set.unwrap_or_else(|| hsla_to_rgb(color_for_index(index)));
                    self.write(format(rgb).as_bytes());
                }
                _ => {}
            }
        }
        if exited {
            self.exited = true;
            cx.emit(TerminalEvent::Exited);
        }
        cx.notify();
    }

    pub fn write(&mut self, bytes: &[u8]) {
        if let Some(w) = self.writer.as_mut() {
            let _ = w.write_all(bytes);
            let _ = w.flush();
        }
    }

    /// 用户输入：清除选区、回到底部、光标保持常亮，再写入
    fn input(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.term.lock().selection = None;
        if self.term.lock().grid().display_offset() != 0 {
            self.term.lock().scroll_display(Scroll::Bottom);
        }
        self.last_activity = Instant::now();
        self.blink_on = true;
        self.write(bytes);
        cx.notify();
    }

    /// 正在运行 vim、htop、less 这类全屏程序（使用备用屏幕）
    pub fn in_fullscreen_app(&self) -> bool {
        self.term.lock().mode().contains(TermMode::ALT_SCREEN)
    }

    /// 发送一行命令到终端（供外部调用，如「在终端中打开」）
    pub fn send_line(&mut self, line: &str, cx: &mut Context<Self>) {
        self.input(format!("{line}\r").as_bytes(), cx);
    }

    fn paste(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.term.lock().mode().contains(TermMode::BRACKETED_PASTE) {
            // 去掉文本中可能存在的结束标记，防止粘贴内容逃逸
            let text = text.replace("\x1b[201~", "");
            self.input(format!("\x1b[200~{text}\x1b[201~").as_bytes(), cx);
        } else {
            self.input(text.as_bytes(), cx);
        }
    }

    fn copy(&self, cx: &mut Context<Self>) -> bool {
        match self.term.lock().selection_to_string() {
            Some(text) if !text.is_empty() => {
                // 选整行时末尾会带换行，复制时去掉，避免粘贴后直接执行
                let text = text.strip_suffix('\n').unwrap_or(&text).to_string();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                true
            }
            _ => false,
        }
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        let top = self.term.lock().grid().topmost_line();
        let bottom = self.term.lock().grid().bottommost_line();
        let last = Column(self.size.cols.saturating_sub(1));
        let mut sel = Selection::new(SelectionType::Lines, GridPoint::new(top, Column(0)), Side::Left);
        sel.update(GridPoint::new(bottom, last), Side::Right);
        self.term.lock().selection = Some(sel);
        cx.notify();
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(10);
        let rows = rows.max(3);
        if cols == self.size.cols && rows == self.size.rows {
            return;
        }
        self.size = TermSize { cols, rows };
        self.term.lock().resize(self.size);
        if let Some(m) = self.master.as_ref() {
            let _ = m.resize(PtySize { rows: rows as u16, cols: cols as u16, pixel_width: 0, pixel_height: 0 });
        }
    }

    fn zoom(&mut self, delta: Option<f32>, cx: &mut Context<Self>) {
        match delta {
            Some(d) => termfont::set_font_size(font_size() + d),
            None => termfont::set_font_size(termfont::DEFAULT_SIZE),
        }
        // 字号是所有终端共用的，其他窗口里的终端也要重新排版
        cx.refresh_windows();
    }

    // ---------------------------------------------------------------- 键盘

    fn on_key_down(&mut self, ev: &KeyDownEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if ks.modifiers.platform {
            let handled = match ks.key.as_str() {
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        self.paste(&text, cx);
                    }
                    true
                }
                "c" => {
                    self.copy(cx);
                    true
                }
                "a" => {
                    self.select_all(cx);
                    true
                }
                "k" => {
                    // 清屏并清空回滚历史
                    self.term.lock().grid_mut().clear_history();
                    self.input(b"\x0c", cx);
                    true
                }
                "=" | "+" => {
                    self.zoom(Some(1.0), cx);
                    true
                }
                "-" => {
                    self.zoom(Some(-1.0), cx);
                    true
                }
                "0" => {
                    self.zoom(None, cx);
                    true
                }
                "up" if !self.term.lock().mode().contains(TermMode::ALT_SCREEN) => {
                    self.term.lock().scroll_display(Scroll::PageUp);
                    cx.notify();
                    true
                }
                "down" if !self.term.lock().mode().contains(TermMode::ALT_SCREEN) => {
                    self.term.lock().scroll_display(Scroll::PageDown);
                    cx.notify();
                    true
                }
                _ => false,
            };
            if handled {
                cx.stop_propagation();
            }
            return;
        }
        if self.exited && ks.key == "enter" {
            self.restart(cx);
            cx.stop_propagation();
            return;
        }
        // Shift+PageUp/PageDown 浏览回滚历史
        if ks.modifiers.shift && !self.term.lock().mode().contains(TermMode::ALT_SCREEN) {
            let scroll = match ks.key.as_str() {
                "pageup" => Some(Scroll::PageUp),
                "pagedown" => Some(Scroll::PageDown),
                "home" => Some(Scroll::Top),
                "end" => Some(Scroll::Bottom),
                _ => None,
            };
            if let Some(s) = scroll {
                self.term.lock().scroll_display(s);
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }
        let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);
        if let Some(bytes) = key_to_bytes(ks, app_cursor) {
            self.input(&bytes, cx);
            cx.stop_propagation();
        }
        // 其余可打印字符交给输入法处理（replace_text_in_range），以支持中文输入
    }

    // ---------------------------------------------------------------- 鼠标

    fn grid_point(&self, pos: Point<Pixels>) -> (GridPoint, Side, usize, usize) {
        let Some(l) = self.layout.get() else {
            return (GridPoint::new(Line(0), Column(0)), Side::Left, 0, 0);
        };
        let x = f32::from(pos.x - l.origin.x) / f32::from(l.cell_w);
        let y = f32::from(pos.y - l.origin.y) / f32::from(l.line_h);
        let col = (x.max(0.0).floor() as usize).min(self.size.cols - 1);
        let row = (y.max(0.0).floor() as usize).min(self.size.rows - 1);
        let side = if x - x.floor() < 0.5 { Side::Left } else { Side::Right };
        let offset = self.term.lock().grid().display_offset() as i32;
        (GridPoint::new(Line(row as i32 - offset), Column(col)), side, row, col)
    }

    fn mouse_mode(&self, mods: &Modifiers) -> bool {
        // 按住 Shift 时总是本地选择
        self.term.lock().mode().intersects(TermMode::MOUSE_MODE) && !mods.shift
    }

    fn report_mouse(&mut self, button: u8, pressed: bool, row: usize, col: usize, mods: &Modifiers) {
        let mut b = button;
        if mods.shift { b += 4; }
        if mods.alt { b += 8; }
        if mods.control { b += 16; }
        let seq = if self.term.lock().mode().contains(TermMode::SGR_MOUSE) {
            format!("\x1b[<{};{};{}{}", b, col + 1, row + 1, if pressed { 'M' } else { 'm' }).into_bytes()
        } else {
            let b = if pressed { b } else { 3 + (b & !3) };
            if col > 222 || row > 222 {
                return;
            }
            vec![0x1b, b'[', b'M', 32 + b, 33 + col as u8, 33 + row as u8]
        };
        self.write(&seq);
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        let (p, side, row, col) = self.grid_point(ev.position);
        if ev.modifiers.platform && ev.button == MouseButton::Left {
            if let Some(link) = self.link_at(p) {
                self.open_link(&link, cx);
            }
            return;
        }
        if self.mouse_mode(&ev.modifiers) {
            let b = match ev.button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                _ => return,
            };
            self.reporting_button = Some(b);
            self.last_report_cell = Some((row, col));
            self.report_mouse(b, true, row, col, &ev.modifiers);
            return;
        }
        if ev.button != MouseButton::Left {
            return;
        }
        if ev.modifiers.shift {
            // Shift+点击扩展已有选区
            if let Some(sel) = self.term.lock().selection.as_mut() {
                sel.update(p, side);
                self.selecting = true;
                cx.notify();
                return;
            }
        }
        let ty = match ev.click_count {
            2 => SelectionType::Semantic,
            n if n >= 3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        self.term.lock().selection = Some(Selection::new(ty, p, side));
        self.selecting = true;
        cx.notify();
    }

    /// 窗口级鼠标移动（拖出终端范围也能继续选择）
    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        self.update_hover(ev.position, ev.modifiers.platform && ev.pressed_button.is_none(), cx);
        if let Some(b) = self.reporting_button {
            if ev.pressed_button.is_some() && self.term.lock().mode().intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                let (_, _, row, col) = self.grid_point(ev.position);
                if self.last_report_cell != Some((row, col)) {
                    self.last_report_cell = Some((row, col));
                    self.report_mouse(b + 32, true, row, col, &ev.modifiers);
                }
            }
            return;
        }
        if !self.selecting || ev.pressed_button != Some(MouseButton::Left) {
            return;
        }
        // 拖到上下边缘之外时自动滚动
        if let Some(l) = self.layout.get() {
            let bottom = l.origin.y + l.line_h * self.size.rows as f32;
            if ev.position.y < l.origin.y {
                self.term.lock().scroll_display(Scroll::Delta(1));
            } else if ev.position.y > bottom {
                self.term.lock().scroll_display(Scroll::Delta(-1));
            }
        }
        let (p, side, _, _) = self.grid_point(ev.position);
        if let Some(sel) = self.term.lock().selection.as_mut() {
            sel.update(p, side);
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, ev: &MouseUpEvent, cx: &mut Context<Self>) {
        if let Some(b) = self.reporting_button.take() {
            let (_, _, row, col) = self.grid_point(ev.position);
            self.report_mouse(b, false, row, col, &ev.modifiers);
            return;
        }
        if self.selecting {
            self.selecting = false;
            if self.term.lock().selection.as_ref().is_some_and(|s| s.is_empty()) {
                self.term.lock().selection = None;
            }
            cx.notify();
        }
    }

    fn on_scroll(&mut self, ev: &ScrollWheelEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let lh = line_height();
        let lines = match ev.delta {
            ScrollDelta::Lines(p) => p.y * 3.0,
            ScrollDelta::Pixels(p) => f32::from(p.y) / lh,
        };
        self.scroll_acc += lines;
        let whole = self.scroll_acc.trunc() as i32;
        if whole == 0 {
            return;
        }
        self.scroll_acc -= whole as f32;
        let mode = *self.term.lock().mode();
        if self.mouse_mode(&ev.modifiers) {
            let (_, _, row, col) = self.grid_point(ev.position);
            let b = if whole > 0 { 64 } else { 65 };
            for _ in 0..whole.abs().min(10) {
                self.report_mouse(b, true, row, col, &ev.modifiers);
            }
        } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            // 全屏程序（less、man）里滚轮转成方向键
            let app = mode.contains(TermMode::APP_CURSOR);
            let key: &[u8] = match (whole > 0, app) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            for _ in 0..whole.abs() {
                self.write(key);
            }
        } else {
            self.term.lock().scroll_display(Scroll::Delta(whole));
            cx.notify();
        }
    }

    /// 某个网格位置上的链接：先看 OSC 8 超链接，再从文字里找网址
    fn link_at(&self, p: GridPoint) -> Option<Hover> {
        let term = self.term.lock();
        let grid = term.grid();
        if p.line < grid.topmost_line() || p.line > grid.bottommost_line() {
            return None;
        }
        let row = &grid[p.line];
        if let Some(h) = row[p.column].hyperlink() {
            return Some(Hover::Osc8(h));
        }
        let mut chars: Vec<char> = Vec::with_capacity(self.size.cols);
        for c in 0..self.size.cols {
            let cell = &row[Column(c)];
            chars.push(if cell.flags.contains(Flags::WIDE_CHAR_SPACER) { '\u{0}' } else { cell.c });
        }
        find_url(&chars, p.column.0).map(|(url, start, end)| Hover::Url { line: p.line.0, start, end, url })
    }

    /// 按住 ⌘ 时高亮鼠标下的链接
    fn update_hover(&mut self, pos: Point<Pixels>, cmd: bool, cx: &mut Context<Self>) {
        let inside = self.layout.get().is_some_and(|l| {
            let x = f32::from(pos.x - l.origin.x) / f32::from(l.cell_w);
            let y = f32::from(pos.y - l.origin.y) / f32::from(l.line_h);
            x >= 0.0 && y >= 0.0 && (x as usize) < self.size.cols && (y as usize) < self.size.rows
        });
        let hover = if cmd && inside { self.link_at(self.grid_point(pos).0) } else { None };
        if hover != self.hover {
            self.hover = hover;
            cx.notify();
        }
    }

    /// 调试用：模拟按住 ⌘ 悬停在屏幕第 row 行、第 col 列
    pub fn debug_hover(&mut self, row: usize, col: usize, cx: &mut Context<Self>) {
        let offset = self.term.lock().grid().display_offset() as i32;
        self.hover = self.link_at(GridPoint::new(Line(row as i32 - offset), Column(col)));
        cx.notify();
    }

    fn open_link(&mut self, link: &Hover, cx: &mut Context<Self>) {
        let uri = link.target();
        let scheme = uri.split_once(':').map(|(s, _)| s.to_ascii_lowercase()).unwrap_or_default();
        match scheme.as_str() {
            "http" | "https" | "mailto" | "ftp" => cx.open_url(uri),
            // file://主机名/路径：路径在服务器上，交给「文件」页打开
            "file" => {
                let rest = uri["file:".len()..].trim_start_matches("//");
                let path = match rest.find('/') {
                    Some(i) => percent_decode(&rest[i..]),
                    None => return,
                };
                cx.emit(TerminalEvent::OpenPath(path));
            }
            // 其他协议可能触发本机程序，不打开
            _ => {}
        }
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 在一行文字里找 col 位置上的网址，返回网址和起止列（不含 end）
fn find_url(chars: &[char], col: usize) -> Option<(String, usize, usize)> {
        let is_url_char = |c: char| !c.is_whitespace() && c != '\u{0}' && !"<>\"'`|".contains(c) && c.is_ascii();
        if !chars.get(col).is_some_and(|&c| is_url_char(c)) {
            return None;
        }
        let mut start = col;
        while start > 0 && is_url_char(chars[start - 1]) {
            start -= 1;
        }
        let mut end = col;
        while end + 1 < chars.len() && is_url_char(chars[end + 1]) {
            end += 1;
        }
        // 网址只含 ASCII 字符，字节下标就是列号
        let token: String = chars[start..=end].iter().collect();
        let begin = token.find("https://").or_else(|| token.find("http://"))?;
        let url = token[begin..].trim_end_matches(['.', ',', ';', ':', ')', ']', '}', '!', '?']);
        let first = start + begin;
        (url.len() > "https://".len() && col >= first && col < first + url.len())
            .then(|| (url.to_string(), first, first + url.len()))
}

impl TerminalView {
    // ---------------------------------------------------------------- 绘制数据

    fn snapshot(&self) -> Snapshot {
        let term = self.term.lock();
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let colors = content.colors;
        let selection = content.selection;
        let sel_bg = theme::accent().opacity(0.35);
        let mut segs: Vec<Segment> = Vec::new();
        let mut glyphs: Vec<(usize, usize, char, Hsla)> = Vec::new();
        let mut bgs: Vec<(usize, usize, usize, Hsla)> = Vec::new();
        let mut links: Vec<LinkRun> = Vec::new();
        let default_bg = theme::term_bg();
        let mut cursor_char: Option<(char, bool)> = None;
        let cursor_point = content.cursor.point;
        let hover_osc8 = match &self.hover {
            Some(Hover::Osc8(h)) => Some(h),
            _ => None,
        };
        for item in content.display_iter {
            let cell = item.cell;
            let row = (item.point.line.0 + offset) as usize;
            let col = item.point.column.0;
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let bold = cell.flags.contains(Flags::BOLD);
            let mut fg = resolve(cell.fg, colors, bold);
            let mut bg = resolve(cell.bg, colors, false);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.flags.contains(Flags::DIM) {
                fg.a *= 0.65;
            }
            let wide = cell.flags.contains(Flags::WIDE_CHAR);
            let cells = if wide { 2 } else { 1 };
            if selection.is_some_and(|s| s.contains(item.point)) {
                bg = sel_bg;
            }
            if item.point == cursor_point {
                cursor_char = Some((cell.c, wide));
            }
            if bg != default_bg {
                match bgs.last_mut() {
                    Some(last) if last.0 == row && last.1 + last.2 == col && last.3 == bg => last.2 += cells,
                    _ => bgs.push((row, col, cells, bg)),
                }
            }
            let hidden = cell.flags.contains(Flags::HIDDEN);
            let ch = if hidden { ' ' } else { cell.c };
            let underline = underline_kind(cell.flags);
            if let Some(h) = cell.hyperlink() {
                let hovered = hover_osc8 == Some(&h);
                match links.last_mut() {
                    Some(l) if l.row == row && l.col + l.len == col && l.link == h => l.len += cells,
                    _ => links.push(LinkRun { row, col, len: cells, link: h, color: fg, hovered, styled: underline != Ul::None }),
                }
            }
            let style = Style {
                fg,
                bold,
                italic: cell.flags.contains(Flags::ITALIC),
                underline,
                ul_color: if underline == Ul::None { None } else { cell.underline_color().map(|c| resolve(c, colors, false)) },
                strike: cell.flags.contains(Flags::STRIKEOUT),
            };
            if boxdraw::handles(ch) && underline == Ul::None && !style.strike {
                glyphs.push((row, col, ch, fg));
                continue;
            }
            // 带组合符号（重音、emoji 变体、国旗等）的字符单独排版
            let zerowidth = if hidden { None } else { cell.zerowidth() };
            let class = if zerowidth.is_some() { Class::Free } else { char_class(ch, wide) };
            match segs.last_mut() {
                Some(s) if class != Class::Free && s.class == class && s.row == row && s.col + s.len == col && s.style == style => {
                    s.text.push(ch);
                    s.len += cells;
                }
                // 肤色修饰符接在前一个 emoji 后面，两个区域指示符拼成国旗
                Some(s) if s.class == Class::Free && s.row == row && s.col + s.len == col && joins_previous(&s.text, ch) => {
                    s.text.push(ch);
                    s.len += cells;
                }
                _ => {
                    if ch == ' ' && style.underline == Ul::None && !style.strike {
                        continue; // 空格不必绘制
                    }
                    let mut text = ch.to_string();
                    text.extend(zerowidth.into_iter().flatten());
                    segs.push(Segment { row, col, len: cells, text, style, class });
                }
            }
        }
        // 文字里识别出的网址：按住 ⌘ 悬停时加下划线
        if let Some(Hover::Url { line, start, end, .. }) = &self.hover {
            let row = line + offset;
            if row >= 0 && (row as usize) < self.size.rows {
                let color = theme::accent();
                links.push(LinkRun {
                    row: row as usize,
                    col: *start,
                    len: end - start,
                    link: Hyperlink::new(None::<String>, String::new()),
                    color,
                    hovered: true,
                    styled: false,
                });
            }
        }
        let shape = content.cursor.shape;
        let cursor = (offset == 0 && shape != CursorShape::Hidden).then(|| {
            let (ch, wide) = cursor_char.unwrap_or((' ', false));
            CursorInfo { row: cursor_point.line.0.max(0) as usize, col: cursor_point.column.0, shape, ch, wide }
        });
        let hist = term.grid().history_size();
        Snapshot { segs, glyphs, bgs, links, cursor, display_offset: content.display_offset, history: hist }
    }
}

/// 一段文字怎么排版
#[derive(Clone, Copy, PartialEq, Debug)]
enum Class {
    /// 半角字符：一个字符一个字形，连续的合成一段、按格宽对齐
    Narrow,
    /// 中日韩全角字符：连续的合成一段，每个字占两格并居中
    Wide,
    /// 其他（带组合符号的字符、emoji、阿拉伯文等复杂文字）：每个单独排版
    Free,
}

fn is_regional_indicator(c: char) -> bool {
    matches!(c as u32, 0x1F1E6..=0x1F1FF)
}

/// 这个字符在终端里单独占格，但要和前面的字符合在一起显示
fn joins_previous(prev: &str, c: char) -> bool {
    let mut it = prev.chars();
    let first = it.next();
    match c as u32 {
        0x1F3FB..=0x1F3FF => first.is_some_and(|f| (f as u32) >= 0x1F000 || matches!(f as u32, 0x261D | 0x26F9 | 0x270A..=0x270D)),
        _ if is_regional_indicator(c) => first.is_some_and(is_regional_indicator) && it.next().is_none(),
        _ => false,
    }
}

fn char_class(c: char, wide: bool) -> Class {
    let u = c as u32;
    if wide {
        let cjk = matches!(u,
            0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x3FFFD);
        if cjk { Class::Wide } else { Class::Free }
    } else if u < 0x0590 || matches!(u, 0x1E00..=0x1FFF | 0x2010..=0x2027 | 0x2030..=0x2BFF | 0xE000..=0xF8FF) {
        // 拉丁 / 希腊 / 西里尔字母、标点、箭头、数学符号、Nerd Font 图标（私用区）
        Class::Narrow
    } else {
        Class::Free
    }
}

/// 启动读 pty 线程和解析线程。
///
/// 读线程只做阻塞读取；解析线程把数据喂给终端状态，并负责「同步输出」的超时：
/// 程序声明开始同步刷新后，数据会先缓存起来，150ms 内没收到结束标记就强制显示，
/// 避免程序中途崩溃时屏幕一直卡住。
fn spawn_io(mut reader: Box<dyn Read + Send>, term: SharedTerm, wake: mpsc::UnboundedSender<Wake>, dirty: Arc<AtomicBool>) {
    // 有界队列：解析跟不上时读线程会阻塞，自然给远端施加背压
    let (tx, rx) = std_mpsc::sync_channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 65536];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    std::thread::spawn(move || {
        let mut parser: Processor = Processor::new();
        let notify = || {
            // 界面还没处理上一次通知时不重复发送，每帧最多刷新一次
            if !dirty.swap(true, Ordering::AcqRel) {
                let _ = wake.unbounded_send(Wake::Dirty);
            }
        };
        loop {
            let first = match parser.sync_timeout().sync_timeout() {
                Some(deadline) => match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(b) => Some(b),
                    Err(std_mpsc::RecvTimeoutError::Timeout) => {
                        parser.stop_sync(&mut *term.lock());
                        notify();
                        continue;
                    }
                    Err(std_mpsc::RecvTimeoutError::Disconnected) => None,
                },
                None => rx.recv().ok(),
            };
            let Some(mut bytes) = first else { break };
            while bytes.len() < MAX_BATCH {
                match rx.try_recv() {
                    Ok(more) => bytes.extend_from_slice(&more),
                    Err(_) => break,
                }
            }
            parser.advance(&mut *term.lock(), &bytes);
            notify();
        }
        {
            let mut t = term.lock();
            parser.stop_sync(&mut *t);
            parser.advance(&mut *t, "\r\n\x1b[90m[连接已结束 · 按 Enter 重新连接]\x1b[0m\r\n".as_bytes());
        }
        let _ = wake.unbounded_send(Wake::Exited);
    });
}

fn term_config() -> Config {
    Config { scrolling_history: 10000, ..Default::default() }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        self.kill();
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// 下划线样式（neovim 用波浪线标出诊断错误）
#[derive(Clone, Copy, PartialEq, Debug)]
enum Ul {
    None,
    Single,
    Double,
    Curl,
    Dotted,
    Dashed,
}

fn underline_kind(f: Flags) -> Ul {
    if f.contains(Flags::UNDERCURL) {
        Ul::Curl
    } else if f.contains(Flags::DOUBLE_UNDERLINE) {
        Ul::Double
    } else if f.contains(Flags::DOTTED_UNDERLINE) {
        Ul::Dotted
    } else if f.contains(Flags::DASHED_UNDERLINE) {
        Ul::Dashed
    } else if f.contains(Flags::UNDERLINE) {
        Ul::Single
    } else {
        Ul::None
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Style {
    fg: Hsla,
    bold: bool,
    italic: bool,
    underline: Ul,
    /// 程序单独指定的下划线颜色，没有时跟文字同色
    ul_color: Option<Hsla>,
    strike: bool,
}

struct Segment {
    row: usize,
    col: usize,
    /// 占用的格子数（宽字符占两格）
    len: usize,
    text: String,
    style: Style,
    class: Class,
}

/// 一段带链接的格子
struct LinkRun {
    row: usize,
    col: usize,
    len: usize,
    link: Hyperlink,
    color: Hsla,
    /// 按住 ⌘ 悬停中
    hovered: bool,
    /// 文字本身已经有下划线，平时不再加点线
    styled: bool,
}

struct CursorInfo {
    row: usize,
    col: usize,
    shape: CursorShape,
    ch: char,
    wide: bool,
}

struct Snapshot {
    segs: Vec<Segment>,
    /// 自绘的线框 / 方块 / 盲文 / Powerline 字符
    glyphs: Vec<(usize, usize, char, Hsla)>,
    bgs: Vec<(usize, usize, usize, Hsla)>,
    links: Vec<LinkRun>,
    cursor: Option<CursorInfo>,
    display_offset: usize,
    history: usize,
}

fn cell_width(window: &mut Window) -> Pixels {
    let font_id = window.text_system().resolve_font(&termfont::font(false, false));
    window.text_system().advance(font_id, px(font_size()), 'm').map(|s| s.width).unwrap_or(px(font_size() * 0.6))
}

fn run_for(text: &str, style: &Style, color: Hsla) -> TextRun {
    TextRun {
        len: text.len(),
        font: termfont::font(style.bold, style.italic),
        color,
        background_color: None,
        underline: None,
        strikethrough: style.strike.then(|| gpui::StrikethroughStyle { thickness: px(1.), color: Some(color) }),
    }
}

/// 按格子画一段文字。半角按格宽对齐；全角按两格对齐，并把比两格窄的字形居中
#[allow(clippy::too_many_arguments)]
fn paint_cells(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    style: &Style,
    color: Hsla,
    class: Class,
    origin: Point<Pixels>,
    cells: usize,
    cell_w: Pixels,
    line_h: Pixels,
    font_size: Pixels,
) {
    let force = match class {
        Class::Narrow => Some(cell_w),
        Class::Wide => Some(cell_w * 2.0),
        Class::Free => None,
    };
    let line = window.text_system().shape_line(text.to_string().into(), font_size, &[run_for(text, style, color)], force);
    let mut origin = origin;
    if class == Class::Wide && cells >= 2 {
        // line.width 是字形本来的总宽度
        let advance = line.width / (cells / 2) as f32;
        let slack = cell_w * 2.0 - advance;
        if slack > px(0.) {
            origin.x += slack / 2.0;
        }
    }
    let _ = line.paint(origin, line_h, window, cx);
}

/// 在一段文字下方画下划线。origin 是这段文字所在格子的左上角
fn paint_underline(window: &mut Window, kind: Ul, origin: Point<Pixels>, width: Pixels, line_h: Pixels, font_size: f32, color: Hsla) {
    let scale = window.scale_factor();
    let snap = |v: f32| (v * scale).round() / scale;
    let t = snap((font_size / 13.0).max(1.0));
    let x0 = f32::from(origin.x);
    let w = f32::from(width);
    let y = snap(f32::from(origin.y) + f32::from(line_h) - (f32::from(line_h) * 0.12).max(2.0));
    let rect = |window: &mut Window, x: f32, y: f32, w: f32, h: f32| {
        window.paint_quad(fill(Bounds::new(point(px(snap(x)), px(y)), size(px(snap(x + w) - snap(x)), px(h))), color));
    };
    match kind {
        Ul::None => {}
        Ul::Single => rect(window, x0, y, w, t),
        Ul::Double => {
            rect(window, x0, y - t * 2.0, w, t);
            rect(window, x0, y, w, t);
        }
        Ul::Curl => window.paint_underline(
            point(px(x0), px(y - t)),
            width,
            &UnderlineStyle { thickness: px(t), color: Some(color), wavy: true },
        ),
        Ul::Dotted => {
            let mut x = x0;
            while x + t <= x0 + w + 0.01 {
                rect(window, x, y, t, t);
                x += t * 2.0;
            }
        }
        Ul::Dashed => {
            let (dash, gap) = (t * 4.0, t * 2.0);
            let mut x = x0;
            while x < x0 + w {
                rect(window, x, y, dash.min(x0 + w - x), t);
                x += dash + gap;
            }
        }
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font_size = px(font_size());
        let line_h = px(line_height());
        let cell_w = cell_width(window);
        self.focused = self.focus.is_focused(window);
        let snap = self.snapshot();
        let focused = self.focused;
        let blink_on = self.blink_on;
        let marked = self.marked.clone();
        let entity = cx.entity();
        let entity_paint = cx.entity();
        let focus = self.focus.clone();
        let layout = self.layout.clone();
        let (cur_cols, cur_rows) = (self.size.cols, self.size.rows);
        let scrolled = snap.display_offset > 0;
        let offset_now = snap.display_offset;
        // 悬停的链接指向哪里（OSC 8 链接的文字和目标可能不一样）
        let hover_label = self.hover.as_ref().map(|h| match h {
            Hover::Osc8(l) if l.uri().starts_with("file:") => {
                let rest = l.uri()["file:".len()..].trim_start_matches("//");
                format!("⌘+点击在「文件」中打开 {}", rest.find('/').map(|i| percent_decode(&rest[i..])).unwrap_or_default())
            }
            h => format!("⌘+点击打开 {}", h.target()),
        });

        div()
            .id("terminal")
            .track_focus(&self.focus)
            .key_context("Terminal")
            .relative()
            .size_full()
            .bg(theme::term_bg())
            .pl_2()
            .pr_3()
            .py_1()
            .cursor_text()
            .when(hover_label.is_some(), |d| d.cursor_pointer())
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .child(
                canvas(
                    move |bounds, _window, cx| {
                        layout.set(Some(Layout { origin: bounds.origin, cell_w, line_h }));
                        let cols = (f32::from(bounds.size.width) / f32::from(cell_w)).floor() as usize;
                        let rows = (f32::from(bounds.size.height) / f32::from(line_h)).floor() as usize;
                        if cols != cur_cols || rows != cur_rows {
                            entity.update(cx, |t, cx| {
                                t.resize(cols, rows);
                                cx.notify();
                            });
                        }
                    },
                    move |bounds, _, window, cx| {
                        let o = bounds.origin;
                        let at = |row: usize, col: usize| point(o.x + cell_w * col as f32, o.y + line_h * row as f32);
                        for (row, col, w, color) in &snap.bgs {
                            window.paint_quad(fill(Bounds::new(at(*row, *col), size(cell_w * *w as f32, line_h)), *color));
                        }
                        for (row, col, ch, color) in &snap.glyphs {
                            boxdraw::paint(*ch, Bounds::new(at(*row, *col), size(cell_w, line_h)), f32::from(font_size), *color, window);
                        }
                        for s in &snap.segs {
                            paint_cells(window, cx, &s.text, &s.style, s.style.fg, s.class, at(s.row, s.col), s.len, cell_w, line_h, font_size);
                            if s.style.underline != Ul::None {
                                let o = at(s.row, s.col);
                                let color = s.style.ul_color.unwrap_or(s.style.fg);
                                paint_underline(window, s.style.underline, o, cell_w * s.len as f32, line_h, f32::from(font_size), color);
                            }
                        }
                        // 链接：OSC 8 超链接平时有淡淡的点线，按住 ⌘ 悬停时换成实线
                        for l in &snap.links {
                            let (kind, color) = if l.hovered {
                                (Ul::Single, theme::accent())
                            } else if !l.styled {
                                (Ul::Dotted, l.color.opacity(0.55))
                            } else {
                                continue;
                            };
                            paint_underline(window, kind, at(l.row, l.col), cell_w * l.len as f32, line_h, f32::from(font_size), color);
                        }
                        // 光标
                        if let Some(c) = &snap.cursor {
                            if marked.is_none() {
                                let w = if c.wide { cell_w * 2.0 } else { cell_w };
                                let origin = at(c.row, c.col);
                                let color = theme::accent();
                                if !focused || c.shape == CursorShape::HollowBlock {
                                    window.paint_quad(gpui::outline(Bounds::new(origin, size(w, line_h)), color, gpui::BorderStyle::Solid));
                                } else if blink_on {
                                    match c.shape {
                                        CursorShape::Beam => window.paint_quad(fill(Bounds::new(origin, size(px(2.), line_h)), color)),
                                        CursorShape::Underline => window.paint_quad(fill(
                                            Bounds::new(point(origin.x, origin.y + line_h - px(2.)), size(w, px(2.))),
                                            color,
                                        )),
                                        _ => {
                                            window.paint_quad(fill(Bounds::new(origin, size(w, line_h)), color));
                                            if boxdraw::handles(c.ch) {
                                                boxdraw::paint(c.ch, Bounds::new(origin, size(w, line_h)), f32::from(font_size), theme::term_bg(), window);
                                            } else if c.ch != ' ' && c.ch != '\0' {
                                                let text = c.ch.to_string();
                                                let st = Style { fg: theme::term_bg(), bold: false, italic: false, underline: Ul::None, ul_color: None, strike: false };
                                                let class = char_class(c.ch, c.wide);
                                                paint_cells(window, cx, &text, &st, theme::term_bg(), class, origin, if c.wide { 2 } else { 1 }, cell_w, line_h, font_size);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        // 输入法组字中的文本
                        if let (Some(text), Some(c)) = (marked.as_ref(), &snap.cursor) {
                            let run = TextRun {
                                len: text.len(),
                                font: termfont::font(false, false),
                                color: theme::text(),
                                background_color: Some(theme::selected()),
                                underline: Some(UnderlineStyle { thickness: px(1.), color: Some(theme::accent()), wavy: false }),
                                strikethrough: None,
                            };
                            let line = window.text_system().shape_line(text.clone().into(), font_size, &[run], None);
                            let _ = line.paint(at(c.row, c.col), line_h, window, cx);
                        }
                        // 滚动条：只在浏览历史时显示
                        if snap.display_offset > 0 && snap.history > 0 {
                            let rows = f32::from(bounds.size.height / line_h).floor().max(1.0);
                            let total = snap.history as f32 + rows;
                            let h = f32::from(bounds.size.height);
                            let thumb_h = (rows / total * h).max(24.0);
                            let top = (snap.history - snap.display_offset) as f32 / snap.history as f32 * (h - thumb_h);
                            let x = bounds.origin.x + bounds.size.width + px(5.);
                            window.paint_quad(
                                fill(Bounds::new(point(x, bounds.origin.y + px(top)), size(px(4.), px(thumb_h))), theme::muted().opacity(0.5))
                                    .corner_radii(px(2.)),
                            );
                        }
                        window.handle_input(&focus, ElementInputHandler::new(bounds, entity_paint.clone()), cx);

                        // 窗口级的拖动与松开，拖出终端区域也能继续选择
                        let e = entity_paint.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble {
                                e.update(cx, |t, cx| t.on_mouse_move(ev, cx));
                            }
                        });
                        let e = entity_paint.clone();
                        window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble {
                                e.update(cx, |t, cx| t.on_mouse_up(ev, cx));
                            }
                        });
                        // 鼠标不动、只按下或松开 ⌘ 时也要更新链接高亮
                        let e = entity_paint.clone();
                        window.on_modifiers_changed(move |ev: &ModifiersChangedEvent, window, cx| {
                            let pos = window.mouse_position();
                            e.update(cx, |t, cx| t.update_hover(pos, ev.modifiers.platform, cx));
                        });
                    },
                )
                .size_full(),
            )
            .when_some(hover_label, |d, label| {
                // 外层占满宽度，提示框按文字长短伸缩，太长时省略
                d.child(div().absolute().bottom_1().left_2().right_5().flex().child(
                    div()
                        .min_w(px(0.))
                        .px_2()
                        .py(px(2.))
                        .corner_md()
                        .bg(theme::card())
                        .border_1()
                        .border_color(theme::border())
                        .text_xs()
                        .text_color(theme::muted())
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(label),
                ))
            })
            .when(scrolled, |d| {
                d.child(
                    div().absolute().bottom_3().right_5().child(
                        div()
                            .id("jump-bottom")
                            .px_3()
                            .py_1()
                            .corner_full()
                            .bg(theme::card())
                            .border_1()
                            .border_color(theme::border())
                            .text_xs()
                            .text_color(theme::muted())
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme::text()))
                            .drop_shadow_md()
                            .child(format!("↓ 回到底部（上方 {} 行）", snap_offset_label(offset_now)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.term.lock().scroll_display(Scroll::Bottom);
                                window.focus(&this.focus);
                                cx.notify();
                            })),
                    ),
                )
            })
    }
}

fn snap_offset_label(n: usize) -> String {
    n.to_string()
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        None
    }
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| 0..m.encode_utf16().count())
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }
    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        if self.exited {
            cx.notify();
            return;
        }
        if !text.is_empty() {
            self.input(text.as_bytes(), cx);
        }
        cx.notify();
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        new_text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = (!new_text.is_empty()).then(|| new_text.to_string());
        cx.notify();
    }
    fn bounds_for_range(&mut self, _: Range<usize>, element_bounds: Bounds<Pixels>, window: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        // 让输入法候选框出现在光标附近
        let cell_w = cell_width(window);
        let lh = px(line_height());
        let p = self.term.lock().grid().cursor.point;
        Some(Bounds::new(
            point(element_bounds.origin.x + cell_w * p.column.0 as f32, element_bounds.origin.y + lh * p.line.0 as f32),
            size(cell_w, lh),
        ))
    }
    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

// ------------------------------------------------------------------ 按键映射

fn key_to_bytes(ks: &Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
    let m = &ks.modifiers;
    let key = ks.key.as_str();
    let modcode = 1 + (m.shift as u8) + 2 * (m.alt as u8) + 4 * (m.control as u8);
    let arrow = |c: char| -> Vec<u8> {
        if modcode > 1 {
            format!("\x1b[1;{modcode}{c}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if modcode > 1 { format!("\x1b[{n};{modcode}~").into_bytes() } else { format!("\x1b[{n}~").into_bytes() }
    };
    let special: Option<Vec<u8>> = match key {
        "enter" => Some(if m.alt { b"\x1b\r".to_vec() } else { b"\r".to_vec() }),
        "backspace" => Some(if m.alt { b"\x1b\x7f".to_vec() } else if m.control { b"\x08".to_vec() } else { b"\x7f".to_vec() }),
        "tab" => Some(if m.shift { b"\x1b[Z".to_vec() } else { b"\t".to_vec() }),
        "escape" => Some(b"\x1b".to_vec()),
        "up" => Some(arrow('A')),
        "down" => Some(arrow('B')),
        "right" => Some(arrow('C')),
        "left" => Some(arrow('D')),
        "home" => Some(arrow('H')),
        "end" => Some(arrow('F')),
        "pageup" => Some(tilde(5)),
        "pagedown" => Some(tilde(6)),
        "delete" => Some(tilde(3)),
        "insert" => Some(tilde(2)),
        "f1" => Some(b"\x1bOP".to_vec()),
        "f2" => Some(b"\x1bOQ".to_vec()),
        "f3" => Some(b"\x1bOR".to_vec()),
        "f4" => Some(b"\x1bOS".to_vec()),
        "f5" => Some(tilde(15)),
        "f6" => Some(tilde(17)),
        "f7" => Some(tilde(18)),
        "f8" => Some(tilde(19)),
        "f9" => Some(tilde(20)),
        "f10" => Some(tilde(21)),
        "f11" => Some(tilde(23)),
        "f12" => Some(tilde(24)),
        _ => None,
    };
    if special.is_some() {
        return special;
    }
    if m.control {
        if key.chars().count() != 1 && key != "space" {
            return None;
        }
        let k = if key == "space" { ' ' } else { key.chars().next()? };
        let b = match k {
            'a'..='z' => k as u8 - b'a' + 1,
            ' ' | '@' | '2' => 0,
            '[' | '3' => 0x1b,
            '\\' | '4' => 0x1c,
            ']' | '5' => 0x1d,
            '6' | '^' => 0x1e,
            '-' | '_' | '7' | '/' => 0x1f,
            '8' | '?' => 0x7f,
            _ => return None,
        };
        let mut v = if m.alt { vec![0x1b] } else { vec![] };
        v.push(b);
        return Some(v);
    }
    if m.alt {
        // macOS 上 Option 作为 Meta（Alt+B / Alt+F 按词移动等）
        let k = if key == "space" { " " } else { key };
        if k.chars().count() == 1 {
            let mut s = if m.shift { k.to_uppercase() } else { k.to_string() };
            s.insert(0, '\x1b');
            return Some(s.into_bytes());
        }
    }
    None
}

// ------------------------------------------------------------------ 颜色

fn rgb_to_hsla(c: Rgb) -> Hsla {
    rgb(((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32).into()
}

fn indexed(i: u8) -> Hsla {
    match i {
        0..=15 => theme::ansi(i as usize),
        16..=231 => {
            let i = i - 16;
            let v = |x: u8| if x == 0 { 0 } else { 55 + x * 40 };
            rgb_to_hsla(Rgb { r: v(i / 36), g: v(i / 6 % 6), b: v(i % 6) })
        }
        _ => {
            let g = 8 + (i - 232) * 10;
            rgb_to_hsla(Rgb { r: g, g, b: g })
        }
    }
}

/// bold 为 true 时，前 8 种基础色显示为对应的亮色（与多数终端一致）
fn resolve(c: Color, colors: &alacritty_terminal::term::color::Colors, bold: bool) -> Hsla {
    match c {
        Color::Spec(rgb) => rgb_to_hsla(rgb),
        Color::Indexed(i) => {
            let i = if bold && i < 8 { i + 8 } else { i };
            colors[i as usize].map(rgb_to_hsla).unwrap_or_else(|| indexed(i))
        }
        Color::Named(n) => {
            let n = if bold && (n as usize) < 8 { named_bright(n) } else { n };
            if let Some(c) = colors[n] {
                return rgb_to_hsla(c);
            }
            match n {
                NamedColor::Foreground | NamedColor::BrightForeground => theme::text(),
                NamedColor::Background => theme::term_bg(),
                NamedColor::Cursor => theme::accent(),
                NamedColor::DimForeground => theme::muted(),
                n if (n as usize) < 16 => indexed(n as u8),
                n => {
                    // Dim 系列颜色
                    let base = (n as usize).saturating_sub(NamedColor::DimBlack as usize);
                    let mut c = indexed(base.min(7) as u8);
                    c.a = 0.7;
                    c
                }
            }
        }
    }
}

/// 调色板序号（0–255 为索引色，256 起为前景 / 背景 / 光标）在当前主题下的颜色
fn color_for_index(index: usize) -> Hsla {
    match index {
        0..=255 => indexed(index as u8),
        i if i == NamedColor::Background as usize => theme::term_bg(),
        i if i == NamedColor::Cursor as usize => theme::accent(),
        _ => theme::text(),
    }
}

fn hsla_to_rgb(c: Hsla) -> Rgb {
    let c: gpui::Rgba = c.into();
    let v = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    Rgb { r: v(c.r), g: v(c.g), b: v(c.b) }
}

fn named_bright(n: NamedColor) -> NamedColor {
    match n {
        NamedColor::Black => NamedColor::BrightBlack,
        NamedColor::Red => NamedColor::BrightRed,
        NamedColor::Green => NamedColor::BrightGreen,
        NamedColor::Yellow => NamedColor::BrightYellow,
        NamedColor::Blue => NamedColor::BrightBlue,
        NamedColor::Magenta => NamedColor::BrightMagenta,
        NamedColor::Cyan => NamedColor::BrightCyan,
        NamedColor::White => NamedColor::BrightWhite,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(cols: usize, rows: usize) -> Term<Listener> {
        Term::new(term_config(), &TermSize { cols, rows }, Listener(Arc::new(Mutex::new(vec![]))))
    }

    #[test]
    fn scrollback_keeps_history() {
        let mut t = term(40, 10);
        let mut p: Processor = Processor::new();
        for i in 0..100 {
            p.advance(&mut t, format!("line {i}\r\n").as_bytes());
        }
        assert!(t.grid().history_size() >= 90);
        t.scroll_display(Scroll::Delta(50));
        assert_eq!(t.grid().display_offset(), 50);
        // 视口第一行应是更早的输出
        let first = t.renderable_content().display_iter.next().unwrap();
        assert_eq!(first.point.line.0, -50);
        // 新输出到来时，正在查看的历史位置保持不动
        p.advance(&mut t, b"more\r\n");
        assert_eq!(t.grid().display_offset(), 51);
        t.scroll_display(Scroll::Bottom);
        assert_eq!(t.grid().display_offset(), 0);
    }

    #[test]
    fn selection_copy() {
        let mut t = term(40, 5);
        let mut p: Processor = Processor::new();
        p.advance(&mut t, b"hello world\r\nsecond line");
        let mut sel = Selection::new(SelectionType::Semantic, GridPoint::new(Line(0), Column(7)), Side::Left);
        sel.update(GridPoint::new(Line(0), Column(7)), Side::Right);
        t.selection = Some(sel);
        assert_eq!(t.selection_to_string().as_deref(), Some("world"));
        let mut sel = Selection::new(SelectionType::Lines, GridPoint::new(Line(0), Column(0)), Side::Left);
        sel.update(GridPoint::new(Line(1), Column(0)), Side::Right);
        t.selection = Some(sel);
        assert_eq!(t.selection_to_string().as_deref(), Some("hello world\nsecond line\n"));
    }

    /// 用通道模拟 pty：测试里可以控制什么时候来数据、什么时候断开
    struct ChanReader(std_mpsc::Receiver<Vec<u8>>, Vec<u8>);
    impl Read for ChanReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.1.is_empty() {
                match self.0.recv() {
                    Ok(v) => self.1 = v,
                    Err(_) => return Ok(0),
                }
            }
            let n = buf.len().min(self.1.len());
            buf[..n].copy_from_slice(&self.1[..n]);
            self.1.drain(..n);
            Ok(n)
        }
    }

    fn row_text(t: &SharedTerm, line: i32) -> String {
        let t = t.lock();
        let row = &t.grid()[Line(line)];
        (0..t.columns())
            .map(|c| &row[Column(c)])
            .filter(|c| !c.flags.contains(Flags::WIDE_CHAR_SPACER))
            .map(|c| c.c)
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    #[test]
    fn background_parsing_and_sync_timeout() {
        let shared: SharedTerm = Arc::new(FairMutex::new(term(40, 5)));
        let (data_tx, data_rx) = std_mpsc::channel();
        let (wake_tx, mut wake_rx) = mpsc::unbounded();
        spawn_io(Box::new(ChanReader(data_rx, vec![])), shared.clone(), wake_tx, Arc::new(AtomicBool::new(false)));

        data_tx.send(b"hello".to_vec()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(row_text(&shared, 0), "hello");
        assert!(matches!(wake_rx.try_next(), Ok(Some(Wake::Dirty))));

        // 开始同步刷新后数据先缓存；收不到结束标记，超时后也要显示出来
        data_tx.send(b"\r\n\x1b[?2026hworld".to_vec()).unwrap();
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(row_text(&shared, 1), "");
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(row_text(&shared, 1), "world");

        // 断开后写入结束提示并通知界面
        drop(data_tx);
        std::thread::sleep(Duration::from_millis(50));
        assert!(row_text(&shared, 2).contains("连接已结束"));
        let mut got_exit = false;
        while let Ok(Some(w)) = wake_rx.try_next() {
            got_exit |= matches!(w, Wake::Exited);
        }
        assert!(got_exit);
    }

    #[test]
    fn underline_styles() {
        let mut t = term(40, 3);
        let mut p: Processor = Processor::new();
        p.advance(&mut t, b"\x1b[4:3mA\x1b[4:2mB\x1b[4mC\x1b[0mD");
        let row = &t.grid()[Line(0)];
        let kinds: Vec<Ul> = (0..4).map(|c| underline_kind(row[Column(c)].flags)).collect();
        assert_eq!(kinds, vec![Ul::Curl, Ul::Double, Ul::Single, Ul::None]);
    }

    #[test]
    fn urls() {
        let line: Vec<char> = "see (https://example.com/a?b=1). ok".chars().collect();
        assert_eq!(find_url(&line, 10), Some(("https://example.com/a?b=1".to_string(), 5, 30)));
        assert_eq!(find_url(&line, 1), None);
        // 括号不算网址的一部分
        assert_eq!(find_url(&line, 4), None);
    }

    #[test]
    fn osc8_hyperlinks() {
        let mut t = term(40, 3);
        let mut p: Processor = Processor::new();
        p.advance(&mut t, b"\x1b]8;;file://srv/home/a%20b.txt\x1b\\a b.txt\x1b]8;;\x1b\\ x");
        let row = &t.grid()[Line(0)];
        let link = row[Column(0)].hyperlink().expect("hyperlink");
        assert_eq!(link.uri(), "file://srv/home/a%20b.txt");
        assert_eq!(row[Column(6)].hyperlink().as_ref(), Some(&link));
        assert!(row[Column(8)].hyperlink().is_none());
        assert_eq!(percent_decode("/home/a%20b.txt"), "/home/a b.txt");
        assert_eq!(percent_decode("/x%2"), "/x%2");
        assert_eq!(percent_decode("/%E4%B8%AD"), "/中");
    }

    #[test]
    fn char_classes() {
        assert_eq!(char_class('a', false), Class::Narrow);
        assert_eq!(char_class('é', false), Class::Narrow);
        assert_eq!(char_class('→', false), Class::Narrow);
        assert_eq!(char_class('\u{e0a0}', false), Class::Narrow); // Nerd Font 图标
        assert_eq!(char_class('中', true), Class::Wide);
        assert_eq!(char_class('한', true), Class::Wide);
        assert_eq!(char_class('😀', true), Class::Free);
        assert_eq!(char_class('ש', false), Class::Free);
        assert!(joins_previous("👍", '\u{1F3FD}'));
        assert!(joins_previous("🇨", '🇳'));
        assert!(!joins_previous("🇨🇳", '🇺'));
        assert!(!joins_previous("a", '\u{1F3FD}'));
    }

    #[test]
    fn keys() {
        let ks = |s: &str| Keystroke::parse(s).unwrap();
        assert_eq!(key_to_bytes(&ks("ctrl-c"), false), Some(vec![3]));
        assert_eq!(key_to_bytes(&ks("up"), false), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_to_bytes(&ks("up"), true), Some(b"\x1bOA".to_vec()));
        assert_eq!(key_to_bytes(&ks("alt-b"), false), Some(b"\x1bb".to_vec()));
        assert_eq!(key_to_bytes(&ks("ctrl-left"), false), Some(b"\x1b[1;5D".to_vec()));
        assert_eq!(key_to_bytes(&ks("a"), false), None); // 普通字符交给输入法
    }
}
