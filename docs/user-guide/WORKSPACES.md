# Workspaces

The workspace is the directory Nirmaan may work in: the one you start it from,
or `--workspace DIR`, or `/workspace`.

Started from your home directory, one of its parents, or a system directory,
Nirmaan picks **no workspace**: you can chat, but nothing can be read, changed or
run. Choosing a directory explicitly allows anything except the filesystem root,
so choose with care.

Paths are resolved through symlinks and `..` before checks, so a file tool cannot
leave the workspace without the permission check seeing it. `unrestricted` allows
leaving. Commands are not confined this way; see
[SECURITY](../architecture/SECURITY.md).

## Instruction files

Tell the agent about a project once, in a file, instead of in every message.

| Where | Applies to |
|---|---|
| `AGENTS.md` in Nirmaan's settings folder (beside `config.toml`) | every project of yours |
| `AGENTS.md` at the project root | the project |
| `AGENTS.md` in a folder below | work in that folder |

In each folder the first of `AGENTS.override.md`, `NIRMAAN.md`, `AGENTS.md` and
`CLAUDE.md` is used. In a git repository, files between the repository's top and
your workspace apply too. A folder's file is loaded when the agent first works
there, and a change there waits until the model has read it. Files in
dependencies, git-ignored folders and repositories nested inside yours are left
alone.

- `nirmaan init` writes a starter `AGENTS.md` from your manifests, without a
  model. It never replaces a file.
- `/init` in Nirmaan has the agent write it, or improve the one you have.
- `/context` lists the files in force and what they cost.

They guide the model. They cannot grant a permission: approvals are asked for
whatever a file says.
