//! 本机媒体服务：只监听 127.0.0.1，把服务器上的文件以 HTTP Range 的方式提供给 AVPlayer。
//! 播放器要哪一段，就通过 SSH 复用连接执行 `tail -c +N | head -c LEN` 读哪一段，
//! 不用先把整个视频下载下来，拖动进度条也只读需要的部分。
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

use crate::remote;

#[derive(Clone)]
struct Entry {
    host: String,
    path: String,
    size: u64,
    mime: &'static str,
}

struct Server {
    port: u16,
    entries: Arc<Mutex<HashMap<String, Entry>>>,
}

static SERVER: OnceLock<Option<Server>> = OnceLock::new();

/// AVFoundation 能直接播放的格式
pub fn mime_for(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" | "qt" => "video/quicktime",
        "3gp" => "video/3gpp",
        "mp3" => "audio/mpeg",
        "m4a" | "m4b" => "audio/mp4",
        "aac" => "audio/aac",
        "wav" => "audio/wav",
        "aif" | "aiff" => "audio/aiff",
        "caf" => "audio/x-caf",
        "flac" => "audio/flac",
        _ => return None,
    })
}

/// 常见但 macOS 自带解码器不支持的格式，用来给出更明确的提示
pub fn is_unsupported_video(name: &str) -> bool {
    let ext = name.rsplit_once('.').map(|x| x.1.to_ascii_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "mkv" | "webm" | "avi" | "flv" | "wmv" | "rmvb" | "rm" | "ts" | "mpg" | "mpeg" | "ogv")
}

fn server() -> Option<&'static Server> {
    SERVER
        .get_or_init(|| {
            let listener = TcpListener::bind("127.0.0.1:0").ok()?;
            let port = listener.local_addr().ok()?.port();
            let entries: Arc<Mutex<HashMap<String, Entry>>> = Arc::default();
            let map = entries.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let map = map.clone();
                    std::thread::spawn(move || {
                        let _ = handle(stream, &map);
                    });
                }
            });
            Some(Server { port, entries })
        })
        .as_ref()
}

fn token() -> String {
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    format!("{:016x}", h.finish())
}

/// 注册一个远程文件，返回给 AVPlayer 用的本地 URL
pub fn register(host: &str, path: &str, size: u64) -> Result<String, String> {
    let name = path.rsplit('/').next().unwrap_or("media");
    let mime = mime_for(name).ok_or_else(|| format!("不支持的格式：{name}"))?;
    let srv = server().ok_or("无法启动本地媒体服务")?;
    let tok = token();
    srv.entries.lock().unwrap().insert(tok.clone(), Entry { host: host.into(), path: path.into(), size, mime });
    Ok(format!("http://127.0.0.1:{}/{tok}/{}", srv.port, percent_encode(name)))
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// 解析 `Range: bytes=a-b`，返回闭区间 [start, end]
pub fn parse_range(v: &str, size: u64) -> Option<(u64, u64)> {
    let r = v.trim().strip_prefix("bytes=")?.split(',').next()?.trim();
    let (a, b) = r.split_once('-')?;
    if size == 0 {
        return None;
    }
    let (start, end) = if a.is_empty() {
        // bytes=-N：最后 N 字节
        let n: u64 = b.parse().ok()?;
        (size.saturating_sub(n), size - 1)
    } else {
        let start: u64 = a.parse().ok()?;
        let end = if b.is_empty() { size - 1 } else { b.parse::<u64>().ok()?.min(size - 1) };
        (start, end)
    };
    (start <= end && start < size).then_some((start, end))
}

fn handle(mut stream: TcpStream, map: &Mutex<HashMap<String, Entry>>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut range = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                range = Some(v.trim().to_string());
            }
        }
    }
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let tok = parts.next().unwrap_or("").trim_start_matches('/').split('/').next().unwrap_or("").to_string();
    let Some(e) = map.lock().unwrap().get(&tok).cloned() else {
        return stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    };
    let (start, end, partial) = match range.as_deref().map(|r| parse_range(r, e.size)) {
        Some(Some((a, b))) => (a, b, true),
        Some(None) => {
            let h = format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", e.size);
            return stream.write_all(h.as_bytes());
        }
        None => (0, e.size.saturating_sub(1), false),
    };
    let len = if e.size == 0 { 0 } else { end - start + 1 };
    let mut head = if partial {
        format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\n", e.size)
    } else {
        "HTTP/1.1 200 OK\r\n".to_string()
    };
    head += &format!("Content-Type: {}\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n", e.mime);
    stream.write_all(head.as_bytes())?;
    if method == "HEAD" || len == 0 {
        return Ok(());
    }
    let cmd = format!("tail -c +{} -- {} | head -c {len}", start + 1, remote::sh_quote(&e.path));
    let mut child = Command::new("ssh")
        .args(remote::mux_args())
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8", &e.host, "--", &cmd])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut out = child.stdout.take().unwrap();
    let mut buf = vec![0u8; 256 * 1024];
    // 播放器经常读到一半就断开连接（拖动进度条时），此时结束 ssh 进程
    let res = loop {
        match out.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                if let Err(err) = stream.write_all(&buf[..n]) {
                    break Err(err);
                }
            }
            Err(err) => break Err(err),
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-1", 100), Some((0, 1)));
        assert_eq!(parse_range("bytes=10-", 100), Some((10, 99)));
        assert_eq!(parse_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=50-1000", 100), Some((50, 99)));
        assert_eq!(parse_range("bytes=100-", 100), None);
        assert_eq!(parse_range("items=0-1", 100), None);
    }

    #[test]
    fn mimes() {
        assert_eq!(mime_for("a.MP4"), Some("video/mp4"));
        assert_eq!(mime_for("song.flac"), Some("audio/flac"));
        assert_eq!(mime_for("movie.mkv"), None);
        assert!(is_unsupported_video("movie.mkv"));
        assert_eq!(percent_encode("视频 1.mp4"), "%E8%A7%86%E9%A2%91%201.mp4");
    }
}
