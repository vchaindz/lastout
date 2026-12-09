# LastOut config

Optional, at `~/.config/lastout/config.toml`. Defaults shown, except `folders` and `clone`.

```toml
folders = ["~/github/foo", "~/github"]   # a repo, or a parent scanned two levels deep
days = 7                                 # session lookback when folders is empty
until = "07:00"                          # start no agent work after this time; default: no limit
run_minutes = 30                         # time limit for one agent run
max_issues = 2                           # per repo per night
worker = ["claude", "codex", "gemini"]   # first one that is installed and not at its usage limit
reviewer = ["codex", "claude"]           # first one that is not the worker

[[clone]]                                # cloned when the path is missing
url = "git@github.com:org/repo.git"
path = "~/github/repo"

[agents.claude]                          # replace a built-in command; the prompt arrives on stdin
worker = ["claude", "-p", "--permission-mode", "acceptEdits"]
```

More keys:

| Key | Default | Effect |
|---|---|---|
| `armed` | `false` | Without it every run is report-only, like `--dry-run` |
| `fix_vulns` | `true` | Prepare a draft PR that raises vulnerable dependencies |
| `repair_prs` | `true` | One repair try for a LastOut PR with failing checks |
| `review_commits` | `true` | Let a reviewer agent read your commits since the last run |
| `orphan_hours` | `12` | Minimum age before a parentless agent process counts as orphan |
| `orphan_patterns` | `["claude", "codex", "gemini", "mcp"]` | Command line must contain one of these |
| `kill_orphans` | `false` | Kill orphans instead of only reporting them |
| `stale_days` | `30` | A repo untouched this long has its build output measured |
| `reclaim_disk` | `false` | Delete that build output instead of only reporting it |

Settings for one repo:

```toml
[[repo]]
path = "~/github/example"
skip = false
off = ["issues", "docs"]
```

`skip = true` leaves the repo out. `off` switches single steps off for it.

State lives in `~/.local/state/lastout/`: one folder per night with `REPORT.md`, `events.jsonl`,
agent logs and worktrees, plus `seen.json`.
