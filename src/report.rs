use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset, Local};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Parent folder plus name, so `a/api` and `b/api` stay apart.
pub fn label(repo: &Path) -> String {
    let part = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    match (repo.parent().and_then(part), part(repo)) {
        (Some(parent), Some(name)) => format!("{parent}/{name}"),
        (None, Some(name)) => name,
        _ => String::new(),
    }
}

pub struct Night {
    pub dir: PathBuf,
    date: String,
    run: String,
    dry: bool,
    events: File,
    rows: Vec<(String, String, String)>,
}

impl Night {
    pub fn open(state: &Path, dry: bool) -> Result<Night> {
        let date = Local::now().format("%Y-%m-%d").to_string();
        let dir = state.join(&date);
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        let events = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("events.jsonl"))?;
        let run = Local::now().to_rfc3339();
        // A run that reports nothing still happened; history must be able to see it.
        writeln!(&events, "{}", json!({"run": run, "dry": dry}))?;
        Ok(Night {
            dir,
            date,
            run,
            dry,
            events,
            rows: vec![],
        })
    }

    pub fn event(&mut self, repo: &Path, step: &str, message: impl Into<String>) {
        let message = message.into();
        let repo = label(repo);
        eprintln!("{repo:>24}  {step:<8} {message}");
        let line = json!({"time": Local::now().to_rfc3339(), "run": self.run, "dry": self.dry, "repo": repo, "step": step, "message": message});
        if let Err(err) = writeln!(self.events, "{line}") {
            eprintln!("events.jsonl: {err}");
        }
        self.rows.push((repo, step.to_string(), message));
    }

    pub fn write_report(&self) -> Result<String> {
        let mut text = format!("# LastOut {} {}\n", self.date, Local::now().format("%H:%M"));
        let mut current: Option<&str> = None;
        for (repo, step, message) in &self.rows {
            if current != Some(repo) {
                text += &format!("\n## {}\n", if repo.is_empty() { "general" } else { repo });
                current = Some(repo);
            }
            text += &format!("- {step}: {message}\n");
        }
        // Appends, so a second run on the same day keeps the first run's report.
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("REPORT.md"))?;
        writeln!(file, "{text}")?;
        Ok(text)
    }
}

pub fn last_report(state: &Path) -> Result<String> {
    let mut nights: Vec<PathBuf> = std::fs::read_dir(state)
        .with_context(|| format!("no runs in {}", state.display()))?
        .filter_map(|e| Some(e.ok()?.path().join("REPORT.md")))
        .filter(|p| p.exists())
        .collect();
    nights.sort();
    let last = nights.last().context("no report yet")?;
    Ok(std::fs::read_to_string(last)?)
}

/// Posts the report to a Mattermost incoming webhook when LASTOUT_MATTERMOST_WEBHOOK is set.
pub fn send_to_mattermost(dir: &Path, report: &str) -> Result<()> {
    let Some(url) = std::env::var("LASTOUT_MATTERMOST_WEBHOOK")
        .ok()
        .filter(|u| !u.is_empty())
    else {
        return Ok(());
    };
    // Mattermost rejects posts above 16383 characters.
    let text: String = report.chars().take(16000).collect();
    let body = dir.join("mattermost.json");
    std::fs::write(&body, json!({ "text": text }).to_string())?;
    // The URL is the secret, so curl reads it from stdin; argv shows up in `ps`.
    let mut curl = Command::new("curl")
        .args(["--fail", "--silent", "--show-error", "--max-time", "30"])
        .args(["--header", "Content-Type: application/json"])
        .arg("--data-binary")
        .arg(format!("@{}", body.display()))
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .context("spawn curl")?;
    writeln!(curl.stdin.take().context("curl stdin")?, "url = \"{url}\"")?;
    anyhow::ensure!(curl.wait()?.success(), "curl could not post the report");
    Ok(())
}

type Line = (String, String, String);

/// What the last real run reported that the one before did not, and the other way round.
pub fn history(state: &Path) -> Result<String> {
    let mut runs: BTreeMap<DateTime<FixedOffset>, BTreeSet<Line>> = BTreeMap::new();
    let nights =
        std::fs::read_dir(state).with_context(|| format!("no runs in {}", state.display()))?;
    for night in nights.filter_map(Result::ok) {
        let events = std::fs::read_to_string(night.path().join("events.jsonl")).unwrap_or_default();
        for event in events
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        {
            let text = |key: &str| event[key].as_str().unwrap_or_default().to_string();
            // Dry runs say "would ...", which would show up as a change every time.
            if event["dry"] == true {
                continue;
            }
            if let Ok(run) = DateTime::parse_from_rfc3339(&text("run")) {
                let lines = runs.entry(run).or_default();
                if event.get("step").is_some() {
                    lines.insert((text("repo"), text("step"), text("message")));
                }
            }
        }
    }
    let mut last_two = runs.iter().rev().take(2);
    let (Some((new_time, new)), Some((old_time, old))) = (last_two.next(), last_two.next()) else {
        anyhow::bail!("history needs two real runs");
    };
    let stamp = |t: &DateTime<FixedOffset>| t.format("%Y-%m-%d %H:%M").to_string();
    Ok(diff(old, new, &stamp(old_time), &stamp(new_time)))
}

fn diff(old: &BTreeSet<Line>, new: &BTreeSet<Line>, old_time: &str, new_time: &str) -> String {
    let mut text = format!("# LastOut changes, {old_time} to {new_time}\n");
    let changed = new
        .difference(old)
        .map(|line| ('+', line))
        .chain(old.difference(new).map(|line| ('-', line)));
    let mut by_repo: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (sign, (repo, step, message)) in changed {
        let lines = by_repo.entry(repo).or_default();
        lines.push(format!("{sign} {step}: {message}\n"));
    }
    if by_repo.is_empty() {
        text += "\nNo changes.\n";
    }
    for (repo, lines) in by_repo {
        text += &format!("\n## {}\n", if repo.is_empty() { "general" } else { repo });
        text += &lines.concat();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_shows_only_what_changed() {
        let line = |repo: &str, message: &str| {
            (repo.to_string(), "vulns".to_string(), message.to_string())
        };
        let old = BTreeSet::from([line("a/x", "1 new"), line("a/y", "same")]);
        let new = BTreeSet::from([line("a/x", "2 new"), line("a/y", "same")]);
        let text = diff(&old, &new, "mon", "tue");
        assert!(
            text.contains("## a/x\n+ vulns: 2 new\n- vulns: 1 new\n"),
            "{text}"
        );
        assert!(!text.contains("a/y"));
        assert!(diff(&old, &old, "mon", "tue").contains("No changes."));
    }
}
