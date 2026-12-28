# Open-source agent research

## Scope and honesty note

This is a **light, targeted reading** of source, done on 2026-12-28 *after* the
first version of the engine was written. It checked a few areas (permissions,
loop protection, context, storage). Nothing was built or run, and most of each
codebase was not read. No code was copied. A fuller study is still owed.

| Project | Commit | Licence | Language |
|---|---|---|---|
| [openai/codex](https://github.com/openai/codex) | `9867be85` | Apache-2.0 | Rust |
| [block/goose](https://github.com/block/goose) | `250d77de` | Apache-2.0 | Rust |
| [anomalyco/opencode](https://github.com/anomalyco/opencode) | `e093eb35` | MIT | TypeScript |
| [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent) | `2b95d3b9` | MIT | Python |

## Observations

**Codex**
- Approval policy (`AskForApproval`: untrusted, on-request, granular, never) and
  sandbox mode (read-only, workspace-write, danger-full-access) are separate
  settings: `codex-rs/protocol/src/protocol.rs`, `config_types.rs`.
- Enforces isolation in the OS: bubblewrap/seccomp on Linux, Seatbelt on macOS,
  Windows support: `codex-rs/linux-sandbox`, `codex-rs/sandboxing`.

**Goose**
- Modes: auto (default), approve, smart_approve:
  `crates/oi-kit-provider-types/src/goose_mode.rs`.
- Tool calls pass through `ToolInspector`s (`tool_inspection.rs`), including a
  counter of consecutive identical calls (`tool_monitor.rs`).
- Compaction threshold 0.8: `crates/oi-kit-context-management/src/lib.rs`.
- Sessions in SQLite: `crates/goose/src/session/session_manager.rs`.

**OpenCode**
- Permission rules, last match wins: `packages/core/src/permission/policy.ts`.
- With nobody present, what would need approval is denied: `permission.ts`.
- On the last allowed step the model is told tools will not run and asked to
  report: `packages/core/src/session/runner/llm.ts`.

**Hermes Agent**
- Per-agent iteration budget, unlimited by default: `agent/iteration_budget.py`.
- Repeated identical calls steer the model through the tool result instead of
  ending the turn: `agent/tool_guardrails.py`.
- Some command blocks apply before any auto-approve setting: `approval/floors.py`.
- SQLite FTS5 session search: `persistence/sqlite/`.

## Where Nirmaan stands

| Topic | Nirmaan | Compared |
|---|---|---|
| Mode vs approval | Separate settings | Like Codex's split |
| Repetition | Warn at 3, stop at 5, keyed on call *and result* | Between Hermes (steer) and Goose (count calls) |
| No one to ask | Deny | Like OpenCode |
| Destructive commands | Refused in every profile | Like Hermes floors, far simpler |
| Compaction | At 80% | Same figure as Goose |
| OS sandbox | **None** | Well behind Codex |

## Ideas worth taking next

1. OS sandboxing for commands, starting with Linux.
2. User-editable allow/deny rules for commands.
3. A closing report when the step limit is reached.
4. Full-text search over past sessions.
