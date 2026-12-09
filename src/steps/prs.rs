use super::Ctx;
use crate::git::{gh, github_slug};
use anyhow::{Context, Result};
use serde_json::Value;
use std::path::Path;

/// Read-only: your open PRs that wait on you. Healthy PRs give no line.
pub fn run(ctx: &mut Ctx, repo: &Path) -> Result<()> {
    let Some(slug) = github_slug(repo) else {
        return Ok(());
    };
    let fields = "number,title,url,mergeable,reviewDecision,statusCheckRollup";
    let list = gh(
        repo,
        &[
            "pr", "list", "--repo", &slug, "--author", "@me", "--state", "open", "--json", fields,
        ],
    )?;
    let prs: Value = serde_json::from_str(&list).context("pr list")?;
    for pr in prs.as_array().into_iter().flatten() {
        let problems = problems(pr);
        if !problems.is_empty() {
            let (number, title) = (pr["number"].as_u64().unwrap_or(0), pr["title"].as_str());
            ctx.night.event(
                repo,
                "prs",
                format!(
                    "#{number} {}: {} {}",
                    title.unwrap_or(""),
                    problems.join(", "),
                    pr["url"].as_str().unwrap_or("")
                ),
            );
        }
    }
    Ok(())
}

fn problems(pr: &Value) -> Vec<&'static str> {
    // Check runs carry `conclusion`, commit statuses carry `state`.
    let failed = |check: &Value| {
        ["conclusion", "state"].iter().any(|key| {
            matches!(
                check[*key].as_str(),
                Some("FAILURE" | "ERROR" | "TIMED_OUT")
            )
        })
    };
    let mut out = vec![];
    if pr["statusCheckRollup"]
        .as_array()
        .is_some_and(|c| c.iter().any(failed))
    {
        out.push("failing checks");
    }
    if pr["mergeable"] == "CONFLICTING" {
        out.push("merge conflicts");
    }
    if pr["reviewDecision"] == "CHANGES_REQUESTED" {
        out.push("changes requested");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn healthy_pr_has_no_problems() {
        let pr = json!({"mergeable": "MERGEABLE", "reviewDecision": "APPROVED",
            "statusCheckRollup": [{"conclusion": "SUCCESS"}, {"state": "SUCCESS"}]});
        assert!(problems(&pr).is_empty());
        assert!(problems(&json!({})).is_empty());
    }

    #[test]
    fn every_problem_is_named() {
        let pr = json!({"mergeable": "CONFLICTING", "reviewDecision": "CHANGES_REQUESTED",
            "statusCheckRollup": [{"conclusion": "SUCCESS"}, {"state": "FAILURE"}]});
        assert_eq!(
            problems(&pr),
            ["failing checks", "merge conflicts", "changes requested"]
        );
    }
}
