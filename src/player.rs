#![allow(unexpected_cfgs)] // objc 0.2 的宏会触发这个警告
//! 轻量视频播放器：用 macOS 自带的 AVPlayer 解码（硬件加速、带声音），
//! 通过 AVPlayerItemVideoOutput 取出每一帧，交给 gpui 的 surface 元素用 Metal 直接绘制。
use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::rc::Rc;
use std::time::{Duration, Instant};

use core_foundation::base::TCFType;
use core_video::pixel_buffer::{CVPixelBuffer, CVPixelBufferRef};
use gpui::{
    Bounds, Context, FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    PathPromptOptions, Pixels, Task, Window, canvas, div, prelude::*, px, surface,
};
use objc::runtime::{BOOL, NO, Object, YES};
use objc::{class, msg_send, sel, sel_impl};

use crate::theme::{self, Shape};

type Id = *mut Object;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMTimeGetSeconds(time: CMTime) -> f64;
    fn CMTimeMakeWithSeconds(seconds: f64, preferred_timescale: i32) -> CMTime;
}

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    fn CACurrentMediaTime() -> f64;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: Id;
    static kCVPixelBufferMetalCompatibilityKey: Id;
    static kCVPixelBufferIOSurfacePropertiesKey: Id;
}

/// gpui 的 surface 只接受这种像素格式（'420f'）
const PIXEL_FORMAT_420F: u32 = 0x3432_3066;

fn seconds(t: CMTime) -> Option<f64> {
    let s = unsafe { CMTimeGetSeconds(t) };
    (s.is_finite() && s >= 0.0).then_some(s)
}

unsafe fn nsstring(s: &str) -> Id {
    let c = CString::new(s.replace('\0', "")).unwrap_or_default();
    unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
}

/// 对 AVPlayer 的最小封装；只在主线程使用
struct Native {
    player: Id,
    item: Id,
    output: Id,
}

impl Native {
    fn open(url: &str, is_file: bool) -> Option<Native> {
        unsafe {
            let pool: Id = msg_send![class!(NSAutoreleasePool), new];
            let s = nsstring(url);
            let nsurl: Id =
                if is_file { msg_send![class!(NSURL), fileURLWithPath: s] } else { msg_send![class!(NSURL), URLWithString: s] };
            let result = if nsurl.is_null() {
                None
            } else {
                let item: Id = msg_send![class!(AVPlayerItem), playerItemWithURL: nsurl];
                let _: Id = msg_send![item, retain];
                let fmt: Id = msg_send![class!(NSNumber), numberWithUnsignedInt: PIXEL_FORMAT_420F];
                let yes: Id = msg_send![class!(NSNumber), numberWithBool: YES];
                let empty: Id = msg_send![class!(NSDictionary), dictionary];
                let keys = [kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferIOSurfacePropertiesKey];
                let vals = [fmt, yes, empty];
                let attrs: Id = msg_send![class!(NSDictionary), dictionaryWithObjects: vals.as_ptr() forKeys: keys.as_ptr() count: 3usize];
                let output: Id = msg_send![class!(AVPlayerItemVideoOutput), alloc];
                let output: Id = msg_send![output, initWithPixelBufferAttributes: attrs];
                let _: () = msg_send![item, addOutput: output];
                let player: Id = msg_send![class!(AVPlayer), playerWithPlayerItem: item];
                let _: Id = msg_send![player, retain];
                Some(Native { player, item, output })
            };
            let _: () = msg_send![pool, drain];
            result
        }
    }

    fn play(&self, rate: f32) {
        unsafe {
            let _: () = msg_send![self.player, play];
            let _: () = msg_send![self.player, setRate: rate];
        }
    }

    fn pause(&self) {
        unsafe {
            let _: () = msg_send![self.player, pause];
        }
    }

    fn set_muted(&self, muted: bool) {
        unsafe {
            let _: () = msg_send![self.player, setMuted: if muted { YES } else { NO }];
        }
    }

    /// 精确跳转。默认的 seekToTime 只会落在关键帧上，关键帧间隔长的视频会跳回很远
    fn seek(&self, secs: f64) {
        unsafe {
            let t = CMTimeMakeWithSeconds(secs.max(0.0), 600);
            let zero = CMTime { value: 0, timescale: 1, flags: 1, epoch: 0 };
            let _: () = msg_send![self.player, seekToTime: t toleranceBefore: zero toleranceAfter: zero];
        }
    }

    fn current(&self) -> f64 {
        unsafe {
            let t: CMTime = msg_send![self.player, currentTime];
            seconds(t).unwrap_or(0.0)
        }
    }

    fn duration(&self) -> Option<f64> {
        unsafe {
            let t: CMTime = msg_send![self.item, duration];
            seconds(t).filter(|d| *d > 0.0)
        }
    }

    /// 0 未就绪, 1 可播放, 2 失败
    fn status(&self) -> isize {
        unsafe { msg_send![self.item, status] }
    }

    fn error(&self) -> Option<String> {
        unsafe {
            let err: Id = msg_send![self.item, error];
            if err.is_null() {
                return None;
            }
            let desc: Id = msg_send![err, localizedDescription];
            let p: *const c_char = msg_send![desc, UTF8String];
            (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
        }
    }

    fn buffering(&self) -> bool {
        unsafe {
            // AVPlayerTimeControlStatusWaitingToPlayAtSpecifiedRate = 1
            let s: isize = msg_send![self.player, timeControlStatus];
            s == 1
        }
    }

    /// 取当前时刻应显示的新帧
    fn frame(&self) -> Option<CVPixelBuffer> {
        unsafe {
            let host = CACurrentMediaTime();
            let it: CMTime = msg_send![self.output, itemTimeForHostTime: host];
            let has: BOOL = msg_send![self.output, hasNewPixelBufferForItemTime: it];
            if has == NO {
                return None;
            }
            let pb: *mut c_void =
                msg_send![self.output, copyPixelBufferForItemTime: it itemTimeForDisplay: std::ptr::null_mut::<CMTime>()];
            if pb.is_null() {
                return None;
            }
            let buf = CVPixelBuffer::wrap_under_create_rule(pb as CVPixelBufferRef);
            (buf.get_pixel_format() == PIXEL_FORMAT_420F).then_some(buf)
        }
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![self.player, pause];
            let _: () = msg_send![self.player, replaceCurrentItemWithPlayerItem: std::ptr::null_mut::<Object>()];
            let _: () = msg_send![self.item, removeOutput: self.output];
            let _: () = msg_send![self.output, release];
            let _: () = msg_send![self.item, release];
            let _: () = msg_send![self.player, release];
        }
    }
}

// ==================================================================== 界面

pub struct VideoView {
    native: Option<Native>,
    title: String,
    source: String,
    audio_only: bool,
    frame: Option<CVPixelBuffer>,
    playing: bool,
    speed: f32,
    muted: bool,
    pos: f64,
    dur: Option<f64>,
    buffering: bool,
    error: Option<String>,
    seek_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    dragging: bool,
    focus: FocusHandle,
    last_ui: Instant,
    _ticker: Option<Task<()>>,
}

const SPEEDS: [f32; 4] = [1.0, 1.25, 1.5, 2.0];

pub fn fmt_time(s: f64) -> String {
    let s = s.max(0.0) as u64;
    let (h, m, s) = (s / 3600, s % 3600 / 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") }
}

impl VideoView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            native: None,
            title: String::new(),
            source: String::new(),
            audio_only: false,
            frame: None,
            playing: false,
            speed: 1.0,
            muted: false,
            pos: 0.0,
            dur: None,
            buffering: false,
            error: None,
            seek_bounds: Rc::default(),
            dragging: false,
            focus: cx.focus_handle(),
            last_ui: Instant::now(),
            _ticker: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.native.is_some()
    }

    /// 打开并开始播放。`url` 为 http 地址或本地文件路径
    pub fn open(&mut self, url: &str, is_file: bool, title: String, source: String, audio_only: bool, cx: &mut Context<Self>) {
        self.close(cx);
        let Some(native) = Native::open(url, is_file) else {
            self.error = Some("无法打开该地址".into());
            cx.notify();
            return;
        };
        native.set_muted(self.muted);
        native.play(self.speed);
        self.native = Some(native);
        self.title = title;
        self.source = source;
        self.audio_only = audio_only;
        self.playing = true;
        self.error = None;
        self._ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(15)).await;
                let alive = this.update(cx, |v, cx| v.poll(cx)).unwrap_or(false);
                if !alive {
                    break;
                }
            }
        }));
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.native = None;
        self._ticker = None;
        self.frame = None;
        self.playing = false;
        self.pos = 0.0;
        self.dur = None;
        self.error = None;
        cx.notify();
    }

    pub fn open_local(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("播放".into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            this.update(cx, |v, cx| {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let audio = crate::media::mime_for(&name).is_some_and(|m| m.starts_with("audio/"));
                v.open(&p.to_string_lossy(), true, name, p.display().to_string(), audio, cx);
            })
            .ok();
        })
        .detach();
    }

    /// 定时调用：取新帧、刷新进度。返回 false 表示播放器已关闭
    fn poll(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(n) = &self.native else { return false };
        let mut dirty = false;
        if let Some(f) = n.frame() {
            self.frame = Some(f);
            dirty = true;
        }
        if self.last_ui.elapsed() > Duration::from_millis(250) {
            self.last_ui = Instant::now();
            self.pos = n.current();
            self.dur = n.duration();
            self.buffering = self.playing && n.buffering();
            if n.status() == 2 {
                self.error = Some(n.error().unwrap_or_else(|| "无法播放".into()));
                self.playing = false;
            }
            // 播放到结尾 AVPlayer 会自动暂停
            if self.playing && self.dur.is_some_and(|d| self.pos >= d - 0.05) && !n.buffering() {
                self.playing = false;
            }
            dirty = true;
        }
        if dirty {
            cx.notify();
        }
        true
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        let Some(n) = &self.native else { return };
        if self.playing {
            n.pause();
            self.playing = false;
        } else {
            if self.dur.is_some_and(|d| self.pos >= d - 0.5) {
                n.seek(0.0);
            }
            n.play(self.speed);
            self.playing = true;
        }
        cx.notify();
    }

    fn seek_to(&mut self, secs: f64, cx: &mut Context<Self>) {
        let Some(n) = &self.native else { return };
        // 正好跳到结尾时 AVPlayer 会卡住，留 0.1 秒
        let secs = match self.dur {
            Some(d) => secs.clamp(0.0, (d - 0.1).max(0.0)),
            None => secs.max(0.0),
        };
        n.seek(secs);
        self.pos = secs;
        cx.notify();
    }

    fn skip(&mut self, delta: f64, cx: &mut Context<Self>) {
        let p = self.native.as_ref().map(|n| n.current()).unwrap_or(self.pos);
        self.seek_to(p + delta, cx);
    }

    fn seek_at(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let (Some(b), Some(d)) = (self.seek_bounds.get(), self.dur) else { return };
        let frac = ((x - b.left()) / b.size.width).clamp(0.0, 1.0) as f64;
        self.seek_to(frac * d, cx);
    }

    fn cycle_speed(&mut self, cx: &mut Context<Self>) {
        let i = SPEEDS.iter().position(|s| *s == self.speed).unwrap_or(0);
        self.speed = SPEEDS[(i + 1) % SPEEDS.len()];
        if let (Some(n), true) = (&self.native, self.playing) {
            n.play(self.speed);
        }
        cx.notify();
    }

    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        self.muted = !self.muted;
        if let Some(n) = &self.native {
            n.set_muted(self.muted);
        }
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match ev.keystroke.key.as_str() {
            "space" => self.toggle(cx),
            "left" => self.skip(-5.0, cx),
            "right" => self.skip(5.0, cx),
            "m" => self.toggle_mute(cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Focusable for VideoView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

fn ctl(id: &'static str, text: impl Into<gpui::SharedString>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(26.))
        .min_w(px(28.))
        .px_2()
        .flex()
        .items_center()
        .justify_center()
        .corner_md()
        .text_xs()
        .text_color(theme::muted())
        .cursor_pointer()
        .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
        .child(text.into())
}

impl Render for VideoView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .id("video")
            .track_focus(&self.focus)
            .key_context("VideoView")
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col();

        if self.native.is_none() {
            return root
                .items_center()
                .justify_center()
                .gap_3()
                .px_8()
                .child(div().text_3xl().text_color(theme::faint()).child("▶"))
                .child(div().text_sm().text_color(theme::muted()).child("在「文件」里双击视频或音频即可在这里播放"))
                .child(ctl("open-local", "打开本地文件…").border_1().border_color(theme::border()).on_click(cx.listener(|v, _, _, cx| v.open_local(cx))))
                .child(
                    div().max_w(px(360.)).text_xs().text_color(theme::faint()).text_center()
                        .child("使用 macOS 自带解码器：支持 mp4 / mov / m4v / mp3 / m4a / wav / flac 等。服务器上的文件边读边播，不需要先下载。"),
                )
                .when_some(self.error.clone(), |d, e| d.child(div().text_xs().text_color(theme::bad()).child(e)))
                .into_any_element();
        }

        let progress = match self.dur {
            Some(d) if d > 0.0 => (self.pos / d).clamp(0.0, 1.0) as f32,
            _ => 0.0,
        };
        let bounds_cell = self.seek_bounds.clone();
        let status = if let Some(e) = &self.error {
            Some(e.clone())
        } else if self.frame.is_none() && !self.audio_only {
            Some("正在缓冲…".to_string())
        } else if self.buffering {
            Some("缓冲中…".to_string())
        } else {
            None
        };

        root.child(
            // 画面
            div()
                .id("video-screen")
                .flex_1()
                .min_h(px(0.))
                .relative()
                .bg(gpui::black())
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(|v, ev: &gpui::ClickEvent, window, cx| {
                    window.focus(&v.focus);
                    if ev.click_count() == 1 {
                        v.toggle(cx);
                    }
                }))
                .when(self.audio_only, |d| d.child(div().text_3xl().text_color(theme::faint()).child("♪")))
                .when_some(self.frame.clone().filter(|_| !self.audio_only), |d, f| d.child(surface(f).size_full()))
                .when_some(status, |d, s| {
                    d.child(
                        div().absolute().bottom_3().left_0().right_0().flex().justify_center().child(
                            div().px_3().py_1().corner_md().bg(gpui::black().opacity(0.6)).text_xs()
                                .text_color(if self.error.is_some() { theme::bad() } else { theme::muted() })
                                .child(s),
                        ),
                    )
                }),
        )
        .child(
            div().px_3().pt_2().flex().flex_col().gap_0p5()
                .child(div().text_sm().text_color(theme::text()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(self.title.clone()))
                .child(div().text_xs().text_color(theme::faint()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(self.source.clone())),
        )
        .child(
            // 进度条：点击或拖动跳转
            div()
                .id("seek")
                .mx_3()
                .h(px(16.))
                .flex()
                .items_center()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, window, cx| {
                    window.focus(&v.focus);
                    v.dragging = true;
                    v.seek_at(ev.position.x, cx);
                }))
                .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                    if v.dragging {
                        if ev.pressed_button == Some(MouseButton::Left) {
                            v.seek_at(ev.position.x, cx);
                        } else {
                            v.dragging = false;
                        }
                    }
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(|v, _, _, _| v.dragging = false))
                .on_mouse_up_out(MouseButton::Left, cx.listener(|v, _, _, _| v.dragging = false))
                .child(
                    div().relative().w_full().h(px(4.)).corner_full().bg(theme::track())
                        .child(canvas(move |b, _, _| bounds_cell.set(Some(b)), |_, _, _, _| {}).absolute().inset_0())
                        .child(div().h_full().corner_full().bg(theme::accent()).w(gpui::relative(progress))),
                ),
        )
        .child(
            div().px_2().pb_2().flex().items_center().gap_0p5()
                .child(ctl("v-back", "« 10").on_click(cx.listener(|v, _, _, cx| v.skip(-10.0, cx))))
                .child(ctl("v-play", if self.playing { "❚❚" } else { "▶" }).text_sm().on_click(cx.listener(|v, _, _, cx| v.toggle(cx))))
                .child(ctl("v-fwd", "10 »").on_click(cx.listener(|v, _, _, cx| v.skip(10.0, cx))))
                .child(div().pl_1().font_family(theme::mono_font()).text_xs().text_color(theme::muted()).whitespace_nowrap()
                    .child(format!("{} / {}", fmt_time(self.pos), self.dur.map(fmt_time).unwrap_or_else(|| "--:--".into()))))
                .child(div().flex_1())
                .child(ctl("v-speed", format!("{}×", self.speed)).on_click(cx.listener(|v, _, _, cx| v.cycle_speed(cx))))
                .child(ctl("v-mute", if self.muted { "静音" } else { "声音" }).when(self.muted, |d| d.text_color(theme::warn()))
                    .on_click(cx.listener(|v, _, _, cx| v.toggle_mute(cx))))
                .child(ctl("v-local", "本地…").on_click(cx.listener(|v, _, _, cx| v.open_local(cx))))
                .child(ctl("v-close", "✕").on_click(cx.listener(|v, _, _, cx| v.close(cx)))),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn times() {
        assert_eq!(super::fmt_time(5.4), "00:05");
        assert_eq!(super::fmt_time(3725.0), "1:02:05");
    }
}

/// `lithium --selftest-player 主机 路径`：不开窗口，播放几秒并打印解码结果
pub fn selftest(url: &str, is_file: bool) {
    use core_foundation::runloop::{CFRunLoop, kCFRunLoopDefaultMode};
    let Some(n) = Native::open(url, is_file) else {
        println!("无法打开 {url}");
        return;
    };
    n.set_muted(true);
    n.play(1.0);
    let start = Instant::now();
    let mut frames = 0;
    let mut last: Option<(usize, usize, u32)> = None;
    let mut seeked = false;
    while start.elapsed() < Duration::from_secs(8) {
        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, Duration::from_millis(15), false);
        if let Some(f) = n.frame() {
            frames += 1;
            last = Some((f.get_width(), f.get_height(), f.get_pixel_format()));
        }
        if std::env::var("LITHIUM_DEBUG").is_ok() && frames % 30 == 0 {
            let rate: f32 = unsafe { msg_send![n.player, rate] };
            let tcs: isize = unsafe { msg_send![n.player, timeControlStatus] };
            println!("  t={:.1} pos={:.2} rate={rate} tcs={tcs} frames={frames}", start.elapsed().as_secs_f32(), n.current());
        }
        if !seeked && start.elapsed() > Duration::from_secs(4) {
            let target = n.duration().unwrap_or(8.0) * 0.75;
            n.seek(target);
            seeked = true;
            println!("4s: pos={:.2} frames={frames} → seek {target:.1}s", n.current());
        }
        if n.status() == 2 {
            println!("失败：{:?}", n.error());
            return;
        }
    }
    println!(
        "status={} duration={:?} pos={:.2} frames={frames} last={:?} buffering={}",
        n.status(),
        n.duration(),
        n.current(),
        last,
        n.buffering()
    );
}
