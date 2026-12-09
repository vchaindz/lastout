use super::Ctx;
use super::cleanup::parse_worktrees;
use crate::git::git;
use anyhow::Result;
use std::path::Path;

/// Read-only: what would be lost or forgotten if this machine died tonight.
pub fn run(ctx: &mut Ctx, repo: &Path) -> Result<()> {
    let mut found = vec![];
    for wt in parse_worktrees(&git(repo, &["worktree", "list", "--porcelain"])?) {
        let Ok(status) = git(&wt.path, &["status", "--porcelain"]) else {
            continue;
        };
        if !status.is_empty() {
            let name = wt.path.file_name().unwrap_or_default().to_string_lossy();
            found.push(format!("{} uncommitted in {name}", status.lines().count()));
        }
    }
    for branch in git(repo, &["branch", "--format=%(refname:short)"])?.lines() {
        let unpushed = git(repo, &["rev-list", "--count", branch, "--not", "--remotes"])?;
        if unpushed != "0" {
            found.push(format!("{unpushed} unpushed on {branch}"));
        }
    }
    let stashes = git(repo, &["stash", "list"])?.lines().count();
    if stashes > 0 {
        found.push(format!("{stashes} stashed"));
    }
    if !found.is_empty() {
        let more = match found.len().saturating_sub(6) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        found.truncate(6);
        ctx.night
            .event(repo, "leftovers", format!("{}{more}", found.join(", ")));
    }
    Ok(())
}
