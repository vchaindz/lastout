use super::Ctx;
use super::disk::BUILD_OUTPUT;
use crate::git::{default_branch, gh, git};
use anyhow::Result;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub locked: bool,
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Delete,
    Keep(&'static str),
}

// A never-pushed branch at an old commit also counts as merged, so plain branches need a gone upstream.
fn verdict(
    worktree: bool,
    in_merged_set: bool,
    upstream_gone: bool,
    merged_pr_at_tip: impl FnOnce() -> bool,
) -> Verdict {
    if in_merged_set && (worktree || upstream_gone) {
        Verdict::Delete
    } else if in_merged_set {
        Verdict::Keep("never pushed")
    } else if upstream_gone && merged_pr_at_tip() {
        Verdict::Delete
    } else {
        Verdict::Keep("not merged")
    }
}

// `git worktree remove` deletes ignored files too, so only ignored build output may go with it.
fn blocker(status: &str) -> Option<&'static str> {
    status
        .lines()
        .find_map(|line| match line.strip_prefix("!! ") {
            None => Some("has local changes"),
            Some(path)
                if Path::new(path)
                    .components()
                    .any(|part| BUILD_OUTPUT.iter().any(|name| part.as_os_str() == *name)) =>
            {
                None
            }
            Some(_) => Some("has ignored files"),
        })
}

pub fn run(ctx: &mut Ctx, repo: &Path) -> Result<()> {
    if !ctx.dry {
        git(repo, &["worktree", "prune"])?;
    }
    let default = default_branch(repo)?;
    let lines = |args: &[&str]| -> Result<Vec<String>> {
        Ok(git(repo, args)?.lines().map(str::to_string).collect())
    };
    let merged: HashSet<String> = lines(&[
        "branch",
        "--merged",
        &format!("origin/{default}"),
        "--format=%(refname:short)",
    ])?
    .into_iter()
    .collect();
    let gone: HashSet<String> = lines(&[
        "for-each-ref",
        "--format=%(refname:short) %(upstream:track)",
        "refs/heads",
    ])?
    .iter()
    .filter_map(|l| l.strip_suffix(" [gone]").map(str::to_string))
    .collect();
    let squashed = |branch: &str| {
        let tip = git(repo, &["rev-parse", branch]).unwrap_or_default();
        gh(
            repo,
            &[
                "pr",
                "list",
                "--head",
                branch,
                "--state",
                "merged",
                "--json",
                "headRefOid",
                "--jq",
                ".[].headRefOid",
            ],
        )
        .is_ok_and(|shas| !tip.is_empty() && shas.lines().any(|sha| sha == tip))
    };

    let worktrees = parse_worktrees(&git(repo, &["worktree", "list", "--porcelain"])?);
    let mut checked_out: HashSet<String> =
        worktrees.iter().filter_map(|w| w.branch.clone()).collect();
    checked_out.insert(default.clone());

    for wt in worktrees.iter().skip(1) {
        let name = wt.path.display();
        let Some(branch) = &wt.branch else {
            ctx.night.event(
                repo,
                "cleanup",
                format!("kept worktree {name}: detached HEAD"),
            );
            continue;
        };
        let decision = if branch == &default {
            Verdict::Keep("default branch")
        } else if wt.locked {
            Verdict::Keep("locked")
        } else if let Some(why) = git(&wt.path, &["status", "--porcelain", "--ignored"])
            .map_or(Some("has local changes"), |status| blocker(&status))
        {
            Verdict::Keep(why)
        } else {
            verdict(true, merged.contains(branch), gone.contains(branch), || {
                squashed(branch)
            })
        };
        match decision {
            Verdict::Keep(why) => {
                ctx.night
                    .event(repo, "cleanup", format!("kept worktree {name}: {why}"))
            }
            _ if ctx.dry => ctx.night.event(
                repo,
                "cleanup",
                format!("would remove worktree {name} and branch {branch}"),
            ),
            _ => {
                // `-D` because `-d` re-checks against the current checkout, not the default branch.
                let removed = git(repo, &["worktree", "remove", &wt.path.to_string_lossy()])
                    .and_then(|_| git(repo, &["branch", "-D", branch]));
                let message = match removed {
                    Ok(_) => format!("removed worktree {name} and branch {branch}"),
                    Err(err) => format!("could not remove worktree {name}: {err:#}"),
                };
                ctx.night.event(repo, "cleanup", message);
            }
        }
    }

    let mut kept = 0;
    for branch in lines(&["branch", "--format=%(refname:short)"])? {
        if checked_out.contains(&branch) {
            continue;
        }
        match verdict(
            false,
            merged.contains(&branch),
            gone.contains(&branch),
            || squashed(&branch),
        ) {
            Verdict::Keep(_) => kept += 1,
            _ if ctx.dry => {
                ctx.night
                    .event(repo, "cleanup", format!("would delete branch {branch}"))
            }
            _ => {
                let message = match git(repo, &["branch", "-D", &branch]) {
                    Ok(_) => format!("deleted branch {branch}"),
                    Err(err) => format!("could not delete branch {branch}: {err:#}"),
                };
                ctx.night.event(repo, "cleanup", message);
            }
        }
    }
    if kept > 0 {
        ctx.night.event(
            repo,
            "cleanup",
            format!("kept {kept} branches: not merged or never pushed"),
        );
    }
    Ok(())
}

pub fn parse_worktrees(porcelain: &str) -> Vec<Worktree> {
    let mut out: Vec<Worktree> = vec![];
    for line in porcelain.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            out.push(Worktree {
                path: PathBuf::from(path),
                branch: None,
                locked: false,
            });
        } else if let Some(wt) = out.last_mut() {
            if let Some(branch) = line.strip_prefix("branch refs/heads/") {
                wt.branch = Some(branch.to_string());
            } else if line.starts_with("locked") {
                wt.locked = true;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_table() {
        let cases = [
            (true, true, false, false, Verdict::Delete),
            (true, false, true, true, Verdict::Delete),
            (true, false, true, false, Verdict::Keep("not merged")),
            (true, false, false, true, Verdict::Keep("not merged")),
            (false, true, true, false, Verdict::Delete),
            (false, true, false, false, Verdict::Keep("never pushed")),
            (false, false, true, true, Verdict::Delete),
            (false, false, false, false, Verdict::Keep("not merged")),
        ];
        for (worktree, in_set, gone, pr, want) in cases {
            assert_eq!(
                verdict(worktree, in_set, gone, || pr),
                want,
                "{worktree} {in_set} {gone} {pr}"
            );
        }
    }

    #[test]
    fn blocker_table() {
        let cases = [
            ("", None),
            ("!! target/", None),
            ("!! web/node_modules/", None),
            ("!! .env", Some("has ignored files")),
            ("!! target/\n!! .env", Some("has ignored files")),
            ("!! targets/", Some("has ignored files")),
            ("?? notes.md", Some("has local changes")),
            ("M a.rs\n!! target/", Some("has local changes")),
        ];
        for (status, want) in cases {
            assert_eq!(blocker(status), want, "{status:?}");
        }
    }

    #[test]
    fn parses_porcelain_blocks() {
        let text = "worktree /r\nHEAD abc\nbranch refs/heads/main\n\nworktree /r/wt\nHEAD def\nbranch refs/heads/feat/x\nlocked reason\n\nworktree /r/d\nHEAD 123\ndetached\n";
        let wts = parse_worktrees(text);
        assert_eq!(wts.len(), 3);
        assert_eq!(wts[1].branch.as_deref(), Some("feat/x"));
        assert!(wts[1].locked);
        assert_eq!(wts[2].branch, None);
    }
}
