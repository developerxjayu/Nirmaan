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
| Command | prompt | small read-only list, else prompt | yes |

Always: no workspace means no file or command access; `chat` and `plan` are
read-only; a few obviously destructive commands are refused.

## Limits of these protections

- A command can read or change anything your user can, including files the file
  tools would guard. Approving a command trusts all of it.
- The destructive-command check is a tripwire, easy to evade, and Unix-oriented.
- Allowed `git status`/`diff`/`log` can run programs named in the repository's
  own git config. Be careful with directories you did not clone yourself.
- A path is checked, then used; a link swapped in between is not detected.
- Credential files are recognised by name only.
- Only `*_API_KEY` and configured key variables are hidden from commands. Other
  secrets in your environment (for example `GITHUB_TOKEN`) are inherited.

## Keys and data

- Config stores the *name* of the environment variable, never the key. No OS
  keychain support yet.
- Keys are not sent over plain HTTP except to this machine, redirects are not
  followed, and keys are removed from error text.
- The session database holds prompts, file contents and command output
  unencrypted (mode 0600 on Unix). Exports contain them too: check before sharing.
