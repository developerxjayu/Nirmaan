# Nirmaan

A terminal coding agent written in Rust. It reads your project, edits files, runs
commands, checks the result and reports only what actually happened.

**Early development (0.2).** The agent loop, context management, permissions,
file and shell tools, subagents, background processes, web search and page
reading, undo, git and GitHub tools, sessions and a terminal interface work.
Several planned features are not built yet. **No real model, search or GitHub
API has been called**: they are tested against local stand-ins only. See [implementation status](docs/development/IMPLEMENTATION_STATUS.md).

## Quick start

Linux, macOS, Raspberry Pi and Android (Termux):

```sh
curl -fsSL https://raw.githubusercontent.com/developerxjayu/Nirmaan/main/scripts/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/developerxjayu/Nirmaan/main/scripts/install.ps1 | iex
```

Until a release is published this builds from source, so install Rust and a C
compiler first: see [installing and updating](docs/user-guide/INSTALLATION.md).
Then:

```sh
nirmaan keys set anthropic        # or openrouter, openai, gemini
cd ~/code/my-project
nirmaan init                      # optional: a starter AGENTS.md
nirmaan
```

One task without the interface:

```sh
nirmaan run "explain what this project does" --mode chat
```

## What it does today

- Agent loop with tool use, retries, interruption, stall detection and layered context compaction
- Modes `chat`, `plan`, `build`, `goal`; permission profiles `ask`, `balanced`, `unrestricted`
- `AGENTS.md` instructions, yours, the project's and each folder's, sized to the model; `/init`, `/review`, `/plan`
- Tools: read, list, search, write, edit and delete files; run commands, also in the background; ask you; plan; remember
- Undo, redo and diff of what each task changed, without touching your git history
- Git: status, diff, history, commit, branch and push; GitHub pull requests, issues and Actions through `gh`, asking before anything is pushed or posted
- Subagents that explore, review or carry out a piece of work in their own context
- Web search (Tavily, Brave, Firecrawl) and page reading, with page text treated as untrusted
- Providers: Anthropic, OpenAI, OpenRouter, Gemini, Ollama and other OpenAI-compatible APIs
- API keys saved in the system keychain, or a private file
- Saved sessions and per-project notes in SQLite
- Terminal UI with a slash menu, activity timeline, session sidebar and follow-up queue

Nirmaan is **not a sandbox**. A command you approve runs with your full user
rights. Read [SECURITY](docs/architecture/SECURITY.md) before using
`unrestricted`.

## Documentation

- User guide: [installing and updating](docs/user-guide/INSTALLATION.md),
  [configuration](docs/user-guide/CONFIGURATION.md),
  [commands](docs/user-guide/COMMANDS.md),
  [providers](docs/user-guide/PROVIDERS.md),
  [workspaces](docs/user-guide/WORKSPACES.md),
  [memory](docs/user-guide/MEMORY.md),
  [troubleshooting](docs/user-guide/TROUBLESHOOTING.md)
- Design: [architecture](docs/architecture/ARCHITECTURE.md), [decisions](docs/adr/),
  [research](docs/research/OPEN_SOURCE_AGENT_RESEARCH.md)
- Project: [roadmap](docs/development/ROADMAP.md),
  [testing](docs/development/TESTING_STRATEGY.md),
  [known issues](docs/development/KNOWN_ISSUES.md)

## Licence

No licence has been chosen yet, so none is granted. This is the repository
owner's decision to make.
