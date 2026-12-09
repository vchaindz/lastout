use super::{Ctx, agent_branch};
use crate::git::{github_slug, open_pr_with_prefix};
use anyhow::{Context, Result, bail};
use chrono::Local;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, PartialEq)]
struct Finding {
    /// `id (package)`, the form `seen.json` and the report use.
    key: String,
    /// 4 critical, 3 high, 2 medium, 1 low, 0 unknown.
    severity: u8,
    fixable: bool,
}

const SEVERITIES: [&str; 5] = ["unknown", "low", "medium", "high", "critical"];

pub fn run(ctx: &mut Ctx, repo: &Path) -> Result<()> {
    let Some((report, fallback)) = scan(repo)? else {
        return Ok(());
    };
    if fallback {
        ctx.night
            .event(repo, "vulns", "scanned with trivy: osv-scanner failed");
    }
    let mut found = findings(&report);
    found.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.key.cmp(&b.key)));
    let keys: BTreeSet<String> = found.iter().map(|f| f.key.clone()).collect();
    let known = &ctx.seen.repo(repo).vulns;
    let new: Vec<&Finding> = found.iter().filter(|f| !known.contains(&f.key)).collect();
    if !new.is_empty() {
        let counts: Vec<String> = [4, 3]
            .iter()
            .map(|level| (level, new.iter().filter(|f| f.severity == *level).count()))
            .filter(|(_, count)| *count > 0)
            .map(|(level, count)| format!("{count} {}", SEVERITIES[*level as usize]))
            .collect();
        let counts = match counts.is_empty() {
            true => String::new(),
            false => format!(" ({})", counts.join(", ")),
        };
        let more = match new.len() {
            n if n > 8 => format!(" and {} more", n - 8),
            _ => String::new(),
        };
        let shown: Vec<&str> = new.iter().take(8).map(|f| f.key.as_str()).collect();
        ctx.night.event(
            repo,
            "vulns",
            format!("{} new{counts}: {}{more}", new.len(), shown.join(", ")),
        );
    }
    if !ctx.dry {
        ctx.seen.repo(repo).vulns = keys;
    }
    if ctx.cfg.fix_vulns {
        fix(ctx, repo, &found)?;
    }
    Ok(())
}

/// The scan report and whether trivy had to stand in for a broken osv-scanner. None: nothing to scan.
fn scan(repo: &Path) -> Result<Option<(Value, bool)>> {
    let run = |tool: &str, args: &[&str]| Command::new(tool).args(args).arg(repo).output();
    // osv-scanner exits non-zero both when it finds something and when there is nothing to scan.
    let osv = run("osv-scanner", &["scan", "source", "-r", "--format", "json"]);
    let mut osv_error = None;
    if let Ok(out) = &osv {
        let errors = String::from_utf8_lossy(&out.stderr);
        if !out.stdout.is_empty() {
            let report = serde_json::from_slice(&out.stdout).context("scanner output")?;
            return Ok(Some((report, false)));
        }
        if out.status.success() || errors.contains("No package sources found") {
            return Ok(None);
        }
        osv_error = Some(errors.lines().last().unwrap_or("no output").to_string());
    }
    let trivy = run(
        "trivy",
        &["fs", "--quiet", "--scanners", "vuln", "--format", "json"],
    );
    match (trivy, osv_error) {
        (Ok(out), osv_error) if out.status.success() && !out.stdout.is_empty() => {
            let report = serde_json::from_slice(&out.stdout).context("scanner output")?;
            Ok(Some((report, osv_error.is_some())))
        }
        // No result and no "nothing to scan": the repo was not scanned, which must not look clean.
        (_, Some(error)) => bail!("scan failed: {error}"),
        (Ok(out), None) => bail!(
            "scan failed: {}",
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .last()
                .unwrap_or("no output")
        ),
        (Err(_), None) => bail!("neither osv-scanner nor trivy is installed"),
    }
}

fn fix(ctx: &mut Ctx, repo: &Path, found: &[Finding]) -> Result<()> {
    let fixable: Vec<&str> = found
        .iter()
        .filter(|f| f.fixable)
        .map(|f| f.key.as_str())
        .collect();
    let tried: BTreeSet<String> = fixable.iter().map(|key| key.to_string()).collect();
    // Same findings as at the last try means the last try could not fix them; do not burn a run every night.
    if tried.is_empty() || ctx.seen.repo(repo).vulns_tried == tried {
        return Ok(());
    }
    let Some(slug) = github_slug(repo) else {
        return Ok(());
    };
    if open_pr_with_prefix(repo, &slug, "lastout/vulns-")? {
        return Ok(());
    }
    let list = &fixable[..fixable.len().min(30)];
    let task = format!(
        "This repository has dependencies with known vulnerabilities, listed worst first as `id (package)`:\n\
         <findings>\n{}\n</findings>\n\
         Raise each listed package to the nearest version that fixes its finding, with the repository's own \
         package manager, and keep lockfiles in step. Prefer the smallest version jump. Change nothing else. \
         Leave a package alone when no fixed version exists or the update breaks the build.",
        list.join("\n")
    );
    let branch = format!("lastout/vulns-{}", Local::now().format("%Y-%m-%d"));
    let body = format!(
        "Addresses up to {} of {} findings from the nightly scan, worst first.",
        list.len(),
        found.len()
    );
    if !ctx.dry {
        ctx.seen.repo(repo).vulns_tried = tried;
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
fn findings(report: &Value) -> Vec<Finding> {
    let list = |v: &Value, key: &str| v[key].as_array().cloned().unwrap_or_default();
    let mut out: Vec<Finding> = vec![];
    for result in list(report, "results") {
        for package in list(&result, "packages") {
            let name = package["package"]["name"].as_str().unwrap_or("?");
            let groups = list(&package, "groups");
            for vuln in list(&package, "vulnerabilities") {
                let Some(id) = vuln["id"].as_str() else {
                    continue;
                };
                // osv-scanner scores a group of aliases, not the single entry.
                let score = groups
                    .iter()
                    .find(|group| list(group, "ids").iter().any(|member| member == id))
                    .and_then(|group| group["max_severity"].as_str()?.parse::<f32>().ok());
                let severity = match score {
                    Some(s) if s >= 9.0 => 4,
                    Some(s) if s >= 7.0 => 3,
                    Some(s) if s >= 4.0 => 2,
                    Some(s) if s > 0.0 => 1,
                    _ => 0,
                };
                let fixable = list(&vuln, "affected").iter().any(|affected| {
                    list(affected, "ranges").iter().any(|range| {
                        list(range, "events")
                            .iter()
                            .any(|event| event["fixed"].is_string())
                    })
                });
                out.push(Finding {
                    key: format!("{id} ({name})"),
                    severity,
                    fixable,
                });
            }
        }
    }
    for result in list(report, "Results") {
        for vuln in list(&result, "Vulnerabilities") {
            let Some(id) = vuln["VulnerabilityID"].as_str() else {
                continue;
            };
            let severity = vuln["Severity"].as_str().unwrap_or("").to_lowercase();
            out.push(Finding {
                key: format!("{id} ({})", vuln["PkgName"].as_str().unwrap_or("?")),
                severity: SEVERITIES.iter().position(|s| *s == severity).unwrap_or(0) as u8,
                fixable: vuln["FixedVersion"].as_str().is_some_and(|v| !v.is_empty()),
            });
        }
    }
    // The same finding can sit in several lockfiles of one repo.
    out.sort_by(|a, b| a.key.cmp(&b.key).then(b.severity.cmp(&a.severity)));
    out.dedup_by(|a, b| a.key == b.key);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_report_shapes() {
        let fixed =
            serde_json::json!([{"ranges": [{"events": [{"introduced": "0"}, {"fixed": "2.0"}]}]}]);
        let report = serde_json::json!({"results": [{"packages": [
            {"package": {"name": "chrono"},
             "vulnerabilities": [{"id": "RUSTSEC-1", "affected": fixed}, {"id": "GHSA-2"}],
             "groups": [{"ids": ["RUSTSEC-1"], "max_severity": "9.8"}, {"ids": ["GHSA-2"], "max_severity": ""}]},
            {"package": {"name": "clean"}}
        ]}]});
        let finding = |key: &str, severity, fixable| Finding {
            key: key.into(),
            severity,
            fixable,
        };
        assert_eq!(
            findings(&report),
            [
                finding("GHSA-2 (chrono)", 0, false),
                finding("RUSTSEC-1 (chrono)", 4, true)
            ]
        );
        assert!(findings(&serde_json::json!({})).is_empty());
        let trivy = serde_json::json!({"Results": [
            {"Target": "a.lock", "Vulnerabilities": [
                {"VulnerabilityID": "CVE-1", "PkgName": "time", "Severity": "HIGH", "FixedVersion": "1.2"},
                {"VulnerabilityID": "CVE-2", "PkgName": "time", "Severity": "LOW", "FixedVersion": ""}]},
            {"Target": "b.lock", "Vulnerabilities": [
                {"VulnerabilityID": "CVE-1", "PkgName": "time", "Severity": "HIGH", "FixedVersion": "1.2"}]},
            {"Target": "clean.lock"}
        ]});
        assert_eq!(
            findings(&trivy),
            [
                finding("CVE-1 (time)", 3, true),
                finding("CVE-2 (time)", 1, false)
            ]
        );
    }
}
