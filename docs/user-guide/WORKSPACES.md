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

Put instructions for the agent in `NIRMAAN.md` or `AGENTS.md` at the root.
