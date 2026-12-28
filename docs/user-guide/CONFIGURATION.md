# Configuration

Created when you first change a setting.

| Platform | `config.toml` | Database |
|---|---|---|
| Linux | `~/.config/nirmaan/` | `~/.local/share/nirmaan/nirmaan.db` |
| macOS | `~/Library/Application Support/nirmaan/` | same folder |
| Windows | `%APPDATA%\nirmaan\` | same folder |

`NIRMAAN_HOME` puts both in one directory of your choice.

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

[[providers]]
name = "anthropic"
kind = "anthropic"
api_key_env = "ANTHROPIC_API_KEY"

[[models]]
provider = "anthropic"
id = "claude-sonnet-5-6"
thinking = "effort"                     # none, effort, budget
level = "medium"                        # default, low, medium, high
```

If you write `providers` or `models` yourself, list every one you want: your
list replaces the built-in one.
