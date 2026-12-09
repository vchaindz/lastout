use crate::config::{Config, expand};
use crate::git::git;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use walkdir::WalkDir;

const BUSY: Duration = Duration::from_secs(30 * 60);

pub struct Found {
    pub kept: Vec<PathBuf>,
    pub dropped: Vec<(PathBuf, String)>,
}

pub fn discover(cfg: &Config, paths: &[String], state: &Path) -> Found {
    let since = SystemTime::now() - Duration::from_secs(cfg.days * 86400);
    let mut found = Found {
        kept: vec![],
        dropped: vec![],
    };
    let mut activity: BTreeMap<PathBuf, SystemTime> = BTreeMap::new();
    for (cwd, seen) in session_cwds(since) {
        // LastOut's own agent runs must not make a repo look busy, or keep it discovered forever.
        if cwd.starts_with(state) {
            continue;
        }
        match repo_root(&cwd) {
            Some(repo) => {
                let latest = activity.entry(repo).or_insert(seen);
                *latest = (*latest).max(seen);
            }
            None if cwd.is_dir() => found.dropped.push((cwd, "not a git repo".into())),
            None => {}
        }
    }

    let explicit = if paths.is_empty() {
        &cfg.folders
    } else {
        paths
    };
    let candidates: Vec<PathBuf> = if explicit.is_empty() {
        found.dropped.sort();
        activity.keys().cloned().collect()
    } else {
        found.dropped.clear();
        let mut repos = vec![];
        for folder in explicit.iter().map(|f| expand(f)) {
            let under = repos_under(&folder);
            if under.is_empty() {
                found.dropped.push((folder, "no git repo found".into()));
            }
            repos.extend(under);
        }
        repos
    };

    for repo in candidates {
        let busy = activity
            .get(&repo)
            .is_some_and(|seen| seen.elapsed().is_ok_and(|age| age < BUSY));
        let reason = if cfg.repo_spec(&repo).is_some_and(|spec| spec.skip) {
            Some("skipped in config")
        } else if repo.starts_with(state) || repo.starts_with(std::env::temp_dir()) {
            Some("temporary path")
        } else if git(&repo, &["remote", "get-url", "origin"]).is_err() {
            Some("no origin remote")
        } else if busy {
            Some("agent session active in last 30 minutes")
        } else {
            None
        };
        match reason {
            Some(reason) => found.dropped.push((repo, reason.into())),
            None if !found.kept.contains(&repo) => found.kept.push(repo),
            None => {}
        }
    }
    found
}

pub fn repos_under(folder: &Path) -> Vec<PathBuf> {
    let folder = folder
        .canonicalize()
        .unwrap_or_else(|_| folder.to_path_buf());
    if folder.join(".git").exists() {
        return vec![folder];
    }
    WalkDir::new(&folder)
        .min_depth(1)
        .max_depth(2)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_dir() && e.path().join(".git").is_dir())
        .map(|e| e.into_path())
        .collect()
}

// Worktrees share one common dir, so every worktree maps to its main checkout.
fn repo_root(cwd: &Path) -> Option<PathBuf> {
    if !cwd.is_dir() {
        return None;
    }
    let common = git(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok()?;
    let root = match Path::new(&common).parent() {
        Some(parent) if common.ends_with("/.git") => parent.to_path_buf(),
        _ => PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"]).ok()?),
    };
    // Session files record the path as typed; configured folders are resolved. Both must compare equal.
    root.canonicalize().ok()
}

fn session_cwds(since: SystemTime) -> Vec<(PathBuf, SystemTime)> {
    let Some(home) = dirs::home_dir() else {
        return vec![];
    };
    let mut out = vec![];
    for (root, depth, pointer) in [
        (".claude/projects", 2, "/cwd"),
        (".codex/sessions", 4, "/payload/cwd"),
    ] {
        for entry in WalkDir::new(home.join(root))
            .min_depth(depth)
            .max_depth(depth)
            .into_iter()
            .filter_map(Result::ok)
        {
            if entry.path().extension().is_none_or(|x| x != "jsonl") {
                continue;
            }
            let Some(seen) = modified(entry.path()).filter(|m| *m >= since) else {
                continue;
            };
            let Ok(file) = std::fs::File::open(entry.path()) else {
                continue;
            };
            let lines = BufReader::new(file).lines().take(50).map_while(Result::ok);
            if let Some(cwd) = lines.filter_map(|l| cwd_of_line(&l, pointer)).next() {
                out.push((cwd, seen));
            }
        }
    }
    out.extend(
        gemini_projects(&home)
            .into_iter()
            .filter(|(_, seen)| *seen >= since),
    );
    out
}

fn gemini_projects(home: &Path) -> Vec<(PathBuf, SystemTime)> {
    let Ok(text) = std::fs::read_to_string(home.join(".gemini/projects.json")) else {
        return vec![];
    };
    let Ok(json) = serde_json::from_str::<Value>(&text) else {
        return vec![];
    };
    let Some(projects) = json["projects"].as_object() else {
        return vec![];
    };
    projects
        .iter()
        .filter_map(|(path, slug)| {
            let seen = modified(&home.join(".gemini/tmp").join(slug.as_str()?))?;
            Some((PathBuf::from(path), seen))
        })
        .collect()
}

fn modified(path: &Path) -> Option<SystemTime> {
    path.metadata().and_then(|m| m.modified()).ok()
}

fn cwd_of_line(line: &str, pointer: &str) -> Option<PathBuf> {
    let json: Value = serde_json::from_str(line).ok()?;
    json.pointer(pointer)?.as_str().map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_line_without_cwd_is_skipped() {
        assert_eq!(
            cwd_of_line(r#"{"type":"mode","mode":"plan"}"#, "/cwd"),
            None
        );
        assert_eq!(
            cwd_of_line(r#"{"type":"user","cwd":"/home/u/my-repo"}"#, "/cwd"),
            Some(PathBuf::from("/home/u/my-repo"))
        );
    }

    #[test]
    fn codex_session_meta_carries_cwd() {
        let line = r#"{"type":"session_meta","payload":{"cwd":"/work/x","cli_version":"0.1"}}"#;
        assert_eq!(
            cwd_of_line(line, "/payload/cwd"),
            Some(PathBuf::from("/work/x"))
        );
        assert_eq!(cwd_of_line("not json", "/payload/cwd"), None);
    }
}
