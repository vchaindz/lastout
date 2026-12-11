use super::{Ctx, human};
use crate::config::expand;
use crate::discover::repos_under;
use crate::git::git;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use walkdir::WalkDir;

pub(super) const BUILD_OUTPUT: [&str; 4] = ["target", "node_modules", "dist", ".venv"];

/// Build output in repos nobody touched for `stale_days`. Reported always, deleted only with `reclaim_disk`.
pub fn run(ctx: &mut Ctx, discovered: &[PathBuf]) {
    let roots: BTreeSet<PathBuf> = if ctx.cfg.folders.is_empty() {
        let parents = discovered.iter().filter_map(|repo| repo.parent());
        parents.map(Path::to_path_buf).collect()
    } else {
        ctx.cfg.folders.iter().map(|f| expand(f)).collect()
    };
    let stale = Duration::from_secs(ctx.cfg.stale_days * 86400);
    let mut found: Vec<(u64, PathBuf)> = vec![];
    for repo in roots.iter().flat_map(|root| repos_under(root)) {
        if !is_stale(&repo, stale) {
            continue;
        }
        // One level down too: `web/node_modules` is as common as `node_modules`.
        let mut dirs = WalkDir::new(&repo).min_depth(1).max_depth(2).into_iter();
        while let Some(Ok(entry)) = dirs.next() {
            let name = entry.file_name().to_string_lossy();
            if !entry.file_type().is_dir() || !BUILD_OUTPUT.contains(&name.as_ref()) {
                continue;
            }
            dirs.skip_current_dir();
            // Only what git ignores: a tracked `dist/` is source, not build output.
            if git(
                &repo,
                &["check-ignore", "-q", &entry.path().to_string_lossy()],
            )
            .is_ok()
            {
                found.push((size(entry.path()), entry.into_path()));
            }
        }
    }
    found.retain(|(bytes, _)| *bytes > 0);
    if found.is_empty() {
        return;
    }
    found.sort_by_key(|(bytes, _)| std::cmp::Reverse(*bytes));
    let total = human(found.iter().map(|(bytes, _)| bytes).sum());
    let shown: Vec<String> = found
        .iter()
        .take(5)
        .map(|(bytes, path)| format!("{} {}", path.display(), human(*bytes)))
        .collect();
    let delete = ctx.cfg.reclaim_disk && !ctx.dry;
    if delete {
        for (_, path) in &found {
            if let Err(err) = std::fs::remove_dir_all(path) {
                eprintln!("disk: {}: {err}", path.display());
            }
        }
    }
    let verb = if delete { "freed" } else { "reclaimable" };
    ctx.night.event(
        Path::new(""),
        "disk",
        format!(
            "{total} {verb} in {} folders: {}",
            found.len(),
            shown.join(", ")
        ),
    );
}

fn is_stale(repo: &Path, stale: Duration) -> bool {
    let old = |time: SystemTime| time.elapsed().is_ok_and(|age| age >= stale);
    let Ok(index) = repo
        .join(".git/index")
        .metadata()
        .and_then(|m| m.modified())
    else {
        return false;
    };
    let newest_commit = git(repo, &["log", "-1", "--all", "--format=%ct"])
        .ok()
        .and_then(|seconds| seconds.parse::<u64>().ok())
        .map(|seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
    old(index) && newest_commit.is_none_or(old)
}

fn size(dir: &Path) -> u64 {
    WalkDir::new(dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.metadata().ok())
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .sum()
}
