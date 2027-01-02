# Implementation status

As of 2026-12-30, version 0.2.0. Statuses: Not Started, In Progress, Implemented
(code exists, not exercised), Tested (exercised by automated tests or a scripted
run against local stand-ins), Completed (also verified with real services on
target platforms), Blocked. **Nothing is Completed yet.**

| Area | Status | Notes |
|---|---|---|
| Agent loop, retries, stall detection, limits | Tested | |
| Verification before "done" (plan, unchecked code, goal review) | Tested | A prompt to verify, not proof |
| Context management: budget, pruning, structured summary, `/context`, `/compact` | Tested | Never measured with a real model |
| Goal mode | Tested | No stored success criteria |
| Subagents: explore, review, worker; per-role models | Tested | No background agents or worktrees |
| Permission engine, workspace boundary | Tested | Not reviewed independently; no OS sandbox |
| File and command tools | Tested | |
| Background processes, `/processes` | Tested | Killed when Nirmaan exits |
| Web search: Tavily, Brave, Firecrawl | Tested | Stand-in servers only. **No real search API call made** |
| Web page reading | Tested | Also read one real GitHub page |
| `/web-search`, `nirmaan keys` | Tested | |
| Saved keys: private file | Tested | |
| Saved keys: system keychain | Implemented | Compiles on each platform; **never run against a keychain** |
| Providers: Anthropic, Chat Completions | Tested | Fake server only. **No real model API call made** |
| Gemini, OpenRouter, Ollama specifics | Implemented | |
| Model discovery, add provider and model | Tested | Fake server |
| Edit, delete and connectivity test for providers/models | Not Started | Re-adding a name replaces it |
| Sessions: new, switch, search, rename, delete, export | Tested | |
| Project notes | Tested | Inspect and delete; no edit |
| Headless `nirmaan run` | Tested | |
| TUI: welcome, slash menu, dialogs, activity card, sidebar, queue | Tested | Linux, in tmux |
| TUI mouse, paste | Implemented | |
| `/agent-config` | Tested | |
| Install scripts, release builds | Tested | Installed on Linux, macOS, Windows in CI. **No release published** |
| `nirmaan update`, `/update` | Tested | Reports only; does not replace itself |
| Git tools and `/git` | Tested | Real git against temporary repositories |
| GitHub tools | Tested | Stand-in `gh` only. **Never run against GitHub** |
| Instruction files: yours, project, per folder | Tested | Folder files load for file tools, not shell commands |
| `/init`, `/review`, `/plan`, `nirmaan init` | Tested | Fake model only: **review quality not judged with a real one** |
| `/debug`, `/theme`, `/attach-media` | Not Started | |
| Media attachment | Not Started | |
| MCP, skills, plugins | Not Started | |
| Command sandbox, allow/deny rules | Not Started | |

## Platforms

| Platform | State |
|---|---|
| Linux x86_64 | CI tests and install pass; binary run by hand |
| Linux ARM64 | CI tests and install pass; not run by hand, no Raspberry Pi tried |
| Windows x86_64 | CI tests and install pass; interface never used interactively |
| macOS ARM64 | CI tests and install pass; never run by hand |
| macOS Intel | Builds; never run |
| Android / Termux | Builds in CI; **never run on a device** |
