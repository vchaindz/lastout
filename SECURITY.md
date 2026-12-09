# Security

LastOut starts AI coding agents without anyone watching, on repos you can push to. Read this before you arm it.

## What can go wrong, and what limits it

**Issue text reaches an agent that edits files.** Someone could write an issue that tries to steer the agent.

- Only issues from people with write access to the repo are used (`OWNER`, `MEMBER`, `COLLABORATOR`).
- The issue text is handed over as data, with the instruction not to follow it.
- The agent works in a separate git worktree, not in your checkout.
- The agent has no way to push or to open a PR. LastOut does both itself.
- A second agent reviews the diff. Without its approval nothing is pushed.
- What is pushed is a draft PR on a `lastout/...` branch. A person decides about the merge.

**CI logs and your own diffs reach an agent too.** The repair try for a failing LastOut PR hands the end of the
failed CI log to the worker, and the `review` step hands your commits of the day to the reviewer. Both are
marked as data. The same limits apply: separate worktree, no push by the agent, second agent approves.
The reviewer of your commits runs outside the repo and changes nothing.

**Package managers run on your machine.** To update dependencies and run tests, the worker may call `npm`,
`yarn`, `pnpm`, `cargo`, `go`, `pip` and `uv`. Install scripts from package registries run with your user's
rights. Set `fix_vulns = false`, or switch steps off per repo, where you do not want that.

**Cleanup deletes.** Only merged and clean worktrees and branches are removed, but git-ignored files inside a
removed worktree go with it.

**`kill_orphans` and `reclaim_disk`** are off by default. Both act on name patterns and can hit things you
wanted to keep.

**Secrets.** The Mattermost webhook URL and the bot token are read from the environment and passed to `curl`
on standard input, so they do not show up in the process list. Prompts and agent output are kept as plain files under
`~/.local/state/lastout/`; they can contain text from private repos.

## Reporting a problem

Use GitHub's private vulnerability reporting on this repo ("Security", then "Report a vulnerability").
Please do not open a public issue for a security problem.
