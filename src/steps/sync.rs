use super::Ctx;
use crate::git::git;
use anyhow::Result;
use std::path::Path;

pub fn run(ctx: &mut Ctx, repo: &Path) -> Result<()> {
    git(repo, &["fetch", "--all", "--prune", "--quiet"])?;
    let Ok(behind) = git(repo, &["rev-list", "--count", "HEAD..@{upstream}"]) else {
        ctx.night
            .event(repo, "sync", "fetched only: current branch has no upstream");
        return Ok(());
    };
    if behind == "0" {
        ctx.night.event(repo, "sync", "up to date");
    } else if ctx.dry {
        ctx.night
            .event(repo, "sync", format!("would pull {behind} commits"));
    } else {
        // Git refuses by itself when a local change or a diverged branch stands in the way.
        let message = match git(repo, &["pull", "--ff-only", "--quiet"]) {
            Ok(_) => format!("pulled {behind} commits"),
            Err(_) => {
                format!("fetched only: local changes or commits block the pull of {behind} commits")
            }
        };
        ctx.night.event(repo, "sync", message);
    }
    Ok(())
}
