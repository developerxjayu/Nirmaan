# Memory

`crates/nirmaan-store`, one SQLite database.

- **Session history:** every message and timeline event.
- **Project notes:** short facts (up to 500 bytes) saved with `remember`, keyed
  by workspace path. Duplicates are ignored. Newest notes go into the system
  prompt, up to about 6,000 bytes, marked as possibly out of date.
- **Project guidance:** `NIRMAAN.md`, else `AGENTS.md`, from the workspace root
  (first 8,000 characters).

A damaged database is moved aside, not deleted. There is no semantic search, no
note editing and no user-level (cross-project) memory yet.
