use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::Command;

pub fn cmd(program: &str, dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .with_context(|| format!("spawn {program}"))?;
    if !out.status.success() {
        bail!(
            "{program} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    cmd("git", dir, args)
}

pub fn gh(dir: &Path, args: &[&str]) -> Result<String> {
    cmd("gh", dir, args)
}

pub fn is_clean(dir: &Path) -> Result<bool> {
    Ok(git(dir, &["status", "--porcelain"])?.is_empty())
}

pub fn default_branch(repo: &Path) -> Result<String> {
    if let Ok(head) = git(
        repo,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    ) {
        return Ok(head.trim_start_matches("origin/").to_string());
    }
    for name in ["main", "master"] {
        if git(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("origin/{name}"),
            ],
        )
        .is_ok()
        {
            return Ok(name.to_string());
        }
    }
    bail!("no default branch on origin")
}

/// `owner/name` of `origin` when it is a GitHub repo; None for other hosts.
pub fn github_slug(repo: &Path) -> Option<String> {
    let url = git(repo, &["remote", "get-url", "origin"]).ok()?;
    // Asked by URL: left to guess, gh picks the parent project in a fork checkout.
    let query = [
        "repo",
        "view",
        &url,
        "--json",
        "nameWithOwner",
        "--jq",
        ".nameWithOwner",
    ];
    gh(repo, &query).ok().filter(|slug| !slug.is_empty())
}

pub fn open_pr_with_prefix(repo: &Path, slug: &str, prefix: &str) -> Result<bool> {
    let query = [
        "pr",
        "list",
        "--repo",
        slug,
        "--state",
        "open",
        "--json",
        "headRefName",
        "--jq",
        ".[].headRefName",
    ];
    Ok(gh(repo, &query)?
        .lines()
        .any(|head| head.starts_with(prefix)))
}
