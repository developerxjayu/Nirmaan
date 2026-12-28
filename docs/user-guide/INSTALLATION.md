# Installation

There are no released binaries. Build from source with a recent stable Rust
(developed with 1.100) and a C compiler.

```sh
git clone https://github.com/developerxjayu/Nirmaan && cd Nirmaan
cargo install --path apps/nirmaan-cli     # installs `nirmaan`
nirmaan --version
```

- **Linux, Raspberry Pi:** install `build-essential` or your distribution's equivalent.
- **macOS:** `xcode-select --install`. Tests pass in CI; not yet used by hand.
- **Windows:** Rust with the MSVC build tools. Commands run in PowerShell.
- **Termux (experimental, never run on a device):** `pkg install rust clang make git`,
  then the commands above.
