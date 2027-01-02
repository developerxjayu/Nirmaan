# Security

This describes what is enforced. It has had **no independent security review**,
and Nirmaan is **not an OS sandbox**.

## Assumptions

The model can be wrong or manipulated, for example by instructions hidden in a
file it reads. So limits are enforced in code, not only in the prompt.

## Permission policy

| Action | ask | balanced | unrestricted |
|---|---|---|---|
| Read inside workspace | yes | yes | yes |
| Read credential file or outside workspace | prompt | prompt | yes (credential files outside: prompt) |
| Write inside workspace | prompt | yes (`.git`, `.nirmaan`, credential files: prompt) | yes |
| Write outside workspace | prompt | prompt | yes (credential files: prompt) |
| Delete | prompt | prompt | yes (credential files outside: prompt) |
| Rename | prompt | yes (prompt if either name is `.git`, `.nirmaan`, a credential file or outside) | yes (credential files outside: prompt) |
| Command | prompt | small read-only list, else prompt | yes |
| Look at the repository (`git`) | yes | yes | yes |
| Stage, commit, branch, switch | prompt | prompt | yes |
| Discard uncommitted changes | prompt, every time | prompt, every time | yes |
| Push, or post to GitHub | prompt, every time | prompt, every time | prompt, every time |
| Read from GitHub | prompt | yes | yes |
| Web search | prompt | yes | yes |
| Fetch a page | prompt | prompt (per site) | yes |
| Fetch from your private network | prompt | prompt | prompt |

Always: no workspace means no file or command access; `chat` and `plan` are
read-only; a few obviously destructive commands are refused. Searching, reading
pages and reading GitHub change nothing, so they work in every mode.

"Every time" means the answer is never remembered: the dialog offers only Allow
or Deny. What a push or a post would send is shown first.

## Git and GitHub

- The git tools cannot force a push, skip hooks, rewrite history or delete a
  branch. Looking at a repository runs no hooks.
- Commit and push look for credential files and common key formats and refuse.
  This is pattern matching and **will miss some secrets**; review what you push.
- The token stays with `gh`. Nirmaan runs `gh auth token` only to learn whether
  you are signed in, and discards what it prints.
- A shell command is a different path with none of these checks: `git push` run
  as a command is treated as any command, which `unrestricted` does not ask
  about.

## Instruction files

They are text from the project, placed in the system prompt, so a repository you
did not write can try to steer the model with one. What limits it:

- Permissions are enforced by the program, not the prompt.
- Only files named in [Workspaces](../user-guide/WORKSPACES.md#instruction-files)
  are read, and only from your settings folder and the project. A link leading
  outside, or to a credential file, is skipped.
- Dependencies, build output, hidden folders, git-ignored folders and nested
  repositories give no instructions.
- Characters that hide or reorder text are removed, and a file cannot close its
  own block.

Read the instruction files of a project you do not trust before working in it.

## Web access

- Cloud metadata and link-local addresses are never fetched.
- A public name that resolves to this machine or your network is refused, and the
  checked address is the one connected to, so a second lookup cannot differ.
  Through an HTTP proxy the proxy resolves names, so that check is the proxy's.
- Only `http` and `https`; addresses with a user name or password are refused.
- A search query or address that contains a saved key is refused. Other private
  data could still leave through a query or an address the model composes:
  search is allowed without asking in `balanced`, so use `ask` or `/web-search`
  → off for sensitive projects.
- What a page says is untrusted. The model is told so, but can still be misled;
  the permission prompts are the real limit.

## Undo copies

To undo a task, copies of the files it changed, and for tasks that run commands,
snapshots of the project, are kept in a separate git store under the data
directory (`checkpoints/`, mode 0700 on Unix). The project's own repository is
not touched. Files that look like credentials by name (`.env`, private keys,
`.npmrc`, …) are never copied, so they also cannot be restored. A secret inside
an ordinary file is copied with it. `[checkpoints] enabled = false` turns this
off; deleting the folder removes all copies.

## Limits of these protections

- A command can read or change anything your user can, including files the file
  tools would guard. Approving a command trusts all of it.
- The destructive-command check is a tripwire, easy to evade, and Unix-oriented.
- A repository's own git config can name programs. The git tools switch off the
  file monitor, signature checks, external diffs and text converters, but a
  content filter still runs, as it would in your terminal; `git status`, `diff`
  and `log` run as shell commands have none of these precautions. Be careful
  with directories you did not clone yourself.
- A path is checked, then used; a link swapped in between is not detected.
- Credential files are recognised by name only.
- Only `*_API_KEY` and configured key variables are hidden from commands. Other
  secrets in your environment (for example `GITHUB_TOKEN`) are inherited.

## Keys and data

- `config.toml` holds variable names, never keys.
- Saved keys go to the system keychain, or where there is none to
  `secrets.toml` (mode 0600 on Unix, **not encrypted**; on Windows it relies on
  your profile folder's permissions).
- A saved key is bound to the server it was saved for.
- Keys are sent only over HTTPS, or plain HTTP to this machine; redirects from
  APIs are not followed; keys are removed from error text and tool output.
  Redaction matches the exact text, so an encoded or split key gets through.
- A command you approve can read the secrets file, like anything of yours.
- The session database holds prompts, file contents, page text and command
  output unencrypted (mode 0600 on Unix). Exports contain them too.

## Installing and updating

The install scripts check a release's SHA-256 against the list published with
it. That catches damaged downloads, not a compromised repository: there is no
signature. Nirmaan never updates itself; `nirmaan update` only asks GitHub for
the newest release name when you run it.
