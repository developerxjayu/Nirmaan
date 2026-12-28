# Provider system

`crates/nirmaan-providers`. Two wire formats cover all providers:

| Adapter | Used for |
|---|---|
| Anthropic Messages | `anthropic` |
| Chat Completions | `openai`, `openrouter`, `gemini`, `ollama`, `openai-compatible` |

Both stream. Gemini is reached through Google's OpenAI-compatible endpoint.

A model declares its reasoning control (`none`, `effort`, `budget`); nothing is
guessed from its name. `level` is `default`, `low`, `medium` or `high`.

| Style | Anthropic | Chat Completions |
|---|---|---|
| effort | adaptive thinking with `output_config.effort` | `reasoning_effort` (OpenRouter: `reasoning.effort`) |
| budget | `budget_tokens` 4096 / 10000 / 24000 | not sent |

Provider-specific data that must be replayed (thinking blocks, Gemini thought
signatures) is stored with the model that produced it and only sent back to it.

**Untested against real services.** `tests/wire.rs` checks parsing against a
local fake server built from the documented formats.
