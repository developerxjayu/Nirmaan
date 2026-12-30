# 0006: Web access and saved keys

**Status:** accepted, 2026-12-30.

## Web

A separate crate, `nirmaan-web`, fetches and tidies; the tool gateway decides
what is allowed. Redirects are followed by hand so each hop is checked and a
change of site goes back to the permission engine. Names are resolved once and
pinned. HTML is converted with `htmd` rather than a browser engine, which keeps
the build small enough for Termux; pages that need JavaScript can go through
Firecrawl.

Rejected: letting the model use `curl` (no address checks, no labelling of
untrusted text), and a headless browser (too heavy for the target devices).

## Keys

Environment variable first, then a saved key: the system keychain on macOS,
Windows and Linux desktops, otherwise a private file that is plainly described as
unencrypted. Encrypting the file with a key kept beside it would add no
protection. Keys are filed under the server they belong to.

The keychain is off when `NIRMAAN_HOME` is set, so tests and throwaway setups
never touch it.
