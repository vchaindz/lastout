use super::{Ctx, human};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

struct Proc {
    pid: u32,
    parent: u32,
    has_terminal: bool,
    is_service: bool,
    age_hours: u64,
    memory: u64,
    command: String,
}

/// Agent and MCP processes whose session is gone. Reported always, killed only with `kill_orphans`.
pub fn run(ctx: &mut Ctx) {
    let procs = read_all();
    // A process whose starter died is handed to PID 1 or to the user's own systemd.
    let mut adopters = vec![1];
    adopters.extend(
        procs
            .iter()
            .filter(|p| p.parent == 1 && p.command.contains("systemd --user"))
            .map(|p| p.pid),
    );
    let (hours, patterns) = (ctx.cfg.orphan_hours, ctx.cfg.orphan_patterns.clone());
    let mut orphans: Vec<&Proc> = procs
        .iter()
        .filter(|p| p.pid != std::process::id() && is_orphan(p, &adopters, hours, &patterns))
        .collect();
    if orphans.is_empty() {
        return;
    }
    orphans.sort_by_key(|p| std::cmp::Reverse(p.memory));
    let total = human(orphans.iter().map(|p| p.memory).sum());
    let shown: Vec<String> = orphans
        .iter()
        .take(5)
        .map(|p| {
            let command: String = p.command.chars().take(100).collect();
            format!("pid {} {command} ({} h)", p.pid, p.age_hours)
        })
        .collect();
    let kill = ctx.cfg.kill_orphans && !ctx.dry;
    if kill {
        let pids: Vec<String> = orphans.iter().map(|p| p.pid.to_string()).collect();
        let signal = |sig: &str| drop(Command::new("kill").arg(sig).args(&pids).output());
        signal("-TERM");
        let alive = || pids.iter().any(|pid| Path::new("/proc").join(pid).exists());
        for _ in 0..50 {
            if !alive() {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        if alive() {
            signal("-KILL");
        }
    }
    let verb = if kill { "killed" } else { "found" };
    let count = orphans.len();
    ctx.night.event(
        Path::new(""),
        "processes",
        format!("{verb} {count} orphans, {total}: {}", shown.join("; ")),
    );
}

fn is_orphan(p: &Proc, adopters: &[u32], hours: u64, patterns: &[String]) -> bool {
    let command = p.command.to_lowercase();
    adopters.contains(&p.parent)
        && !p.has_terminal
        // A unit someone installed on purpose also has systemd as parent.
        && !p.is_service
        && p.age_hours >= hours
        && patterns.iter().any(|pattern| command.contains(&pattern.to_lowercase()))
}

/// Parent pid, terminal number and start time in clock ticks, from `/proc/<pid>/stat`.
fn parse_stat(stat: &str) -> Option<(u32, i64, u64)> {
    // The command name sits in brackets and may itself contain spaces and brackets.
    let fields: Vec<&str> = stat.rsplit_once(") ")?.1.split(' ').collect();
    Some((
        fields.get(1)?.parse().ok()?,
        fields.get(4)?.parse().ok()?,
        fields.get(19)?.parse().ok()?,
    ))
}

fn read_all() -> Vec<Proc> {
    let read = |path: String| std::fs::read_to_string(path).unwrap_or_default();
    let me = std::fs::metadata("/proc/self").map(|m| m.uid()).ok();
    let uptime: f64 = read("/proc/uptime".into())
        .split(' ')
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return vec![];
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            if entry.metadata().ok().map(|m| m.uid()) != me {
                return None;
            }
            let command = read(format!("/proc/{pid}/cmdline")).replace('\0', " ");
            let (parent, terminal, started) = parse_stat(&read(format!("/proc/{pid}/stat")))?;
            let pages: u64 = read(format!("/proc/{pid}/statm"))
                .split(' ')
                .nth(1)?
                .parse()
                .ok()?;
            // shortcut: 100 ticks per second and 4 KiB pages, true on x86-64 and arm64 Linux defaults.
            let age = (uptime - started as f64 / 100.0).max(0.0);
            Some(Proc {
                pid,
                parent,
                has_terminal: terminal != 0,
                is_service: read(format!("/proc/{pid}/cgroup"))
                    .trim()
                    .ends_with(".service"),
                age_hours: (age / 3600.0) as u64,
                memory: pages * 4096,
                command: command.trim().to_string(),
            })
        })
        .filter(|p| !p.command.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(
        parent: u32,
        has_terminal: bool,
        is_service: bool,
        age_hours: u64,
        command: &str,
    ) -> Proc {
        Proc {
            pid: 500,
            parent,
            has_terminal,
            is_service,
            age_hours,
            memory: 0,
            command: command.into(),
        }
    }

    #[test]
    fn orphan_rule() {
        let patterns = vec!["mcp".to_string()];
        let orphan = |p: Proc| is_orphan(&p, &[1, 900], 12, &patterns);
        assert!(orphan(proc(1, false, false, 30, "node /x/MCP-server.js")));
        assert!(orphan(proc(900, false, false, 12, "node mcp")));
        assert!(
            !orphan(proc(4242, false, false, 30, "node mcp")),
            "parent still alive"
        );
        assert!(
            !orphan(proc(1, true, false, 30, "node mcp")),
            "has a terminal"
        );
        assert!(
            !orphan(proc(1, false, true, 30, "node mcp")),
            "installed service"
        );
        assert!(!orphan(proc(1, false, false, 2, "node mcp")), "too young");
        assert!(
            !orphan(proc(1, false, false, 30, "postgres")),
            "not an agent tool"
        );
    }

    #[test]
    fn stat_with_brackets_in_name() {
        let stat =
            "77 (tmux: server (1)) S 1 77 77 0 -1 4194560 1 2 3 4 5 6 7 8 20 0 1 0 123456 9 9";
        assert_eq!(parse_stat(stat), Some((1, 0, 123456)));
        assert_eq!(parse_stat("garbage"), None);
    }
}
