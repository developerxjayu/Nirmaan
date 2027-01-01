# Subagents

A subagent is a second run of the same engine with its own context window. It
does one job and hands back a report, so the detail it read along the way never
enters the main agent's window. Code: `crates/nirmaan-agent/src/delegate.rs`.

## The `delegate` tool

`delegate { role, task }`. The subagent sees none of the conversation, so `task`
must be a complete brief; the tool description says so.

| Role | May | Runs |
|---|---|---|
| `explore` | read the project and the web | several at once |
| `review` | read the project and the web | several at once |
| `worker` | also change files and run commands | one at a time |

`worker` is only offered in `build` and `goal` mode. Read-only roles run in
`plan` mode, so the policy, not the prompt, stops them changing anything.

## What a subagent inherits, and what it does not

- Inherited: permission profile, approvals already given for the session, the
  workspace, the interrupt.
- Its approval requests are labelled, for example `[worker subagent] Run …`.
- Never available: `delegate` (no nesting), `ask_user`, `update_plan`,
  `remember`, `git_write`, `github_write`, and the conversation.
- Its own: context window and compaction, file-freshness records, step limit
  (`subagent_max_steps`, 30).

## What the main agent is told

The report, the step and token counts, whether it finished, and, for a worker,
the files changed and commands run afterwards, **taken from tool records**, not
from what the subagent claims. A change a worker made counts as a change of the
task, so the main agent is still asked to verify it.

## Limits and settings

`/subagents` shows recent ones. `/agent-config` sets whether delegation is on,
how many read-only subagents run at once (4) and their step limit. A role can use
another model:

```toml
[agents]
explore = "openrouter/some-cheaper-model"
```

If that model cannot be used, the role falls back to the main model and says so.

## Not built

Background subagents, separate git worktrees for parallel workers, and resuming
a finished subagent.
