# Commands and keys

## Shell

```
nirmaan [--workspace DIR] [--model provider/id] [--continue | --resume ID]
nirmaan run "task" [--mode M] [--permissions P] [--json]
nirmaan init                 # a starter AGENTS.md from your manifests
nirmaan sessions
nirmaan diff                 # what the latest task changed
nirmaan undo [--yes]         # take the latest task's changes back
nirmaan redo [--yes]         # put them back again
nirmaan keys set NAME | list | remove NAME
nirmaan update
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
| `/init [what to stress]` | Have the agent write or improve `AGENTS.md` |
| `/plan [task]` | Plan one task without changing anything; alone, switch to plan mode |
| `/review [branch, commit, #PR or words]` | Review without changing anything |
| `/memory` | View and delete project notes |
| `/diff` | What the latest task changed |
| `/git`, `/git diff` | Branch, commits and GitHub access; everything not committed |
| `/undo`, `/redo` | Take a task's changes back, or put them back |
| `/context`, `/compact` | Show what fills the context window; summarise older turns |
| `/subagents` | What subagents did, and their limits |
| `/processes` | Background processes: output, stop, restart |
| `/web-search` | Web search and page reading: keys, services, tests |
| `/agent-config` | Limits and animation |
| `/queue` | Remove queued messages |
| `/export`, `/clear` | Save as Markdown, or clear history |
| `/doctor` | Show the setup and where each key comes from |
| `/update` | Check for a newer release and show how to update |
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
Pushing, posting to GitHub and discarding changes offer only `y` or `n`: they
are asked about every time.

## Review and plan

`/review` alone reviews what is not committed. `/review main` reviews what your
branch adds to `main`, `/review a1b2c3d` one commit, `/review #12` a pull
request (needs `gh`). Findings are ranked P0 to P3 with file and line.

`/review` and `/plan <task>` are read-only whatever your mode is, and leave the
mode as you set it. A message typed while one runs stays in the input box.
See [Workspaces](WORKSPACES.md#instruction-files) for `AGENTS.md`.

## Git and GitHub

In a git repository the agent can look at status, differences and history on its
own. It commits, branches or pushes when you ask, and each of those is approved
first.

For pull requests, issues and Actions runs, install the
[GitHub CLI](https://cli.github.com) and sign in once:

```sh
pkg install gh        # Termux; elsewhere see cli.github.com
gh auth login
```

`/git` or `/doctor` says whether it is ready. Nirmaan uses that sign-in and never
sees the token.

## Undo

Each task that changes files can be undone, one at a time, newest first. Before
anything happens you see which files would be removed, restored or recreated.

- A file you edited after the task is left as it is, and listed with the reason.
- Your own git history, staging area and stashes are not touched.
- The agent is told what was undone, so it does not assume its changes are
  still there.

What undo cannot bring back: files that look like credentials, files over the
size limit, writes made by a background process after the task, changes made by
commands to files your `.gitignore` excludes, and anything outside the project.
Undo needs `git` to be installed.
