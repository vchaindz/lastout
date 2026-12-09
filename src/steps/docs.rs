use super::{Ctx, agent_branch};
use crate::git::{default_branch, git, github_slug, open_pr_with_prefix};
use anyhow::Result;
use chrono::Local;
use std::path::Path;

pub fn run(ctx: &mut Ctx, repo: &Path) -> Result<()> {
    let Some(slug) = github_slug(repo) else {
        return Ok(());
    };
    let base = format!("origin/{}", default_branch(repo)?);
    let head = git(repo, &["rev-parse", &base])?;
    // A range, not dates: a branch merged today can carry commits dated last week.
    let log = match &ctx.seen.repo(repo).docs_base {
        Some(old) => {
            let range = format!("{old}..{head}");
            git(repo, &["log", "--no-merges", "--format=%h %s", &range]).unwrap_or_default()
        }
        None => String::new(),
    };
    if !log.is_empty() {
        if open_pr_with_prefix(repo, &slug, "lastout/docs-")? {
            return Ok(());
        }
        let task = format!(
            "These commits landed on {base} since the docs were last checked. Inspect them with `git show`.\n\
             <commits>\n{log}\n</commits>\n\
             Update CLAUDE.md and README.md only where these commits made them wrong or incomplete. \
             Do not create either file when it is missing. Touch no other file. When nothing needs to change, change nothing."
        );
        let branch = format!("lastout/docs-{}", Local::now().format("%Y-%m-%d"));
        agent_branch(
            ctx,
            repo,
            "docs",
            &branch,
            "Update CLAUDE.md and README",
            "Brings the docs in line with recent commits.",
            &task,
        )?;
    }
    if !ctx.dry {
        ctx.seen.repo(repo).docs_base = Some(head);
    }
    Ok(())
}
