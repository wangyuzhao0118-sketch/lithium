//! Docker / Podman 容器：列表、资源占用、启停、日志。
//! 输出格式用制表符分隔的模板（docker 和 podman 都支持），不依赖 JSON。
use crate::remote::sh_quote;

#[derive(Clone, Debug, PartialEq)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    /// running / exited / paused / restarting / created / dead
    pub state: String,
    pub status: String,
    pub ports: String,
    pub created: String,
    pub cpu: Option<f32>,
    pub mem: String,
    pub mem_pct: Option<f32>,
    pub net: String,
    pub block: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DockerList {
    NoDocker,
    /// 没有权限访问 docker（不在 docker 组，也没有免密 sudo）
    NoPermission(String),
    Ok { cli: String, containers: Vec<Container> },
}

const PS_FMT: &str = "{{.ID}}\t{{.Names}}\t{{.Image}}\t{{.State}}\t{{.Status}}\t{{.Ports}}\t{{.RunningFor}}";
const STATS_FMT: &str = "{{.ID}}\t{{.CPUPerc}}\t{{.MemUsage}}\t{{.MemPerc}}\t{{.NetIO}}\t{{.BlockIO}}";

/// 先找 docker，没有再找 podman；没有权限时尝试免密 sudo
pub fn list_cmd() -> String {
    let ps = sh_quote(PS_FMT);
    let st = sh_quote(STATS_FMT);
    format!(
        "D=docker; command -v docker >/dev/null 2>&1 || D=podman; \
command -v $D >/dev/null 2>&1 || {{ echo NODOCKER; exit 0; }}; \
if ! out=$($D ps -a --no-trunc --format {ps} 2>&1); then \
if out2=$(sudo -n $D ps -a --no-trunc --format {ps} 2>/dev/null); then D=\"sudo -n $D\"; out=$out2; \
else echo NOPERM; printf '%s\\n' \"$out\" | tail -1; exit 0; fi; fi; \
echo \"CLI $D\"; printf '%s\\n' \"$out\"; echo @@; $D stats --no-stream --no-trunc --format {st} 2>/dev/null; true"
    )
}

fn pct(s: &str) -> Option<f32> {
    s.trim().trim_end_matches('%').trim().parse().ok()
}

pub fn parse_list(s: &str) -> DockerList {
    let mut lines = s.lines();
    let first = lines.next().unwrap_or("").trim();
    if first == "NODOCKER" {
        return DockerList::NoDocker;
    }
    if first == "NOPERM" {
        return DockerList::NoPermission(lines.next().unwrap_or("").trim().to_string());
    }
    let Some(cli) = first.strip_prefix("CLI ") else {
        return DockerList::NoPermission(first.to_string());
    };
    let rest: Vec<&str> = lines.collect();
    let rest = rest.join("\n");
    let (ps, stats) = rest.split_once("@@").unwrap_or((&rest, ""));
    let mut containers: Vec<Container> = ps
        .lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split('\t').collect();
            (p.len() >= 7).then(|| Container {
                id: p[0].trim().to_string(),
                name: p[1].trim().to_string(),
                image: p[2].trim().to_string(),
                state: p[3].trim().to_lowercase(),
                status: p[4].trim().to_string(),
                ports: p[5].trim().to_string(),
                created: p[6].trim().to_string(),
                cpu: None,
                mem: String::new(),
                mem_pct: None,
                net: String::new(),
                block: String::new(),
            })
        })
        .collect();
    for l in stats.lines() {
        let p: Vec<&str> = l.split('\t').collect();
        if p.len() < 6 || p[0].trim().is_empty() {
            continue;
        }
        let id = p[0].trim();
        // podman 的 stats 可能给短 ID，按前缀匹配
        if let Some(c) = containers.iter_mut().find(|c| c.id.starts_with(id) || id.starts_with(&c.id)) {
            c.cpu = pct(p[1]);
            c.mem = p[2].trim().to_string();
            c.mem_pct = pct(p[3]);
            c.net = p[4].trim().to_string();
            c.block = p[5].trim().to_string();
        }
    }
    // 运行中的排前面，然后按名称
    containers.sort_by(|a, b| (a.state != "running").cmp(&(b.state != "running")).then(a.name.cmp(&b.name)));
    DockerList::Ok { cli: cli.trim().to_string(), containers }
}

/// 发布到宿主机的端口，如 `0.0.0.0:8096->8096/tcp, :::8096->8096/tcp` → [8096]
pub fn host_ports(ports: &str) -> Vec<u16> {
    let mut out = vec![];
    for part in ports.split(',') {
        let Some((host, _)) = part.trim().split_once("->") else { continue };
        let Some(port) = host.rsplit(':').next().and_then(|p| p.split('-').next()).and_then(|p| p.parse::<u16>().ok()) else {
            continue;
        };
        if !out.contains(&port) {
            out.push(port);
        }
    }
    out
}

/// 容器 ID 或名称只允许安全字符，避免拼进命令时出问题
pub fn valid_ref(r: &str) -> bool {
    !r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

pub fn action_cmd(cli: &str, action: &str, id: &str) -> String {
    format!("{cli} {action} {id}")
}

pub fn logs_cmd(cli: &str, id: &str) -> String {
    format!("{cli} logs --tail 300 --timestamps {id} 2>&1")
}

/// 在终端里执行时用交互式 sudo（可以输入密码）
pub fn terminal_cli(cli: &str) -> String {
    cli.replace("sudo -n ", "sudo ")
}

pub fn shell_cmd(cli: &str, id: &str) -> String {
    format!(
        "{} exec -it {id} sh -c 'command -v bash >/dev/null && exec bash || exec sh'",
        terminal_cli(cli)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list() {
        let DockerList::Ok { cli, containers } = parse_list(include_str!("../tests/fixtures/docker.txt")) else {
            panic!("parse failed")
        };
        assert_eq!(cli, "docker");
        assert_eq!(containers.len(), 4);
        // 运行中的排前面
        assert_eq!(containers[0].name, "jellyfin");
        assert_eq!(containers[1].name, "postgres");
        let j = &containers[0];
        assert_eq!(j.cpu, Some(12.5));
        assert_eq!(j.mem_pct, Some(3.1));
        assert_eq!(j.mem, "512.3MiB / 15.53GiB");
        assert_eq!(host_ports(&j.ports), vec![8096, 8920]);
        let old = containers.iter().find(|c| c.name == "old-job").unwrap();
        assert_eq!((old.state.as_str(), old.cpu), ("exited", None));
        assert_eq!(parse_list("NODOCKER\n"), DockerList::NoDocker);
        assert_eq!(
            parse_list("NOPERM\npermission denied while trying to connect to the Docker daemon socket\n"),
            DockerList::NoPermission("permission denied while trying to connect to the Docker daemon socket".into())
        );
    }

    /// 用假的 docker 命令真正执行一遍 list_cmd 生成的脚本
    #[test]
    fn script() {
        let dir = std::env::temp_dir().join(format!("lithium-fake-docker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fake = |body: &str| {
            let p = dir.join("docker");
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let run = || {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(list_cmd())
                .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
                .output()
                .unwrap();
            parse_list(&String::from_utf8_lossy(&out.stdout))
        };
        // 正常：ps 和 stats 都有输出
        fake("case \"$1\" in ps) printf 'abc123\\tweb\\tnginx\\trunning\\tUp 1 hour\\t0.0.0.0:80->80/tcp\\t1 hour ago\\n';; \
stats) printf 'abc123\\t1.5%%\\t10MiB / 1GiB\\t1.0%%\\t1kB / 2kB\\t0B / 0B\\n';; esac");
        match run() {
            DockerList::Ok { cli, containers } => {
                assert_eq!(cli, "docker");
                assert_eq!(containers.len(), 1);
                assert_eq!((containers[0].name.as_str(), containers[0].cpu), ("web", Some(1.5)));
            }
            other => panic!("{other:?}"),
        }
        // 没有权限
        fake("echo 'permission denied while trying to connect to the Docker daemon socket' >&2; exit 1");
        assert!(matches!(run(), DockerList::NoPermission(e) if e.contains("permission denied")));
        // 没有安装
        std::fs::remove_file(dir.join("docker")).unwrap();
        assert_eq!(run(), DockerList::NoDocker);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ports_and_refs() {
        assert_eq!(host_ports("127.0.0.1:5432->5432/tcp"), vec![5432]);
        assert_eq!(host_ports("9000/tcp"), Vec::<u16>::new());
        assert_eq!(host_ports("0.0.0.0:8000-8001->8000-8001/tcp"), vec![8000]);
        assert!(valid_ref("a1b2c3") && valid_ref("my_app-1.web"));
        assert!(!valid_ref("x; rm -rf /") && !valid_ref(""));
        assert_eq!(terminal_cli("sudo -n docker"), "sudo docker");
        assert!(list_cmd().contains("--format '{{.ID}}\t{{.Names}}"));
    }
}
