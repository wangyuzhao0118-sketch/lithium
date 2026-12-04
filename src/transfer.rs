//! 传输队列：带进度、速度、剩余时间的上传 / 下载，可以取消和重试，最多同时进行 3 个。
//! 文件和文件夹都用 tar 流通过 SSH 复用连接传输（本机 tar ⇄ ssh ⇄ 服务器 tar），
//! 数据经过本进程转发，所以能准确统计进度；修改时间和权限会保留。
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gpui::{Context, EventEmitter, Task, Window, div, prelude::*, px};

use crate::remote::{self, fmt_bytes, sh_quote};
use crate::theme::{self, Shape};

const PARALLEL: usize = 3;
/// 不带 macOS 扩展属性，否则会多出 `._xxx` 文件，服务器上的 GNU tar 也会报警告
const TAR_FLAGS: [&str; 3] = ["--no-xattrs", "--no-mac-metadata", "--no-acls"];

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Upload,
    Download,
}

#[derive(Clone, PartialEq)]
pub enum State {
    Queued,
    Running,
    Done,
    Failed(String),
    Cancelled,
}

#[derive(Default)]
struct Shared {
    done: AtomicU64,
    /// 0 表示未知
    total: AtomicU64,
    cancel: AtomicBool,
    children: Mutex<Vec<Child>>,
    result: Mutex<Option<Result<Option<PathBuf>, String>>>,
}

pub struct Transfer {
    id: usize,
    kind: Kind,
    host: String,
    name: String,
    /// 上传：本地源文件；下载：本地目标文件夹
    local: PathBuf,
    /// 上传：远程目标文件夹；下载：远程源路径
    remote: String,
    state: State,
    shared: Arc<Shared>,
    started: Option<Instant>,
    elapsed: Duration,
    speed: f64,
    sample: (Instant, u64),
    saved_to: Option<PathBuf>,
}

/// 传输结束时发出，主界面据此刷新文件列表、显示提示
pub struct TransferDone {
    pub kind: Kind,
    pub host: String,
    pub remote_dir: String,
    pub name: String,
    pub result: Result<Option<PathBuf>, String>,
}

pub struct Transfers {
    items: Vec<Transfer>,
    next_id: usize,
    _pump: Task<()>,
}

impl EventEmitter<TransferDone> for Transfers {}

impl Transfers {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let pump = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                if this.update(cx, |t, cx| t.pump(cx)).is_err() {
                    break;
                }
            }
        });
        Self { items: vec![], next_id: 1, _pump: pump }
    }

    /// 正在进行和排队中的数量
    pub fn active(&self) -> usize {
        self.items.iter().filter(|t| matches!(t.state, State::Queued | State::Running)).count()
    }

    fn push(&mut self, kind: Kind, host: &str, name: String, local: PathBuf, remote: String, cx: &mut Context<Self>) {
        let id = self.next_id;
        self.next_id += 1;
        self.items.push(Transfer {
            id,
            kind,
            host: host.into(),
            name,
            local,
            remote,
            state: State::Queued,
            shared: Arc::default(),
            started: None,
            elapsed: Duration::ZERO,
            speed: 0.0,
            sample: (Instant::now(), 0),
            saved_to: None,
        });
        self.pump(cx);
    }

    pub fn upload(&mut self, host: &str, paths: Vec<PathBuf>, remote_dir: &str, cx: &mut Context<Self>) {
        for p in paths {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            self.push(Kind::Upload, host, name, p, remote_dir.into(), cx);
        }
    }

    pub fn download(&mut self, host: &str, remote_path: &str, dest_dir: PathBuf, cx: &mut Context<Self>) {
        let name = remote_path.trim_end_matches('/').rsplit('/').next().unwrap_or("download").to_string();
        self.push(Kind::Download, host, name, dest_dir, remote_path.into(), cx);
    }

    fn start(t: &mut Transfer) {
        t.state = State::Running;
        t.started = Some(Instant::now());
        t.sample = (Instant::now(), 0);
        t.speed = 0.0;
        let sh = t.shared.clone();
        let (kind, host, local, remote) = (t.kind, t.host.clone(), t.local.clone(), t.remote.clone());
        std::thread::spawn(move || {
            let res = match kind {
                Kind::Upload => run_upload(&host, &local, &remote, &sh).map(|_| None),
                Kind::Download => run_download(&host, &remote, &local, &sh).map(Some),
            };
            *sh.result.lock().unwrap() = Some(res);
        });
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        let mut events = vec![];
        for t in self.items.iter_mut().filter(|t| t.state == State::Running) {
            changed = true;
            let done = t.shared.done.load(Ordering::Relaxed);
            let dt = t.sample.0.elapsed().as_secs_f64();
            if dt >= 0.25 {
                let rate = done.saturating_sub(t.sample.1) as f64 / dt;
                t.speed = if t.speed == 0.0 { rate } else { t.speed * 0.7 + rate * 0.3 };
                t.sample = (Instant::now(), done);
            }
            let Some(res) = t.shared.result.lock().unwrap().take() else { continue };
            t.elapsed = t.started.map(|s| s.elapsed()).unwrap_or_default();
            t.state = match &res {
                Ok(_) => State::Done,
                Err(_) if t.shared.cancel.load(Ordering::SeqCst) => State::Cancelled,
                Err(e) => State::Failed(e.clone()),
            };
            if let Ok(Some(p)) = &res {
                t.saved_to = Some(p.clone());
            }
            let remote_dir = match t.kind {
                Kind::Upload => t.remote.clone(),
                Kind::Download => remote::parent(&t.remote),
            };
            if t.state != State::Cancelled {
                events.push(TransferDone { kind: t.kind, host: t.host.clone(), remote_dir, name: t.name.clone(), result: res });
            }
        }
        let running = self.items.iter().filter(|t| t.state == State::Running).count();
        for t in self.items.iter_mut().filter(|t| t.state == State::Queued).take(PARALLEL.saturating_sub(running)) {
            Self::start(t);
            changed = true;
        }
        for e in events {
            cx.emit(e);
        }
        if changed {
            cx.notify();
        }
    }

    fn cancel(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(t) = self.items.iter_mut().find(|t| t.id == id) else { return };
        match t.state {
            State::Queued => t.state = State::Cancelled,
            State::Running => {
                t.shared.cancel.store(true, Ordering::SeqCst);
                for c in t.shared.children.lock().unwrap().iter_mut() {
                    let _ = c.kill();
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn retry(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(t) = self.items.iter_mut().find(|t| t.id == id) {
            t.shared = Arc::default();
            t.state = State::Queued;
            t.saved_to = None;
        }
        self.pump(cx);
    }

    fn remove(&mut self, id: usize, cx: &mut Context<Self>) {
        self.items.retain(|t| t.id != id || matches!(t.state, State::Queued | State::Running));
        cx.notify();
    }

    fn clear_finished(&mut self, cx: &mut Context<Self>) {
        self.items.retain(|t| matches!(t.state, State::Queued | State::Running));
        cx.notify();
    }
}

// ==================================================================== 后台执行

fn round512(n: u64) -> u64 {
    n.div_ceil(512) * 512
}

/// tar 输出会补齐到 10240 字节（20 个块）的整数倍
fn round_record(n: u64) -> u64 {
    n.div_ceil(10240) * 10240
}

/// 估算 tar 流的大小：每项一个 512 字节的头，文件内容按 512 对齐，结尾 1024 字节，再按 10240 补齐
pub fn tar_estimate(path: &Path) -> u64 {
    fn walk(p: &Path) -> u64 {
        let Ok(m) = std::fs::symlink_metadata(p) else { return 0 };
        let mut n = 512;
        if m.is_file() {
            n += round512(m.len());
        } else if m.is_dir() {
            if let Ok(rd) = std::fs::read_dir(p) {
                n += rd.flatten().map(|e| walk(&e.path())).sum::<u64>();
            }
        }
        n
    }
    round_record(walk(path) + 1024)
}

fn drain(err: Option<ChildStderr>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut e) = err {
            let _ = e.read_to_string(&mut s);
        }
        s
    })
}

/// 在两个进程之间转发数据并计数
fn pump_bytes(from: &mut impl Read, to: &mut impl Write, sh: &Shared) -> std::io::Result<()> {
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if sh.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let n = from.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        to.write_all(&buf[..n])?;
        sh.done.fetch_add(n as u64, Ordering::Relaxed);
    }
}

fn ssh_cmd(host: &str, cmd: &str) -> Command {
    let mut c = Command::new("ssh");
    c.args(remote::mux_args()).args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8", host, "--", cmd]);
    c
}

fn local_tar() -> Command {
    let mut c = Command::new("tar");
    c.env("COPYFILE_DISABLE", "1");
    c
}

/// 远程目录的 shell 表达式（`~` 要交给远程 shell 展开）
fn remote_dir_expr(dir: &str) -> String {
    if dir == "~" { "\"$HOME\"".into() } else { sh_quote(dir) }
}

/// 等待两个进程结束，汇总错误信息
fn finish(sh: &Shared, errs: Vec<(&str, JoinHandle<String>)>, copy: std::io::Result<()>) -> Result<(), String> {
    let mut children = std::mem::take(&mut *sh.children.lock().unwrap());
    // 字节传完后 tar 或 ssh 还可能在收尾，这时取消也要能结束它们。
    let mut ok = true;
    while !children.is_empty() {
        let cancelled = sh.cancel.load(Ordering::SeqCst);
        children.retain_mut(|child| {
            if cancelled {
                let _ = child.kill();
            }
            match child.try_wait() {
                Ok(None) => true,
                Ok(Some(status)) => { ok &= status.success(); false }
                Err(_) => { ok = false; false }
            }
        });
        if !children.is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    if sh.cancel.load(Ordering::SeqCst) {
        return Err("已取消".into());
    }
    let msgs: Vec<String> = errs
        .into_iter()
        .map(|(who, h)| (who, h.join().unwrap_or_default()))
        .filter(|(_, m)| !m.trim().is_empty())
        .map(|(who, m)| format!("{who}：{}", m.trim().lines().last().unwrap_or("")))
        .collect();
    if ok && copy.is_ok() {
        Ok(())
    } else if !msgs.is_empty() {
        Err(msgs.join("；"))
    } else {
        Err(copy.err().map(|e| e.to_string()).unwrap_or_else(|| "传输失败".into()))
    }
}

fn run_upload(host: &str, src: &Path, remote_dir: &str, sh: &Shared) -> Result<(), String> {
    let parent = src.parent().ok_or("无效的路径")?;
    let name = src.file_name().ok_or("无效的路径")?;
    sh.total.store(tar_estimate(src), Ordering::Relaxed);
    if sh.cancel.load(Ordering::SeqCst) {
        return Err("已取消".into());
    }
    let mut tar = local_tar()
        .args(["-c", "-f", "-"])
        .args(TAR_FLAGS)
        .arg("-C")
        .arg(parent)
        .arg(Path::new(".").join(name))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法运行 tar：{e}"))?;
    let d = remote_dir_expr(remote_dir);
    let mut ssh = ssh_cmd(host, &format!("mkdir -p -- {d} && tar -x -f - --no-same-owner -C {d}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            let _ = tar.kill();
            let _ = tar.wait();
            format!("无法运行 ssh：{e}")
        })?;
    let (mut from, mut to) = (tar.stdout.take().unwrap(), ssh.stdin.take().unwrap());
    let errs = vec![("本机", drain(tar.stderr.take())), ("服务器", drain(ssh.stderr.take()))];
    sh.children.lock().unwrap().extend([tar, ssh]);
    let copy = pump_bytes(&mut from, &mut to, sh);
    drop(to);
    drop(from);
    finish(sh, errs, copy)
}

/// 原子地保存为 name、name (1)、name (2)…，并发下载也不会覆盖已有内容。
fn save_download(src: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    let mut dest = dir.join(name);
    let mut n = 1;
    loop {
        match renameat_with(CWD, src, CWD, &dest, RenameFlags::NOREPLACE) {
            Ok(()) => return Ok(dest),
            Err(rustix::io::Errno::EXIST | rustix::io::Errno::NOTEMPTY) => {
                dest = dir.join(format!("{name} ({n})"));
                n += 1;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn run_download(host: &str, src: &str, dest_dir: &Path, sh: &Shared) -> Result<PathBuf, String> {
    let src = src.trim_end_matches('/');
    let (parent, name) = (remote::parent(src), src.rsplit('/').next().unwrap_or("").to_string());
    remote::valid_name(&name)?;
    let item = sh_quote(&format!("./{name}"));
    let size_cmd = format!(
        "cd -- {} && find {item} -printf '%y %s\\n' | awk '{{ n += 512; if ($1 == \"f\") n += int(($2 + 511) / 512) * 512 }} END {{ print n + 1024 }}'",
        sh_quote(&parent)
    );
    if let Ok(out) = remote::run(host, &size_cmd) {
        sh.total.store(out.trim().parse().map(round_record).unwrap_or(0), Ordering::Relaxed);
    }
    if sh.cancel.load(Ordering::SeqCst) {
        return Err("已取消".into());
    }
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("无法写入 {}：{e}", dest_dir.display()))?;
    let tmp = tempfile::Builder::new().prefix(".lithium-").tempdir_in(dest_dir).map_err(|e| format!("无法创建临时目录：{e}"))?;
    let mut ssh = ssh_cmd(host, &format!("cd -- {} && tar -c -f - {item}", sh_quote(&parent)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法运行 ssh：{e}"))?;
    let mut tar = local_tar()
        .args(["-x", "-f", "-", "-C"])
        .arg(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            let _ = ssh.kill();
            let _ = ssh.wait();
            format!("无法运行 tar：{e}")
        })?;
    let (mut from, mut to) = (ssh.stdout.take().unwrap(), tar.stdin.take().unwrap());
    let errs = vec![("服务器", drain(ssh.stderr.take())), ("本机", drain(tar.stderr.take()))];
    sh.children.lock().unwrap().extend([ssh, tar]);
    let copy = pump_bytes(&mut from, &mut to, sh);
    drop(to);
    drop(from);
    finish(sh, errs, copy)?;
    save_download(&tmp.path().join(&name), dest_dir, &name).map_err(|e| format!("无法保存：{e}"))
}

// ==================================================================== 界面

fn fmt_eta(secs: f64) -> String {
    crate::player::fmt_time(secs.ceil())
}

fn small_button(id: (&'static str, usize), text: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2()
        .py(px(2.))
        .corner_md()
        .text_xs()
        .text_color(theme::muted())
        .cursor_pointer()
        .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
        .child(text)
}

impl Render for Transfers {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let el = self.render_list(cx);
        // 进度条在两次刷新之间平滑前进
        if crate::anim::frame_needed() {
            window.request_animation_frame();
        }
        el
    }
}

impl Transfers {
    fn render_list(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let active = self.active();
        let finished = self.items.len() - active;
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().px_4().py_2().flex().items_center().gap_2().border_b_1().border_color(theme::border())
                    .child(div().flex_1().text_xs().text_color(theme::muted()).child(if active > 0 {
                        format!("{active} 个进行中 / 排队（最多同时 {PARALLEL} 个）")
                    } else {
                        "没有进行中的传输".to_string()
                    }))
                    .when(finished > 0, |d| d.child(small_button(("clear", 0), "清除已结束").on_click(cx.listener(|t, _, _, cx| t.clear_finished(cx))))),
            )
            .child(
                div().id("transfers").flex_1().overflow_y_scroll().p_3().flex().flex_col().gap_2()
                    .when(self.items.is_empty(), |d| d.child(
                        div().p_4().text_xs().text_color(theme::faint())
                            .child("还没有传输任务。在「文件」页点「上传…」「下载」，或者直接把 Finder 里的文件拖进文件列表（拖到文件夹上就传进该文件夹）。"),
                    ))
                    .children(self.items.iter().rev().map(|t| {
                        let id = t.id;
                        let done = t.shared.done.load(Ordering::Relaxed);
                        let total = t.shared.total.load(Ordering::Relaxed);
                        let frac = match t.state {
                            State::Done => 1.0,
                            _ if total > 0 => (done as f32 / total as f32).min(0.99),
                            _ => 0.0,
                        };
                        let (arrow, color) = match t.kind {
                            Kind::Upload => ("↑", theme::accent()),
                            Kind::Download => ("↓", theme::ok()),
                        };
                        let route = match t.kind {
                            Kind::Upload => format!("→ {}:{}", t.host, t.remote),
                            Kind::Download => format!("{}:{} → {}", t.host, t.remote, t.local.display()),
                        };
                        let status = match &t.state {
                            State::Queued => "排队中".to_string(),
                            State::Running => {
                                let mut s = if total > 0 {
                                    format!("{} / {}", fmt_bytes(done as f64), fmt_bytes(total as f64))
                                } else {
                                    fmt_bytes(done as f64)
                                };
                                if t.speed > 1.0 {
                                    s += &format!(" · {}/s", fmt_bytes(t.speed));
                                    if total > done {
                                        s += &format!(" · 剩余 {}", fmt_eta((total - done) as f64 / t.speed));
                                    }
                                }
                                s
                            }
                            State::Done => {
                                let secs = t.elapsed.as_secs_f64().max(0.001);
                                format!("完成 · {} · 用时 {} · 平均 {}/s", fmt_bytes(done as f64), fmt_eta(secs), fmt_bytes(done as f64 / secs))
                            }
                            State::Failed(e) => format!("失败：{e}"),
                            State::Cancelled if t.kind == Kind::Upload && t.started.is_some() => "已取消（服务器上可能留下不完整的文件）".to_string(),
                            State::Cancelled => "已取消".to_string(),
                        };
                        let status_color = match t.state {
                            State::Failed(_) => theme::bad(),
                            State::Done => theme::ok(),
                            _ => theme::muted(),
                        };
                        let saved = t.saved_to.clone();
                        div()
                            .p_3()
                            .corner_lg()
                            .bg(theme::card())
                            .border_1()
                            .border_color(theme::border())
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div().flex().items_center().gap_2()
                                    .child(div().w(px(14.)).text_sm().text_color(color).child(arrow))
                                    .child(div().flex_1().min_w(px(0.)).text_sm().text_color(theme::text()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(t.name.clone()))
                                    .when(matches!(t.state, State::Queued | State::Running), |d| {
                                        d.child(small_button(("cancel", id), "取消").on_click(cx.listener(move |t, _, _, cx| t.cancel(id, cx))))
                                    })
                                    .when(matches!(t.state, State::Failed(_) | State::Cancelled), |d| {
                                        d.child(small_button(("retry", id), "重试").on_click(cx.listener(move |t, _, _, cx| t.retry(id, cx))))
                                    })
                                    .when_some(saved, |d, p| {
                                        d.child(small_button(("reveal", id), "在 Finder 中显示").on_click(cx.listener(move |_, _, _, cx| cx.reveal_path(&p))))
                                    })
                                    .when(!matches!(t.state, State::Queued | State::Running), |d| {
                                        d.child(small_button(("remove", id), "✕").on_click(cx.listener(move |t, _, _, cx| t.remove(id, cx))))
                                    }),
                            )
                            .child(div().font_family(theme::mono_font()).text_xs().text_color(theme::faint()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(route))
                            .when(matches!(t.state, State::Running | State::Done), |d| {
                                let frac = crate::anim::smooth(&format!("xfer{id}"), frac * 100.0) / 100.0;
                                d.child(if theme::tty() {
                                    theme::meter(frac, color)
                                } else {
                                    div().h(px(4.)).w_full().corner_full().bg(theme::track())
                                        .child(div().h_full().corner_full().bg(color).w(gpui::relative(frac)))
                                })
                            })
                            .child(div().text_xs().text_color(status_color).child(status))
                    })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_and_names() {
        let dir = std::env::temp_dir().join(format!("lithium-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.txt"), vec![0u8; 1000]).unwrap();
        // 目录 512 + 子目录 512 + 文件头 512 + 内容 1024 + 结尾 1024
        assert_eq!(tar_estimate(&dir), 10240);
        assert_eq!(round_record(10241), 20480);
        std::fs::write(dir.join("x"), "").unwrap();
        assert_eq!(save_download(&dir.join("sub/a.txt"), &dir, "x").unwrap(), dir.join("x (1)"));
        assert_eq!(save_download(&dir.join("sub"), &dir, "y").unwrap(), dir.join("y"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(remote_dir_expr("~"), "\"$HOME\"");
    }

    #[test]
    fn concurrent_downloads_preserve_every_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::os::unix::fs::symlink("missing", dir.join("same")).unwrap();
        std::thread::scope(|s| {
            for n in 0..8 {
                s.spawn(move || {
                    let src = dir.join(n.to_string());
                    std::fs::write(&src, [n]).unwrap();
                    save_download(&src, dir, "same").unwrap();
                });
            }
        });
        assert!(dir.join("same").is_symlink());
        let mut bytes: Vec<_> = (1..=8).map(|n| std::fs::read(dir.join(format!("same ({n})"))).unwrap()[0]).collect();
        bytes.sort_unstable();
        assert_eq!(bytes, (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn cancellation_while_waiting_for_process_exit() {
        let sh = Arc::new(Shared::default());
        sh.children.lock().unwrap().push(Command::new("/bin/sleep").arg("5").spawn().unwrap());
        let worker = sh.clone();
        let worker = std::thread::spawn(move || finish(&worker, vec![], Ok(())));
        let start = Instant::now();
        while !sh.children.lock().unwrap().is_empty() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        sh.cancel.store(true, Ordering::SeqCst);
        assert_eq!(worker.join().unwrap(), Err("已取消".into()));
        assert!(start.elapsed() < Duration::from_secs(4));
    }
}

/// `lithium --selftest-transfer 主机`：上传一个测试文件夹到服务器 /tmp，再下载回来逐字节比对，并测试取消
pub fn selftest(host: &str) {
    fn files(dir: &Path, base: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        let mut list: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
        list.sort();
        for p in list {
            let m = std::fs::symlink_metadata(&p).unwrap();
            let rel = p.strip_prefix(base).unwrap().to_path_buf();
            if m.is_dir() {
                files(&p, base, out);
            } else if m.file_type().is_symlink() {
                out.push((rel, std::fs::read_link(&p).unwrap().to_string_lossy().as_bytes().to_vec()));
            } else {
                out.push((rel, std::fs::read(&p).unwrap()));
            }
        }
    }
    let pid = std::process::id();
    let base = std::env::temp_dir().join(format!("lithium-xfer-{pid}"));
    let src = base.join("上传 测试");
    std::fs::create_dir_all(src.join("子目录/深一层")).unwrap();
    std::fs::write(src.join("说明.txt"), "你好，Lithium\n").unwrap();
    std::fs::write(src.join("空文件"), "").unwrap();
    let big: Vec<u8> = (0..30_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    std::fs::write(src.join("子目录/深一层/big.bin"), &big).unwrap();
    std::os::unix::fs::symlink("说明.txt", src.join("链接")).unwrap();
    let remote_dir = format!("/tmp/lithium-selftest-{pid}");

    let sh = Shared::default();
    let t = Instant::now();
    let up = run_upload(host, &src, &remote_dir, &sh);
    let secs = t.elapsed().as_secs_f64();
    let (done, total) = (sh.done.load(Ordering::Relaxed), sh.total.load(Ordering::Relaxed));
    println!("上传：{up:?} 用时 {secs:.2}s 传输 {done} 估算 {total}（误差 {:+}）速度 {}/s", total as i64 - done as i64, fmt_bytes(done as f64 / secs));

    let sh = Shared::default();
    let down_dir = base.join("下载");
    std::fs::create_dir_all(&down_dir).unwrap();
    let t = Instant::now();
    let down = run_download(host, &format!("{remote_dir}/上传 测试"), &down_dir, &sh);
    let secs = t.elapsed().as_secs_f64();
    let (done, total) = (sh.done.load(Ordering::Relaxed), sh.total.load(Ordering::Relaxed));
    println!("下载：{down:?} 用时 {secs:.2}s 传输 {done} 估算 {total}（误差 {:+}）", total as i64 - done as i64);
    if let Ok(dest) = &down {
        let (mut a, mut b) = (vec![], vec![]);
        files(&src, &src, &mut a);
        files(dest, dest, &mut b);
        println!("比对：{} 个文件，内容{}", a.len(), if a == b { "完全一致" } else { "不一致！" });
        let again = run_download(host, &format!("{remote_dir}/上传 测试"), &down_dir, &Shared::default());
        println!("重名下载：{:?}", again.map(|p| p.file_name().unwrap().to_string_lossy().into_owned()));
    }

    let sh = Arc::new(Shared::default());
    let (s2, h, src2, rd) = (sh.clone(), host.to_string(), src.join("子目录/深一层/big.bin"), format!("{remote_dir}/cancel"));
    let worker = std::thread::spawn(move || run_upload(&h, &src2, &rd, &s2));
    std::thread::sleep(Duration::from_millis(40));
    sh.cancel.store(true, Ordering::SeqCst);
    for c in sh.children.lock().unwrap().iter_mut() {
        let _ = c.kill();
    }
    println!("取消：{:?}，已传 {} / {} 字节", worker.join().unwrap(), sh.done.load(Ordering::Relaxed), sh.total.load(Ordering::Relaxed));
    let leftovers: Vec<_> = std::fs::read_dir(&down_dir).unwrap().flatten().map(|e| e.file_name()).collect();
    println!("下载目录内容：{leftovers:?}");

    let _ = remote::run(host, &format!("rm -rf -- {}", sh_quote(&remote_dir)));
    let _ = std::fs::remove_dir_all(&base);
}
