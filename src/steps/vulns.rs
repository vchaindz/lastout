use super::{Ctx, agent_branch};
use crate::git::{github_slug, open_pr_with_prefix};
use anyhow::{Context, Result, bail};
use chrono::Local;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

pub fn run(ctx: &mut Ctx, repo: &Path) -> Result<()> {
    // osv-scanner exits non-zero both when it finds something and when there is nothing to scan.
    let osv = Command::new("osv-scanner")
        .args(["scan", "source", "-r", "--format", "json"])
        .arg(repo)
        .output();
    let out = match osv {
        Ok(out) => out,
        Err(_) => Command::new("trivy")
            .args(["fs", "--quiet", "--scanners", "vuln", "--format", "json"])
            .arg(repo)
            .output()
            .context("neither osv-scanner nor trivy is installed")?,
    };
    let stdout = out.stdout;
    if stdout.is_empty() {
        let errors = String::from_utf8_lossy(&out.stderr);
        if out.status.success() || errors.contains("No package sources found") {
            return Ok(());
        }
        // No result and no "nothing to scan": the repo was not scanned, which must not look clean.
        bail!(
            "scan failed: {}",
            errors.lines().last().unwrap_or("no output")
        );
    }
    let found = ids(&serde_json::from_slice(&stdout).context("scanner output")?);
    let known = &ctx.seen.repo(repo).vulns;
    let new: Vec<&str> = found.difference(known).map(String::as_str).collect();
    if !new.is_empty() {
        let more = if new.len() > 8 {
            format!(" and {} more", new.len() - 8)
        } else {
            String::new()
        };
        let shown = new[..new.len().min(8)].join(", ");
        ctx.night
            .event(repo, "vulns", format!("{} new: {shown}{more}", new.len()));
    }
    if !ctx.dry {
        ctx.seen.repo(repo).vulns = found.clone();
    }
    if ctx.cfg.fix_vulns && !found.is_empty() {
        fix(ctx, repo, found)?;
    }
    Ok(())
}

fn fix(ctx: &mut Ctx, repo: &Path, found: BTreeSet<String>) -> Result<()> {
    // Same findings as at the last try means the last try could not fix them; do not burn a run every night.
    if ctx.seen.repo(repo).vulns_tried == found {
        return Ok(());
    }
    let Some(slug) = github_slug(repo) else {
        return Ok(());
    };
    if open_pr_with_prefix(repo, &slug, "lastout/vulns-")? {
        return Ok(());
    }
    let list: Vec<&str> = found.iter().take(30).map(String::as_str).collect();
    let task = format!(
        "This repository has dependencies with known vulnerabilities, listed as `id (package)`:\n\
         <findings>\n{}\n</findings>\n\
         Raise each listed package to the nearest version that fixes its finding, with the repository's own \
         package manager, and keep lockfiles in step. Prefer the smallest version jump. Change nothing else. \
         Leave a package alone when no fixed version exists or the update breaks the build.",
        list.join("\n")
    );
    let branch = format!("lastout/vulns-{}", Local::now().format("%Y-%m-%d"));
    let body = format!(
        "Addresses up to {} of {} findings from the nightly scan.",
        list.len(),
        found.len()
    );
    if !ctx.dry {
        ctx.seen.repo(repo).vulns_tried = found;
    }
    agent_branch(
        ctx,
        repo,
        "vulns",
        &branch,
        "Update vulnerable dependencies",
        &body,
        &task,
    )
    .map(drop)
}

/// Reads both report shapes: osv-scanner (`results`) and trivy (`Results`).
fn ids(report: &Value) -> BTreeSet<String> {
    let list = |v: &Value, key: &str| v[key].as_array().cloned().unwrap_or_default();
    let mut out = BTreeSet::new();
    for result in list(report, "results") {
        for package in list(&result, "packages") {
            let name = package["package"]["name"].as_str().unwrap_or("?");
            for vuln in list(&package, "vulnerabilities") {
                if let Some(id) = vuln["id"].as_str() {
                    out.insert(format!("{id} ({name})"));
                }
            }
        }
    }
    for result in list(report, "Results") {
        for vuln in list(&result, "Vulnerabilities") {
            if let Some(id) = vuln["VulnerabilityID"].as_str() {
                out.insert(format!(
                    "{id} ({})",
                    vuln["PkgName"].as_str().unwrap_or("?")
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_id_and_package() {
        let report = serde_json::json!({"results": [{"packages": [
            {"package": {"name": "chrono"}, "vulnerabilities": [{"id": "RUSTSEC-1"}, {"id": "GHSA-2"}]},
            {"package": {"name": "clean"}}
        ]}]});
        let got: Vec<String> = ids(&report).into_iter().collect();
        assert_eq!(got, ["GHSA-2 (chrono)", "RUSTSEC-1 (chrono)"]);
        assert!(ids(&serde_json::json!({})).is_empty());
        let trivy = serde_json::json!({"Results": [
            {"Target": "Cargo.lock", "Vulnerabilities": [{"VulnerabilityID": "CVE-1", "PkgName": "time"}]},
            {"Target": "clean.lock"}
        ]});
        assert_eq!(
            ids(&trivy).into_iter().collect::<Vec<_>>(),
            ["CVE-1 (time)"]
        );
    }
}
