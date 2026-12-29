# Open-source agent research

## Scope

Targeted source reading on 2026-12-28, focused on the **agent loop** and
**context management**. Nothing was built or run, large parts of each codebase
were not read, and no code was copied. Repository contents were treated as
untrusted data.

| Project | Commit | Licence | Language |
|---|---|---|---|
| [openai/codex](https://github.com/openai/codex) | `9867be85` | Apache-2.0 | Rust |
| [block/goose](https://github.com/block/goose) | `250d77de` | Apache-2.0 | Rust |
| [anomalyco/opencode](https://github.com/anomalyco/opencode) | `e093eb35` | MIT | TypeScript |
| [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent) | `2b95d3b9` | MIT | Python |
| [OpenRouter Agent SDK](https://openrouter.ai/docs/agent-sdk/overview.md) | docs only | — | TypeScript |

## Context management

| | When it compacts | What survives verbatim | Summary shape |
|---|---|---|---|
| Codex | 90% of window, from real token usage | Newest user messages within 20k tokens | Hand-off note: progress, constraints, next steps, references |
| OpenCode | Window minus max(15%, 16k) | ~15k tokens of recent history | Fixed headings; updates the previous summary; retries if a heading is missing |
| Goose | 80% of window | Recent messages | JSON: intent, files, errors and fixes, pending work, next step; on overflow drops tool responses middle-out |
| Hermes | 50% of window (75% for small windows) | Head and tail by token budget | Headings including unverified hypotheses; old tool results become one-line stubs; stops after repeated ineffective compactions |
| OpenRouter SDK | Optional, host-defined | — | — |

Sources: `codex-rs/core/src/compact.rs`, `codex-rs/protocol/src/openai_models.rs`,
`codex-rs/prompts/templates/compact/prompt.md`;
`opencode/packages/core/src/session/compaction.ts`;
`goose/crates/oi-kit-context-management/src/{lib,summarize}.rs`;
`hermes-agent/agent/compaction/{policy,guard,stubs}.py`.

## Agent workflow

- **Stale-write refusals** (Hermes `tools/builtin/files/state.py`): a write is
  refused if the file changed since it was read, was only partly read, was never
  read and would be replaced whole, or was written by a sibling agent.
- **Loop protection**: Hermes warns and then halts on repeated calls with no
  progress (`agent/tool_guardrails.py`); Goose counts consecutive identical calls
  (`tool_monitor.rs`); the OpenRouter SDK uses stop conditions such as step count
  and maximum cost.
- **Delegation**: Codex allows 6 agent threads and depth 1
  (`core/src/config/mod.rs`); Hermes allows 10 concurrent children and depth 1;
  OpenCode runs subagents with a depth limit and its normal permission checks.
- **Last step**: OpenCode tells the model tools will not run and asks for a report
  (`packages/core/src/session/runner/llm.ts`).
- **Retries**: the OpenRouter harness tutorial retries 429/5xx only while no
  mutating tool has run.
- **Edits**: OpenCode requires a unique match and keeps the file's line endings.

## Permissions and storage

- Codex separates approval policy from sandbox mode and enforces the sandbox in
  the OS (`codex-rs/linux-sandbox`, `codex-rs/sandboxing`).
- Goose has auto, approve and smart_approve modes and a chain of tool inspectors.
- OpenCode's permission rules are last-match-wins; with nobody present, anything
  needing approval is denied.
- Goose, OpenCode and Hermes keep sessions in SQLite.

## What Nirmaan takes from this

The design that follows from these notes is in
[CONTEXT_MANAGEMENT.md](../architecture/CONTEXT_MANAGEMENT.md). Nirmaan's largest
remaining gap against this group is an **operating-system sandbox** for commands.
