# ADR 0007: Undo records what the agent changed, in a separate git store

Status: accepted (0.3.0)

## Context

Users need to take back what a task did. The project may not be a git
repository, and if it is, its history and staging area belong to the user.
Agents we studied snapshot the whole working tree into a shadow git repository
and restore it; that also reverts edits the user made while the task ran.

## Decision

A git repository per project, outside it, with its own environment. Only what
the task changed is recorded: file tools hash each file before and after;
commands are bracketed by two project snapshots. Restoring writes a file only
if it still holds exactly what the task left there.

## Consequences

- The user's later or concurrent edits survive an undo.
- `git` must be installed.
- Changes a command makes to ignored files, and writes by background processes
  after a task, are not covered.
