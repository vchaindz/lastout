use super::Ctx;
use crate::git::cmd;
use serde_json::Value;
use std::path::{Path, PathBuf};

const TOOLS: [(&str, &str, &[&str]); 3] = [
    (
        "claude",
        "@anthropic-ai/claude-code",
        &["claude", "plugin", "marketplace", "update"],
    ),
    (
        "codex",
        "@openai/codex",
        &["codex", "plugin", "marketplace", "upgrade"],
    ),
    (
        "gemini",
        "@google/gemini-cli",
        &["gemini", "extensions", "update", "--all"],
    ),
];

fn binary(tool: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(tool))
        .find(|path| path.is_file())?
        .canonicalize()
        .ok()
}

// An npm install refuses the tool's own updater; gemini has no updater at all.
fn self_update(tool: &str, package: &str, binary: Option<&Path>) -> Vec<String> {
    let from_npm = binary.is_some_and(|b| b.components().any(|c| c.as_os_str() == "node_modules"));
    let command: &[&str] = if from_npm || tool == "gemini" {
        &["npm", "install", "--global", &format!("{package}@latest")]
    } else {
        &[tool, "update"]
    };
    command.iter().map(|s| s.to_string()).collect()
}

/// Runs last, so no CLI is replaced under an agent that is still working.
pub fn run(ctx: &mut Ctx) {
    let here = Path::new(".");
    let general = Path::new("");
    for (tool, package, plugins) in TOOLS {
        let Ok(before) = cmd(tool, here, &["--version"]) else {
            continue;
        };
        let mut commands = vec![
            self_update(tool, package, binary(tool).as_deref()),
            plugins.iter().map(|s| s.to_string()).collect(),
        ];
        if tool == "claude" {
            let plugins = cmd("claude", here, &["plugin", "list", "--json"]).unwrap_or_default();
            let plugins: Value = serde_json::from_str(&plugins).unwrap_or_default();
            for id in plugins
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p["id"].as_str())
            {
                commands.push(vec![
                    "claude".into(),
                    "plugin".into(),
                    "update".into(),
                    id.into(),
                ]);
            }
        }
        if ctx.dry {
            ctx.night.event(
                general,
                "update",
                format!(
                    "would run {} update commands for {tool} ({before})",
                    commands.len()
                ),
            );
            continue;
        }
        let mut failed = vec![];
        for command in &commands {
            let args: Vec<&str> = command[1..].iter().map(String::as_str).collect();
            if let Err(err) = cmd(&command[0], here, &args) {
                failed.push(
                    format!("{err:#}")
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                );
            }
        }
        let after =
            cmd(tool, here, &["--version"]).unwrap_or_else(|_| "broken after update".into());
        let version = if after == before {
            format!("{tool} {before}, unchanged")
        } else {
            format!("{tool} {before} to {after}")
        };
        let plugins = if failed.is_empty() {
            "plugins updated".to_string()
        } else {
            format!("{} failed: {}", failed.len(), failed.join("; "))
        };
        ctx.night
            .event(general, "update", format!("{version}; {plugins}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn npm_installs_update_through_npm() {
        let npm = Path::new("/home/u/.nvm/lib/node_modules/@openai/codex/bin/codex.js");
        assert_eq!(self_update("codex", "@openai/codex", Some(npm))[0], "npm");
        assert_eq!(
            self_update("codex", "@openai/codex", Some(Path::new("/usr/bin/codex"))),
            ["codex", "update"]
        );
        assert_eq!(self_update("gemini", "@google/gemini-cli", None)[0], "npm");
    }
}
