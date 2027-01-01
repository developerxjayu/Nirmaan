# Tool system

`crates/nirmaan-tools`. A tool gives its schema, the `Action`s a call would take,
and how to run it. `Registry::execute` checks every action before running.

| Tool | Notes |
|---|---|
| `read_file` | UTF-8, up to 4 MB, optional line range |
| `list_dir` | Given a file: size, line count, line endings, age, executable |
| `search_files` | By contents (regex), by name (glob), or both; respects `.gitignore`; contents of credential files are not searched |
| `write_file` | Creates or replaces a whole file |
| `edit_file` | One replacement, or a list that applies together or not at all; see [Editing](#editing) |
| `apply_patch` | Creates, changes, renames and deletes several files; all or nothing |
| `delete_file` | Asks first except in `unrestricted`; refuses symbolic links |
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

## Editing

Text an edit names is looked for, in order: exactly; with typographic quotes,
dashes, spaces and line endings treated as plain; ignoring trailing spaces;
ignoring indentation. Every line must agree. There is no "similar enough" step.

- A match that is not exact must be the only one, and the model is told what
  differed and shown the resulting lines.
- With indentation ignored, the new lines are moved to the file's indentation
  (including spaces to tabs). If that cannot be worked out from the matched
  lines, the edit is refused.
- Lines an edit leaves alone keep their own bytes and line endings.
- A file that changed on disk since it was read is not edited until it is read
  again.
- `apply_patch` uses the `*** Begin Patch` format. Every change is worked out in
  memory first; if writing fails partway, what was written is put back. A patch
  without its closing line is refused, so a cut-off reply changes nothing.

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
