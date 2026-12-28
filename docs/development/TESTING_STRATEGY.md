# Testing

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

| Level | Where | Uses |
|---|---|---|
| Policy and paths | `nirmaan-permissions` | temp directories |
| Tools | `nirmaan-tools/tests` | real files and processes |
| Wire formats | `nirmaan-providers/tests` | local fake server |
| Storage | `nirmaan-store` | temp database |
| Agent runs | `nirmaan-agent/tests` | scripted model, real tools |
| Interface | `nirmaan-tui/src/tests.rs` | off-screen terminal |

CI runs the above on Linux x86_64 and ARM64, macOS and Windows, and compiles for
Android.

The release binary has also been driven by hand against a fake OpenAI-compatible
server, headless and in tmux. That script is not part of the repository yet.

Gaps: no tests with real models, none of the CLI argument handling, no Windows or
macOS interactive testing, no fuzzing of stream parsers or path handling.
