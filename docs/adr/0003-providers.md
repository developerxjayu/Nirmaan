# 3. Two wire adapters; keys from the environment

Status: accepted.

Decision: an Anthropic adapter and a Chat Completions adapter, written directly
on HTTP rather than through vendor SDKs. Config names an environment variable
for each key.

Consequences: one code path for most providers. Provider-only features need
explicit handling. Keychain storage can be added later without storing keys in
config.
