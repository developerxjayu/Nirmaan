# Testing

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

| Level | Where | Uses |
|---|---|---|
| Policy and paths | `nirmaan-permissions` | temp directories |
| Tools | `nirmaan-tools/tests` | real files and processes, local fake web server |
| Search and page reading | `nirmaan-web` | local fake services |
| Saved keys, error wording | `nirmaan-core` | temp files |
| Wire formats | `nirmaan-providers/tests` | local fake server |
| Storage | `nirmaan-store` | temp database |
| Agent runs | `nirmaan-agent/tests` | scripted model, real tools |
| Interface | `nirmaan-tui/src/tests.rs` | off-screen terminal |

CI runs the above on Linux x86_64 and ARM64, macOS and Windows, and compiles for
Android. The release workflow builds six targets and installs them with the
install scripts, without publishing unless a version tag is pushed.

The release binary has also been driven by hand against a fake OpenAI-compatible
server, headless and in tmux. That script is not part of the repository yet.

Gaps: no tests with real models or search services, none of the CLI argument
handling, no system keychain test on any platform, no Windows or macOS
interactive testing, no fuzzing of stream or HTML parsing or path handling.
