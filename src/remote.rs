//! 通过系统 ssh / scp 与服务器交互。
//! 所有连接共用 ControlMaster 复用通道：右侧终端登录一次后，后台命令直接复用，无需再次认证。
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

pub fn mux_args() -> Vec<String> {
    mux_args_in(control_dir())
}

fn mux_args_in(dir: Option<&Path>) -> Vec<String> {
    let mut v: Vec<String> = match dir {
        // 路径里可能有空格，加引号（ssh 解析 -o 的值时会去掉）
        Some(dir) => vec![
            "-o".into(), "ControlMaster=auto".into(),
            "-o".into(), format!("ControlPath=\"{}/%C\"", dir.display()),
            "-o".into(), "ControlPersist=10m".into(),
        ],
        None => vec!["-o".into(), "ControlMaster=no".into(), "-o".into(), "ControlPath=none".into()],
    };
    v.extend(["-o".into(), "ServerAliveInterval=30".into()]);
    v
}

/// 连接复用的 socket 放在只有自己能访问的目录里（`~/.ssh/lithium`，权限 700），不放 /tmp：
/// /tmp 谁都能写，socket 的文件名又能推算出来，同一台 Mac 上的其他账户可以抢先放一个假的。
/// 用户目录的路径太长（socket 路径有长度上限）时退到 `/tmp/lithium-用户ID`，同样要求只有自己能访问；
/// 两个都不行就不复用连接。
pub fn control_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let uid = getuid();
        let home = dirs::home_dir().map(|h| h.join(".ssh").join("lithium"));
        let tmp = Some(PathBuf::from(format!("/tmp/lithium-{uid}")));
        let dir = [home, tmp].into_iter().flatten().find(|d| fits_socket(d) && private_dir(d, uid));
        if dir.is_none() {
            eprintln!("没有只属于自己的目录可以存放连接复用的 socket，不复用连接");
        }
        dir
    })
    .as_deref()
}

unsafe extern "C" {
    safe fn getuid() -> u32;
}

/// 这个目录放得下复用 socket 吗：`%C` 展开后是 40 位十六进制；ssh 建 socket 时先用
/// 「路径.16 位随机字符」的临时名再改名；macOS 上 socket 路径最多 103 字节
fn fits_socket(dir: &Path) -> bool {
    dir.as_os_str().len() + "/".len() + 40 + ".".len() + 16 <= 103
}

/// 建好目录并确认只有自己能访问：是真目录（不是符号链接）、属于当前用户、别人没有任何权限
fn private_dir(dir: &Path, uid: u32) -> bool {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() && m.uid() == uid => {
            m.mode() & 0o077 == 0 || std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).is_ok()
        }
        _ => false,
    }
}

/// 本机有没有这台服务器的复用连接（`ssh -O check` 只连本机的 socket，不发网络请求）
pub fn master_running(host: &str) -> bool {
    Command::new("ssh")
        .args(mux_args())
        .args(["-o", "BatchMode=yes", "-O", "check", host])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// ssh 的报错是不是要用户自己登录才能解决：输密码、确认主机指纹、输验证码……
pub fn needs_login(err: &str) -> bool {
    ["Permission denied", "Host key", "passphrase", "verification", "authentication"].iter().any(|k| err.contains(k))
}

/// 网络原因连不上时，第几次失败后隔多久再试：4、8、16、32 秒，之后每 60 秒一次
pub fn retry_delay(fails: u32) -> Duration {
    Duration::from_secs((2u64 << fails.clamp(1, 5)).min(60))
}

/// 单引号转义，用于拼接远程 shell 命令
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// 每条远程命令前面都会加上这一段：输出固定用英文（方便解析），并定义 `__limit 秒数 命令…`：
/// 超时就结束命令。服务器上有卡死的 NFS 挂载、显卡驱动出问题时，df、nvidia-smi 会一直不返回。
/// 先试一下服务器上的 timeout 认哪种参数：GNU 的带 -k（发 TERM 后 2 秒还没退出就强杀）；
/// 不认 -k 的 BusyBox 只限时；没有 timeout，或是参数完全不同的老版 BusyBox，就直接执行。
pub const PRELUDE: &str = "LC_ALL=C; export LC_ALL; \
if timeout -k 2 1 true >/dev/null 2>&1; then __limit() { timeout -k 2 \"$@\"; }; \
elif timeout 1 true >/dev/null 2>&1; then __limit() { timeout \"$@\"; }; \
else __limit() { shift; \"$@\"; }; fi; ";

/// 在远程执行一条 shell 命令（阻塞，在后台线程调用）
pub fn run(host: &str, cmd: &str) -> Result<String, String> {
    run_within(host, cmd, None)
}

/// 和 `run` 一样，但最多等 `limit`：超时就结束本地的 ssh 进程并返回错误，调用方不会一直等下去
pub fn run_within(host: &str, cmd: &str, limit: Option<Duration>) -> Result<String, String> {
    run_bytes_within(host, cmd, limit).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// 和 `run` 一样，但返回原始字节（预览二进制文件、图片时用）
pub fn run_bytes(host: &str, cmd: &str) -> Result<Vec<u8>, String> {
    run_bytes_within(host, cmd, None)
}

fn run_bytes_within(host: &str, cmd: &str, limit: Option<Duration>) -> Result<Vec<u8>, String> {
    let mut ssh = Command::new("ssh");
    ssh.args(mux_args())
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8", host, "--"])
        .arg(format!("{PRELUDE}{cmd}"))
        .stdin(Stdio::null());
    let out = output_within(ssh, limit)?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { format!("命令失败（退出码 {:?}）", out.status.code()) } else { err })
    }
}

/// 运行命令并收集输出，和 `Command::output` 一样；`limit` 为 Some 时，超时就结束进程并返回错误
pub fn output_within(mut cmd: Command, limit: Option<Duration>) -> Result<Output, String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let Some(limit) = limit else {
        return cmd.output().map_err(|e| format!("无法运行 {program}：{e}"));
    };
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法运行 {program}：{e}"))?;
    // stdout、stderr 各用一个线程读到结束，输出多时也不会互相堵住
    fn drain<R: Read + Send + 'static>(r: Option<R>) -> mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            let _ = tx.send(buf);
        });
        rx
    }
    let (out_rx, err_rx) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let deadline = Instant::now() + limit;
    let timed_out = || format!("服务器 {} 秒内没有响应", limit.as_secs());
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                // 结束本地 ssh 就够了：复用连接的主进程会随之关掉这条会话，读线程拿到 EOF 后自己退出
                let _ = child.kill();
                let _ = child.wait();
                return Err(timed_out());
            }
            Err(e) => return Err(format!("等待 {program} 失败：{e}")),
        }
    };
    // 进程结束时输出可能还没读完（复用连接时由主进程往管道里写），读完为止，但不超过总时限
    let left = || deadline.saturating_duration_since(Instant::now());
    let stdout = out_rx.recv_timeout(left()).map_err(|_| timed_out())?;
    let stderr = err_rx.recv_timeout(left()).map_err(|_| timed_out())?;
    Ok(Output { status, stdout, stderr })
}

/// 没有 root、也不能免密 sudo 时的提示
pub const NEED_SUDO: &str = "需要 root 或免密 sudo 权限";

/// 以 root 或免密 sudo 执行
pub fn run_privileged(host: &str, cmd: &str) -> Result<String, String> {
    run(host, &privileged_cmd(cmd))
}

/// 新终端标签里要执行的远程命令（`ssh -t 主机 -- 这条`）：执行完留在登录 shell 里，和亲手敲的一样。
/// 按 Ctrl+C 结束命令（如 `docker logs -f`）时，外层 shell 不会跟着退出（trap）
pub fn tab_command(cmd: &str) -> String {
    format!("trap : INT; {cmd}; exec \"${{SHELL:-/bin/sh}}\" -l")
}

/// 先单独检查能不能免密 sudo，再执行命令。这样命令本身失败时（比如服务配置有错、重启失败）
/// 返回的是它自己的报错，而不是一律提示没有权限
pub fn privileged_cmd(cmd: &str) -> String {
    let q = sh_quote(cmd);
    format!(
        "if [ \"$(id -u)\" = 0 ]; then sh -c {q}; \
elif sudo -n true 2>/dev/null; then sudo -n sh -c {q}; \
else echo '{NEED_SUDO}' >&2; exit 1; fi"
    )
}

// ------------------------------------------------------------------ ~/.ssh/config

pub fn load_hosts() -> Vec<String> {
    let Some(home) = dirs::home_dir() else { return vec![] };
    let mut hosts = Vec::new();
    parse_config(&home.join(".ssh/config"), &home, &mut hosts, 0);
    hosts.dedup();
    hosts
}

fn parse_config(path: &Path, home: &Path, out: &mut Vec<String>, depth: u8) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    for line in text.lines() {
        let line = line.trim();
        let mut it = line.splitn(2, |c: char| c.is_whitespace() || c == '=');
        let (Some(key), Some(rest)) = (it.next(), it.next()) else { continue };
        match key.to_ascii_lowercase().as_str() {
            "host" => {
                for h in rest.split_whitespace() {
                    if !h.contains(['*', '?', '!']) && !out.iter().any(|x| x == h) {
                        out.push(h.to_string());
                    }
                }
            }
            "include" if depth < 3 => {
                for inc in rest.split_whitespace() {
                    if inc.contains('*') {
                        continue;
                    }
                    let p = if let Some(s) = inc.strip_prefix("~/") {
                        home.join(s)
                    } else if inc.starts_with('/') {
                        PathBuf::from(inc)
                    } else {
                        home.join(".ssh").join(inc)
                    };
                    parse_config(&p, home, out, depth + 1);
                }
            }
            _ => {}
        }
    }
}

// ------------------------------------------------------------------ 系统状态

// df、nvidia-smi 用 `__limit`（见 PRELUDE）限时：卡死的网络挂载、出问题的显卡驱动会让它们一直不返回
const DF_ALL: &str = "__limit 5 df -P -B1 -x tmpfs -x devtmpfs -x squashfs -x overlay -x efivarfs 2>/dev/null";

pub const STATS_CMD: &str = "head -1 /proc/stat; echo @@; cat /proc/meminfo; echo @@; cat /proc/loadavg; echo @@; \
cat /proc/uptime; echo @@; __limit 5 df -P -B1 -x tmpfs -x devtmpfs -x squashfs -x overlay -x efivarfs 2>/dev/null; echo @@; \
cat /proc/net/dev; echo @@; hostname; uname -sr; nproc; echo @@; \
command -v nvidia-smi >/dev/null 2>&1 && __limit 10 nvidia-smi --query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,power.limit,fan.speed,uuid \
--format=csv,noheader,nounits 2>/dev/null; echo @@; \
command -v nvidia-smi >/dev/null 2>&1 && __limit 10 nvidia-smi --query-compute-apps=gpu_uuid,pid,used_memory,process_name --format=csv,noheader,nounits 2>/dev/null; true";

#[derive(Clone, Default)]
pub struct Disk {
    pub mount: String,
    pub total: u64,
    pub used: u64,
}

/// 一张 NVIDIA 显卡；读不到的值（N/A、Not Supported）为 None
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Gpu {
    pub index: u32,
    pub name: String,
    pub util: Option<f32>,
    pub mem_used: Option<u64>,
    pub mem_total: Option<u64>,
    pub temp: Option<f32>,
    pub power: Option<f32>,
    pub power_limit: Option<f32>,
    pub fan: Option<f32>,
    pub uuid: String,
}

/// 占用显卡的进程
#[derive(Clone, Default, Debug, PartialEq)]
pub struct GpuProc {
    pub uuid: String,
    pub pid: u32,
    pub mem: u64,
    pub name: String,
}

fn num(s: &str) -> Option<f32> {
    s.trim().parse().ok()
}

/// 解析 nvidia-smi --query-gpu 的 csv（显存单位 MiB）
pub fn parse_gpus(s: &str) -> Vec<Gpu> {
    s.lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split(", ").collect();
            if p.len() < 10 {
                return None;
            }
            let mib = |x: &str| x.trim().parse::<u64>().ok().map(|v| v * 1024 * 1024);
            Some(Gpu {
                index: p[0].trim().parse().ok()?,
                name: p[1].trim().to_string(),
                util: num(p[2]),
                mem_used: mib(p[3]),
                mem_total: mib(p[4]),
                temp: num(p[5]),
                power: num(p[6]),
                power_limit: num(p[7]),
                fan: num(p[8]),
                uuid: p[9].trim().to_string(),
            })
        })
        .collect()
}

pub fn parse_gpu_procs(s: &str) -> Vec<GpuProc> {
    s.lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.splitn(4, ',').collect();
            if p.len() < 4 {
                return None;
            }
            let name = p[3].trim();
            Some(GpuProc {
                uuid: p[0].trim().to_string(),
                pid: p[1].trim().parse().ok()?,
                mem: p[2].trim().parse::<u64>().unwrap_or(0) * 1024 * 1024,
                name: name.rsplit('/').next().unwrap_or(name).to_string(),
            })
        })
        .collect()
}

#[derive(Clone, Default)]
pub struct RawStats {
    pub cpu_total: u64,
    pub cpu_idle: u64,
    pub mem_total: u64,
    pub mem_avail: u64,
    pub swap_total: u64,
    pub swap_free: u64,
    pub load: [f32; 3],
    pub uptime: f64,
    pub disks: Vec<Disk>,
    pub rx: u64,
    pub tx: u64,
    pub hostname: String,
    pub kernel: String,
    pub cores: u32,
    pub gpus: Vec<Gpu>,
    pub gpu_procs: Vec<GpuProc>,
}

pub fn parse_stats(s: &str) -> Result<RawStats, String> {
    let sec: Vec<&str> = s.split("@@\n").collect();
    if sec.len() < 7 {
        return Err("无法解析服务器状态（仅支持 Linux）".into());
    }
    let mut r = RawStats::default();
    let cpu: Vec<u64> = sec[0].split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    r.cpu_total = cpu.iter().take(8).sum();
    r.cpu_idle = cpu.get(3).copied().unwrap_or(0) + cpu.get(4).copied().unwrap_or(0);
    for line in sec[1].lines() {
        let mut p = line.split_whitespace();
        let (Some(k), Some(v)) = (p.next(), p.next()) else { continue };
        let v: u64 = v.parse::<u64>().unwrap_or(0) * 1024;
        match k {
            "MemTotal:" => r.mem_total = v,
            "MemAvailable:" => r.mem_avail = v,
            "SwapTotal:" => r.swap_total = v,
            "SwapFree:" => r.swap_free = v,
            _ => {}
        }
    }
    let l: Vec<f32> = sec[2].split_whitespace().take(3).filter_map(|x| x.parse().ok()).collect();
    if l.len() == 3 {
        r.load = [l[0], l[1], l[2]];
    }
    r.uptime = sec[3].split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
    r.disks = parse_disks(sec[4]);
    for line in sec[5].lines().skip(2) {
        let Some((iface, rest)) = line.split_once(':') else { continue };
        if iface.trim() == "lo" {
            continue;
        }
        let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        if v.len() >= 9 {
            r.rx += v[0];
            r.tx += v[8];
        }
    }
    let mut tail = sec[6].lines();
    r.hostname = tail.next().unwrap_or("").to_string();
    r.kernel = tail.next().unwrap_or("").to_string();
    r.cores = tail.next().and_then(|x| x.trim().parse().ok()).unwrap_or(0);
    r.gpus = sec.get(7).map(|x| parse_gpus(x)).unwrap_or_default();
    r.gpu_procs = sec.get(8).map(|x| parse_gpu_procs(x)).unwrap_or_default();
    Ok(r)
}

/// 解析 `df -P -B1` 的输出（含表头）
pub fn parse_disks(s: &str) -> Vec<Disk> {
    s.lines()
        .skip(1)
        .filter_map(|line| {
            let p: Vec<&str> = line.split_whitespace().collect();
            (p.len() >= 6).then(|| Disk { mount: p[5..].join(" "), total: p[1].parse().unwrap_or(0), used: p[2].parse().unwrap_or(0) })
        })
        .collect()
}

// ------------------------------------------------------------------ 进程

pub const PS_CMD: &str = "ps -eo pid=,user:24=,pcpu=,pmem=,rss=,etime=,args= --sort=-pcpu | head -400";

#[derive(Clone)]
pub struct Proc {
    pub pid: u32,
    pub user: String,
    pub cpu: f32,
    pub mem: f32,
    pub rss: u64,
    pub etime: String,
    pub name: String,
    pub args: String,
}

pub fn parse_ps(s: &str) -> Vec<Proc> {
    s.lines()
        .filter_map(|line| {
            let mut p = line.split_whitespace();
            let pid = p.next()?.parse().ok()?;
            let user = p.next()?.to_string();
            let cpu = p.next()?.parse().ok()?;
            let mem = p.next()?.parse().ok()?;
            let rss = p.next()?.parse::<u64>().ok()? * 1024;
            let etime = p.next()?.to_string();
            let args: Vec<&str> = p.collect();
            let args = args.join(" ");
            let first = args.split_whitespace().next().unwrap_or("");
            // 内核线程形如 [kworker/0:1]，保留原名；普通进程取可执行文件名
            let name = if args.starts_with('[') {
                args.trim_start_matches('[').trim_end_matches(']').to_string()
            } else {
                first.rsplit('/').next().unwrap_or(first).trim_end_matches(':').to_string()
            };
            Some(Proc { pid, user, cpu, mem, rss, etime, name, args })
        })
        .collect()
}

// ------------------------------------------------------------------ systemd 服务

pub const SERVICES_CMD: &str = "command -v systemctl >/dev/null || { echo NOSYSTEMD; exit 0; }; \
systemctl list-units --type=service --all --no-pager --plain --no-legend; echo @@; \
systemctl list-unit-files --type=service --no-pager --plain --no-legend";

#[derive(Clone)]
pub struct Service {
    pub unit: String,
    pub active: String,
    pub sub: String,
    pub enabled: String,
    pub desc: String,
}

pub fn parse_services(s: &str) -> Option<Vec<Service>> {
    if s.trim() == "NOSYSTEMD" {
        return None;
    }
    let (units, files) = s.split_once("@@\n").unwrap_or((s, ""));
    let enabled: std::collections::HashMap<&str, &str> = files
        .lines()
        .filter_map(|l| {
            let mut p = l.split_whitespace();
            Some((p.next()?, p.next()?))
        })
        .collect();
    let mut out: Vec<Service> = units
        .lines()
        .filter_map(|l| {
            let mut p = l.split_whitespace();
            let unit = p.next()?.trim_start_matches('●').to_string();
            let _load = p.next()?;
            let active = p.next()?.to_string();
            let sub = p.next()?.to_string();
            let desc = p.collect::<Vec<_>>().join(" ");
            let en = enabled.get(unit.as_str()).copied().unwrap_or("").to_string();
            Some(Service { unit, active, sub, enabled: en, desc })
        })
        .collect();
    out.sort_by(|a, b| a.unit.cmp(&b.unit));
    Some(out)
}

pub fn valid_unit(u: &str) -> bool {
    !u.is_empty() && u.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@:\\".contains(c))
}

// 服务名一定要加引号：systemd 用 `\x2d` 这类写法转义（如 `systemd-fsck@dev-disk-by\x2duuid-….service`），
// 不加引号时 shell 会去掉反斜杠，变成另一个不存在的服务

/// 服务最近的日志
pub fn journal_cmd(unit: &str) -> String {
    format!("journalctl -u {} -n 200 --no-pager -o short-iso", sh_quote(unit))
}

/// 启动 / 停止 / 重启 / 开机自启等
pub fn systemctl_cmd(action: &str, unit: &str) -> String {
    format!("systemctl {action} {}", sh_quote(unit))
}

// ------------------------------------------------------------------ 文件

#[derive(Clone)]
pub struct FileEntry {
    pub name: String,
    pub kind: char, // d 目录, f 文件, l 链接 ...
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
    pub mode: String,
}

pub fn list_cmd(path: &str) -> String {
    let cd = cd_cmd(path);
    // %y 类型, %Y 链接目标类型
    format!("{cd} && printf '%s\\0' \"$PWD\" && find . -mindepth 1 -maxdepth 1 -printf '%y\\t%Y\\t%s\\t%T@\\t%M\\t%f\\0'")
}

pub fn parse_ls(s: &str) -> (String, Vec<FileEntry>) {
    let mut lines = s.split_terminator(if s.contains('\0') { '\0' } else { '\n' });
    let cwd = lines.next().unwrap_or("/").to_string();
    let mut v: Vec<FileEntry> = lines
        .filter_map(|l| {
            let mut fields = l.splitn(6, '\t');
            let kind = fields.next()?.chars().next()?;
            let target = fields.next()?;
            let size = fields.next()?.parse().unwrap_or(0);
            let mtime = fields.next()?.split('.').next()?.parse().unwrap_or(0);
            Some(FileEntry {
                kind,
                is_dir: kind == 'd' || (kind == 'l' && target == "d"),
                size,
                mtime,
                mode: fields.next()?.to_string(),
                name: fields.next()?.to_string(),
            })
        })
        .collect();
    v.sort_by_cached_key(|f| (!f.is_dir, f.name.to_lowercase()));
    (cwd, v)
}

fn cd_cmd(path: &str) -> String {
    if path == "~" { "cd ~".to_string() } else { format!("cd -- {}", sh_quote(path)) }
}

// ------------------------------------------------------------------ 磁盘占用

/// 目录所在的文件系统
#[derive(Clone, Debug, PartialEq)]
pub struct DiskInfo {
    pub dir: String,
    pub device: String,
    pub total: u64,
    pub used: u64,
    pub avail: u64,
    pub mount: String,
}

pub fn df_cmd(path: &str) -> String {
    format!("{} && pwd && __limit 5 df -P -B1 .", cd_cmd(path))
}

/// 磁盘面板：当前目录所在磁盘 + 所有磁盘
pub fn disk_panel_cmd(path: &str) -> String {
    format!("{{ {}; }}; echo @@; {DF_ALL}", df_cmd(path))
}

pub fn parse_disk_panel(s: &str) -> (Option<DiskInfo>, Vec<Disk>) {
    let (a, b) = s.split_once("@@\n").unwrap_or((s, ""));
    (parse_df(a), parse_disks(b))
}

pub fn parse_df(s: &str) -> Option<DiskInfo> {
    let mut lines = s.lines();
    let dir = lines.next()?.to_string();
    // 第二行是表头；设备名过长时 df -P 也保证一行
    let p: Vec<&str> = lines.nth(1)?.split_whitespace().collect();
    if p.len() < 6 {
        return None;
    }
    Some(DiskInfo {
        dir,
        device: p[0].to_string(),
        total: p[1].parse().ok()?,
        used: p[2].parse().ok()?,
        avail: p[3].parse().ok()?,
        mount: p[5..].join(" "),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct DuItem {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DuResult {
    pub dir: String,
    pub items: Vec<DuItem>,
    pub total: u64,
    /// 超时被中断，结果不完整
    pub partial: bool,
}

/// 逐项统计当前文件夹下每个文件 / 子文件夹的大小（不跨文件系统），最多 60 秒
pub fn du_cmd(path: &str) -> String {
    let script = "for f in * .[!.]* ..?*; do [ -e \"$f\" ] || [ -L \"$f\" ] || continue; \
if [ -d \"$f\" ] && [ ! -L \"$f\" ]; then t=d; else t=f; fi; \
s=$(du -sxB1 -- \"$f\" 2>/dev/null | cut -f1); printf '%s\\t%s\\t%s\\n' \"$t\" \"${s:-0}\" \"$f\"; done";
    format!("{} && pwd && timeout 60 nice sh -c {}; echo \"@@END $?\"", cd_cmd(path), sh_quote(script))
}

pub fn parse_du(s: &str) -> DuResult {
    let mut lines = s.lines();
    let dir = lines.next().unwrap_or("").to_string();
    let mut items = Vec::new();
    let mut partial = false;
    for l in lines {
        if let Some(code) = l.strip_prefix("@@END ") {
            partial = code.trim() != "0";
            continue;
        }
        let p: Vec<&str> = l.splitn(3, '\t').collect();
        if p.len() == 3 {
            items.push(DuItem { name: p[2].to_string(), is_dir: p[0] == "d", size: p[1].parse().unwrap_or(0) });
        }
    }
    items.sort_by(|a, b| b.size.cmp(&a.size).then(a.name.cmp(&b.name)));
    let total = items.iter().map(|i| i.size).sum();
    DuResult { dir, items, total, partial }
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') { format!("{dir}{name}") } else { format!("{dir}/{name}") }
}

/// 新建 / 重命名时检查文件名
pub fn valid_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        Err("名称不能为空".into())
    } else if name == "." || name == ".." {
        Err("名称不能是 . 或 ..".into())
    } else if name.contains('/') || name.contains('\0') {
        Err("名称不能包含 /".into())
    } else {
        Ok(())
    }
}

/// 重命名，目标已存在时拒绝覆盖
pub fn rename_cmd(from: &str, to: &str) -> String {
    let (f, t) = (sh_quote(from), sh_quote(to));
    format!("if [ -e {t} ] || [ -L {t} ]; then echo '已存在同名文件' >&2; exit 1; fi; mv -- {f} {t}")
}

pub fn parent(dir: &str) -> String {
    match dir.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/".into(),
        Some((p, _)) => p.into(),
    }
}

// ------------------------------------------------------------------ 格式化

pub fn fmt_bytes(b: f64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{v:.0} {}", units[i]) } else { format!("{v:.1} {}", units[i]) }
}

pub fn fmt_duration(secs: f64) -> String {
    let s = secs as u64;
    let (d, h, m) = (s / 86400, s % 86400 / 3600, s % 3600 / 60);
    if d > 0 { format!("{d} 天 {h} 小时") } else if h > 0 { format!("{h} 小时 {m} 分") } else { format!("{m} 分钟") }
}

pub fn fmt_time(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats() {
        let r = parse_stats(include_str!("../tests/fixtures/stats.txt")).unwrap();
        assert_eq!(r.cores, 8);
        assert_eq!(r.hostname, "myserver");
        assert_eq!(r.mem_total, 16314420 * 1024);
        assert_eq!(r.disks.len(), 3);
        assert_eq!(r.disks[2].mount, "/data");
        assert!((r.load[0] - 0.42).abs() < 1e-6);
        assert!(r.rx > 0 && r.cpu_total > r.cpu_idle);
    }

    #[test]
    fn gpus() {
        let g = parse_gpus("0, NVIDIA GeForce RTX 4080, 100, 15325, 16376, 71, 276.43, 320.00, 50, GPU-f459\n1, Tesla T4, 0, 0, 15360, 34, [N/A], 70.00, [Not Supported], GPU-aa\n");
        assert_eq!(g.len(), 2);
        assert_eq!((g[0].util, g[0].mem_used, g[0].temp), (Some(100.0), Some(15325 * 1024 * 1024), Some(71.0)));
        assert_eq!((g[1].power, g[1].fan, g[1].name.as_str()), (None, None, "Tesla T4"));
        let p = parse_gpu_procs("GPU-f459, 1024267, 15272, /home/u/ComfyUI/venv/bin/python\n");
        assert_eq!((p[0].pid, p[0].name.as_str(), p[0].mem), (1024267, "python", 15272 * 1024 * 1024));
        // 没有显卡的服务器：旧格式的输出也能解析
        assert!(parse_stats(include_str!("../tests/fixtures/stats.txt")).unwrap().gpus.is_empty());
    }

    #[test]
    fn ps() {
        let p = parse_ps(include_str!("../tests/fixtures/ps.txt"));
        assert_eq!(p.len(), 8);
        assert_eq!(p[0].name, "postgres");
        assert_eq!(p[2].name, "python3");
        assert_eq!(p[5].name, "kworker/0:1H-kblockd");
        assert_eq!(p[0].rss, 1003456 * 1024);
        assert_eq!((p[0].etime.as_str(), p[1].args.as_str()), ("3-04:11:02", "nginx: worker process"));
    }

    /// 复用 socket 的目录：放得下 socket 路径，只有自己能访问
    #[test]
    fn control_dir_checks() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        assert!(fits_socket(Path::new("/Users/alice/.ssh/lithium")));
        assert!(fits_socket(Path::new(&"a".repeat(45))) && !fits_socket(Path::new(&"a".repeat(46))));
        let uid = getuid();
        let base = fake_dir("cm");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        // 新建的目录（连同上级）是 700；已有的目录权限太宽时改成 700
        let d = base.join("a").join("b");
        assert!(private_dir(&d, uid));
        assert_eq!((mode(&d), mode(&base.join("a"))), (0o700, 0o700));
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_dir(&d, uid));
        assert_eq!(mode(&d), 0o700);
        // 符号链接、别人的目录都不用
        let link = base.join("link");
        symlink(&d, &link).unwrap();
        assert!(!private_dir(&link, uid));
        assert!(!private_dir(&d, uid + 1));
        std::fs::remove_dir_all(&base).unwrap();

        let a = mux_args_in(Some(Path::new("/Users/a b/.ssh/lithium")));
        assert!(a.contains(&"ControlPath=\"/Users/a b/.ssh/lithium/%C\"".to_string()));
        assert!(mux_args_in(None).contains(&"ControlMaster=no".to_string()));
    }

    #[test]
    fn login_errors() {
        assert!(needs_login("wang@myserver: Permission denied (publickey,password)."));
        assert!(needs_login("Host key verification failed."));
        assert!(needs_login("Received disconnect from 10.0.0.9 port 22:2: Too many authentication failures"));
        assert!(!needs_login("ssh: connect to host 10.0.0.9 port 22: Operation timed out"));
        assert!(!needs_login("ssh: connect to host 10.0.0.9 port 22: Connection refused"));
        assert!(!needs_login("kex_exchange_identification: read: Connection reset by peer"));
        assert!(!needs_login("服务器 45 秒内没有响应"));
        let secs: Vec<u64> = (1..=7).map(|n| retry_delay(n).as_secs()).collect();
        assert_eq!(secs, [4, 8, 16, 32, 60, 60, 60]);
    }

    #[test]
    fn services() {
        let s = parse_services(include_str!("../tests/fixtures/svc.txt")).unwrap();
        assert_eq!(s.len(), 8);
        let b = s.iter().find(|x| x.unit == "backup-sync.service").unwrap();
        assert_eq!((b.active.as_str(), b.enabled.as_str()), ("failed", "enabled"));
        assert!(parse_services("NOSYSTEMD\n").is_none());
    }

    #[test]
    fn ls() {
        let (cwd, f) = parse_ls(include_str!("../tests/fixtures/ls.txt"));
        assert_eq!(cwd, "/home/alice");
        assert_eq!(f.len(), 7);
        assert!(f[..3].iter().all(|x| x.is_dir)); // 目录（含指向目录的链接）排在前面
        assert!(f.iter().any(|x| x.name == "backup 2024-11.tar.gz" && x.size == 104857600));
        let (cwd, f) = parse_ls("/home/换\n行\0f\tf\t12\t10.5\t-rw-------\t一\n二\t三\r\0");
        assert_eq!(cwd, "/home/换\n行");
        assert_eq!(f[0].name, "一\n二\t三\r");
    }

    #[test]
    fn paths() {
        assert_eq!(parent("/home/a"), "/home");
        assert_eq!(parent("/home"), "/");
        assert_eq!(join("/", "etc"), "/etc");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn disk() {
        let d = parse_df("/data/x\nFilesystem 1-blocks Used Available Capacity Mounted on\n/dev/sdb1 1000 400 600 40% /data\n").unwrap();
        assert_eq!((d.dir.as_str(), d.mount.as_str(), d.total, d.used, d.avail), ("/data/x", "/data", 1000, 400, 600));
        let r = parse_du("/data/x\nd\t300\tlogs\nf\t500\tbig file.bin\nd\t0\t.cache\n@@END 124\n");
        assert_eq!(r.items[0].name, "big file.bin");
        assert_eq!(r.total, 800);
        assert!(r.partial && r.items[1].is_dir);
        assert!(!parse_du("/a\n@@END 0\n").partial);
        let (cur, all) = parse_disk_panel("/home\nH\n/dev/sda1 100 50 50 50% /\n@@\nH\n/dev/sda1 100 50 50 50% /\n/dev/sdb1 10 1 9 10% /data\n");
        assert_eq!(cur.unwrap().mount, "/");
        assert_eq!(all.len(), 2);
        assert!(du_cmd("~").starts_with("cd ~ && pwd && timeout 60 nice sh -c '"));
    }

    #[test]
    fn names() {
        assert!(valid_name("新建文件夹").is_ok());
        assert!(valid_name(".env").is_ok());
        assert!(valid_name("").is_err());
        assert!(valid_name("..").is_err());
        assert!(valid_name("a/b").is_err());
        assert_eq!(
            rename_cmd("/tmp/a b", "/tmp/c"),
            "if [ -e '/tmp/c' ] || [ -L '/tmp/c' ]; then echo '已存在同名文件' >&2; exit 1; fi; mv -- '/tmp/a b' '/tmp/c'"
        );
    }

    fn fake_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lithium-fake-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_bin(dir: &Path, name: &str, body: &str) {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// 像在服务器上那样（带 PRELUDE）用本机 /bin/sh 执行脚本，假命令所在目录放在 PATH 最前面
    fn sh_with_fakes(dir: &Path, script: &str) -> (i32, String, String) {
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("{PRELUDE}{script}"))
            .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
            .output()
            .unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status.code().unwrap_or(-1), text(&out.stdout), text(&out.stderr))
    }

    /// 用假的 id / sudo / journalctl / systemctl 真正执行 privileged_cmd 生成的脚本
    #[test]
    fn privileged_script() {
        let dir = fake_dir("sudo");
        // journalctl 把参数一行一个打出来；systemctl 像重启失败那样报错退出
        fake_bin(&dir, "journalctl", "printf '%s\\n' \"$@\"");
        fake_bin(&dir, "systemctl", "printf 'Job for %s failed\\n' \"$2\" >&2; exit 3");
        let unit = r"systemd-fsck@dev-disk-by\x2duuid-1234.service";

        // root：直接执行，服务名里的反斜杠原样传到 journalctl
        fake_bin(&dir, "id", "echo 0");
        let (code, out, _) = sh_with_fakes(&dir, &privileged_cmd(&journal_cmd(unit)));
        assert_eq!((code, out.lines().nth(1)), (0, Some(unit)));

        // 普通用户 + 免密 sudo：同样不丢反斜杠；命令失败时返回它自己的报错和退出码
        fake_bin(&dir, "id", "echo 1000");
        fake_bin(&dir, "sudo", "[ \"$1\" = -n ] && shift; exec \"$@\"");
        let (code, out, _) = sh_with_fakes(&dir, &privileged_cmd(&journal_cmd(unit)));
        assert_eq!((code, out.lines().nth(1)), (0, Some(unit)));
        let (code, _, err) = sh_with_fakes(&dir, &privileged_cmd(&systemctl_cmd("restart", unit)));
        assert_eq!((code, err.trim()), (3, format!("Job for {unit} failed").as_str()));

        // 不能免密 sudo：提示需要权限，命令不执行
        fake_bin(&dir, "sudo", "echo 'sudo: a password is required' >&2; exit 1");
        let (code, out, err) = sh_with_fakes(&dir, &privileged_cmd(&journal_cmd(unit)));
        assert_eq!((code, out.as_str(), err.trim()), (1, "", NEED_SUDO));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// PRELUDE 里的 __limit：按服务器上 timeout 认的参数选用法，都不行就直接执行
    #[test]
    fn limit_fn() {
        let dir = fake_dir("timeout");
        let (code, out, _) = sh_with_fakes(&dir, "__limit 5 echo hello world");
        assert_eq!((code, out.as_str()), (0, "hello world\n"));
        // GNU：带 -k
        fake_bin(&dir, "timeout", "echo \"timeout $*\"");
        let (_, out, _) = sh_with_fakes(&dir, "__limit 5 df -P .");
        assert_eq!(out, "timeout -k 2 5 df -P .\n");
        // 不认 -k 的 BusyBox：只限时
        fake_bin(&dir, "timeout", "[ \"$1\" = -k ] && { echo 'timeout: unrecognized option: k' >&2; exit 1; }; echo \"timeout $*\"");
        let (_, out, _) = sh_with_fakes(&dir, "__limit 5 df -P .");
        assert_eq!(out, "timeout 5 df -P .\n");
        // 老版 BusyBox（timeout -t 秒数 命令）：两种用法都报错，直接执行
        fake_bin(&dir, "timeout", "[ \"$1\" = -t ] || { echo 'BusyBox usage' >&2; exit 1; }");
        let (code, out, err) = sh_with_fakes(&dir, "__limit 5 echo hello world");
        assert_eq!((code, out.as_str(), err.as_str()), (0, "hello world\n", ""));
        assert!(STATS_CMD.contains("; __limit 5 df -P -B1 "));
        assert_eq!(STATS_CMD.matches("&& __limit 10 nvidia-smi ").count(), 2);
        assert!(disk_panel_cmd("/data").contains("&& __limit 5 df -P -B1 .; }; echo @@; __limit 5 df -P -B1 -x"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn output_limit() {
        let sh = |script: &str| {
            let mut c = Command::new("/bin/sh");
            c.arg("-c").arg(script);
            c
        };
        // 正常结束：stdout、stderr 都完整（1 MB 也不会堵住）
        let out = output_within(sh("echo err >&2; head -c 1000000 /dev/zero"), Some(Duration::from_secs(10))).unwrap();
        assert!(out.status.success());
        assert_eq!((out.stdout.len(), out.stderr.as_slice()), (1_000_000, b"err\n".as_slice()));
        // 超时：结束进程并报错，不等命令自己结束
        let t = Instant::now();
        let err = output_within(sh("exec sleep 20"), Some(Duration::from_millis(300))).unwrap_err();
        assert!(err.contains("没有响应"), "{err}");
        assert!(t.elapsed() < Duration::from_secs(5));
        // 不限时：和 Command::output 一样
        assert_eq!(output_within(sh("exit 7"), None).unwrap().status.code(), Some(7));
        assert!(output_within(Command::new("/no/such/program"), None).unwrap_err().starts_with("无法运行"));
    }

    /// 新标签里的命令：执行完换成登录 shell（这里用 echo 代替 shell，看到它收到 -l）
    #[test]
    fn tab_cmd() {
        let out = Command::new("/bin/sh").arg("-c").arg(tab_command("cd / && pwd")).env("SHELL", "/bin/echo").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "/\n-l\n");
    }
}
