# Subagents

**Status: Not Started.** Nothing in the code creates a subagent.

Intended design, to be revisited when built:

- A `spawn_agent` tool that runs a child `Engine` with its own history.
- A child's permissions are never wider than its parent's.
- The parent sees only the child's final report; its events nest in the timeline.
- Parallel children are limited in number and must not write the same files.
- A model can be chosen per role.
