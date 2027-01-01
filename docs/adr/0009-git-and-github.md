# 0009. Git and GitHub through the installed programs

Status: accepted (0.3).

**Decision.** The git tools run `git`, and the GitHub tools run `gh`, each with a
fixed set of actions. Nirmaan does not link a git library and does not hold a
GitHub token.

**Why.**

- The user's hooks, signing, credential helpers and `gh` sign-in keep working.
- A token Nirmaan never has cannot be logged, saved or shown to a model.
- Fixed actions can be checked: no force push, no hook skipping, no branch
  deletion, and no argument that can pass for an option.

**Consequences.**

- GitHub features need `gh` installed and signed in. Without it, local git still
  works and public pages can be read with `web_fetch`. A direct API client with
  its own token was left out on purpose.
- Everything others can see is asked about every time, in every profile. A
  remembered "yes" to one push could otherwise cover a different one.
- A shell command is outside these checks; see
  [SECURITY](../architecture/SECURITY.md).
