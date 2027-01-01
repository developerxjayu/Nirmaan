# Configuration

Created when you first change a setting.

| Platform | `config.toml` | Database |
|---|---|---|
| Linux | `~/.config/nirmaan/` | `~/.local/share/nirmaan/nirmaan.db` |
| macOS | `~/Library/Application Support/nirmaan/` | same folder |
| Windows | `%APPDATA%\nirmaan\` | same folder |

`NIRMAAN_HOME` puts both in one directory of your choice.

## API keys

Keys are never written to `config.toml`. Nirmaan looks, in this order, at:

1. the environment variable (`ANTHROPIC_API_KEY`, `TAVILY_API_KEY`, …);
2. a key saved with `nirmaan keys set NAME`, `/web-search` or `/model` → *API keys*.

A saved key goes to the system keychain (macOS Keychain, Windows Credential
Manager, or `secret-tool` on a Linux desktop). Where there is none — Termux,
servers, `NIRMAAN_HOME` set, or `NIRMAAN_SECRETS=file` — it goes to
`secrets.toml` next to the database, readable only by you but **not
encrypted**. A saved key is tied to the server it was saved for, so changing a
provider's URL never sends the old key to the new address.

```sh
nirmaan keys set openrouter     # typed hidden, or piped in
nirmaan keys list               # where each key comes from, never its value
nirmaan keys remove openrouter
```

```toml
model = "anthropic/claude-sonnet-5-6"   # provider/model-id
mode = "build"                          # chat, plan, build, goal
permissions = "balanced"                # ask, balanced, unrestricted
reduced_motion = false

[limits]                                # 0 means unlimited
max_steps = 60
goal_max_steps = 0
max_retries = 5
max_runtime_secs = 0
command_timeout_secs = 120
context_tokens = 120000
max_output_tokens = 16000

[checkpoints]                           # what /undo keeps
enabled = true
max_file_mb = 10                        # larger files are not copied
keep = 100                              # tasks remembered per project

[[providers]]
name = "anthropic"
kind = "anthropic"
api_key_env = "ANTHROPIC_API_KEY"

[[models]]
provider = "anthropic"
id = "claude-sonnet-5-6"
thinking = "effort"                     # none, effort, budget
level = "medium"                        # default, low, medium, high

[web]                                   # /web-search changes these
enabled = true
search = "auto"                         # auto, tavily, brave, firecrawl
fetch = "auto"                          # auto, direct, firecrawl
results = 6
deep_search = false                     # Tavily "advanced" search

[web.tavily]                            # likewise [web.brave], [web.firecrawl]
enabled = true
# api_key_env = "TAVILY_API_KEY"
# base_url = "https://api.tavily.com"   # for a self-hosted or compatible server
```

If you write `providers` or `models` yourself, list every one you want: your
list replaces the built-in one.
