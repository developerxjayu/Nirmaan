# 1. Rust, as a workspace of small crates

Status: accepted.

Context: one portable binary for Linux, macOS, Windows, ARM and Termux; an
engine usable without the TUI.

Decision: Rust, with the engine in library crates and frontends in `apps/`.
TLS through rustls and bundled SQLite, to avoid system libraries.

Consequences: a C compiler is still needed to build (SQLite, ring).
