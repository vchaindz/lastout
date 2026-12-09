use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    repo: PathBuf,
}

fn identity(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
}

fn git(dir: &Path, args: &[&str]) {
    let out = identity(Command::new("git").args(args).current_dir(dir))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let origin = dir.path().join("origin.git");
    let repo = dir.path().join("repo");
    git(
        dir.path(),
        &["init", "--quiet", "--bare", "-b", "main", "origin.git"],
    );
    git(
        dir.path(),
        &["clone", "--quiet", origin.to_str().unwrap(), "repo"],
    );
    git(&repo, &["checkout", "--quiet", "-b", "main"]);
    git(&repo, &["commit", "--quiet", "--allow-empty", "-m", "init"]);
    git(&repo, &["push", "--quiet", "-u", "origin", "main"]);
    Fixture { dir, repo }
}

impl Fixture {
    fn lastout(&self, args: &[&str]) -> Output {
        self.lastout_env(args, &[])
    }

    fn lastout_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let home = self.dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        // Tests exercise the real paths; a test that wants report-only mode writes `armed` itself.
        let config = self.dir.path().join("config.toml");
        let text = std::fs::read_to_string(&config).unwrap_or_default();
        if !text.contains("armed") {
            std::fs::write(&config, format!("armed = true\n{text}")).unwrap();
        }
        let path = format!(
            "{}:{}",
            self.dir.path().join("bin").display(),
            std::env::var("PATH").unwrap()
        );
        identity(
            Command::new(env!("CARGO_BIN_EXE_lastout"))
                .args(args)
                .arg(&self.repo),
        )
        .envs(env.iter().copied())
        .env("HOME", &home)
        .env("PATH", path)
        .env("LASTOUT_STATE", self.dir.path().join("state"))
        .env("LASTOUT_CONFIG", self.dir.path().join("config.toml"))
        // The fixture lives under the real temp dir, which discovery drops.
        .env("TMPDIR", self.dir.path().join("tmp"))
        .output()
        .unwrap()
    }

    /// Fake `gh` with one fresh issue, and fake agents: a limited worker, a working one, and a reviewer.
    fn with_agents(&self, verdict: &str) {
        use std::os::unix::fs::PermissionsExt;
        let bin = self.dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let issue = r#"[{"number":7,"title":"Crash on start","body":"It crashes.","author_association":"OWNER","created_at":"2999-01-01T00:00:00Z"}]"#;
        let gh = format!(
            "#!/bin/sh\necho \"$@\" >> {calls}\ncase \"$*\" in *--author*) cat {prs} 2>/dev/null; exit 0;; esac\ncase \"$1 $2\" in\n'repo view') echo o/r;;\napi*) echo '{issue}';;\n'issue view') cat {linked} 2>/dev/null;;\n'pr create') echo \"$@\" > {}; echo https://example.com/pr/1;;\nesac\n",
            self.dir.path().join("pr.txt").display(),
            linked = self.dir.path().join("linked.txt").display(),
            calls = self.dir.path().join("gh-calls.txt").display(),
            prs = self.dir.path().join("prs.json").display()
        );
        std::fs::write(bin.join("gh"), gh).unwrap();
        std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = format!(
            r#"worker = ["sleepy", "fake"]
reviewer = ["fake", "rev"]
[agents.sleepy]
worker = ["sh", "-c", "echo 'You hit your usage limit' >&2; exit 1"]
[agents.fake]
worker = ["sh", "-c", "grep -q -e 'Crash on start' -e CLAUDE.md -e vulnerabilities -e 'CI checks' && echo fixed > fix.txt"]
reviewer = ["sh", "-c", "echo APPROVE"]
[agents.rev]
reviewer = ["sh", "-c", "echo {verdict}; echo because"]
"#
        );
        std::fs::write(self.dir.path().join("config.toml"), config).unwrap();
    }

    fn seen(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("state/seen.json")).unwrap()
    }

    fn on_origin(&self, branch: &str) -> bool {
        let origin = self.dir.path().join("origin.git");
        Command::new("git")
            .args(["rev-parse", "--verify", "--quiet", branch])
            .current_dir(origin)
            .output()
            .unwrap()
            .status
            .success()
    }

    fn branch_exists(&self, name: &str) -> bool {
        Command::new("git")
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{name}"),
            ])
            .current_dir(&self.repo)
            .output()
            .unwrap()
            .status
            .success()
    }
}

#[test]
fn cleanup_removes_only_merged_and_clean() {
    let f = fixture();
    let (done, wip) = (f.dir.path().join("wt-done"), f.dir.path().join("wt-wip"));
    git(
        &f.repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "done",
            done.to_str().unwrap(),
        ],
    );
    git(
        &f.repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "wip",
            wip.to_str().unwrap(),
        ],
    );
    std::fs::write(wip.join("untracked.txt"), "work").unwrap();
    git(&f.repo, &["branch", "local-only"]);
    git(&f.repo, &["branch", "shipped"]);
    git(&f.repo, &["push", "--quiet", "-u", "origin", "shipped"]);
    git(
        &f.repo,
        &["push", "--quiet", "origin", "--delete", "shipped"],
    );

    let dry = f.lastout(&["run", "--only", "sync,cleanup", "--dry-run"]);
    assert!(
        dry.status.success(),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(
        done.exists() && f.branch_exists("shipped"),
        "dry run must not delete"
    );
    assert!(String::from_utf8_lossy(&dry.stdout).contains("would remove worktree"));

    let out = f.lastout(&["run", "--only", "sync,cleanup"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !done.exists() && !f.branch_exists("done"),
        "merged clean worktree goes"
    );
    assert!(
        wip.join("untracked.txt").exists() && f.branch_exists("wip"),
        "dirty worktree stays"
    );
    assert!(
        !f.branch_exists("shipped"),
        "merged branch with gone upstream goes"
    );
    assert!(f.branch_exists("local-only"), "never-pushed branch stays");
    assert!(f.branch_exists("main"));
}

#[test]
fn second_run_stops_on_lock() {
    let f = fixture();
    let state = f.dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let held = std::fs::File::create(state.join("lock")).unwrap();
    held.lock().unwrap();
    let out = f.lastout(&["run", "--only", "sync"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("holds the lock"));
}

#[test]
fn issue_becomes_reviewed_draft_pr_after_handover() {
    let f = fixture();
    f.with_agents("APPROVE");
    let out = f.lastout(&["run", "--only", "issues"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(report.contains("sleepy hit its usage limit"), "{report}");
    assert!(
        report.contains("draft PR https://example.com/pr/1"),
        "{report}"
    );
    assert!(f.on_origin("lastout/issue-7"));
    let pr = std::fs::read_to_string(f.dir.path().join("pr.txt")).unwrap();
    assert!(
        pr.contains("--draft") && pr.contains("Review by rev"),
        "reviewer must differ from worker: {pr}"
    );
}

#[test]
fn rejected_review_is_not_pushed() {
    let f = fixture();
    f.with_agents("REJECT");
    let out = f.lastout(&["run", "--only", "issues"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(report.contains("rev rejected: because"), "{report}");
    assert!(f.branch_exists("lastout/issue-7") && !f.on_origin("lastout/issue-7"));
    assert!(!f.dir.path().join("pr.txt").exists());
}

#[test]
fn dry_run_prepares_nothing() {
    let f = fixture();
    f.with_agents("APPROVE");
    let out = f.lastout(&["run", "--only", "issues", "--dry-run"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("would prepare draft PR"));
    assert!(!f.branch_exists("lastout/issue-7"));
}

#[test]
fn issue_with_linked_pr_is_skipped() {
    let f = fixture();
    f.with_agents("APPROVE");
    std::fs::write(f.dir.path().join("linked.txt"), "1\n").unwrap();
    let out = f.lastout(&["run", "--only", "issues"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!f.branch_exists("lastout/issue-7"));
}

#[test]
fn failed_worker_leaves_nothing_and_issue_comes_back() {
    let f = fixture();
    f.with_agents("APPROVE");
    let config = "worker = [\"broken\"]\n[agents.broken]\nworker = [\"sh\", \"-c\", \"echo partial > x.txt; exit 1\"]\n";
    std::fs::write(f.dir.path().join("config.toml"), config).unwrap();
    let out = f.lastout(&["run", "--only", "issues"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("#7 failed"));
    assert!(
        !f.branch_exists("lastout/issue-7"),
        "leftover branch would block the retry"
    );
    assert!(
        f.seen().contains(r#""issues_since": null"#),
        "mark must not move past a failed issue"
    );
    let again = f.lastout(&["run", "--only", "issues"]);
    assert!(String::from_utf8_lossy(&again.stdout).contains("try 2 of 2, giving up"));
    assert!(
        !f.seen().contains(r#""issues_since": null"#),
        "a hopeless issue must not hold the mark forever"
    );
}

#[test]
fn issue_over_the_nightly_limit_comes_back() {
    let f = fixture();
    f.with_agents("APPROVE");
    let config = std::fs::read_to_string(f.dir.path().join("config.toml")).unwrap();
    std::fs::write(
        f.dir.path().join("config.toml"),
        format!("max_issues = 0\n{config}"),
    )
    .unwrap();
    f.lastout(&["run", "--only", "issues"]);
    assert!(f.seen().contains(r#""issues_since": null"#));
}

#[test]
fn docs_pr_covers_commits_with_old_dates() {
    let f = fixture();
    f.with_agents("APPROVE");
    f.lastout(&["run", "--only", "docs"]);
    assert!(
        !f.dir.path().join("pr.txt").exists(),
        "first run only records the baseline"
    );
    let old = "2020-01-01T00:00:00";
    let commit = identity(Command::new("git").args([
        "commit",
        "--quiet",
        "--allow-empty",
        "-m",
        "old work",
    ]))
    .env("GIT_AUTHOR_DATE", old)
    .env("GIT_COMMITTER_DATE", old)
    .current_dir(&f.repo)
    .status()
    .unwrap();
    assert!(commit.success());
    git(&f.repo, &["push", "--quiet", "origin", "main"]);
    let out = f.lastout(&["run", "--only", "docs"]);
    let pr = std::fs::read_to_string(f.dir.path().join("pr.txt")).unwrap_or_default();
    assert!(
        pr.contains("Update CLAUDE.md"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn typed_path_without_origin_is_reported() {
    let f = fixture();
    git(&f.repo, &["remote", "remove", "origin"]);
    let out = f.lastout(&["run", "--only", "sync"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("no origin remote"));
}

#[test]
fn merged_branch_goes_even_when_checkout_is_elsewhere() {
    let f = fixture();
    git(&f.repo, &["branch", "old-feature"]);
    git(
        &f.repo,
        &["commit", "--quiet", "--allow-empty", "-m", "more"],
    );
    git(&f.repo, &["branch", "shipped"]);
    git(&f.repo, &["push", "--quiet", "origin", "main"]);
    git(&f.repo, &["push", "--quiet", "-u", "origin", "shipped"]);
    git(
        &f.repo,
        &["push", "--quiet", "origin", "--delete", "shipped"],
    );
    git(&f.repo, &["checkout", "--quiet", "old-feature"]);
    f.lastout(&["run", "--only", "sync,cleanup"]);
    assert!(!f.branch_exists("shipped"));
}

#[test]
fn default_branch_in_a_linked_worktree_survives() {
    let f = fixture();
    let wt = f.dir.path().join("wt-main");
    git(&f.repo, &["checkout", "--quiet", "-b", "feat"]);
    git(
        &f.repo,
        &["worktree", "add", "--quiet", wt.to_str().unwrap(), "main"],
    );
    let out = f.lastout(&["run", "--only", "cleanup"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(wt.exists() && f.branch_exists("main"));
}

#[test]
fn repo_with_a_live_agent_session_is_skipped() {
    let f = fixture();
    let sessions = f
        .dir
        .path()
        .join("home/.claude/projects/-some-encoded-name");
    std::fs::create_dir_all(&sessions).unwrap();
    let line = format!(
        "{{\"type\":\"mode\"}}\n{{\"type\":\"user\",\"cwd\":\"{}\"}}\n",
        f.repo.display()
    );
    std::fs::write(sessions.join("s.jsonl"), line).unwrap();
    let wt = f.dir.path().join("wt-done");
    git(
        &f.repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "done",
            wt.to_str().unwrap(),
        ],
    );
    let out = f.lastout(&["run", "--only", "cleanup"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("agent session active"));
    assert!(wt.exists(), "nothing may be cleaned under a live session");
}

#[test]
fn second_run_keeps_first_report() {
    let f = fixture();
    f.lastout(&["run", "--only", "sync"]);
    f.lastout(&["run", "--only", "sync"]);
    let state = f.dir.path().join("state");
    let report = std::fs::read_dir(&state)
        .unwrap()
        .filter_map(|e| std::fs::read_to_string(e.unwrap().path().join("REPORT.md")).ok())
        .next()
        .unwrap();
    assert_eq!(report.matches("# LastOut").count(), 2);
}

#[test]
fn failed_commit_keeps_branch_and_says_so() {
    let f = fixture();
    f.with_agents("APPROVE");
    let hook = f.repo.join(".git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let out = f.lastout(&["run", "--only", "issues"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("lastout/issue-7 kept, finish by hand"),
        "{report}"
    );
    assert!(f.branch_exists("lastout/issue-7"));
}

#[test]
fn report_goes_to_mattermost_without_url_in_argv() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    let bin = f.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let (stdin, argv) = (
        f.dir.path().join("curl-stdin.txt"),
        f.dir.path().join("curl-argv.txt"),
    );
    let curl = format!(
        "#!/bin/sh\necho \"$@\" > {}\ncat > {}\n",
        argv.display(),
        stdin.display()
    );
    std::fs::write(bin.join("curl"), curl).unwrap();
    std::fs::set_permissions(bin.join("curl"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let hook = [(
        "LASTOUT_MATTERMOST_WEBHOOK",
        "https://chat.example.com/hooks/secret",
    )];

    f.lastout_env(&["run", "--only", "sync", "--dry-run"], &hook);
    assert!(!argv.exists(), "dry run posts nothing");

    f.lastout_env(&["run", "--only", "sync"], &hook);
    assert!(
        std::fs::read_to_string(&stdin)
            .unwrap()
            .contains("hooks/secret")
    );
    assert!(!std::fs::read_to_string(&argv).unwrap().contains("secret"));
    let state = f.dir.path().join("state");
    let body = std::fs::read_dir(&state)
        .unwrap()
        .filter_map(|e| std::fs::read_to_string(e.unwrap().path().join("mattermost.json")).ok())
        .next()
        .unwrap();
    assert!(body.contains("LastOut") && body.contains("sync"));
}

#[test]
fn gh_calls_are_pinned_to_origin_repo() {
    let f = fixture();
    f.with_agents("APPROVE");
    f.lastout(&["run", "--only", "issues,prs"]);
    let calls = std::fs::read_to_string(f.dir.path().join("gh-calls.txt")).unwrap();
    let unpinned: Vec<&str> = calls
        .lines()
        .filter(|l| l.starts_with("pr ") || l.starts_with("issue "))
        .filter(|l| !l.contains("--repo o/r"))
        .collect();
    assert!(unpinned.is_empty(), "{unpinned:?}");
    assert!(calls.contains("pr create --repo o/r"));
}

#[test]
fn only_prs_that_need_you_are_listed() {
    let f = fixture();
    f.with_agents("APPROVE");
    let prs = r#"[{"number":1,"title":"Broken","url":"https://example.com/1","mergeable":"CONFLICTING","statusCheckRollup":[{"conclusion":"FAILURE"}]},
                  {"number":2,"title":"Fine","url":"https://example.com/2","mergeable":"MERGEABLE","statusCheckRollup":[{"conclusion":"SUCCESS"}]}]"#;
    std::fs::write(f.dir.path().join("prs.json"), prs).unwrap();
    let out = f.lastout(&["run", "--only", "prs"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("#1 Broken: failing checks, merge conflicts"),
        "{report}"
    );
    assert!(!report.contains("Fine"));
}

#[test]
fn leftovers_and_history_show_what_was_left_behind() {
    let f = fixture();
    f.lastout(&["run", "--only", "leftovers"]);
    std::fs::write(f.repo.join("draft.txt"), "wip").unwrap();
    git(&f.repo, &["checkout", "--quiet", "-b", "local-work"]);
    git(
        &f.repo,
        &["commit", "--quiet", "--allow-empty", "-m", "not pushed"],
    );
    let out = f.lastout(&["run", "--only", "leftovers"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("1 uncommitted in repo, 1 unpushed on local-work"),
        "{report}"
    );

    f.lastout(&["run", "--only", "leftovers", "--dry-run"]);
    let history = Command::new(env!("CARGO_BIN_EXE_lastout"))
        .arg("history")
        .env("LASTOUT_STATE", f.dir.path().join("state"))
        .env("LASTOUT_CONFIG", f.dir.path().join("config.toml"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&history.stdout);
    assert!(
        text.contains("+ leftovers: 1 uncommitted in repo"),
        "{text}{}",
        String::from_utf8_lossy(&history.stderr)
    );
}

#[test]
fn per_repo_settings_are_honoured() {
    let f = fixture();
    std::fs::write(f.repo.join("draft.txt"), "wip").unwrap();
    let path = f.repo.display();
    let config = |body: &str| {
        std::fs::write(
            f.dir.path().join("config.toml"),
            format!("[[repo]]\npath = \"{path}\"\n{body}\n"),
        )
        .unwrap()
    };

    config("off = [\"leftovers\"]");
    let out = f.lastout(&["run", "--only", "sync,leftovers"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("sync:") && !report.contains("leftovers:"),
        "{report}"
    );

    config("skip = true");
    let out = f.lastout(&["run", "--only", "sync"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("skipped in config"));

    config("off = [\"nonsense\"]");
    let out = f.lastout(&["run", "--only", "sync"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown step nonsense"));
}

#[test]
fn failed_scan_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    let bin = f.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        bin.join("osv-scanner"),
        "#!/bin/sh\necho 'error when retrieving vulns: 400 Bad Request' >&2\nexit 127\n",
    )
    .unwrap();
    std::fs::set_permissions(
        bin.join("osv-scanner"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    script(&f, "trivy", "exit 1");
    let out = f.lastout(&["run", "--only", "vulns"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("scan failed: error when retrieving vulns"),
        "{report}"
    );

    let trivy = r#"{"Results":[{"Vulnerabilities":[{"VulnerabilityID":"CVE-9","PkgName":"tar","Severity":"HIGH","FixedVersion":""}]}]}"#;
    script(&f, "trivy", &format!("echo '{trivy}'"));
    let out = f.lastout(&["run", "--only", "vulns"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("scanned with trivy: osv-scanner failed"),
        "{report}"
    );
    assert!(report.contains("1 new (1 high): CVE-9 (tar)"), "{report}");
    assert!(
        !f.dir.path().join("pr.txt").exists(),
        "no fix run without a fixed version"
    );
}

fn script(f: &Fixture, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let bin = f.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join(name), format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn findings_become_one_fix_pr_and_are_not_retried() {
    let f = fixture();
    f.with_agents("APPROVE");
    let report = r#"{"results":[{"packages":[{"package":{"name":"tar"},"vulnerabilities":[{"id":"GHSA-1","affected":[{"ranges":[{"events":[{"fixed":"2.0"}]}]}]}],"groups":[{"ids":["GHSA-1"],"max_severity":"9.1"}]}]}]}"#;
    script(&f, "osv-scanner", &format!("echo '{report}'; exit 1"));
    let out = f.lastout(&["run", "--only", "vulns"]);
    let pr = std::fs::read_to_string(f.dir.path().join("pr.txt")).unwrap_or_default();
    assert!(
        pr.contains("Update vulnerable dependencies"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(f.seen().contains("vulns_tried"));

    std::fs::remove_file(f.dir.path().join("pr.txt")).unwrap();
    let calls = f.dir.path().join("gh-calls.txt");
    std::fs::remove_file(&calls).unwrap();
    f.lastout(&["run", "--only", "vulns"]);
    assert!(!calls.exists(), "same findings must not start a second try");
}

#[test]
fn fix_vulns_off_only_reports() {
    let f = fixture();
    f.with_agents("APPROVE");
    let config = std::fs::read_to_string(f.dir.path().join("config.toml")).unwrap();
    std::fs::write(
        f.dir.path().join("config.toml"),
        format!("fix_vulns = false\n{config}"),
    )
    .unwrap();
    let report = r#"{"results":[{"packages":[{"package":{"name":"tar"},"vulnerabilities":[{"id":"GHSA-1","affected":[{"ranges":[{"events":[{"fixed":"2.0"}]}]}]}],"groups":[{"ids":["GHSA-1"],"max_severity":"9.1"}]}]}]}"#;
    script(&f, "osv-scanner", &format!("echo '{report}'; exit 1"));
    let out = f.lastout(&["run", "--only", "vulns"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 new (1 critical): GHSA-1 (tar)"));
    assert!(!f.dir.path().join("pr.txt").exists());
}

#[test]
fn limited_agent_is_retried_after_its_reset() {
    let f = fixture();
    f.with_agents("APPROVE");
    let marker = f.dir.path().join("was-limited");
    let flaky = format!(
        "if [ -e {m} ]; then echo fixed > fix.txt; else touch {m}; echo 'usage limit reached, try again in 2 seconds' >&2; exit 1; fi",
        m = marker.display()
    );
    let config = format!(
        "worker = [\"flaky\"]\nreviewer = [\"rev\"]\n[agents.flaky]\nworker = [\"sh\", \"-c\", \"{flaky}\"]\n[agents.rev]\nreviewer = [\"sh\", \"-c\", \"echo APPROVE\"]\n"
    );
    std::fs::write(f.dir.path().join("config.toml"), config).unwrap();
    let out = f.lastout(&["run", "--only", "issues"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("all agents at their limit; waiting until"),
        "{report}"
    );
    assert!(report.contains("draft PR"), "{report}");
}

#[test]
fn stale_build_output_is_reported_then_freed() {
    let f = fixture();
    std::fs::write(f.repo.join(".gitignore"), "node_modules/\n").unwrap();
    for dir in ["node_modules", "dist"] {
        std::fs::create_dir_all(f.repo.join(dir)).unwrap();
        std::fs::write(f.repo.join(dir).join("big.bin"), vec![0u8; 2 << 20]).unwrap();
    }
    let config = |extra: &str| {
        std::fs::write(
            f.dir.path().join("config.toml"),
            format!("stale_days = 0\n{extra}"),
        )
        .unwrap()
    };

    config("");
    let out = f.lastout(&["run", "--only", "disk"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(report.contains("2 MB reclaimable in 1 folders"), "{report}");
    assert!(f.repo.join("node_modules").exists());

    config("reclaim_disk = true\n");
    f.lastout(&["run", "--only", "disk"]);
    assert!(
        !f.repo.join("node_modules").exists(),
        "ignored build output goes"
    );
    assert!(
        f.repo.join("dist/big.bin").exists(),
        "a folder git does not ignore stays"
    );
}

#[test]
fn without_armed_nothing_changes_and_report_says_how() {
    let f = fixture();
    let wt = f.dir.path().join("wt-done");
    git(
        &f.repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "done",
            wt.to_str().unwrap(),
        ],
    );
    std::fs::write(f.dir.path().join("config.toml"), "armed = false\n").unwrap();
    let out = f.lastout(&["run", "--only", "cleanup"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("report-only: add `armed = true`"),
        "{report}"
    );
    assert!(report.contains("would remove worktree"), "{report}");
    assert!(wt.exists() && f.branch_exists("done"));
}

#[test]
fn own_agent_session_does_not_make_repo_busy() {
    let f = fixture();
    let wt = f.dir.path().join("state/2026-01-01/wt/own");
    std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
    git(
        &f.repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "own",
            wt.to_str().unwrap(),
        ],
    );
    let sessions = f.dir.path().join("home/.claude/projects/-own");
    std::fs::create_dir_all(&sessions).unwrap();
    let line = format!("{{\"type\":\"user\",\"cwd\":\"{}\"}}\n", wt.display());
    std::fs::write(sessions.join("s.jsonl"), line).unwrap();
    let out = f.lastout(&["run", "--only", "sync"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(!report.contains("agent session active"), "{report}");
}

#[test]
fn pull_works_beside_local_changes_and_gives_way_to_conflicts() {
    let f = fixture();
    let other = f.dir.path().join("other");
    git(
        f.dir.path(),
        &[
            "clone",
            "--quiet",
            f.dir.path().join("origin.git").to_str().unwrap(),
            "other",
        ],
    );
    let push = |text: &str| {
        std::fs::write(other.join("shared.txt"), text).unwrap();
        git(&other, &["add", "-A"]);
        git(&other, &["commit", "--quiet", "-m", text]);
        git(&other, &["push", "--quiet"]);
    };
    push("one");
    std::fs::write(f.repo.join("untracked.txt"), "mine").unwrap();
    let out = f.lastout(&["run", "--only", "sync"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("pulled 1 commits"));

    push("two");
    std::fs::write(f.repo.join("shared.txt"), "my edit").unwrap();
    let out = f.lastout(&["run", "--only", "sync"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("fetched only: local changes or commits block the pull"),
        "{report}"
    );
    assert_eq!(
        std::fs::read_to_string(f.repo.join("shared.txt")).unwrap(),
        "my edit"
    );
}

#[test]
fn own_failing_pr_gets_one_repair_and_healthy_ones_are_listed() {
    let f = fixture();
    f.with_agents("APPROVE");
    git(&f.repo, &["checkout", "--quiet", "-b", "lastout/issue-7"]);
    git(
        &f.repo,
        &["commit", "--quiet", "--allow-empty", "-m", "first try"],
    );
    git(
        &f.repo,
        &["push", "--quiet", "-u", "origin", "lastout/issue-7"],
    );
    git(&f.repo, &["checkout", "--quiet", "main"]);
    let prs = r#"[{"number":5,"title":"Fix #7","url":"u5","headRefName":"lastout/issue-7","statusCheckRollup":[{"name":"build","conclusion":"FAILURE"}]},
                  {"number":6,"title":"Docs","url":"u6","headRefName":"lastout/docs-1","statusCheckRollup":[{"conclusion":"SUCCESS"}]}]"#;
    std::fs::write(f.dir.path().join("prs.json"), prs).unwrap();
    let tip = |f: &Fixture| {
        let out = Command::new("git")
            .args(["rev-parse", "lastout/issue-7"])
            .current_dir(f.dir.path().join("origin.git"))
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let before = tip(&f);

    let out = f.lastout(&["run", "--dry-run", "--only", "prs"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("would try to repair #5"));
    assert_eq!(tip(&f), before);

    let out = f.lastout(&["run", "--only", "prs"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("#5 repaired by fake, approved by rev, pushed"),
        "{report}"
    );
    assert!(
        report.contains("1 LastOut PRs wait for you: #6"),
        "{report}"
    );
    let after = tip(&f);
    assert_ne!(after, before, "the fix must reach the PR branch");

    let out = f.lastout(&["run", "--only", "prs"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(report.contains("#5 Fix #7: failing checks"), "{report}");
    assert_eq!(tip(&f), after, "one repair try per PR");
}

#[test]
fn rejected_repair_leaves_the_pr_branch_alone() {
    let f = fixture();
    f.with_agents("REJECT");
    git(&f.repo, &["checkout", "--quiet", "-b", "lastout/issue-7"]);
    git(
        &f.repo,
        &["commit", "--quiet", "--allow-empty", "-m", "first try"],
    );
    git(
        &f.repo,
        &["push", "--quiet", "-u", "origin", "lastout/issue-7"],
    );
    git(&f.repo, &["checkout", "--quiet", "main"]);
    let prs = r#"[{"number":5,"title":"Fix #7","url":"u5","headRefName":"lastout/issue-7","statusCheckRollup":[{"name":"build","conclusion":"FAILURE"}]}]"#;
    std::fs::write(f.dir.path().join("prs.json"), prs).unwrap();
    let out = f.lastout(&["run", "--only", "prs"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("#5 not repaired, rev rejected the fix: because"),
        "{report}"
    );
    let local = Command::new("git")
        .args([
            "rev-list",
            "--count",
            "origin/lastout/issue-7..lastout/issue-7",
        ])
        .current_dir(&f.repo)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&local.stdout).trim(),
        "0",
        "rejected commit must not stay on the branch"
    );
}

#[test]
fn todays_commits_are_reviewed_once() {
    let f = fixture();
    git(&f.repo, &["config", "user.email", "t@example.com"]);
    let calls = f.dir.path().join("review-calls.txt");
    let config = format!(
        "armed = true\nreviewer = [\"rev\"]\n[agents.rev]\nreviewer = [\"sh\", \"-c\", \"cat >> {}; echo 'src/a.rs:4: off by one'; echo 'src/b.rs:9: unchecked index'\"]\n",
        calls.display()
    );
    std::fs::write(f.dir.path().join("config.toml"), config).unwrap();
    f.lastout(&["run", "--only", "review"]);
    assert!(calls.exists(), "the fixture's first commit is from today");
    std::fs::remove_file(&calls).unwrap();
    f.lastout(&["run", "--only", "review"]);
    assert!(!calls.exists(), "the same commits are not reviewed twice");

    std::fs::write(f.repo.join("a.txt"), "new line").unwrap();
    git(&f.repo, &["add", "-A"]);
    git(&f.repo, &["commit", "--quiet", "-m", "todays work"]);
    let out = f.lastout(&["run", "--only", "review"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("review: 2 findings by rev in 1 commits: src/a.rs:4: off by one; src/b.rs:9: unchecked index"),
        "{report}"
    );
    assert!(
        std::fs::read_to_string(&calls)
            .unwrap()
            .contains("todays work")
    );
}

#[test]
fn bot_account_uploads_report_file_then_posts_it() {
    let f = fixture();
    let (stdin, argv) = (
        f.dir.path().join("curl-stdin.txt"),
        f.dir.path().join("curl-argv.txt"),
    );
    script(
        &f,
        "curl",
        &format!(
            "echo \"$@\" >> {}\nin=$(cat)\necho \"$in\" >> {}\ncase \"$in\" in *api/v4/files*) echo '{{\"file_infos\":[{{\"id\":\"file1\"}}]}}';; esac",
            argv.display(),
            stdin.display()
        ),
    );
    let bot = [
        ("LASTOUT_MATTERMOST_URL", "https://chat.example.com/"),
        ("LASTOUT_MATTERMOST_TOKEN", "sekrit"),
        ("LASTOUT_MATTERMOST_CHANNEL", "chan9"),
        (
            "LASTOUT_MATTERMOST_WEBHOOK",
            "https://chat.example.com/hooks/unused",
        ),
    ];
    f.lastout_env(&["run", "--only", "sync"], &bot);
    let (stdin, argv) = (
        std::fs::read_to_string(&stdin).unwrap(),
        std::fs::read_to_string(&argv).unwrap(),
    );
    assert!(
        stdin.contains("https://chat.example.com/api/v4/files") && stdin.contains("api/v4/posts"),
        "{stdin}"
    );
    assert!(
        stdin.contains("Bearer sekrit") && !stdin.contains("hooks/unused"),
        "{stdin}"
    );
    assert!(
        !argv.contains("sekrit"),
        "token must not be in argv: {argv}"
    );
    assert!(
        argv.contains("channel_id=chan9") && argv.contains("lastout-report.html"),
        "{argv}"
    );
    let night = std::fs::read_dir(f.dir.path().join("state"))
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| e.path().join("mattermost.json").exists())
        .unwrap()
        .path();
    let body = std::fs::read_to_string(night.join("mattermost.json")).unwrap();
    assert!(
        body.contains("\"file_ids\":[\"file1\"]") && body.contains("chan9"),
        "{body}"
    );
    assert!(
        std::fs::read_to_string(night.join("lastout-report.html"))
            .unwrap()
            .contains("<b>sync</b>")
    );
}
