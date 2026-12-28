# Troubleshooting

Start with `/doctor`.

| Message | Fix |
|---|---|
| `set the X environment variable` | Export the key in the shell that starts Nirmaan |
| `refusing to send an API key over unencrypted HTTP` | Use HTTPS |
| `model … is not configured` | Pick one with `/model` |
| `chat mode is read-only` | `/mode` → build |
| `there is no active workspace` | Start in a project directory, or `/workspace` |
| `permission denied: the user declined` in scripts | Nothing can ask; set `--permissions` deliberately |
| `invalid config` | Fix or remove `config.toml` |
| Broken screen after a crash | Run `reset` |
