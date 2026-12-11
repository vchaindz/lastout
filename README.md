# LastOut

**The last one out of the office tidies up and turns off the lights. LastOut does that for your git repos.**

[![ci](https://github.com/vchaindz/lastout/actions/workflows/ci.yml/badge.svg)](https://github.com/vchaindz/lastout/actions/workflows/ci.yml)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![rust 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange.svg)

You leave with three worktrees open, two unpushed branches and an issue you meant to look at. LastOut
starts after you are gone. It syncs the repos you worked in, removes what is merged, scans for new
vulnerabilities, and lets AI coding agents (Claude Code, Codex, Gemini CLI) prepare draft PRs for new issues,
stale docs and vulnerable dependencies. One agent writes, a different one reviews, and nothing is ever
merged for you.

![A LastOut run: sync, cleanup, leftovers, a vulnerability fix PR, an issue PR and a commit review](docs/demo.gif)

*A real run, recorded on a throwaway repo with stand-ins for `gh`, the scanner and the agents.*

In the morning, this waits for you:

```text
# LastOut 2026-12-09 19:00

## github/shop-api
- sync: pulled 4 commits
- cleanup: removed worktree /home/me/github/shop-api-login and branch fix-login
- cleanup: deleted branch old-experiment
- leftovers: 3 uncommitted in shop-api, 2 unpushed on cart-rework
- vulns: 2 new (1 high): GHSA-xxxx-xxxx-xxxx (lodash), GO-2026-0001 (golang.org/x/crypto)
- vulns: draft PR https://github.com/me/shop-api/pull/41
- issues: draft PR https://github.com/me/shop-api/pull/42
- review: 1 findings by codex in 6 commits: src/cart.rs:88: total ignores the discount; full text /home/me/.local/state/lastout/2026-12-09/review-github-shop-api.md
- prs: #38 Add coupon codes: failing checks https://github.com/me/shop-api/pull/38
- prs: 2 LastOut PRs wait for you: #41, #42

## general
- disk: 12.4 GB reclaimable in 31 folders: /home/me/github/old-site/node_modules 1.6 GB
```

Only things that happened or need you get a line.

## Try it in a minute

```sh
cargo install --git https://github.com/vchaindz/lastout
lastout repos
lastout run
```

`repos` lists the repos it would work on, and why it drops the others. `run` prints what it would do:
LastOut changes nothing until you put `armed = true` in the config. Like the report? Go on with
[Set it up](#set-it-up).

> **Status: early.** Built and used on one Linux machine. Covered by tests with fake agents, by dry runs on
> real repos, and by real runs with Claude Code as worker and Codex as reviewer. Not yet run for real: the
> `update` step, `kill_orphans`, `reclaim_disk`, PR repair, the Mattermost bot account, Gemini CLI, Codex as
> worker. Expect rough edges and read the [safety model](#safety-model) first.

## What happens overnight

| You left behind | You find in the morning | Step |
|---|---|---|
| Repos behind `origin` | Fetched and fast-forwarded | `sync` |
| Merged worktrees and branches | Gone, when merged and clean | `cleanup` |
| Uncommitted files, unpushed commits, stashes | A list, so nothing is forgotten | `leftovers` |
| Dependencies with new vulnerabilities | Findings, worst first, and a draft PR with the fixes | `vulns` |
| New issues | Draft PRs | `issues` |
| `CLAUDE.md` and `README.md` behind the code | A draft PR | `docs` |
| The commits you made today | Likely bugs, found by a reviewer agent | `review` |
| Open PRs with failing checks or conflicts | A list with links | `prs` |
| Agent processes without a session, old build output | A list; killing and deleting are opt-in | `processes`, `disk` |
| Outdated agent CLIs | Updated | `update` |

Details for each step: [Steps](#steps).

## Contents

- [Safety model](#safety-model)
- [Requirements](#requirements)
- [Set it up](#set-it-up)
- [Commands](#commands)
- [Steps](#steps)
- [Configure](#configure)
- [Report to Mattermost](#report-to-mattermost)
- [Where things are](#where-things-are)
- [Troubleshooting](#troubleshooting)
- [Known limits](#known-limits)
- [Development](#development)

## Safety model

- **Report-only until you arm it.** Without `armed = true` in the config, every run is a dry run: it fetches,
  scans and reads, and prints what it would do.
- It never merges and never pushes to a default branch. PRs are drafts on `lastout/...` branches, always on
  the `origin` repo, also in a fork checkout.
- Agents cannot push. They edit in a separate worktree; LastOut pushes only after a second agent approved
  the diff.
- It deletes a worktree or branch only when it is merged and clean. A worktree with local changes or
  untracked files, a worktree with ignored files other than build output (a `.env`, say), a locked
  worktree, and the default branch always stay. A plain branch also needs an
  upstream that is gone, so a branch you just created is safe.
- It kills no process and deletes no build output unless the config says so.
- A repo with an agent session active in the last 30 minutes is left alone.

More in [SECURITY.md](SECURITY.md).

## Requirements

| Tool | Needed for | Required |
|---|---|---|
| Linux with systemd | Process check, nightly timer | yes |
| `git` | Everything | yes |
| [`gh`](https://cli.github.com), logged in | Issues, draft PRs, PR watch | yes |
| Rust 1.89 or newer | Building LastOut | yes |
| [`osv-scanner`](https://github.com/google/osv-scanner) or [`trivy`](https://github.com/aquasecurity/trivy) | `vulns` step | no |
| `claude`, `codex` or `gemini`, logged in | Steps that write code: `issues`, `docs`, fix PRs | no; two different ones for review |
| `curl` | Mattermost report | no |

A missing optional tool only stops the step that needs it; the report says so. A draft PR needs two different agent tools:
one writes, the other reviews.

## Set it up

### 1. Install

```sh
cargo install --git https://github.com/vchaindz/lastout
```

The binary lands in `~/.cargo/bin/lastout`.

### 2. Check the logins

```sh
gh auth status
claude --version
codex --version
```

Each agent tool must work without a prompt for login, because nobody is there at night. Run each one once by
hand first.

### 3. See which repos it would work on

```sh
lastout repos
```

Without config, LastOut takes the repos your agent sessions ran in during the last 7 days. Every dropped repo
is listed with its reason.

### 4. Do a report-only run

```sh
lastout run
```

Nothing is changed. Read the report: every delete, pull, PR and update is printed as "would ...".

### 5. Write a config (optional)

`~/.config/lastout/config.toml`, all keys optional:

```toml
folders = ["~/github"]
until = "07:00"
max_issues = 2

[[repo]]
path = "~/github/legacy-app"
off = ["issues", "docs"]
```

See [Configure](#configure) for the common cases and [docs/config.md](docs/config.md) for every key.

### 6. Arm it

```sh
mkdir -p ~/.config/lastout
echo 'armed = true' >> ~/.config/lastout/config.toml
```

Put this line at the top of the file when the file already has `[[repo]]` or other sections; a key after a
section header belongs to that section.

Try it on one repo first:

```sh
lastout run --only sync,cleanup ~/github/some-repo
```

### 7. Run it every evening

```sh
lastout install --at 19:00
```

This writes a systemd user timer and starts it. Pick a time at least 30 minutes after you usually leave, so
your last agent session is no longer counted as active.

```sh
systemctl --user list-timers lastout.timer
journalctl --user -u lastout.service
```

- The timer runs only while your user's systemd is running. To run after logout too:
  `loginctl enable-linger $USER`.
- A run that was missed because the machine was off is not caught up.
- The timer remembers the `PATH` of the shell that ran `lastout install`. Run `lastout install` again after
  you install a tool in a new location.
- `lastout uninstall` removes the timer.

### 8. Read the result

```sh
lastout report
lastout history
```

`report` prints the last report. `history` shows which lines came and went between the last two real runs.
For a chat message instead, see [Report to Mattermost](#report-to-mattermost).

## Commands

| Command | Effect |
|---|---|
| `lastout repos` | Lists the repos it would touch, and why it drops the others |
| `lastout run` | Full run; report-only until armed |
| `lastout run --dry-run` | Report-only, also when armed |
| `lastout run --only sync,cleanup` | Only the named steps |
| `lastout run ~/github/foo ~/work` | Only these repos or parent folders; overrides `folders` |
| `lastout run --until 06:30` | Starts no agent work after this time |
| `lastout report` | Prints the last report |
| `lastout history` | Shows what changed between the last two real runs |
| `lastout install --at 19:00` | Daily systemd user timer |
| `lastout uninstall` | Removes the timer |

Only one run at a time; a second one stops with a message.

## Steps

For every repo:

| Step | What it does | Changes something |
|---|---|---|
| `sync` | `git fetch --all --prune`, then `git pull --ff-only`. Local changes stay; git refuses the pull when they are in the way | pulls |
| `cleanup` | Removes worktrees and branches that are merged and clean | deletes |
| `leftovers` | Lists uncommitted files, unpushed commits, stashes | no |
| `vulns` | Scans dependencies with `osv-scanner`, or `trivy` when that is missing or fails. Reports new findings, worst first. Prepares one draft PR for the findings that have a fixed version | draft PR |
| `issues` | New issues from people with write access, with no PR linked yet, become draft PRs | draft PR |
| `docs` | Brings `CLAUDE.md` and `README.md` in line with new commits | draft PR |
| `review` | A reviewer agent reads the commits you made since the last run and reports likely bugs | no |
| `prs` | Lists your open PRs with failing checks, merge conflicts or requested changes, and LastOut's own PRs that wait for you. A LastOut PR with failing checks gets one repair try | pushes to its own PR branch |

Once per run:

| Step | What it does | Changes something |
|---|---|---|
| `processes` | Finds agent and MCP processes whose session is gone | only with `kill_orphans` |
| `disk` | Finds build output (`target/`, `node_modules/`, `dist/`, `.venv/`) that git ignores, in repos untouched for 30 days | only with `reclaim_disk` |
| `update` | Updates Claude Code, Codex and Gemini CLI and their plugins | updates |

### How a draft PR is made

```mermaid
flowchart LR
    A[Issue, stale docs or<br>vulnerable dependency] --> B[Worker agent edits<br>in its own worktree]
    B --> C{A different agent<br>reviews the diff}
    C -- APPROVE --> D[LastOut pushes the branch<br>and opens a draft PR]
    C -- rejected --> E[Branch stays local,<br>report names it]
```

The worker agent edits in its own worktree under the state folder. A different agent
reviews the diff and must answer `APPROVE`. Only then LastOut pushes the branch and opens the draft PR, with
the review in the PR text. A rejected change is not pushed: its branch stays local and the report names it.

## Configure

All keys with defaults: [docs/config.md](docs/config.md). Common cases:

**Fixed folders instead of session discovery.** A path is a repo, or a parent folder that is searched two
levels deep.

```toml
folders = ["~/github", "~/work/shop-api"]
```

**Leave a repo out, or switch steps off for it.**

```toml
[[repo]]
path = "~/github/customer-project"
skip = true

[[repo]]
path = "~/github/legacy-app"
off = ["issues", "docs", "vulns"]
```

**No agent work at all.** Run only the steps that need no agent:

```sh
lastout run --only sync,cleanup,leftovers,processes,disk
```

Or switch single agent jobs off:

```toml
fix_vulns = false
repair_prs = false
review_commits = false
```

**Choose who writes and who reviews.** The first tool that is installed and not at its usage limit is taken;
the reviewer is never the same tool as the worker.

```toml
worker = ["codex", "claude"]
reviewer = ["claude", "gemini"]
```

**Limit the night.**

```toml
until = "07:00"
run_minutes = 30
max_issues = 2
```

**Clone repos that are missing on this machine.**

```toml
[[clone]]
url = "git@github.com:me/shop-api.git"
path = "~/github/shop-api"
```

**Free disk space and kill leftover processes.** Both only report by default. Read the report for a few
nights before you switch them on.

```toml
reclaim_disk = true
kill_orphans = true
```

## Report to Mattermost

Two ways. Each real run posts its report; a dry run posts nothing.

**Incoming webhook:** the report as message text, cut at 16 000 characters.

```sh
mkdir -p ~/.config/lastout
echo 'LASTOUT_MATTERMOST_WEBHOOK=https://chat.example.com/hooks/xxx' > ~/.config/lastout/env
chmod 600 ~/.config/lastout/env
```

**Bot account:** a short message with the full report attached as HTML file `lastout-report.html`. Create a bot
account in Mattermost (Integrations, Bot Accounts), add it to the channel, and set all three values. They
win over the webhook.

```sh
cat > ~/.config/lastout/env <<'EOF'
LASTOUT_MATTERMOST_URL=https://chat.example.com
LASTOUT_MATTERMOST_TOKEN=xxx
LASTOUT_MATTERMOST_CHANNEL=channel-id
EOF
chmod 600 ~/.config/lastout/env
```

The channel ID is in the channel menu under "View Info". The bot needs the right to post and to upload
files in that channel.

The timer installed by `lastout install` reads the `env` file. For a run by hand, export the variables first.

## Where things are

| Path | Content |
|---|---|
| `~/.config/lastout/config.toml` | Config |
| `~/.config/lastout/env` | Environment for timer runs, for example the webhook URL |
| `~/.local/state/lastout/<date>/REPORT.md` | Reports of that day |
| `~/.local/state/lastout/<date>/logs/` | Prompt, output and errors of every agent run |
| `~/.local/state/lastout/<date>/wt/` | Worktrees the agents worked in |
| `~/.local/state/lastout/seen.json` | What earlier runs already saw: findings, issues, docs state |
| `~/.config/systemd/user/lastout.*` | Timer and service |

`LASTOUT_CONFIG` and `LASTOUT_STATE` point LastOut to another config file or state folder. Useful for a trial
that must not touch your real state.

## Troubleshooting

| Report line or symptom | Meaning | What to do |
|---|---|---|
| `report-only: add armed = true ...` | Config has no `armed = true` | Add it, see step 6 |
| `skipped: agent session active in last 30 minutes` | An agent worked there just now | Run later; the timer should start after you leave |
| `skipped: no origin remote` | Repo has no remote named `origin` | Nothing; LastOut works on repos with `origin` only |
| `skipped: temporary path` | Repo is under the temp folder | Nothing; such repos are left alone |
| `vulns: scanned with trivy: osv-scanner failed` | `osv-scanner` broke, `trivy` took over | Update `osv-scanner`. The two tools name findings differently, so old findings can show up as new once |
| `vulns: failed: scan failed: ...` | No scanner gave a result | Update `osv-scanner`, or install `trivy` |
| `sync: fetched only: local changes or commits block the pull` | A local edit or local commit is in the way | Commit, stash or rebase by hand |
| `prs: #17 not repaired: ...` | The one repair try for a LastOut PR did not work | Fix the PR by hand; LastOut does not try again |
| `... hit its usage limit; handing over` | Agent tool is at its limit | Next tool in the list takes over; LastOut waits when the tool names a reset time |
| `vulns: failed: neither osv-scanner nor trivy is installed` | No scanner found | Install one, or switch the step off with `off = ["vulns"]` per repo |
| `gh is not logged in: no issues, no docs PRs, no PR watch` | `gh` has no login | `gh auth login` |
| `no agent available` | No installed, logged-in tool is left | Check logins by hand; see the agent log |
| `kept local, ... rejected` | Reviewer said no | Read the reason in the line; fix or delete the branch |
| `kept, finish by hand` | Agent finished, but push or PR failed | The worktree path is in the line; push it yourself |
| No draft PR although an issue exists | Issue author has no write access, a PR is already linked, or the issue is older than the last run | By design |
| Timer did not run | User systemd was not running, or machine was off | `loginctl enable-linger $USER`; check `journalctl --user -u lastout.service` |

## Known limits

- Git-ignored files do not count as local changes. A hand-written `.env` inside a merged worktree is removed
  with it.
- `kill_orphans` matches by command line. Desktop apps, terminal multiplexers and background helpers you
  started on purpose can look like orphans.
- The worker may run `npm`, `yarn`, `pnpm`, `cargo`, `go`, `pip` and `uv`, so package install scripts run on
  your machine.
- Waiting for a usage-limit reset depends on the tool naming a time. Without one, the tool is skipped for the
  night.
- The same vulnerability fix is not tried twice. A new fix PR is prepared only when the findings changed.
- A LastOut PR gets one repair try. A check that fails for reasons outside the PR, such as a performance
  budget or a flaky test, costs that one agent run and nothing more.
- `review` costs one agent run per repo that got commits from you. The reviewer sees the diff only, not the
  rest of the repo, and a diff above 60 000 characters is cut.
- Findings without a fixed version are reported but never sent to an agent.
- Ctrl-C stops LastOut but not an agent it started; that agent ends at its own time limit. Timer runs are not
  affected.
- Issues and PRs work with GitHub only.

## Development

```sh
git clone https://github.com/vchaindz/lastout
cd lastout
cargo test
cargo clippy --all-targets -- -D warnings
```

The integration tests in `tests/night.rs` build throwaway repos and use fake `gh`, agent and scanner
programs. They need `git` only and touch nothing outside their temp folder.

## Credits

The run mechanics (agent CLIs as subprocesses, usage-limit handover, work in git worktrees) were inspired by
[sleepytoken](https://github.com/erkamyaman/sleepytoken). No code is shared.

## License

[MIT](LICENSE)
