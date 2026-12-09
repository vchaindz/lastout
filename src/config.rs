use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// Without this, every run is a dry run.
    pub armed: bool,
    pub folders: Vec<String>,
    pub days: u64,
    pub until: Option<String>,
    pub run_minutes: u64,
    pub max_issues: usize,
    pub worker: Vec<String>,
    pub reviewer: Vec<String>,
    pub clone: Vec<CloneSpec>,
    pub agents: BTreeMap<String, AgentCommands>,
    pub repo: Vec<RepoSpec>,
    pub fix_vulns: bool,
    pub repair_prs: bool,
    pub review_commits: bool,
    pub orphan_hours: u64,
    pub orphan_patterns: Vec<String>,
    pub kill_orphans: bool,
    pub stale_days: u64,
    pub reclaim_disk: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoSpec {
    pub path: String,
    #[serde(default)]
    pub skip: bool,
    #[serde(default)]
    pub off: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct AgentCommands {
    pub worker: Option<Vec<String>>,
    pub reviewer: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloneSpec {
    pub url: String,
    pub path: String,
}

impl Default for Config {
    fn default() -> Self {
        let names = |list: &[&str]| -> Vec<String> { list.iter().map(|s| s.to_string()).collect() };
        Config {
            armed: false,
            folders: vec![],
            days: 7,
            until: None,
            run_minutes: 30,
            max_issues: 2,
            worker: names(&["claude", "codex", "gemini"]),
            reviewer: names(&["codex", "claude"]),
            clone: vec![],
            agents: BTreeMap::new(),
            repo: vec![],
            fix_vulns: true,
            repair_prs: true,
            review_commits: true,
            orphan_hours: 12,
            orphan_patterns: names(&["claude", "codex", "gemini", "mcp"]),
            kill_orphans: false,
            stale_days: 30,
            reclaim_disk: false,
        }
    }
}

impl Config {
    pub fn path() -> Result<PathBuf> {
        Ok(match std::env::var_os("LASTOUT_CONFIG") {
            Some(p) => PathBuf::from(p),
            None => dirs::config_dir()
                .context("no config directory")?
                .join("lastout/config.toml"),
        })
    }

    pub fn load() -> Result<Config> {
        let path = Config::path()?;
        if !path.exists() {
            return Ok(Config::default());
        }
        let text =
            std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parse {}", path.display()))
    }

    /// Settings for one repo; `repo` must be a resolved path, as discovery returns it.
    pub fn repo_spec(&self, repo: &Path) -> Option<&RepoSpec> {
        self.repo
            .iter()
            .find(|spec| expand(&spec.path).canonicalize().is_ok_and(|p| p == repo))
    }
}

pub fn state_dir() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("LASTOUT_STATE") {
        return Ok(PathBuf::from(p));
    }
    Ok(dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .context("no state directory")?
        .join("lastout"))
}

pub fn expand(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_key_is_rejected() {
        assert!(toml::from_str::<Config>("folder = []").is_err());
    }

    #[test]
    fn partial_config_keeps_defaults() {
        let cfg: Config = toml::from_str("days = 3").unwrap();
        assert_eq!(cfg.days, 3);
        assert_eq!(cfg.run_minutes, 30);
        assert_eq!(cfg.worker[0], "claude");
    }
}
