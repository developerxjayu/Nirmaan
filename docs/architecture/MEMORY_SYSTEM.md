# Memory

`crates/nirmaan-store`, one SQLite database.

- **Session history:** every message and timeline event.
- **Project notes:** short facts (up to 500 bytes) saved with `remember`, keyed
  by workspace path. Duplicates are ignored. Newest notes go into the system
  prompt, up to about 6,000 bytes, marked as possibly out of date.
- **Instruction files:** `AGENTS.md` and the like, yours, the project's and each
  folder's. See [CONTEXT_MANAGEMENT](CONTEXT_MANAGEMENT.md#instruction-files).

A damaged database is moved aside, not deleted. There is no semantic search, no
note editing and no cross-project memory beyond your own instruction file.
