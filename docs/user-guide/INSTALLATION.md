# Installing and updating

The install script downloads a released binary when there is one, checks its
SHA-256, and otherwise builds from source. **No release has been published yet**,
so for now it builds from source: that needs Rust and a C compiler and takes a
few minutes (longer on a phone or Raspberry Pi).

## 1. Get the tools (needed while there is no release)

| System | Run |
|---|---|
| Android, in Termux | `pkg update && pkg install rust clang make git curl` |
| Ubuntu, Debian, Raspberry Pi OS | `sudo apt install build-essential git curl`, then Rust from <https://rustup.rs> |
| Fedora | `sudo dnf install gcc make git curl`, then Rust from <https://rustup.rs> |
| macOS | `xcode-select --install`, then Rust from <https://rustup.rs> |
| Windows | Rust from <https://rustup.rs>, accepting the MSVC build tools it offers |

After installing Rust, open a new terminal. Nirmaan is developed with Rust 1.100.

## 2. Install

Linux, macOS, Raspberry Pi and Termux:

```sh
curl -fsSL https://raw.githubusercontent.com/developerxjayu/Nirmaan/main/scripts/install.sh | sh
```

Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/developerxjayu/Nirmaan/main/scripts/install.ps1 | iex
```

The program goes to `~/.local/bin` (Termux: `$PREFIX/bin`; Windows:
`%LOCALAPPDATA%\Programs\nirmaan`). If that folder is not on your `PATH`, the
script says which line to add. To read a script before running it, download it
first and run `sh install.sh`.

Options for `install.sh` go after `sh -s --`: `--version v0.2.0`, `--dir DIR`,
`--from-source`. On Windows set `NIRMAAN_VERSION` or `NIRMAAN_INSTALL_DIR`.

## 3. Set up a model and run

```sh
nirmaan --version                 # nirmaan 0.2.0
nirmaan keys set anthropic        # or openrouter, openai, gemini; the key is typed hidden
cd path/to/your-project
nirmaan
```

Inside, choose a model with `/model` and check the setup with `/doctor`. A local
model needs no key: see [providers](PROVIDERS.md).

Optional web search: `nirmaan keys set tavily` (or `brave`, `firecrawl`), or
open `/web-search`. Page reading works without any key.

## Updating

Ask Nirmaan what to run; it knows how it was installed:

```sh
nirmaan update          # or /update inside Nirmaan
```

It is one of:

- **Installed with the script:** run the same install command again.
- **Installed with cargo:**
  `cargo install --git https://github.com/developerxjayu/Nirmaan --locked --force nirmaan-cli`
- **Built from your own copy of the source:**
  `git pull && cargo install --path apps/nirmaan-cli --force`

Updating keeps your configuration, saved keys and sessions. Quit running copies
of Nirmaan first.

**Coming from 0.1.0:** in your copy of the source run
`git pull && cargo install --path apps/nirmaan-cli --force`, then check that
`nirmaan --version` says 0.2.0. Nothing needs migrating. If you switch to the
install script instead, remove the old copy with `cargo uninstall nirmaan-cli`
so that it is not the one that runs.

## Building by hand

```sh
git clone https://github.com/developerxjayu/Nirmaan && cd Nirmaan
cargo install --path apps/nirmaan-cli --force
```

## Uninstalling

Delete the `nirmaan` program (`which nirmaan` shows where it is; for a cargo
install, `cargo uninstall nirmaan-cli`). To remove settings, saved keys and
sessions too, delete the folders that `/doctor` and
[configuration](CONFIGURATION.md) name. Remove saved keys first with
`nirmaan keys remove NAME`, which also clears them from the system keychain.

## What has been tried

- **Linux x86_64:** used by hand in development, including a real from-source
  install with the script.
- **Linux ARM64, macOS, Windows:** built and tested automatically on each change.
  Not used by hand.
- **Android (Termux):** compiles for ARM64 Android. **Never run on a device.**
- **Raspberry Pi:** 64-bit should behave like Linux ARM64; 32-bit builds from
  source. Neither has been run on a Pi.
