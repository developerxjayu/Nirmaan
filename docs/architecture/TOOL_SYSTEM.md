# Tool system

`crates/nirmaan-tools`. A tool gives its schema, the `Action`s a call would take,
and how to run it. `Registry::execute` checks every action before running.

| Tool | Notes |
|---|---|
| `read_file` | UTF-8, up to 4 MB, optional line range |
| `list_dir` | |
| `search_files` | Regex; respects `.gitignore`; skips credential files |
| `write_file`, `edit_file` | `edit_file` needs a unique match unless `replace_all` |
| `delete_file` | Asks first except in `unrestricted` |
| `run_command` | `sh` (PowerShell on Windows), no stdin, timeout, process tree killed on exit |
| `ask_user` | One question with optional choices |
| `update_plan` | Shown in the activity timeline |
| `remember` | Saves a project note (defined in `nirmaan-agent`) |

Output is capped (30,000 characters), keeping the start and end. Configured API
keys are redacted from output, and `*_API_KEY` variables are removed from the
command's environment.

`chat` and `plan` modes do not offer changing tools, and the policy refuses them
anyway if called.

Not built: web search and fetch, background processes, git and GitHub tools, MCP.
