# 0010. Instruction files in the system prompt, loaded as folders are used

Status: accepted (0.3).

**Decision.** `AGENTS.md` files are part of the system prompt. The user's and the
project's load at the start; a folder's loads when a file tool first works in
it, and a change there is held until the model has been given the file.

**Why.**

- In the system prompt they survive compaction without being stored twice.
- Loading everything up front costs context in large repositories for folders
  the task never visits.
- Loading after the fact would let the first change in a folder ignore its rules.

**Consequences.**

- Loading a folder's file changes the system prompt, which costs the provider's
  prompt cache once.
- A held change costs one extra request. It happens only for a change to a
  folder nothing was read from.
- Shell commands do not load folder files, as their paths cannot be known.
