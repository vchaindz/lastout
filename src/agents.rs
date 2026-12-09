use crate::steps::Ctx;
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, NaiveTime};
use std::fs::File;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
pub enum Role {
    Worker,
    Reviewer,
}

const LIMIT_PATTERNS: [&str; 5] = [
    "usage limit",
    "rate limit",
    "limit reached",
    "quota exceeded",
    "resource_exhausted",
];

// The user's own hooks and MCP servers are for interactive work; a Stop hook can keep a headless run going.
const NO_HOOKS: &str = r#"{"disableAllHooks":true}"#;

fn builtin(name: &str, role: Role) -> Option<Vec<String>> {
    let argv: &[&str] = match (name, role) {
        ("claude", Role::Worker) => &[
            "claude",
            "-p",
            "--settings",
            NO_HOOKS,
            "--strict-mcp-config",
            "--permission-mode",
            "acceptEdits",
            "--allowedTools",
            "Bash(npm:*)",
            "Bash(yarn:*)",
            "Bash(pnpm:*)",
            "Bash(cargo:*)",
            "Bash(go:*)",
            "Bash(pip:*)",
            "Bash(uv:*)",
            "--disallowedTools",
            "Bash(git push:*)",
            "Bash(gh:*)",
        ],
        ("claude", Role::Reviewer) => &[
            "claude",
            "-p",
            "--settings",
            NO_HOOKS,
            "--strict-mcp-config",
            "--allowedTools",
            "Read",
            "Grep",
            "Glob",
            "Bash(git diff:*)",
            "Bash(git log:*)",
        ],
        ("codex", Role::Worker) => &[
            "codex",
            "exec",
            "--sandbox",
            "workspace-write",
            "-c",
            "sandbox_workspace_write.network_access=true",
            "-",
        ],
        ("codex", Role::Reviewer) => &["codex", "exec", "--sandbox", "read-only", "-"],
        ("gemini", Role::Worker) => &["gemini", "--approval-mode", "auto_edit", "-p", ""],
        ("gemini", Role::Reviewer) => &["gemini", "--approval-mode", "plan", "-p", ""],
        _ => return None,
    };
    Some(argv.iter().map(|s| s.to_string()).collect())
}

fn is_limit(tail: &str) -> bool {
    let tail = tail.to_lowercase();
    LIMIT_PATTERNS.iter().any(|p| tail.contains(p))
}

fn tail(text: &str) -> &str {
    let mut start = text.len().saturating_sub(3000);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

const MAX_WAITS: usize = 2;

/// Runs the first usable agent for the role and returns its name and stdout.
pub fn run(
    ctx: &mut Ctx,
    repo: &Path,
    role: Role,
    cwd: &Path,
    prompt: &str,
    not: Option<&str>,
) -> Result<(String, String)> {
    let names = if role == Role::Worker {
        ctx.cfg.worker.clone()
    } else {
        ctx.cfg.reviewer.clone()
    };
    let names: Vec<&String> = names.iter().filter(|n| Some(n.as_str()) != not).collect();
    for waits in 0..=MAX_WAITS {
        for name in names.iter().copied() {
            match ctx.limited.get(name) {
                Some(Some(reset)) if Local::now() >= *reset => drop(ctx.limited.remove(name)),
                Some(_) => continue,
                None => {}
            }
            let custom = ctx.cfg.agents.get(name).and_then(|a| {
                if role == Role::Worker {
                    a.worker.clone()
                } else {
                    a.reviewer.clone()
                }
            });
            let Some(argv) = custom.or_else(|| builtin(name, role)) else {
                bail!("unknown agent {name}")
            };
            if ctx.deadline.is_some_and(|d| Local::now() >= d) {
                bail!("past the configured end time");
            }
            let mut timeout = Duration::from_secs(ctx.cfg.run_minutes * 60);
            if let Some(left) = ctx.deadline.and_then(|d| (d - Local::now()).to_std().ok()) {
                timeout = timeout.min(left);
            }

            ctx.runs += 1;
            let logs = ctx.night.dir.join("logs");
            std::fs::create_dir_all(&logs)?;
            let base = logs.join(format!("{:02}-{name}", ctx.runs));
            let (input, out, err) = (
                base.with_extension("in"),
                base.with_extension("out"),
                base.with_extension("err"),
            );
            std::fs::write(&input, prompt)?;
            // Prompt goes through a file on stdin: not visible in `ps`, and no pipe to deadlock on.
            let spawned = Command::new(&argv[0])
                .args(&argv[1..])
                .current_dir(cwd)
                .env("CI", "1")
                .env("LASTOUT", "1")
                .stdin(File::open(&input)?)
                .stdout(File::create(&out)?)
                .stderr(File::create(&err)?)
                .process_group(0)
                .spawn();
            let child = match spawned {
                Ok(child) => child,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e).with_context(|| format!("spawn {name}")),
            };
            let finished = wait(child, timeout)?;
            let stdout = std::fs::read_to_string(&out).unwrap_or_default();
            let stderr = std::fs::read_to_string(&err).unwrap_or_default();
            match finished {
                Some(true) => return Ok((name.clone(), stdout)),
                None => bail!(
                    "{name} timed out after {} minutes; log {}",
                    timeout.as_secs() / 60,
                    err.display()
                ),
                Some(false) if is_limit(tail(&stdout)) || is_limit(tail(&stderr)) => {
                    let said = format!("{}\n{}", tail(&stdout), tail(&stderr));
                    let reset = reset_time(&said, Local::now());
                    ctx.limited.insert(name.clone(), reset);
                    let when = reset.map(|t| format!(", resets {}", t.format("%H:%M")));
                    ctx.night.event(
                        repo,
                        "agents",
                        format!(
                            "{name} hit its usage limit{}; handing over",
                            when.unwrap_or_default()
                        ),
                    );
                }
                Some(false) => bail!(
                    "{name} failed: {}; log {}",
                    tail(&stderr)
                        .lines()
                        .last()
                        .or_else(|| tail(&stdout).lines().last())
                        .unwrap_or(""),
                    err.display()
                ),
            }
        }
        // Everyone is limited. Waiting pays off only when a reset is known and falls inside the night.
        let latest = ctx
            .deadline
            .unwrap_or_else(|| Local::now() + chrono::Duration::hours(6));
        let reset = names
            .iter()
            .filter_map(|n| ctx.limited.get(*n).copied().flatten())
            .min();
        match reset {
            Some(reset) if reset <= latest && waits < MAX_WAITS => {
                ctx.night.event(
                    repo,
                    "agents",
                    format!(
                        "all agents at their limit; waiting until {}",
                        reset.format("%H:%M")
                    ),
                );
                std::thread::sleep((reset - Local::now()).to_std().unwrap_or_default());
            }
            _ => break,
        }
    }
    bail!("no agent available")
}

/// Reset time from a limit message: "try again in 2h 30m", "resets at 3pm", "at 15:00".
fn reset_time(text: &str, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let words: Vec<String> = text
        .to_lowercase()
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string())
        .collect();
    for (i, word) in words.iter().enumerate() {
        let rest = &words[i + 1..];
        if word == "in"
            && let Some(wait) = duration(rest)
        {
            return Some(now + wait);
        }
        if matches!(word.as_str(), "at" | "resets" | "reset")
            && let Some(time) = clock_time(rest)
        {
            return crate::next(time, now);
        }
    }
    None
}

fn duration(words: &[String]) -> Option<chrono::Duration> {
    let (mut total, mut pending) = (0, None);
    for word in words.iter().filter(|w| *w != "and") {
        let digits: String = word.chars().take_while(char::is_ascii_digit).collect();
        let unit = &word[digits.len()..];
        let (number, unit) = match (digits.parse::<i64>().ok(), pending.take()) {
            (Some(number), _) if unit.is_empty() => {
                pending = Some(number);
                continue;
            }
            (Some(number), _) => (number, unit),
            (None, Some(number)) => (number, word.as_str()),
            (None, None) => break,
        };
        total += number
            * match unit {
                "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
                "m" | "min" | "mins" | "minute" | "minutes" => 60,
                "s" | "sec" | "secs" | "second" | "seconds" => 1,
                _ => break,
            };
    }
    (total > 0).then(|| chrono::Duration::seconds(total))
}

fn clock_time(words: &[String]) -> Option<NaiveTime> {
    let mut text = words.first()?.clone();
    if let Some(half) = words.get(1).filter(|w| *w == "am" || *w == "pm") {
        text += half;
    }
    let (clock, half) = match text.strip_suffix("am").or_else(|| text.strip_suffix("pm")) {
        Some(clock) => (clock, Some(text.ends_with("pm"))),
        None => (text.as_str(), None),
    };
    let (hour, minute) = clock.split_once(':').unwrap_or((clock, "0"));
    // A bare number without am, pm or minutes is too weak a sign: "at 3 files".
    if half.is_none() && !clock.contains(':') {
        return None;
    }
    let hour: u32 = hour.parse().ok()?;
    let hour = match half {
        Some(pm) => hour % 12 + if pm { 12 } else { 0 },
        None => hour,
    };
    NaiveTime::from_hms_opt(hour, minute.parse().ok()?, 0)
}

/// Some(success) when the child exits in time, None after killing its process group.
fn wait(mut child: Child, timeout: Duration) -> Result<Option<bool>> {
    let end = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status.success()));
        }
        if Instant::now() >= end {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let group = format!("-{}", child.id());
    let signal = |sig: &str| drop(Command::new("kill").args([sig, "--", &group]).status());
    signal("-TERM");
    for _ in 0..50 {
        if child.try_wait()?.is_some() {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    signal("-KILL");
    child.wait()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_kills_the_whole_process_group() {
        let child = Command::new("sh")
            .args(["-c", "sleep 30 & sleep 30"])
            .process_group(0)
            .spawn()
            .unwrap();
        let group = format!("-{}", child.id());
        let started = Instant::now();
        assert_eq!(wait(child, Duration::from_millis(300)).unwrap(), None);
        assert!(started.elapsed() < Duration::from_secs(5));
        let alive = Command::new("kill")
            .args(["-0", "--", &group])
            .output()
            .unwrap();
        assert!(!alive.status.success(), "background sleep must be gone too");
    }

    #[test]
    fn reset_time_from_limit_messages() {
        let now = Local::now();
        let wait = |text: &str| reset_time(text, now).map(|t| (t - now).num_seconds());
        assert_eq!(
            wait("usage limit reached, try again in 2h 30m."),
            Some(9000)
        );
        assert_eq!(wait("Try again in 2 hours and 30 minutes"), Some(9000));
        assert_eq!(wait("try again in 2 seconds"), Some(2));
        assert_eq!(wait("failed in 3 files"), None);
        assert_eq!(wait("looked at 3 files"), None);
        let clock = |text: &str| reset_time(text, now).map(|t| t.time());
        assert_eq!(
            clock("Your limit resets at 3pm (Europe/Zurich)"),
            NaiveTime::from_hms_opt(15, 0, 0)
        );
        assert_eq!(
            clock("limit reached, resets 12:05 am"),
            NaiveTime::from_hms_opt(0, 5, 0)
        );
        assert_eq!(
            clock("try again at 15:30."),
            NaiveTime::from_hms_opt(15, 30, 0)
        );
    }

    #[test]
    fn limit_patterns() {
        assert!(is_limit(
            "Error: You've hit your usage limit. Try again at 3am."
        ));
        assert!(is_limit("429 RESOURCE_EXHAUSTED"));
        assert!(!is_limit("error: file not found"));
    }

    #[test]
    fn tail_respects_char_boundaries() {
        let text = "é".repeat(4000);
        assert!(tail(&text).len() <= 3000);
    }

    #[test]
    fn every_builtin_has_both_roles() {
        for name in ["claude", "codex", "gemini"] {
            assert!(
                builtin(name, Role::Worker).is_some() && builtin(name, Role::Reviewer).is_some()
            );
        }
    }
}
