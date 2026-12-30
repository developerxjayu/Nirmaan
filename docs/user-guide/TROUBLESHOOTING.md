# Troubleshooting

Start with `/doctor`.

| Message | Fix |
|---|---|
| `set the X environment variable` or a missing key | `nirmaan keys set NAME`, or export the variable in the shell that starts Nirmaan |
| `no connection: …` | Check the address and network; for a local model, that its server is running |
| `the proxy refused the connection` | Check `HTTPS_PROXY` and which hosts the proxy allows |
| `invalid peer certificate` | A proxy uses its own certificate: install it in the system store, or set `SSL_CERT_FILE` |
| `nirmaan: command not found` after installing | Add the folder the installer named to your `PATH`, and open a new terminal |
| The install script cannot build | Install the tools in [installation](INSTALLATION.md), then run it again |
| `refusing to send an API key over unencrypted HTTP` | Use HTTPS |
| Web search says it is not set up | `/web-search` → a service → *Add API key*, then *Test connection* |
| `model … is not configured` | Pick one with `/model` |
| `chat mode is read-only` | `/mode` → build |
| `there is no active workspace` | Start in a project directory, or `/workspace` |
| `permission denied: the user declined` in scripts | Nothing can ask; set `--permissions` deliberately |
| `invalid config` | Fix or remove `config.toml` |
| Broken screen after a crash | Run `reset` |
