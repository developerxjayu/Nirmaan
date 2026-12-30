#!/bin/sh
# Install or update Nirmaan on Linux, macOS or Android (Termux).
#
#   curl -fsSL https://raw.githubusercontent.com/developerxjayu/Nirmaan/main/scripts/install.sh | sh
#
# Running it again updates. Options go after `sh -s --`:
#   --version v0.2.0   install that release instead of the latest
#   --dir DIR          install into DIR
#   --from-source      build from source even if a binary is available
#
# It downloads a released binary and checks its SHA-256. When there is none for
# this system, it builds from source with cargo, which takes a while.
set -eu

REPO=${NIRMAAN_REPO:-https://github.com/developerxjayu/Nirmaan}
# Where release files are; only changed to test this script.
BASE=${NIRMAAN_BASE_URL:-}

say() { printf '%s\n' "$*"; }
die() { printf 'install: %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

is_termux() {
  case "${PREFIX:-}" in */com.termux/*) return 0 ;; *) return 1 ;; esac
}

# The release file for this machine, or nothing when there is none.
target() {
  os=$(uname -s)
  arch=$(uname -m)
  if is_termux; then
    case "$arch" in aarch64 | arm64) say aarch64-linux-android ;; esac
    return
  fi
  case "$os:$arch" in
    Linux:x86_64 | Linux:amd64) say x86_64-unknown-linux-musl ;;
    Linux:aarch64 | Linux:arm64) say aarch64-unknown-linux-musl ;;
    Darwin:arm64) say aarch64-apple-darwin ;;
    Darwin:x86_64) say x86_64-apple-darwin ;;
  esac
}

download() { # url file
  if have curl; then
    curl -fsSL --retry 2 -o "$2" "$1"
  elif have wget; then
    wget -q -O "$2" "$1"
  else
    die "curl or wget is needed"
  fi
}

sha256() {
  if have sha256sum; then
    sha256sum "$1" | cut -d ' ' -f 1
  elif have shasum; then
    shasum -a 256 "$1" | cut -d ' ' -f 1
  fi
}

# Put the new program in place in one step, so a running copy keeps working.
place() { # built-binary
  mkdir -p "$dir"
  cp "$1" "$dir/.nirmaan.new"
  chmod 755 "$dir/.nirmaan.new"
  mv -f "$dir/.nirmaan.new" "$dir/nirmaan"
}

from_release() {
  name="nirmaan-$triple.tar.gz"
  if [ -n "$BASE" ]; then
    url=$BASE
  elif [ "$version" = latest ]; then
    url=$REPO/releases/latest/download
  else
    url=$REPO/releases/download/$version
  fi
  say "Downloading $name ($version)…"
  download "$url/$name" "$tmp/$name" 2>/dev/null || return 1
  download "$url/SHA256SUMS" "$tmp/SHA256SUMS" 2>/dev/null ||
    die "the release has no SHA256SUMS, so $name cannot be checked"
  wanted=$(awk -v f="$name" '$2 == f || $2 == "*" f { print $1 }' "$tmp/SHA256SUMS")
  got=$(sha256 "$tmp/$name")
  [ -n "$got" ] || die "sha256sum or shasum is needed to check the download"
  [ "$wanted" = "$got" ] || die "the checksum of $name does not match; nothing was installed"
  tar -xzf "$tmp/$name" -C "$tmp" nirmaan
  "$tmp/nirmaan" --version >/dev/null 2>&1 || return 1
  place "$tmp/nirmaan"
}

need_tools() {
  if is_termux; then
    say "  pkg install rust clang make"
  else
    case "$(uname -s)" in
      Darwin) say "  xcode-select --install     and Rust from https://rustup.rs" ;;
      *) say "  Rust from https://rustup.rs and a C compiler (apt install build-essential, or your distribution's equivalent)" ;;
    esac
  fi
}

from_source() {
  if ! have cargo && [ -x "$HOME/.cargo/bin/cargo" ]; then
    PATH="$HOME/.cargo/bin:$PATH"
  fi
  if ! have cargo || ! { have cc || have clang || have gcc; }; then
    say "Building from source needs a few tools. Install them, then run this again:"
    need_tools
    exit 1
  fi
  say "Building from source. This can take several minutes, longer on a phone or Raspberry Pi."
  # git itself, when present, follows the system's proxy settings.
  if have git; then export CARGO_NET_GIT_FETCH_WITH_CLI=true; fi
  tag=""
  [ "$version" = latest ] || tag="--tag $version"
  # shellcheck disable=SC2086 # $tag is two words or none.
  cargo install --git "$REPO" $tag --locked \
    --root "$tmp/root" nirmaan-cli
  place "$tmp/root/bin/nirmaan"
}

main() {
  version=latest
  dir=""
  source_only=0
  while [ $# -gt 0 ]; do
    case "$1" in
      --version) [ $# -ge 2 ] || die "--version needs a release name"; version=$2; shift 2 ;;
      --dir) [ $# -ge 2 ] || die "--dir needs a folder"; dir=$2; shift 2 ;;
      --from-source) source_only=1; shift ;;
      *) die "unknown option: $1" ;;
    esac
  done
  if [ -z "$dir" ]; then
    if is_termux; then
      dir=$PREFIX/bin
    else
      [ -n "${HOME:-}" ] || die "HOME is not set; use --dir"
      dir=$HOME/.local/bin
    fi
  fi

  [ "$dir" = / ] || dir=${dir%/}

  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  trap 'exit 1' INT TERM

  triple=$(target)
  if [ "$source_only" = 1 ] || [ -z "$triple" ] || ! from_release; then
    [ "$source_only" = 1 ] ||
      say "No released binary could be downloaded for this system, so building from source."
    from_source
  fi

  say ""
  say "Installed $("$dir/nirmaan" --version) to $dir/nirmaan"
  # An earlier install elsewhere, often by cargo, could keep being the one that runs.
  other=$(command -v nirmaan 2>/dev/null || true)
  if [ -n "$other" ] && [ "$other" != "$dir/nirmaan" ]; then
    say "Another copy is at $other, and typing nirmaan may run that one."
    say "Remove it (after cargo install: cargo uninstall nirmaan-cli), then check nirmaan --version."
  fi
  case ":$PATH:" in
    *":$dir:"*) ;;
    *)
      say "$dir is not on your PATH. Add this line to your shell profile, then open a new terminal:"
      say "  export PATH=\"$dir:\$PATH\""
      ;;
  esac
  say ""
  say "Next:"
  say "  nirmaan keys set anthropic     (or openrouter, openai, gemini)"
  say "  cd your-project && nirmaan"
}

# The whole file is read before anything runs, so a cut-off download does nothing.
main "$@"
