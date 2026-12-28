# Implementation status

As of 2026-12-28. Statuses: Not Started, In Progress, Implemented (code exists,
not exercised), Tested (exercised by automated tests or a scripted run against a
fake model), Completed (also verified with real services on target platforms),
Blocked. **Nothing is Completed yet.**

| Area | Status | Notes |
|---|---|---|
| Agent loop, retries, stall detection, limits | Tested | |
| Goal mode | Tested | Review pass only; no stored success criteria |
| Context compaction | Tested | |
| Permission engine, workspace boundary | Tested | Not reviewed independently; no OS sandbox |
| File and command tools | Tested | |
| Providers: Anthropic, Chat Completions | Tested | Fake server only. **No real API call made** |
| Gemini, OpenRouter, Ollama specifics | Implemented | |
| Model discovery, add provider and model | Tested | Fake server |
| Edit, delete and connectivity test for providers/models | Not Started | Re-adding a name replaces it |
| OS keychain | Not Started | Environment variables only |
| Sessions: new, switch, search, rename, delete, export | Tested | |
| Project notes | Tested | Inspect and delete; no edit |
| Headless `nirmaan run` | Tested | |
| TUI: welcome, slash menu, dialogs, activity card, sidebar, queue | Tested | Linux, in tmux |
| TUI mouse, paste | Implemented | |
| `/agent-config` | Tested | Limits and reduced motion only |
| `/plan`, `/review`, `/debug`, `/git`, `/processes`, `/subagents`, `/theme`, `/update`, `/web-search`, `/attach-media` | Not Started | Plan exists as a mode |
| Web search and fetch | Not Started | |
| Background process manager | Not Started | |
| Git and GitHub tools | Not Started | Possible by hand through commands |
| Subagents | Not Started | |
| Media attachment | Not Started | |
| `nirmaan init` | Not Started | |
| MCP, skills, plugins | Not Started | |
| Packaging and releases | Not Started | |

## Platforms

| Platform | State |
|---|---|
| Linux x86_64 | CI tests pass; binary run by hand |
| Linux ARM64 | CI tests pass; not run by hand, no Raspberry Pi tested |
| Windows | CI tests pass; interface never used interactively |
| macOS | CI tests pass; binary never run by hand |
| Android / Termux | Compiles in CI; **never run** |
