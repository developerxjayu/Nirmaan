# Commands and keys

## Shell

```
nirmaan [--workspace DIR] [--model provider/id] [--continue | --resume ID]
nirmaan run "task" [--mode M] [--permissions P] [--json]
nirmaan sessions
```

`run` exits with status 1 if the task does not complete. A task can complete
even though an action was refused; read the summary. Without a terminal,
anything needing approval is refused.

## In the interface

| Command | |
|---|---|
| `/help` | Commands and keys |
| `/model` | Choose a model and thinking level; add models and providers |
| `/mode`, `/permissions` | Change mode or approval profile |
| `/sessions`, `/session`, `/new` | Browse, rename, delete, clear, export, start |
| `/workspace` | Select the project directory |
| `/memory` | View and delete project notes |
| `/agent-config` | Limits and animation |
| `/queue` | Remove queued messages |
| `/export`, `/clear` | Save as Markdown, or clear history |
| `/doctor` | Show setup and whether key variables are set |
| `/quit`, `/exit` | Leave |

| Key | |
|---|---|
| Enter / Alt+Enter or Ctrl+J | Send / new line |
| Esc | Close a menu, or interrupt |
| Ctrl+C | Interrupt, close, clear input, then quit |
| Ctrl+O, Tab | Open the latest activity, browse activity |
| Ctrl+B, or ← on empty input | Session sidebar (type to search, Del, Ctrl+R, Ctrl+N) |
| Ctrl+X | Remove the last queued message |
| PgUp, PgDn, wheel | Scroll |

In an approval dialog: `y` once, `a` for this session, `n` or Esc to deny.
