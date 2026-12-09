use super::Ctx;
use crate::git::{git, is_clean};
use anyhow::Result;
use std::path::Path;

pub fn run(ctx: &mut Ctx, repo: &Path) -> Result<()> {
    git(repo, &["fetch", "--all", "--prune", "--quiet"])?;
    if !is_clean(repo)? {
        ctx.night
            .event(repo, "sync", "fetched only: checkout has local changes");
        return Ok(());
    }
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
        git(repo, &["pull", "--ff-only", "--quiet"])?;
        ctx.night
            .event(repo, "sync", format!("pulled {behind} commits"));
    }
    Ok(())
}
