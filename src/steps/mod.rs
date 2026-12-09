pub mod cleanup;
pub mod disk;
pub mod docs;
pub mod issues;
pub mod leftovers;
pub mod processes;
pub mod prs;
pub mod review;
pub mod sync;
pub mod update;
pub mod vulns;

use crate::agents::{self, Role};
use crate::config::Config;
use crate::git::{default_branch, gh, git, github_slug, is_clean};
use crate::report::{Night, label};
use anyhow::{Context, Result};
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

pub struct Ctx {
    pub cfg: Config,
    pub night: Night,
    pub dry: bool,
    pub seen: Seen,
    /// Agents at their usage limit, with the reset time when the tool named one.
    pub limited: HashMap<String, Option<DateTime<Local>>>,
    pub deadline: Option<DateTime<Local>>,
    pub runs: u32,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Seen {
    pub repos: BTreeMap<String, RepoSeen>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RepoSeen {
    pub issues_since: Option<DateTime<Utc>>,
    pub issue_failures: BTreeMap<u64, u8>,
    pub docs_base: Option<String>,
    pub vulns: BTreeSet<String>,
    pub vulns_tried: BTreeSet<String>,
    pub pr_repairs: BTreeSet<u64>,
    pub reviewed_until: Option<DateTime<Utc>>,
    /// Commits of the last review: git compares times by the second, so the boundary needs names.
    pub reviewed: BTreeSet<String>,
}

impl Seen {
    pub fn load(state: &Path) -> Seen {
        std::fs::read_to_string(state.join("seen.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, state: &Path) -> Result<()> {
        Ok(std::fs::write(
            state.join("seen.json"),
            serde_json::to_string_pretty(self)?,
        )?)
    }

    pub fn repo(&mut self, repo: &Path) -> &mut RepoSeen {
        self.repos
            .entry(repo.to_string_lossy().into_owned())
            .or_default()
    }
}

pub fn human(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b => format!("{} MB", b >> 20),
    }
}

pub const RULES: &str = "You run unattended overnight. Nobody can answer questions. Work only inside the current directory. \
Do not push, do not open pull requests, do not touch git remotes. Make the smallest change that does the job and follow the repo's own conventions.";

/// Worker edits on a fresh worktree branch, reviewer judges the diff, LastOut pushes a draft PR on approval.
/// Ok(false) means the branch already existed and nothing was done.
pub fn agent_branch(
    ctx: &mut Ctx,
    repo: &Path,
    step: &str,
    branch: &str,
    title: &str,
    body: &str,
    task: &str,
) -> Result<bool> {
    let default = default_branch(repo)?;
    let base = format!("origin/{default}");
    let exists =
        |reference: &str| git(repo, &["rev-parse", "--verify", "--quiet", reference]).is_ok();
    if exists(&format!("refs/heads/{branch}")) || exists(&format!("refs/remotes/origin/{branch}")) {
        return Ok(false);
    }
    if ctx.dry {
        ctx.night.event(
            repo,
            step,
            format!("would prepare draft PR \"{title}\" on {branch}"),
        );
        return Ok(true);
    }
    let folder = format!("{}-{branch}", label(repo)).replace('/', "-");
    let wt = ctx.night.dir.join("wt").join(folder);
    let drop_wt = || git(repo, &["worktree", "remove", &wt.to_string_lossy()]);
    git(
        repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            branch,
            &wt.to_string_lossy(),
            &base,
        ],
    )?;

    let worker = match agents::run(
        ctx,
        repo,
        Role::Worker,
        &wt,
        &format!("{RULES}\n\n{task}"),
        None,
    ) {
        Ok((worker, _)) => worker,
        Err(err) => {
            // A leftover branch would make every later night skip this task.
            let _ = git(
                repo,
                &["worktree", "remove", "--force", &wt.to_string_lossy()],
            );
            let _ = git(repo, &["branch", "-D", branch]);
            return Err(err);
        }
    };
    // The worker's result exists from here on, so a problem keeps the branch and goes to the report.
    let outcome = (|| -> Result<String> {
        Ok(match judge(ctx, repo, &wt, &base, title, &worker)? {
            Change::None => {
                drop_wt()?;
                git(repo, &["branch", "-D", branch])?;
                format!("{worker} made no changes for \"{title}\"")
            }
            Change::Unreviewed(why) => {
                // The commit lives on the branch; the checkout would only fill the disk.
                let _ = drop_wt();
                format!("{branch} kept local, not reviewed: {why}")
            }
            Change::Rejected { reviewer, why } => {
                let _ = drop_wt();
                format!("{branch} kept local, {reviewer} rejected: {why}")
            }
            Change::Approved { reviewer, review } => {
                let slug = github_slug(repo).context("origin is not a GitHub repo")?;
                git(&wt, &["push", "--quiet", "-u", "origin", branch])?;
                let body = format!(
                    "{body}\n\n## Review by {reviewer}\n\n{review}\n\nPrepared overnight by LastOut, written by {worker}."
                );
                let url = gh(
                    &wt,
                    &[
                        "pr", "create", "--repo", &slug, "--draft", "--base", &default, "--head",
                        branch, "--title", title, "--body", &body,
                    ],
                )?;
                format!("draft PR {}", url.lines().last().unwrap_or(&url))
            }
        })
    })();
    let message = outcome.unwrap_or_else(|err| format!("{branch} kept, finish by hand: {err:#}"));
    ctx.night.event(repo, step, message);
    Ok(true)
}

pub enum Change {
    None,
    Unreviewed(String),
    Rejected { reviewer: String, why: String },
    Approved { reviewer: String, review: String },
}

/// Commits what the worker left in `wt`, then lets a different agent judge `git diff {base}...HEAD`.
pub fn judge(
    ctx: &mut Ctx,
    repo: &Path,
    wt: &Path,
    base: &str,
    title: &str,
    worker: &str,
) -> Result<Change> {
    if !is_clean(wt)? {
        git(wt, &["add", "-A"])?;
        git(wt, &["commit", "--quiet", "-m", title])?;
    }
    if git(wt, &["rev-list", "--count", &format!("{base}..HEAD")])? == "0" {
        return Ok(Change::None);
    }
    let review = format!(
        "Review the change `git diff {base}...HEAD` in this repository. It claims to do this: {title}\n\
         Answer with APPROVE or REJECT alone on the first line, then at most ten short findings. \
         REJECT when the change is wrong, unsafe, or unrelated to its claim. Do not edit files."
    );
    let (reviewer, text) = match agents::run(ctx, repo, Role::Reviewer, wt, &review, Some(worker)) {
        Ok(result) => result,
        Err(err) => return Ok(Change::Unreviewed(format!("{err:#}"))),
    };
    if text.trim_start().starts_with("APPROVE") {
        return Ok(Change::Approved {
            reviewer,
            review: text.trim().to_string(),
        });
    }
    let why = text
        .lines()
        .find(|l| !l.trim().is_empty() && !l.contains("REJECT"))
        .unwrap_or("no reason given");
    Ok(Change::Rejected {
        reviewer,
        why: why.trim().to_string(),
    })
}
