//! 端口转发：在已有的 SSH 复用连接上用 `ssh -O forward / -O cancel` 动态增减本地转发，
//! 不用另开连接，也不用重新认证。转发列表会保存下来，下次连上服务器时自动恢复。
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::remote;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Forward {
    pub host: String,
    pub local: u16,
    /// 从服务器那一侧连接的地址，通常是 localhost
    pub target: String,
    pub remote: u16,
}

impl Forward {
    pub fn spec(&self) -> String {
        format!("{}:{}:{}", self.local, self.target, self.remote)
    }

    pub fn url(&self) -> String {
        format!("http://localhost:{}", self.local)
    }
}

/// 服务器上正在监听的 TCP 端口
#[derive(Clone, PartialEq, Debug)]
pub struct Listen {
    pub addr: String,
    pub port: u16,
    pub process: String,
}

pub const LISTEN_CMD: &str = "command -v ss >/dev/null || { echo NOSS; exit 0; }; ss -Hltnp 2>/dev/null";

/// 解析 `ss -Hltnp`；同一端口的 IPv4 / IPv6 只保留一条
pub fn parse_ss(s: &str) -> Option<Vec<Listen>> {
    if s.trim() == "NOSS" {
        return None;
    }
    let mut out: Vec<Listen> = Vec::new();
    for line in s.lines() {
        let p: Vec<&str> = line.split_whitespace().collect();
        if p.len() < 5 || p[0] != "LISTEN" {
            continue;
        }
        let Some((addr, port)) = p[3].rsplit_once(':') else { continue };
        let Ok(port) = port.parse::<u16>() else { continue };
        let process = p
            .get(5)
            .and_then(|x| x.split("((\"").nth(1))
            .and_then(|x| x.split('"').next())
            .unwrap_or("")
            .to_string();
        let addr = addr.split('%').next().unwrap_or(addr).to_string();
        match out.iter_mut().find(|l| l.port == port) {
            // 优先保留有进程名、地址更通用的那条
            Some(l) => {
                if l.process.is_empty() {
                    l.process = process;
                }
            }
            None => out.push(Listen { addr, port, process }),
        }
    }
    out.sort_by_key(|l| l.port);
    Some(out)
}

/// 监听地址对应的转发目标
pub fn target_for(addr: &str) -> String {
    match addr {
        "0.0.0.0" | "*" | "[::]" | "::" | "" => "localhost".into(),
        a => a.to_string(),
    }
}

pub fn local_free(port: u16) -> bool {
    port != 0 && TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// 本地端口优先和远程一致；被占用或是特权端口时换一个
pub fn pick_local(preferred: u16) -> u16 {
    if preferred >= 1024 && local_free(preferred) {
        return preferred;
    }
    for p in (10000u16..60000).step_by(1000).map(|b| b.saturating_add(preferred % 1000)) {
        if local_free(p) {
            return p;
        }
    }
    TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map(|a| a.port()).unwrap_or(0)
}

/// 本地端口是否有人在监听（用来判断转发是否还有效）
pub fn alive(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_ok()
}

fn mux(op: &str, f: &Forward) -> Result<(), String> {
    let out = Command::new("ssh")
        .args(remote::mux_args())
        .args(["-o", "BatchMode=yes", "-O", op, "-L", &f.spec(), &f.host])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("无法运行 ssh：{e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.contains("No such file") || err.contains("Connection refused") {
            "还没有连上这台服务器".into()
        } else if err.is_empty() {
            "ssh 返回失败".into()
        } else {
            err
        })
    }
}

/// 复用连接主进程的 pid（`ssh -O check` 输出 `Master running (pid=N)`）
fn master_pid(host: &str) -> Option<u32> {
    let out = Command::new("ssh")
        .args(remote::mux_args())
        .args(["-o", "BatchMode=yes", "-O", "check", host])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stderr);
    text.split("pid=").nth(1)?.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// 本地端口是不是由这台服务器的 SSH 连接在监听（而不是别的程序）
fn owned_by_master(f: &Forward) -> bool {
    let Some(master) = master_pid(&f.host) else { return false };
    Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{}", f.local), "-sTCP:LISTEN", "-t"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l.trim().parse() == Ok(master)))
        .unwrap_or(false)
}

/// 建立转发（阻塞，在后台线程调用）
pub fn start(f: &Forward) -> Result<(), String> {
    let busy = || Err(format!("本地端口 {} 已被其他程序占用", f.local));
    if alive(f.local) {
        // 可能是上次留下、还在生效的转发（复用连接在 App 退出后会保留 10 分钟）
        return if owned_by_master(f) { Ok(()) } else { busy() };
    }
    if !local_free(f.local) {
        return busy();
    }
    mux("forward", f)?;
    // ssh 在端口冲突时也会返回成功，所以实际连一下确认
    for _ in 0..10 {
        if alive(f.local) {
            return if owned_by_master(f) { Ok(()) } else { busy() };
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("转发没有生效".into())
}

pub fn stop(f: &Forward) -> Result<(), String> {
    mux("cancel", f)
}

/// 解析手动输入：`8080`、`9000:8080`（本地:远程）或 `9000:10.0.0.5:80`
pub fn parse_input(host: &str, s: &str) -> Result<Forward, String> {
    let p: Vec<&str> = s.trim().split(':').map(|x| x.trim()).collect();
    let port = |x: &str| x.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(|| format!("「{x}」不是有效的端口"));
    let (local, target, remote) = match p.as_slice() {
        [r] => {
            let r = port(r)?;
            (pick_local(r), "localhost".to_string(), r)
        }
        [l, r] => (port(l)?, "localhost".to_string(), port(r)?),
        [l, t, r] if !t.is_empty() => (port(l)?, t.to_string(), port(r)?),
        _ => return Err("格式：远程端口，或 本地端口:远程端口，或 本地端口:地址:远程端口".into()),
    };
    Ok(Forward { host: host.into(), local, target, remote })
}

// ------------------------------------------------------------------ 保存

fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("sshdesk").join("forwards"))
}

pub fn serialize(list: &[Forward]) -> String {
    list.iter().map(|f| format!("{}\t{}\t{}\t{}\n", f.host, f.local, f.target, f.remote)).collect()
}

pub fn parse_saved(s: &str) -> Vec<Forward> {
    s.lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split('\t').collect();
            (p.len() == 4).then(|| {
                Some(Forward { host: p[0].into(), local: p[1].parse().ok()?, target: p[2].into(), remote: p[3].parse().ok()? })
            })?
        })
        .collect()
}

pub fn load() -> Vec<Forward> {
    path().and_then(|p| std::fs::read_to_string(p).ok()).map(|s| parse_saved(&s)).unwrap_or_default()
}

pub fn save(list: &[Forward]) {
    let Some(p) = path() else { return };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(p, serialize(list));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ss() {
        let l = parse_ss(include_str!("../tests/fixtures/ss.txt")).unwrap();
        assert_eq!(l.iter().map(|x| x.port).collect::<Vec<_>>(), vec![22, 53, 8096, 8188, 8780, 9090]);
        let p = l.iter().find(|x| x.port == 8780).unwrap();
        assert_eq!((p.addr.as_str(), p.process.as_str()), ("127.0.0.1", "uvicorn"));
        assert_eq!(l.iter().find(|x| x.port == 53).unwrap().addr, "127.0.0.53");
        assert!(parse_ss("NOSS\n").is_none());
        assert_eq!(target_for("0.0.0.0"), "localhost");
        assert_eq!(target_for("[::1]"), "[::1]");
    }

    #[test]
    fn input() {
        let f = parse_input("h", "9000:10.0.0.5:80").unwrap();
        assert_eq!(f.spec(), "9000:10.0.0.5:80");
        assert_eq!(parse_input("h", "9000:8080").unwrap().spec(), "9000:localhost:8080");
        assert!(parse_input("h", "abc").is_err());
        assert!(parse_input("h", "0").is_err());
        let r = parse_input("h", "8188").unwrap();
        assert_eq!((r.remote, r.target.as_str()), (8188, "localhost"));
    }

    #[test]
    fn saved() {
        let list = vec![Forward { host: "srv".into(), local: 18188, target: "localhost".into(), remote: 8188 }];
        assert_eq!(parse_saved(&serialize(&list)), list);
        assert!(parse_saved("bad line\n").is_empty());
    }
}

/// `lithium --selftest-forward 主机 远程端口`：建立转发、访问、再停止
pub fn selftest(host: &str, port: u16) {
    let f = Forward { host: host.into(), local: pick_local(port), target: "localhost".into(), remote: port };
    let t = std::time::Instant::now();
    println!("建立 {}：{:?}（{:?}）", f.spec(), start(&f), t.elapsed());
    println!("本地端口可连：{}", alive(f.local));
    let out = Command::new("curl").args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "--max-time", "5", &f.url()]).output();
    println!("HTTP 状态：{}", out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default());
    println!("重复建立：{:?}", start(&f).map(|_| "复用已有"));
    println!("停止：{:?}", stop(&f));
    std::thread::sleep(Duration::from_millis(200));
    println!("停止后可连：{}", alive(f.local));
    let fresh = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let taken = fresh.local_addr().unwrap().port();
    println!("本地端口被别的程序占用：{:?}", start(&Forward { local: taken, ..f.clone() }).err());
    println!("服务器不存在的连接：{:?}", start(&Forward { host: "no-such-host-lithium".into(), ..f }).err());
}
