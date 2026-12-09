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

/// Posts the report to Mattermost: as a bot with the report attached as a file when
/// LASTOUT_MATTERMOST_URL, _TOKEN and _CHANNEL are set, else to the webhook in LASTOUT_MATTERMOST_WEBHOOK.
pub fn send_to_mattermost(dir: &Path, report: &str) -> Result<()> {
    let var = |name: &str| {
        std::env::var(format!("LASTOUT_MATTERMOST_{name}"))
            .ok()
            .filter(|v| !v.is_empty())
    };
    let body = dir.join("mattermost.json");
    let json_body = [
        "--header",
        "Content-Type: application/json",
        "--data-binary",
    ];
    if let (Some(url), Some(token), Some(channel)) = (var("URL"), var("TOKEN"), var("CHANNEL")) {
        let api = format!("{}/api/v4", url.trim_end_matches('/'));
        let auth = format!("header = \"Authorization: Bearer {token}\"");
        let file = dir.join("lastout-report.html");
        std::fs::write(&file, html(report))?;
        let uploaded = curl(
            &[
                "--form-string",
                &format!("channel_id={channel}"),
                "--form",
                &format!("files=@{}", file.display()),
            ],
            &[&format!("url = \"{api}/files\""), &auth],
        )?;
        let uploaded: Value = serde_json::from_str(&uploaded).context("file upload answer")?;
        let id = uploaded["file_infos"][0]["id"]
            .as_str()
            .context("file upload gave no file id")?;
        let lines = report.lines().filter(|l| l.starts_with("- ")).count();
        let repos = report.lines().filter(|l| l.starts_with("## ")).count();
        let heading = report
            .lines()
            .next()
            .unwrap_or("LastOut")
            .trim_start_matches("# ");
        let message =
            format!("**{heading}**: {lines} lines in {repos} sections, full report attached.");
        std::fs::write(
            &body,
            json!({ "channel_id": channel, "message": message, "file_ids": [id] }).to_string(),
        )?;
        curl(
            &[&json_body[..], &[&format!("@{}", body.display())]].concat(),
            &[&format!("url = \"{api}/posts\""), &auth],
        )?;
        return Ok(());
    }
    let Some(url) = var("WEBHOOK") else {
        return Ok(());
    };
    // Mattermost rejects posts above 16383 characters.
    let text: String = report.chars().take(16000).collect();
    std::fs::write(&body, json!({ "text": text }).to_string())?;
    curl(
        &[&json_body[..], &[&format!("@{}", body.display())]].concat(),
        &[&format!("url = \"{url}\"")],
    )?;
    Ok(())
}

fn html(report: &str) -> String {
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let mut body = String::new();
    let mut in_list = false;
    for line in report.lines() {
        let item = line.strip_prefix("- ");
        if in_list && item.is_none() {
            body += "</ul>\n";
            in_list = false;
        }
        if let Some(item) = item {
            if !in_list {
                body += "<ul>\n";
                in_list = true;
            }
            let (step, message) = item.split_once(": ").unwrap_or(("", item));
            body += &format!("<li><b>{}</b> {}</li>\n", escape(step), escape(message));
        } else if let Some(title) = line.strip_prefix("## ") {
            body += &format!("<h2>{}</h2>\n", escape(title));
        } else if let Some(title) = line.strip_prefix("# ") {
            body += &format!("<h1>{}</h1>\n", escape(title));
        }
    }
    if in_list {
        body += "</ul>\n";
    }
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>LastOut report</title>\n<style>body{{font:15px/1.5 system-ui,sans-serif;max-width:60em;margin:2em auto;padding:0 1em}}h2{{font-size:1.1em;border-bottom:1px solid #ccc;margin-top:1.5em}}li{{margin:.2em 0;overflow-wrap:anywhere}}</style></head><body>\n{body}</body></html>\n"
    )
}

/// Runs curl with the secret lines on stdin as a config file; argv shows up in `ps`.
fn curl(args: &[&str], secret_config: &[&str]) -> Result<String> {
    anyhow::ensure!(
        secret_config
            .iter()
            .all(|line| line.matches('"').count() == 2 && !line.contains(['\n', '\\'])),
        "Mattermost setting contains a quote, backslash or line break"
    );
    let mut curl = Command::new("curl")
        .args(["--fail", "--silent", "--show-error", "--max-time", "30"])
        .args(args)
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("spawn curl")?;
    curl.stdin
        .take()
        .context("curl stdin")?
        .write_all(secret_config.join("\n").as_bytes())?;
    let out = curl.wait_with_output()?;
    anyhow::ensure!(out.status.success(), "curl could not reach Mattermost");
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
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

    #[test]
    fn html_escapes_and_groups_lines() {
        let page = html(
            "# LastOut 1\n\n## a/x\n- sync: pulled <b> & more\n- vulns: 1 new\n\n## a/y\n- sync: ok\n",
        );
        assert!(page.contains("<h2>a/x</h2>\n<ul>\n<li><b>sync</b> pulled &lt;b&gt; &amp; more</li>\n<li><b>vulns</b> 1 new</li>\n</ul>\n<h2>a/y</h2>"), "{page}");
        assert!(page.ends_with("</ul>\n</body></html>\n"), "{page}");
    }
}
