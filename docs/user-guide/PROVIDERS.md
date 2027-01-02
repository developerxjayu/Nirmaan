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

## Change, test or remove

`/model` → *Manage providers* lists them. Choose one to:

- **Test connection:** sends a very short request with the current or first model,
  which checks the address, key and model name together (it can cost a few
  tokens). With no model, it only lists models, which some servers allow without
  a key.
- change the server address or the key variable, or save a key. A saved key is
  sent only to the server it was saved for, so a new address needs its key again;
- open a model to use, test or remove it, or to set its reasoning control and
  context window;
- remove the provider, with its models and its saved key. It asks first.

A provider cannot be renamed: remove it and add it under the new name.

A key is only sent over HTTPS, or plain HTTP to `localhost`/`127.0.0.1`.
