# Providers

None of these has been tried against the real service yet.

| Provider | Variable | Default URL |
|---|---|---|
| anthropic | `ANTHROPIC_API_KEY` | `https://api.anthropic.com` |
| openai | `OPENAI_API_KEY` | `https://api.openai.com/v1` |
| openrouter | `OPENROUTER_API_KEY` | `https://openrouter.ai/api/v1` |
| gemini | `GEMINI_API_KEY` | `https://generativelanguage.googleapis.com/v1beta/openai` |
| ollama | none | `http://localhost:11434/v1` |
| openai-compatible | your choice | you set it |

Add one with `/model` → *Add a provider*: name, type, base URL, the name of the
environment variable that may hold the key, then the key itself (typed hidden;
press Enter to skip). Then *Discover* lists its models, or type a model id.

To save or replace a key later: `/model` → *API keys*, or
`nirmaan keys set NAME`. See [configuration](CONFIGURATION.md#api-keys).

Only Anthropic's default model is preconfigured. For others, add a model first.
Using an existing provider name replaces that provider.

A key is only sent over HTTPS, or plain HTTP to `localhost`/`127.0.0.1`.
