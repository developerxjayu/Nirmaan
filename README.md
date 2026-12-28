# Nirmaan

A terminal coding agent written in Rust. It reads your project, edits files, runs
commands, checks the result and reports only what actually happened.

**Early development.** The core loop, permissions, file and shell tools, sessions
and a terminal interface work. Web search, subagents, GitHub tools and several
other planned features are not built yet. **No real model API has been called**:
providers are tested against a local fake server only. See
[implementation status](docs/development/IMPLEMENTATION_STATUS.md).

## Quick start

```sh
git clone https://github.com/developerxjayu/Nirmaan && cd Nirmaan
cargo install --path apps/nirmaan-cli

export ANTHROPIC_API_KEY=...      # or another provider, see the user guide
cd ~/code/my-project
nirmaan
```

One task without the interface:

```sh
nirmaan run "explain what this project does" --mode chat
```

## What it does today

- Agent loop with tool use, retries, interruption, stall detection and context compaction
- Modes `chat`, `plan`, `build`, `goal`; permission profiles `ask`, `balanced`, `unrestricted`
- Tools: read, list, search, write, edit and delete files; run commands; ask you; plan; remember
- Providers: Anthropic, OpenAI, OpenRouter, Gemini, Ollama and other OpenAI-compatible APIs
- Saved sessions and per-project notes in SQLite
- Terminal UI with a slash menu, activity timeline, session sidebar and follow-up queue

Nirmaan is **not a sandbox**. A command you approve runs with your full user
rights. Read [SECURITY](docs/architecture/SECURITY.md) before using
`unrestricted`.

## Documentation

- User guide: [installation](docs/user-guide/INSTALLATION.md),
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
