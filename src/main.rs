mod agents;
mod config;
mod discover;
mod git;
mod report;
mod steps;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Local, NaiveTime};
use clap::{Parser, Subcommand};
use config::{Config, expand, state_dir};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use steps::{Ctx, Seen};

type Step = fn(&mut Ctx, &Path) -> Result<()>;
const REPO_STEPS: [(&str, Step); 8] = [
    ("sync", steps::sync::run),
    ("cleanup", steps::cleanup::run),
    ("leftovers", steps::leftovers::run),
    ("vulns", steps::vulns::run),
    ("issues", steps::issues::run),
    ("docs", steps::docs::run),
    ("review", steps::review::run),
    ("prs", steps::prs::run),
];
const GLOBAL_STEPS: [&str; 3] = ["processes", "disk", "update"];

fn step_names() -> Vec<&'static str> {
    let repo_steps = REPO_STEPS.iter().map(|(name, _)| *name);
    repo_steps.chain(GLOBAL_STEPS).collect()
}

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the night's maintenance over the configured or discovered repos
    Run {
        /// Print every delete, push and PR instead of doing it
        #[arg(long)]
        dry_run: bool,
        /// Comma-separated steps to run
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
        /// Stop starting agent work at this local time, HH:MM
        #[arg(long)]
        until: Option<String>,
        /// Repos or parent folders; overrides `folders` in the config
        paths: Vec<String>,
    },
    /// List discovered repos and why each was kept or dropped
    Repos { paths: Vec<String> },
    /// Print the last report
    Report,
    /// Show what changed between the last two real runs
    History,
    /// Install a systemd user timer that runs `lastout run` daily
    Install {
        /// Local start time, HH:MM
        #[arg(long)]
        at: String,
    },
    /// Remove the systemd user timer
    Uninstall,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = Config::load()?;
    let state = state_dir()?;
    match cli.command {
        Command::Run {
            dry_run,
            only,
            until,
            paths,
        } => run(cfg, &state, dry_run, &only, until, &paths),
        Command::Install { at } => install(&at),
        Command::Uninstall => uninstall(),
        Command::Repos { paths } => {
            let found = discover::discover(&cfg, &paths, &state);
            for repo in &found.kept {
                println!("keep  {}", repo.display());
            }
            for (path, reason) in &found.dropped {
                println!("drop  {}  ({reason})", path.display());
            }
            Ok(())
        }
        Command::History => {
            print!("{}", report::history(&state)?);
            Ok(())
        }
        Command::Report => {
            print!("{}", report::last_report(&state)?);
            Ok(())
        }
    }
}

fn clock(text: &str) -> Result<NaiveTime> {
    NaiveTime::parse_from_str(text, "%H:%M").with_context(|| format!("{text} is not HH:MM"))
}

fn next(time: NaiveTime, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let today = now
        .date_naive()
        .and_time(time)
        .and_local_timezone(Local)
        .earliest()?;
    Some(if today > now {
        today
    } else {
        today + Duration::days(1)
    })
}

fn run(
    mut cfg: Config,
    state: &Path,
    dry: bool,
    only: &[String],
    until: Option<String>,
    paths: &[String],
) -> Result<()> {
    let names = step_names();
    let asked = only.iter().map(|s| ("--only", s));
    let switched_off = cfg
        .repo
        .iter()
        .flat_map(|r| &r.off)
        .map(|s| ("config `off`", s));
    if let Some((place, unknown)) = asked
        .chain(switched_off)
        .find(|(_, s)| !names.contains(&s.as_str()))
    {
        bail!(
            "unknown step {unknown} in {place}; steps are {}",
            names.join(", ")
        );
    }
    let report_only = !dry && !cfg.armed;
    let dry = dry || !cfg.armed;
    let deadline = match until.or(cfg.until.take()) {
        Some(text) => next(clock(&text)?, Local::now()),
        None => None,
    };
    std::fs::create_dir_all(state)?;
    let lock = std::fs::File::create(state.join("lock"))?;
    lock.try_lock()
        .ok()
        .context("another lastout run holds the lock")?;

    let clones = std::mem::take(&mut cfg.clone);
    let mut ctx = Ctx {
        night: report::Night::open(state, dry)?,
        dry,
        seen: Seen::load(state),
        limited: HashMap::new(),
        deadline,
        runs: 0,
        cfg,
    };
    let general = Path::new("");
    if report_only {
        let config = Config::path()?;
        ctx.night.event(
            general,
            "report-only",
            format!(
                "add `armed = true` to {} to let LastOut make changes",
                config.display()
            ),
        );
    }
    let wanted = |step: &str| only.is_empty() || only.iter().any(|s| s == step);

    for spec in &clones {
        let path = expand(&spec.path);
        if path.exists() {
            continue;
        }
        if dry {
            ctx.night.event(
                general,
                "clone",
                format!("would clone {} to {}", spec.url, path.display()),
            );
        } else {
            let result = git::git(
                Path::new("."),
                &["clone", "--quiet", &spec.url, &path.to_string_lossy()],
            );
            let message = result.map_or_else(
                |err| format!("failed: {err:#}"),
                |_| format!("cloned {}", spec.url),
            );
            ctx.night.event(general, "clone", message);
        }
    }

    let needs_gh = ["issues", "docs", "prs"].iter().any(|step| wanted(step));
    if needs_gh && git::gh(Path::new("."), &["auth", "status"]).is_err() {
        ctx.night.event(
            general,
            "skipped",
            "gh is not logged in: no issues, no docs PRs, no PR watch",
        );
    }
    let busy = |reason: &str| reason.starts_with("agent session");
    let run_steps = |ctx: &mut Ctx, repo: &Path| {
        for (name, step) in REPO_STEPS {
            let off = ctx
                .cfg
                .repo_spec(repo)
                .is_some_and(|spec| spec.off.iter().any(|s| s == name));
            if wanted(name)
                && !off
                && let Err(err) = step(ctx, repo)
            {
                ctx.night.event(repo, name, format!("failed: {err:#}"));
            }
        }
    };
    let found = discover::discover(&ctx.cfg, paths, state);
    for (path, reason) in &found.dropped {
        if !paths.is_empty() && !busy(reason) {
            ctx.night.event(path, "skipped", reason.as_str());
        }
    }
    for repo in &found.kept {
        run_steps(&mut ctx, repo);
    }
    // Repos in use at the start get a second look now; our own agent runs make finished repos look busy.
    let later = discover::discover(&ctx.cfg, paths, state);
    for repo in later.kept.iter().filter(|r| !found.kept.contains(r)) {
        run_steps(&mut ctx, repo);
    }
    for (path, reason) in &later.dropped {
        if busy(reason) && !found.kept.contains(path) {
            ctx.night.event(path, "skipped", reason.as_str());
        }
    }
    if wanted("processes") {
        steps::processes::run(&mut ctx);
    }
    if wanted("disk") {
        steps::disk::run(&mut ctx, &found.kept);
    }
    if wanted("update") {
        steps::update::run(&mut ctx);
    }
    if !dry {
        ctx.seen.save(state)?;
    }
    let text = ctx.night.write_report()?;
    print!("{text}");
    if !dry && let Err(err) = report::send_to_mattermost(&ctx.night.dir, &text) {
        eprintln!("mattermost: {err:#}");
    }
    Ok(())
}

fn unit_dir() -> Result<PathBuf> {
    Ok(dirs::config_dir()
        .context("no config directory")?
        .join("systemd/user"))
}

fn systemctl(args: &[&str]) -> Result<()> {
    git::cmd("systemctl", Path::new("."), &[&["--user"], args].concat()).map(drop)
}

fn install(at: &str) -> Result<()> {
    let at = clock(at)?.format("%H:%M");
    let exe = std::env::current_exe()?;
    let dir = unit_dir()?;
    std::fs::create_dir_all(&dir)?;
    // systemd user units do not see the shell PATH, where node-installed agent CLIs live.
    let path = std::env::var("PATH").unwrap_or_default();
    let service = format!(
        "[Unit]\nDescription=LastOut maintenance run\n\n[Service]\nType=oneshot\nTimeoutStartSec=12h\nEnvironmentFile=-%h/.config/lastout/env\nEnvironment=PATH={path}\nExecStart={} run\n",
        exe.display()
    );
    let timer = format!(
        "[Unit]\nDescription=LastOut nightly run\n\n[Timer]\nOnCalendar=*-*-* {at}:00\n\n[Install]\nWantedBy=timers.target\n"
    );
    std::fs::write(dir.join("lastout.service"), service)?;
    std::fs::write(dir.join("lastout.timer"), timer)?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", "lastout.timer"])?;
    println!("lastout runs daily at {at}; units in {}", dir.display());
    Ok(())
}

fn uninstall() -> Result<()> {
    let dir = unit_dir()?;
    systemctl(&["disable", "--now", "lastout.timer"])?;
    for unit in ["lastout.service", "lastout.timer"] {
        std::fs::remove_file(dir.join(unit))?;
    }
    systemctl(&["daemon-reload"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn until_in_the_past_means_tomorrow() {
        let now = Local::now();
        let earlier = (now - Duration::minutes(5)).time();
        let later = (now + Duration::minutes(5)).time();
        assert!(next(earlier, now).unwrap() > now + Duration::hours(23));
        // Skips the minutes around midnight, where "later" wraps to the next day.
        if later > now.time() {
            assert!(next(later, now).unwrap() < now + Duration::minutes(6));
        }
        assert!(clock("7pm").is_err());
    }
}
