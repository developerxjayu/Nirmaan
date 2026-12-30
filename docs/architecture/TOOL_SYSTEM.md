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
| `run_command` | `sh` (PowerShell on Windows), no stdin, timeout, process tree killed on exit; `background: true` for servers and watchers |
| `process` | List background processes, read or wait for their output, stop or restart them. All are killed when Nirmaan exits |
| `web_search` | Offered only when a search service is set up. Returns titles, addresses and snippets |
| `web_fetch` | A page as Markdown: main content, absolute links. Long pages are saved whole and returned in part |
| `delegate` | Runs a [subagent](SUBAGENT_SYSTEM.md) (defined in `nirmaan-agent`) |
| `ask_user` | One question with optional choices |
| `update_plan` | Shown in the activity timeline |
| `remember` | Saves a project note (defined in `nirmaan-agent`) |

Output is capped (30,000 characters), keeping the start and end. Configured API
keys are redacted from output, and `*_API_KEY` variables are removed from the
command's environment.

`chat` and `plan` modes do not offer changing tools, and the policy refuses them
anyway if called.

## Web tools

`crates/nirmaan-web` does the work; `nirmaan-tools` decides what the model sees.

- Search services (Tavily, Brave, Firecrawl) share one result shape. The chosen
  one is tried first and the others are fallbacks.
- Results and pages are wrapped in `<web_results>` or `<web_content>` with a
  line saying the text is information, not instructions; closing tags inside the
  text are broken so it cannot escape the wrapper. This lowers the risk of
  prompt injection; it does not remove it.
- A redirect to another site is not followed: the agent is told the new address
  and must ask for it, so approval is per site.
- Pages that need JavaScript come back thin. With a Firecrawl key, public pages
  can be read through Firecrawl (`fetch = "auto"` tries it when a direct read
  fails or finds almost nothing).

Not built: git and GitHub tools, MCP.
