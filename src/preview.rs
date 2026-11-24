//! 文件预览（右侧栏「预览」）：文本带行号、图片、二进制文件的十六进制，以及像 `tail -f` 一样跟随日志。
//! 文本只读取开头或末尾的一部分，用虚拟列表显示，几十万行也不卡。
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::ops::Range;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    Context, EventEmitter, FocusHandle, Focusable, ListHorizontalSizingBehavior, ObjectFit, ScrollStrategy, SharedString, Task,
    UniformListScrollHandle, Window, div, img, prelude::*, px, uniform_list,
};

use crate::remote::{self, fmt_bytes, sh_quote};
use crate::theme::{self, Shape};

/// 文本最多读取的字节数
pub const TEXT_LIMIT: u64 = 1024 * 1024;
/// 图片最大尺寸
pub const IMAGE_LIMIT: u64 = 40 * 1024 * 1024;
/// 跟随模式最多保留的行数
const FOLLOW_MAX_LINES: usize = 50_000;
/// 一行最多显示的字符数
const LINE_MAX_CHARS: usize = 2000;
const HEX_BYTES: usize = 64 * 1024;

#[derive(Clone, PartialEq, Debug)]
pub struct Target {
    pub host: String,
    pub path: String,
    pub size: u64,
    pub mtime: i64,
    pub is_dir: bool,
}

impl Target {
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

pub enum PreviewEvent {
    Edit(String),
    Download(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Head,
    Tail,
}

enum Content {
    Empty,
    Loading,
    Dir,
    Text { lines: Vec<SharedString>, longest: usize, truncated: bool },
    Image(PathBuf),
    TooLarge,
    Error(String),
}

pub struct PreviewView {
    target: Option<Target>,
    content: Content,
    mime: String,
    part: Part,
    binary: bool,
    follow: Option<Follower>,
    /// 跟随模式下没有换行结尾的半行
    partial: String,
    /// 每次重新加载加一，丢弃过期的结果
    generation: u64,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _load: Option<Task<()>>,
    _poll: Option<Task<()>>,
}

impl EventEmitter<PreviewEvent> for PreviewView {}

impl Focusable for PreviewView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

pub fn is_image(name: &str) -> bool {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "svg")
}

/// 读取文件开头 / 末尾的命令；输出 `MIME 类型` + `@@` + 内容
pub fn read_cmd(path: &str, tail: bool, limit: u64) -> String {
    let q = sh_quote(path);
    let take = if tail { format!("tail -c {limit} -- {q}") } else { format!("head -c {limit} -- {q}") };
    format!(
        "[ -r {q} ] || {{ echo \"无法读取（没有权限或文件不存在）\" >&2; exit 1; }}; \
printf 'MIME %s\\n@@\\n' \"$(file -b --mime-type -- {q} 2>/dev/null)\"; {take}"
    )
}

/// 拆出 MIME 和内容
pub fn split_output(out: &[u8]) -> (String, &[u8]) {
    let marker = b"\n@@\n";
    match out.windows(marker.len()).position(|w| w == marker) {
        Some(i) => {
            let head = String::from_utf8_lossy(&out[..i]);
            (head.trim_start_matches("MIME").trim().to_string(), &out[i + marker.len()..])
        }
        None => (String::new(), out),
    }
}

/// 含有 NUL，或者大量不是 UTF-8 的字节，就当作二进制
pub fn looks_binary(b: &[u8]) -> bool {
    let head = &b[..b.len().min(8000)];
    if head.contains(&0) {
        return true;
    }
    let text = String::from_utf8_lossy(head);
    let bad = text.chars().filter(|&c| c == '\u{FFFD}').count();
    bad > 8 && bad * 20 > text.chars().count()
}

/// 去掉 ANSI 颜色等控制序列，展开制表符，截断太长的行
pub fn clean_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    let mut n = 0;
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                // CSI：ESC [ ... 字母；其他转义只跳过下一个字符
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for c in chars.by_ref() {
                        if c.is_ascii_alphabetic() || c == '~' {
                            break;
                        }
                    }
                } else {
                    chars.next();
                }
                continue;
            }
            '\t' => {
                let pad = 4 - n % 4;
                out.extend(std::iter::repeat_n(' ', pad));
                n += pad;
            }
            '\r' => continue,
            c if c.is_control() => {
                out.push('·');
                n += 1;
            }
            c => {
                out.push(c);
                n += 1;
            }
        }
        if n >= LINE_MAX_CHARS {
            out.push('…');
            break;
        }
    }
    out
}

pub fn text_lines(b: &[u8]) -> Vec<SharedString> {
    let text = String::from_utf8_lossy(b);
    let text = text.strip_suffix('\n').unwrap_or(&text);
    text.split('\n').map(|l| SharedString::from(clean_line(l))).collect()
}

/// `00000000  7f 45 4c 46 02 01 01 00  00 00 00 00 00 00 00 00  |.ELF............|`
pub fn hex_lines(b: &[u8], base: u64) -> Vec<SharedString> {
    b.chunks(16)
        .enumerate()
        .map(|(i, chunk)| {
            let mut s = format!("{:08x}  ", base + i as u64 * 16);
            for j in 0..16 {
                match chunk.get(j) {
                    Some(x) => s.push_str(&format!("{x:02x} ")),
                    None => s.push_str("   "),
                }
                if j == 7 {
                    s.push(' ');
                }
            }
            s.push_str(" |");
            s.extend(chunk.iter().map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { '.' }));
            s.push('|');
            s.into()
        })
        .collect()
}

fn longest(lines: &[SharedString]) -> usize {
    lines.iter().enumerate().max_by_key(|(_, l)| l.chars().count()).map(|(i, _)| i).unwrap_or(0)
}

fn cache_dir() -> PathBuf {
    // 和配置目录一样沿用改名前的名字
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("sshdesk").join("preview")
}

/// 同一文件内容不变时复用缓存（gpui 按路径缓存图片，所以文件名里带上大小和修改时间）
fn cache_path(t: &Target) -> PathBuf {
    let mut h = DefaultHasher::new();
    (&t.host, &t.path, t.size, t.mtime).hash(&mut h);
    let ext = t.name().rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    cache_dir().join(format!("{:016x}.{ext}", h.finish()))
}

fn fetch_image(t: &Target) -> Result<PathBuf, String> {
    let dest = cache_path(t);
    if dest.exists() {
        return Ok(dest);
    }
    let out = remote::run_bytes(&t.host, &read_cmd(&t.path, false, IMAGE_LIMIT))?;
    let (_, data) = split_output(&out);
    if data.is_empty() {
        return Err("文件是空的".into());
    }
    std::fs::create_dir_all(cache_dir()).map_err(|e| e.to_string())?;
    let tmp = dest.with_extension("part");
    std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}

// ------------------------------------------------------------------ tail -f

/// 后台的 `tail -F`：读到的数据先放进缓冲区，界面定时取走
struct Follower {
    child: Child,
    /// 保持打开；本地 ssh 结束时服务器那边读到 EOF，顺带结束 tail
    _stdin: Option<ChildStdin>,
    buf: Arc<Mutex<Vec<u8>>>,
    ended: Arc<AtomicBool>,
}

impl Follower {
    fn start(host: &str, path: &str) -> Result<Follower, String> {
        let q = sh_quote(path);
        let cmd = format!("tail -n 1000 -F -- {q} 2>&1 & p=$!; cat >/dev/null; kill $p 2>/dev/null");
        let mut child = Command::new("ssh")
            .args(remote::mux_args())
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8", host, "--"])
            .arg(format!("LC_ALL=C; export LC_ALL; {cmd}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("无法运行 ssh：{e}"))?;
        let mut out = child.stdout.take().ok_or("没有输出")?;
        let buf = Arc::new(Mutex::new(Vec::new()));
        let ended = Arc::new(AtomicBool::new(false));
        let (b, e) = (buf.clone(), ended.clone());
        std::thread::spawn(move || {
            let mut chunk = [0u8; 16 * 1024];
            while let Ok(n) = out.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                b.lock().unwrap().extend_from_slice(&chunk[..n]);
            }
            e.store(true, Ordering::SeqCst);
        });
        Ok(Follower { _stdin: child.stdin.take(), child, buf, ended })
    }

    fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.buf.lock().unwrap())
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ------------------------------------------------------------------ 视图

impl PreviewView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // 上次留下的图片缓存直接清掉
        let _ = std::fs::remove_dir_all(cache_dir());
        PreviewView {
            target: None,
            content: Content::Empty,
            mime: String::new(),
            part: Part::Head,
            binary: false,
            follow: None,
            partial: String::new(),
            generation: 0,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _load: None,
            _poll: None,
        }
    }

    pub fn is_following(&self) -> bool {
        self.follow.is_some()
    }

    /// 打开（或刷新）预览；同一个文件且内容没变时什么也不做
    pub fn open(&mut self, t: Target, cx: &mut Context<Self>) {
        if self.target.as_ref() == Some(&t) && !matches!(self.content, Content::Error(_)) {
            return;
        }
        let same_file = self.target.as_ref().is_some_and(|o| o.host == t.host && o.path == t.path);
        if !same_file {
            self.part = Part::Head;
            self.stop_follow();
        } else if self.follow.is_some() {
            // 跟随中：文件变化由 tail 自己处理
            self.target = Some(t);
            return;
        }
        self.target = Some(t);
        self.load(cx);
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.stop_follow();
        self.target = None;
        self.content = Content::Empty;
        self.generation += 1;
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(t) = self.target.clone() else { return };
        self.generation += 1;
        let generation = self.generation;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        if t.is_dir {
            self.content = Content::Dir;
            cx.notify();
            return;
        }
        let part = self.part;
        let image = is_image(&t.path);
        self.mime.clear();
        self.content = if image && t.size > IMAGE_LIMIT { Content::TooLarge } else { Content::Loading };
        cx.notify();
        if matches!(self.content, Content::TooLarge) {
            return;
        }
        self._load = Some(cx.spawn(async move |this, cx| {
            let tt = t.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    if image {
                        return fetch_image(&tt).map(|p| (String::new(), false, Content::Image(p)));
                    }
                    let out = remote::run_bytes(&tt.host, &read_cmd(&tt.path, part == Part::Tail, TEXT_LIMIT))?;
                    let (mime, data) = split_output(&out);
                    let truncated = tt.size > TEXT_LIMIT;
                    if looks_binary(data) {
                        let (base, data) = match part {
                            Part::Head => (0, &data[..data.len().min(HEX_BYTES)]),
                            Part::Tail => {
                                let d = &data[data.len().saturating_sub(HEX_BYTES)..];
                                (tt.size.saturating_sub(d.len() as u64) & !15, d)
                            }
                        };
                        let lines = hex_lines(data, base);
                        return Ok((mime, true, Content::Text { longest: 0, lines, truncated: tt.size > HEX_BYTES as u64 }));
                    }
                    let mut data = data;
                    // 从末尾读取时，第一行多半是半行，去掉
                    if part == Part::Tail && truncated {
                        if let Some(i) = data.iter().position(|&c| c == b'\n') {
                            data = &data[i + 1..];
                        }
                    }
                    let lines = text_lines(data);
                    Ok((mime, false, Content::Text { longest: longest(&lines), lines, truncated }))
                })
                .await;
            this.update(cx, |v, cx| {
                if v.generation != generation {
                    return;
                }
                match res {
                    Ok((mime, binary, content)) => {
                        v.mime = mime;
                        v.binary = binary;
                        v.content = content;
                        if part == Part::Tail {
                            v.scroll_to_end();
                        }
                    }
                    Err(e) => v.content = Content::Error(e),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn set_part(&mut self, part: Part, cx: &mut Context<Self>) {
        self.stop_follow();
        self.part = part;
        self.load(cx);
    }

    fn line_count(&self) -> usize {
        match &self.content {
            Content::Text { lines, .. } => lines.len(),
            _ => 0,
        }
    }

    fn scroll_to_end(&self) {
        let n = self.line_count();
        if n > 0 {
            self.scroll.scroll_to_item(n - 1, ScrollStrategy::Bottom);
        }
    }

    fn at_bottom(&self) -> bool {
        let h = self.scroll.0.borrow().base_handle.clone();
        h.offset().y <= -h.max_offset().height + px(24.)
    }

    fn stop_follow(&mut self) {
        self.follow = None;
        self._poll = None;
        self.partial.clear();
    }

    fn toggle_follow(&mut self, cx: &mut Context<Self>) {
        if self.follow.is_some() {
            self.stop_follow();
            cx.notify();
            return;
        }
        let Some(t) = self.target.clone() else { return };
        match Follower::start(&t.host, &t.path) {
            Ok(f) => self.follow = Some(f),
            Err(e) => {
                self.content = Content::Error(e);
                cx.notify();
                return;
            }
        }
        self.generation += 1;
        self.part = Part::Tail;
        self.binary = false;
        self.content = Content::Text { lines: vec![], longest: 0, truncated: false };
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let Ok(go_on) = this.update(cx, |v, cx| v.pump(cx)) else { break };
                if !go_on {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// 取走 tail 输出的新内容；返回是否继续
    fn pump(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(f) = &self.follow else { return false };
        let data = f.take();
        let ended = f.ended.load(Ordering::SeqCst);
        if !data.is_empty() {
            let stick = self.at_bottom();
            self.partial.push_str(&String::from_utf8_lossy(&data));
            let Content::Text { lines, longest: lg, .. } = &mut self.content else { return false };
            if let Some(cut) = self.partial.rfind('\n') {
                let done: String = self.partial.drain(..=cut).collect();
                for l in done[..done.len() - 1].split('\n') {
                    let l = SharedString::from(clean_line(l));
                    if l.len() > lines.get(*lg).map_or(0, |x| x.len()) {
                        *lg = lines.len();
                    }
                    lines.push(l);
                }
                if lines.len() > FOLLOW_MAX_LINES {
                    let drop = lines.len() - FOLLOW_MAX_LINES;
                    lines.drain(..drop);
                    *lg = longest(lines);
                }
            }
            if stick || lines.len() < 2000 {
                self.scroll_to_end();
            }
            cx.notify();
        }
        if ended {
            self.follow = None;
            cx.notify();
            return false;
        }
        true
    }

    fn render_lines(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (n, lg) = match &self.content {
            Content::Text { lines, longest, .. } => (lines.len(), *longest),
            _ => (0, 0),
        };
        let gutter = if self.binary { 0.0 } else { (n.max(1).to_string().len() as f32) * 7.3 + 14.0 };
        let binary = self.binary;
        uniform_list(
            "preview-lines",
            n,
            cx.processor(move |v, range: Range<usize>, _, _| {
                let Content::Text { lines, .. } = &v.content else { return vec![] };
                range
                    .filter_map(|i| lines.get(i).map(|l| (i, l.clone())))
                    .map(|(i, l)| {
                        div()
                            .flex()
                            .h(px(17.))
                            .items_center()
                            .whitespace_nowrap()
                            .when(!binary, |d| {
                                d.child(div().w(px(gutter)).flex_shrink_0().pr_3().flex().justify_end().text_color(theme::faint()).child((i + 1).to_string()))
                            })
                            .child(div().flex_shrink_0().pr_4().text_color(if binary { theme::muted() } else { theme::text() }).child(l))
                    })
                    .collect()
            }),
        )
        .track_scroll(self.scroll.clone())
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item(Some(lg))
        .flex_1()
        .px_2()
        .py_1()
        .font_family(theme::mono_font())
        .text_size(px(11.5))
    }
}

fn tool_button(id: &'static str, text: impl Into<SharedString>, active: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2()
        .py(px(3.))
        .corner_md()
        .text_xs()
        .cursor_pointer()
        .whitespace_nowrap()
        .when(active, |d| d.bg(theme::selected()).text_color(theme::text()))
        .when(!active, |d| d.text_color(theme::muted()).hover(|s| s.bg(theme::hover()).text_color(theme::text())))
        .child(text.into())
}

impl Render for PreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let center = |t: String| div().flex_1().flex().items_center().justify_center().p_6().text_sm().text_color(theme::faint()).child(t);
        let Some(t) = self.target.clone() else {
            return div()
                .size_full()
                .flex()
                .track_focus(&self.focus)
                .child(center("在「文件」页选中一个文件就会在这里预览\n双击文本文件也会打开预览".into()))
                .into_any_element();
        };
        let is_text = matches!(self.content, Content::Text { .. });
        let following = self.follow.is_some();
        let truncated = matches!(self.content, Content::Text { truncated: true, .. });
        let info = {
            let mut parts = vec![if t.is_dir { "文件夹".to_string() } else { fmt_bytes(t.size as f64) }];
            if !self.mime.is_empty() {
                parts.push(self.mime.clone());
            }
            if let Content::Text { lines, .. } = &self.content {
                if !self.binary {
                    parts.push(format!("{} 行", lines.len()));
                }
            }
            if following {
                parts.push("跟随中".into());
            } else if truncated {
                parts.push(match (self.part, self.binary) {
                    (Part::Head, false) => format!("只显示前 {}", fmt_bytes(TEXT_LIMIT as f64)),
                    (Part::Tail, false) => format!("只显示最后 {}", fmt_bytes(TEXT_LIMIT as f64)),
                    (Part::Head, true) => format!("只显示前 {}", fmt_bytes(HEX_BYTES as f64)),
                    (Part::Tail, true) => format!("只显示最后 {}", fmt_bytes(HEX_BYTES as f64)),
                });
            }
            parts.join(" · ")
        };
        let path = t.path.clone();
        let header = div()
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .border_b_1()
            .border_color(theme::border())
            .child(
                div().flex().items_center().gap_2()
                    .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_sm().text_color(theme::text()).child(t.name().to_string()))
                    .when(!t.is_dir, |d| {
                        let (p1, p2) = (path.clone(), path.clone());
                        d.child(tool_button("pv-edit", "编辑", false).on_click(cx.listener(move |_, _, _, cx| cx.emit(PreviewEvent::Edit(p1.clone())))))
                            .child(tool_button("pv-dl", "下载", false).on_click(cx.listener(move |_, _, _, cx| cx.emit(PreviewEvent::Download(p2.clone())))))
                    }),
            )
            .child(div().text_xs().text_color(theme::faint()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(info))
            .when(is_text || following, |d| {
                d.child(
                    div().flex().items_center().gap_1()
                        .child(tool_button("pv-head", "开头", !following && self.part == Part::Head).on_click(cx.listener(|v, _, _, cx| v.set_part(Part::Head, cx))))
                        .child(tool_button("pv-tail", "末尾", !following && self.part == Part::Tail).on_click(cx.listener(|v, _, _, cx| v.set_part(Part::Tail, cx))))
                        .when(!self.binary, |d| {
                            d.child(
                                tool_button("pv-follow", if following { "■ 停止跟随" } else { "跟随 (tail -f)" }, following)
                                    .when(following, |b| b.text_color(theme::accent()))
                                    .on_click(cx.listener(|v, _, _, cx| v.toggle_follow(cx))),
                            )
                        })
                        .child(div().flex_1())
                        .child(tool_button("pv-copy", "复制路径", false).on_click(cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.clone()));
                        }))),
                )
            });
        let body = match &self.content {
            Content::Empty => center(String::new()).into_any_element(),
            Content::Loading => center("正在读取…".into()).into_any_element(),
            Content::Dir => center("这是一个文件夹，双击进入".into()).into_any_element(),
            Content::TooLarge => center(format!("图片超过 {}，请下载后查看", fmt_bytes(IMAGE_LIMIT as f64))).into_any_element(),
            Content::Error(e) => center(e.clone()).text_color(theme::bad()).into_any_element(),
            Content::Image(p) => div()
                .flex_1()
                .min_h(px(0.))
                .p_3()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    img(p.clone())
                        .size_full()
                        .object_fit(ObjectFit::ScaleDown)
                        .with_loading(|| div().text_sm().text_color(theme::faint()).child("正在解码…").into_any_element())
                        .with_fallback(|| div().text_sm().text_color(theme::faint()).child("无法显示这张图片（格式不支持或文件损坏）").into_any_element()),
                )
                .into_any_element(),
            Content::Text { lines, .. } if lines.is_empty() => {
                center(if following { "等待新内容…".into() } else { "空文件".into() }).into_any_element()
            }
            Content::Text { .. } => div().flex_1().min_h(px(0.)).flex().flex_col().child(self.render_lines(cx)).into_any_element(),
        };
        div().size_full().flex().flex_col().track_focus(&self.focus).child(header).child(body).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_and_text() {
        let (mime, data) = split_output(b"MIME text/plain\n@@\nhello\nworld\n");
        assert_eq!((mime.as_str(), data), ("text/plain", &b"hello\nworld\n"[..]));
        assert_eq!(text_lines(data), vec![SharedString::from("hello"), "world".into()]);
        assert_eq!(text_lines(b""), vec![SharedString::from("")]);
        assert_eq!(clean_line("a\tbc\td"), "a   bc  d");
        assert_eq!(clean_line("\x1b[31mred\x1b[0m ok\r"), "red ok");
        assert_eq!(clean_line("x\x07y"), "x·y");
        assert_eq!(clean_line(&"a".repeat(5000)).chars().count(), LINE_MAX_CHARS + 1);
        assert!(looks_binary(b"\x7fELF\x02\x01\x00\x00"));
        assert!(!looks_binary("中文日志 ✓\n".as_bytes()));
        assert!(looks_binary(&[0xff; 100]));
    }

    #[test]
    fn hex() {
        let l = hex_lines(b"\x7fELF0123456789abcdefg", 0x100);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].as_ref(), "00000100  7f 45 4c 46 30 31 32 33  34 35 36 37 38 39 61 62  |.ELF0123456789ab|");
        assert!(l[1].starts_with("00000110  63 64 65 66 67 "));
        assert!(l[1].ends_with("|cdefg|"));
    }

    #[test]
    fn images() {
        assert!(is_image("a.PNG") && is_image("x.svg") && !is_image("a.txt") && !is_image("png"));
    }

    /// 在本机执行 read_cmd 生成的脚本
    #[test]
    fn script() {
        let dir = std::env::temp_dir().join(format!("lithium-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("it's a file.txt");
        std::fs::write(&f, "line1\nline2\nline3\n").unwrap();
        let run = |cmd: String| std::process::Command::new("/bin/sh").arg("-c").arg(cmd).output().unwrap();
        let p = f.to_str().unwrap();
        let out = run(read_cmd(p, false, 8));
        let (mime, data) = split_output(&out.stdout);
        assert!(mime.starts_with("text/"), "{mime}");
        assert_eq!(data, b"line1\nli");
        let out = run(read_cmd(p, true, 6));
        assert_eq!(split_output(&out.stdout).1, b"line3\n");
        let out = run(read_cmd(&format!("{p}.missing"), false, 8));
        assert!(!out.status.success());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// `lithium --selftest-preview 主机 路径`：读取、判断类型、跟随 3 秒
pub fn selftest(host: &str, path: &str) {
    let t = std::time::Instant::now();
    match remote::run_bytes(host, &read_cmd(path, false, TEXT_LIMIT)) {
        Ok(out) => {
            let (mime, data) = split_output(&out);
            let binary = looks_binary(data);
            let lines = if binary { hex_lines(&data[..data.len().min(HEX_BYTES)], 0) } else { text_lines(data) };
            println!("读取 {} 字节（{:?}）mime={mime} 二进制={binary} 行数={}", data.len(), t.elapsed(), lines.len());
            for l in lines.iter().take(3) {
                println!("  | {l}");
            }
        }
        Err(e) => println!("读取失败：{e}"),
    }
    if is_image(path) {
        let size = remote::run(host, &format!("stat -Lc %s -- {}", sh_quote(path))).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
        let tg = Target { host: host.into(), path: path.into(), size, mtime: 0, is_dir: false };
        let t = std::time::Instant::now();
        match fetch_image(&tg) {
            Ok(p) => println!("图片缓存到 {}（{} 字节，{:?}）", p.display(), std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0), t.elapsed()),
            Err(e) => println!("图片失败：{e}"),
        }
        return;
    }
    match Follower::start(host, path) {
        Ok(f) => {
            std::thread::sleep(Duration::from_secs(3));
            let data = f.take();
            println!("跟随 3 秒收到 {} 字节，最后一行：{:?}", data.len(), String::from_utf8_lossy(&data).lines().last().unwrap_or(""));
        }
        Err(e) => println!("跟随失败：{e}"),
    }
}
