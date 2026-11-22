//! 基于 alacritty_terminal + portable-pty 的终端控件，用 GPUI 自绘。
//!
//! 支持：鼠标选择与复制（单击/双击选词/三击选行，⌘A 全选）、鼠标上报（vim / htop 的鼠标模式）、
//! 光标形状与闪烁、字号缩放、⌘+点击打开链接、滚动条与「回到底部」、中文输入法。
use std::cell::{Cell as StdCell, RefCell};
use std::io::{Read, Write};
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event as TermEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    App, Bounds, ClipboardItem, Context, DispatchPhase, ElementInputHandler, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, Font, FontStyle, FontWeight, Hsla, KeyDownEvent, Keystroke, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollDelta, ScrollWheelEvent,
    Task, TextRun, UTF16Selection, UnderlineStyle, Window, canvas, div, fill, font, point, prelude::*, px, rgb,
    size,
};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::theme;

/// 所有终端共用的字号（⌘+ / ⌘- / ⌘0 调整）
static FONT_SIZE_BITS: AtomicU32 = AtomicU32::new(0x4150_0000); // 13.0
const DEFAULT_FONT_SIZE: f32 = 13.0;
const BLINK_INTERVAL: Duration = Duration::from_millis(530);

fn font_size() -> f32 {
    f32::from_bits(FONT_SIZE_BITS.load(Ordering::Relaxed))
}
fn set_font_size(v: f32) {
    FONT_SIZE_BITS.store(v.clamp(9.0, 28.0).to_bits(), Ordering::Relaxed);
}
fn line_height() -> f32 {
    (font_size() * 1.32).round()
}

#[derive(Clone)]
struct Listener(Rc<RefCell<Vec<TermEvent>>>);
impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        self.0.borrow_mut().push(event);
    }
}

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
}

pub struct TerminalView {
    focus: FocusHandle,
    term: Term<Listener>,
    parser: Processor,
    events: Rc<RefCell<Vec<TermEvent>>>,
    writer: Option<Box<dyn Write + Send>>,
    master: Option<Box<dyn MasterPty + Send>>,
    child: Option<Box<dyn Child + Send + Sync>>,
    size: TermSize,
    command: (String, Vec<String>),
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
    _reader: Option<Task<()>>,
    _blink: Task<()>,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl TerminalView {
    pub fn new(program: &str, args: Vec<String>, cx: &mut Context<Self>) -> Self {
        let events = Rc::new(RefCell::new(Vec::new()));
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
            term: Term::new(term_config(), &size, Listener(events.clone())),
            parser: Processor::new(),
            events,
            writer: None,
            master: None,
            child: None,
            size,
            command: (program.to_string(), args),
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
        cmd.args(&self.command.1);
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
        let mut reader = pair.master.try_clone_reader().expect("pty reader");
        self.writer = pair.master.take_writer().ok();
        self.master = Some(pair.master);
        self.child = Some(child);
        self.exited = false;

        let (tx, mut rx) = mpsc::unbounded::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut buf = [0u8; 65536];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.unbounded_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        self._reader = Some(cx.spawn(async move |this, cx| {
            while let Some(mut chunk) = rx.next().await {
                // 合并已到达的数据，减少重绘次数
                while let Ok(more) = rx.try_recv() {
                    chunk.extend_from_slice(&more);
                }
                if this.update(cx, |t, cx| t.feed(&chunk, cx)).is_err() {
                    return;
                }
            }
            this.update(cx, |t, cx| {
                t.exited = true;
                t.feed("\r\n\x1b[90m[连接已结束 · 按 Enter 重新连接]\x1b[0m\r\n".as_bytes(), cx);
                cx.emit(TerminalEvent::Exited);
            })
            .ok();
        }));
    }

    pub fn restart(&mut self, cx: &mut Context<Self>) {
        self.kill();
        self.term = Term::new(term_config(), &self.size, Listener(self.events.clone()));
        self.parser = Processor::new();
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

    fn feed(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.parser.advance(&mut self.term, bytes);
        let events: Vec<TermEvent> = self.events.borrow_mut().drain(..).collect();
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
                _ => {}
            }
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
        self.term.selection = None;
        if self.term.grid().display_offset() != 0 {
            self.term.scroll_display(Scroll::Bottom);
        }
        self.last_activity = Instant::now();
        self.blink_on = true;
        self.write(bytes);
        cx.notify();
    }

    /// 发送一行命令到终端（供外部调用，如「在终端中打开」）
    pub fn send_line(&mut self, line: &str, cx: &mut Context<Self>) {
        self.input(format!("{line}\r").as_bytes(), cx);
    }

    fn paste(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.term.mode().contains(TermMode::BRACKETED_PASTE) {
            // 去掉文本中可能存在的结束标记，防止粘贴内容逃逸
            let text = text.replace("\x1b[201~", "");
            self.input(format!("\x1b[200~{text}\x1b[201~").as_bytes(), cx);
        } else {
            self.input(text.as_bytes(), cx);
        }
    }

    fn copy(&self, cx: &mut Context<Self>) -> bool {
        match self.term.selection_to_string() {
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
        let top = self.term.grid().topmost_line();
        let bottom = self.term.grid().bottommost_line();
        let last = Column(self.size.cols.saturating_sub(1));
        let mut sel = Selection::new(SelectionType::Lines, GridPoint::new(top, Column(0)), Side::Left);
        sel.update(GridPoint::new(bottom, last), Side::Right);
        self.term.selection = Some(sel);
        cx.notify();
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(10);
        let rows = rows.max(3);
        if cols == self.size.cols && rows == self.size.rows {
            return;
        }
        self.size = TermSize { cols, rows };
        self.term.resize(self.size);
        if let Some(m) = self.master.as_ref() {
            let _ = m.resize(PtySize { rows: rows as u16, cols: cols as u16, pixel_width: 0, pixel_height: 0 });
        }
    }

    fn zoom(&mut self, delta: Option<f32>, cx: &mut Context<Self>) {
        match delta {
            Some(d) => set_font_size(font_size() + d),
            None => set_font_size(DEFAULT_FONT_SIZE),
        }
        cx.notify();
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
                    self.term.grid_mut().clear_history();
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
                "up" if !self.term.mode().contains(TermMode::ALT_SCREEN) => {
                    self.term.scroll_display(Scroll::PageUp);
                    cx.notify();
                    true
                }
                "down" if !self.term.mode().contains(TermMode::ALT_SCREEN) => {
                    self.term.scroll_display(Scroll::PageDown);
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
        if ks.modifiers.shift && !self.term.mode().contains(TermMode::ALT_SCREEN) {
            let scroll = match ks.key.as_str() {
                "pageup" => Some(Scroll::PageUp),
                "pagedown" => Some(Scroll::PageDown),
                "home" => Some(Scroll::Top),
                "end" => Some(Scroll::Bottom),
                _ => None,
            };
            if let Some(s) = scroll {
                self.term.scroll_display(s);
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }
        let app_cursor = self.term.mode().contains(TermMode::APP_CURSOR);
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
        let offset = self.term.grid().display_offset() as i32;
        (GridPoint::new(Line(row as i32 - offset), Column(col)), side, row, col)
    }

    fn mouse_mode(&self, mods: &Modifiers) -> bool {
        // 按住 Shift 时总是本地选择
        self.term.mode().intersects(TermMode::MOUSE_MODE) && !mods.shift
    }

    fn report_mouse(&mut self, button: u8, pressed: bool, row: usize, col: usize, mods: &Modifiers) {
        let mut b = button;
        if mods.shift { b += 4; }
        if mods.alt { b += 8; }
        if mods.control { b += 16; }
        let seq = if self.term.mode().contains(TermMode::SGR_MOUSE) {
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
            if let Some(url) = self.url_at(p) {
                cx.open_url(&url);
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
            if let Some(sel) = self.term.selection.as_mut() {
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
        self.term.selection = Some(Selection::new(ty, p, side));
        self.selecting = true;
        cx.notify();
    }

    /// 窗口级鼠标移动（拖出终端范围也能继续选择）
    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if let Some(b) = self.reporting_button {
            if ev.pressed_button.is_some() && self.term.mode().intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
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
                self.term.scroll_display(Scroll::Delta(1));
            } else if ev.position.y > bottom {
                self.term.scroll_display(Scroll::Delta(-1));
            }
        }
        let (p, side, _, _) = self.grid_point(ev.position);
        if let Some(sel) = self.term.selection.as_mut() {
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
            if self.term.selection.as_ref().is_some_and(|s| s.is_empty()) {
                self.term.selection = None;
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
        let mode = *self.term.mode();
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
            self.term.scroll_display(Scroll::Delta(whole));
            cx.notify();
        }
    }

    /// 找出某个网格位置上的 URL
    fn url_at(&self, p: GridPoint) -> Option<String> {
        let grid = self.term.grid();
        let row = &grid[p.line];
        let mut chars: Vec<char> = Vec::with_capacity(self.size.cols);
        for c in 0..self.size.cols {
            let cell = &row[Column(c)];
            chars.push(if cell.flags.contains(Flags::WIDE_CHAR_SPACER) { '\u{0}' } else { cell.c });
        }
        find_url(&chars, p.column.0)
    }
}

fn find_url(chars: &[char], col: usize) -> Option<String> {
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
        let token: String = chars[start..=end].iter().collect();
        let begin = token.find("https://").or_else(|| token.find("http://"))?;
        let url = token[begin..].trim_end_matches(['.', ',', ';', ':', ')', ']', '}', '!', '?']);
        (url.len() > "https://".len()).then(|| url.to_string())
}

impl TerminalView {
    // ---------------------------------------------------------------- 绘制数据

    fn snapshot(&self) -> Snapshot {
        let content = self.term.renderable_content();
        let offset = content.display_offset as i32;
        let colors = content.colors;
        let selection = content.selection;
        let sel_bg = theme::accent().opacity(0.35);
        let mut segs: Vec<Segment> = Vec::new();
        let mut bgs: Vec<(usize, usize, usize, Hsla)> = Vec::new();
        let default_bg = theme::term_bg();
        let mut cursor_char: Option<(char, bool)> = None;
        let cursor_point = content.cursor.point;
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
            if selection.is_some_and(|s| s.contains(item.point)) {
                bg = sel_bg;
            }
            if item.point == cursor_point {
                cursor_char = Some((cell.c, wide));
            }
            if bg != default_bg {
                let w = if wide { 2 } else { 1 };
                match bgs.last_mut() {
                    Some(last) if last.0 == row && last.1 + last.2 == col && last.3 == bg => last.2 += w,
                    _ => bgs.push((row, col, w, bg)),
                }
            }
            let ch = if cell.flags.contains(Flags::HIDDEN) { ' ' } else { cell.c };
            let style = Style {
                fg,
                bold,
                italic: cell.flags.contains(Flags::ITALIC),
                underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                strike: cell.flags.contains(Flags::STRIKEOUT),
            };
            let can_merge = !wide && ch.is_ascii();
            match segs.last_mut() {
                Some(s) if can_merge && !s.wide && s.row == row && s.col + s.len == col && s.style == style => {
                    s.text.push(ch);
                    s.len += 1;
                }
                _ => {
                    if ch == ' ' && !style.underline && !style.strike {
                        continue; // 空格不必绘制
                    }
                    segs.push(Segment { row, col, len: 1, text: ch.to_string(), style, wide: wide || !ch.is_ascii() });
                }
            }
        }
        let shape = content.cursor.shape;
        let cursor = (offset == 0 && shape != CursorShape::Hidden).then(|| {
            let (ch, wide) = cursor_char.unwrap_or((' ', false));
            CursorInfo { row: cursor_point.line.0.max(0) as usize, col: cursor_point.column.0, shape, ch, wide }
        });
        let hist = self.term.grid().history_size();
        Snapshot { segs, bgs, cursor, display_offset: content.display_offset, history: hist }
    }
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

#[derive(Clone, Copy, PartialEq)]
struct Style {
    fg: Hsla,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

struct Segment {
    row: usize,
    col: usize,
    len: usize,
    text: String,
    style: Style,
    wide: bool,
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
    bgs: Vec<(usize, usize, usize, Hsla)>,
    cursor: Option<CursorInfo>,
    display_offset: usize,
    history: usize,
}

fn term_font() -> Font {
    font("Menlo")
}

fn cell_width(window: &mut Window) -> Pixels {
    let font_id = window.text_system().resolve_font(&term_font());
    window.text_system().advance(font_id, px(font_size()), 'm').map(|s| s.width).unwrap_or(px(font_size() * 0.6))
}

fn run_for(text: &str, style: &Style, color: Hsla) -> TextRun {
    let mut f = term_font();
    if style.bold {
        f.weight = FontWeight::BOLD;
    }
    if style.italic {
        f.style = FontStyle::Italic;
    }
    TextRun {
        len: text.len(),
        font: f,
        color,
        background_color: None,
        underline: style.underline.then(|| UnderlineStyle { thickness: px(1.), color: Some(color), wavy: false }),
        strikethrough: style.strike.then(|| gpui::StrikethroughStyle { thickness: px(1.), color: Some(color) }),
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
                        for s in &snap.segs {
                            let line = window.text_system().shape_line(
                                s.text.clone().into(),
                                font_size,
                                &[run_for(&s.text, &s.style, s.style.fg)],
                                if s.wide { None } else { Some(cell_w) },
                            );
                            let _ = line.paint(at(s.row, s.col), line_h, window, cx);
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
                                            if c.ch != ' ' && c.ch != '\0' {
                                                let text = c.ch.to_string();
                                                let st = Style { fg: theme::term_bg(), bold: false, italic: false, underline: false, strike: false };
                                                let line = window.text_system().shape_line(
                                                    text.clone().into(),
                                                    font_size,
                                                    &[run_for(&text, &st, theme::term_bg())],
                                                    if c.wide { None } else { Some(cell_w) },
                                                );
                                                let _ = line.paint(origin, line_h, window, cx);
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
                                font: term_font(),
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
                    },
                )
                .size_full(),
            )
            .when(scrolled, |d| {
                d.child(
                    div().absolute().bottom_3().right_5().child(
                        div()
                            .id("jump-bottom")
                            .px_3()
                            .py_1()
                            .rounded_full()
                            .bg(theme::card())
                            .border_1()
                            .border_color(theme::border())
                            .text_xs()
                            .text_color(theme::muted())
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme::text()))
                            .shadow_md()
                            .child(format!("↓ 回到底部（上方 {} 行）", snap_offset_label(self.term.grid().display_offset())))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.term.scroll_display(Scroll::Bottom);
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
        let p = self.term.grid().cursor.point;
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

const ANSI: [u32; 16] = [
    0x2e2d2a, 0xe5675f, 0x8cc47c, 0xe3b55b, 0x6fa3e0, 0xc792ea, 0x6fc2c0, 0xd6d4cf,
    0x6c6b66, 0xff8a80, 0xa8e090, 0xf2d07a, 0x8dbbf5, 0xdbaaf5, 0x8ee0dd, 0xf6f5f2,
];

fn rgb_to_hsla(c: Rgb) -> Hsla {
    rgb(((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32).into()
}

fn indexed(i: u8) -> Hsla {
    match i {
        0..=15 => rgb(ANSI[i as usize]).into(),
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
        Term::new(term_config(), &TermSize { cols, rows }, Listener(Rc::new(RefCell::new(vec![]))))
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

    #[test]
    fn urls() {
        let line: Vec<char> = "see (https://example.com/a?b=1). ok".chars().collect();
        assert_eq!(find_url(&line, 10).as_deref(), Some("https://example.com/a?b=1"));
        assert_eq!(find_url(&line, 1), None);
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
