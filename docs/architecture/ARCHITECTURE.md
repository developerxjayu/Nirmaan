# Architecture

A Cargo workspace. The engine knows nothing about the terminal.

```
apps/nirmaan-cli  ──┐            binary `nirmaan`: arguments, headless run
apps/nirmaan-tui  ──┤            rendering and input only
                    ▼
crates/nirmaan-agent             the execution loop, prompt, compaction, memory tool
   ├── nirmaan-providers         model APIs behind one `Provider` trait
   ├── nirmaan-store             SQLite: sessions, timelines, notes
   └── nirmaan-tools             tools and the gateway that runs them
          ├── nirmaan-permissions   the policy and workspace boundary
          └── nirmaan-web           search services, page reading, update check
nirmaan-core                     shared types: messages, events, config, saved keys
```

## Boundaries

- **Engine → frontend:** a stream of `Event`s. The same events are saved and
  replayed when a session is reopened.
- **Engine → user:** the `Interactor` trait (`approve`, `ask`). The TUI shows a
  dialog; `nirmaan run` asks on the terminal, or refuses if there is none.
- **Model → machine:** only through `Registry::execute`, which applies the
  policy to every action of every call.
- **Engine → model:** the `Provider` trait. Provider differences stay in the adapters.

## One task

1. The frontend builds a `Task`: session, prompt, `ToolContext` (workspace,
   mode, profile, interactor, cancellation).
2. The engine loads history, adds the prompt and calls the model.
3. Tool calls go through the gateway, reads together and changes one at a time;
   results go back to the model.
4. It repeats until the model stops, a limit is hit, the run stalls or you cancel.
5. The final summary lists changed files and the commands run after the last
   change, taken from tool results rather than from the model's text.
