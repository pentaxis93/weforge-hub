#!/bin/sh
# Installs the weforge command.
#
#   curl -fsSL https://weforge.build/install.sh | sh
#
# WEFORGE_VERSION       the version to install; the latest release by default
# WEFORGE_INSTALL_DIR   where to install it; ~/.local/bin by default
# WEFORGE_DOWNLOAD_URL  where releases are published;
#                       https://weforge.build/releases/weforge by default
#
# The archive must match its SHA-256 checksum and carry a signature by a
# delegate of the weforge-hub repository, rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr, or
# nothing is installed. The script runs only from its last line, so a
# download cut short does nothing.

set -eu

ISSUES=https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/issues

allowed_signers() {
  cat <<'EOF'
# BEGIN allowed signers
# babbie, did:key:z6Mkj8Xj5E73628Jhxv2JgTkhWqPod7LNqZsiw9JP5kC6JBD
weforge ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEV+ISgk29i7cwgprL3LW+CkmnXPovQv9KoIkh6dd5cM
# mani, did:key:z6MkjhPJfa5NTXyCzafzYns8BgQVois3BDxjPm8oJhbduf5F
weforge ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIE3oxla8H5cyss+jSdDi6qe8tTZLm720piE0RCw/qWpu
# oreb, did:key:z6MkvmyaPn1RRY3T2CcRxRWQjCgkapnVbQSdyzKRpAiMZgjh
weforge ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPKGZ5utQDAl2imKBuPSTuceq4imXzSg+S8l8cGWUqDI
# END allowed signers
EOF
}

say() {
  printf '%s\n' "$*"
}

warn() {
  printf 'weforge install: %s\n' "$*" >&2
}

stop() {
  warn "$*"
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || stop "$1 was not found. $2"
}

detect_target() {
  os=$(uname -s)
  arch=$(uname -m)
  case $os in
    Linux) system=unknown-linux-musl ;;
    Darwin) system=apple-darwin ;;
    MINGW* | MSYS* | CYGWIN*)
      stop "Windows is supported through WSL2. Install WSL2 (https://learn.microsoft.com/windows/wsl/install), then run this command in its Linux shell."
      ;;
    *) stop "there is no weforge build for $os. Builds exist for Linux and macOS." ;;
  esac
  case $arch in
    x86_64 | amd64) cpu=x86_64 ;;
    aarch64 | arm64) cpu=aarch64 ;;
    *) stop "there is no weforge build for $os on $arch. Builds exist for x86_64 and ARM64." ;;
  esac
  target=$cpu-$system
}

is_version() {
  case $1 in
    '' | *[!0-9a-z.-]*) return 1 ;;
  esac
  printf '%s\n' "$1" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+(-rc\.[1-9][0-9]*)?'
}

fetch() {
  curl --proto '=https,file' -fsSL -o "$2" "$1" || stop "could not download $1"
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1"
  else
    shasum -a 256 "$1"
  fi
}

main() {
  need curl "Install curl, then run this command again."
  need tar "Install tar, then run this command again."
  need ssh-keygen "It checks the download's signature. Install OpenSSH: sudo apt-get install openssh-client (Debian, Ubuntu), sudo dnf install openssh (Fedora) or sudo apk add openssh-keygen (Alpine), then run this command again."
  command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1 ||
    stop "sha256sum or shasum was not found. Install coreutils, then run this command again."

  detect_target
  if [ "$system" = apple-darwin ]; then
    warn "the macOS build has not been tested yet. Please report what happens: $ISSUES"
  elif [ "$system" = unknown-linux-musl ] && [ "$cpu" = aarch64 ]; then
    warn "the ARM64 Linux build has not been tested yet. Please report what happens: $ISSUES"
  fi

  if [ -n "${WEFORGE_INSTALL_DIR:-}" ]; then
    dir=$WEFORGE_INSTALL_DIR
  elif [ -n "${HOME:-}" ]; then
    dir=$HOME/.local/bin
  else
    stop "HOME is not set. Set WEFORGE_INSTALL_DIR to the directory to install weforge in."
  fi
  base=${WEFORGE_DOWNLOAD_URL:-https://weforge.build/releases/weforge}

  tmp=$(mktemp -d) || stop "could not create a temporary directory."
  staged=
  trap 'rm -rf "$tmp"; [ -z "$staged" ] || rm -f "$staged"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  if [ -n "${WEFORGE_VERSION:-}" ]; then
    version=${WEFORGE_VERSION#v}
    is_version "$version" ||
      stop "WEFORGE_VERSION must be a version such as 0.1.0, not $WEFORGE_VERSION."
  else
    fetch "$base/latest" "$tmp/latest"
    version=$(head -n 1 "$tmp/latest" | tr -d '\r')
    is_version "$version" ||
      stop "$base/latest does not name a release, so nothing was installed."
  fi

  name=weforge-$version-$target.tar.gz
  fetch "$base/$version/$name" "$tmp/$name"
  fetch "$base/$version/$name.sha256" "$tmp/$name.sha256"
  fetch "$base/$version/$name.sig" "$tmp/$name.sig"

  expected=$(head -n 1 "$tmp/$name.sha256")
  expected=${expected%% *}
  actual=$(sha256 "$tmp/$name")
  actual=${actual%% *}
  [ "$actual" = "$expected" ] ||
    stop "$name does not match its checksum, so nothing was installed."

  allowed_signers >"$tmp/allowed_signers"
  ssh-keygen -Y verify -f "$tmp/allowed_signers" -I weforge -n file \
    -s "$tmp/$name.sig" <"$tmp/$name" >/dev/null 2>"$tmp/verify.log" ||
    stop "$name is not signed by a weforge maintainer, so nothing was installed. Checking needs OpenSSH 8.1 or later. ssh-keygen said: $(cat "$tmp/verify.log")"

  mkdir "$tmp/unpacked"
  tar -xzf "$tmp/$name" -C "$tmp/unpacked" || stop "could not unpack $name."
  binary=$tmp/unpacked/weforge-$version-$target/weforge
  [ -f "$binary" ] || stop "$name holds no weforge-$version-$target/weforge."

  mkdir -p "$dir" || stop "could not create $dir."
  dir=$(cd "$dir" && pwd)
  [ ! -d "$dir/weforge" ] || stop "$dir/weforge is a directory, so nothing was installed."
  staged=$dir/.weforge-install.$$
  if ! { cp "$binary" "$staged" && chmod 755 "$staged" && mv -f "$staged" "$dir/weforge"; }; then
    rm -f "$staged"
    stop "could not install weforge in $dir."
  fi

  case ":${PATH:-}:" in
    *":$dir:"*) ;;
    *)
      say "$dir is not on your PATH. Add this line to your shell's startup file, then open a new shell:"
      say "  export PATH=\"$dir:\$PATH\""
      ;;
  esac
  first=$(command -v weforge || true)
  if [ -n "$first" ] && [ "$first" != "$dir/weforge" ]; then
    say "$first comes first on PATH. Put $dir before it on PATH."
  fi
  say "Installed weforge $version in $dir. Next, run: weforge init"
}

main "$@"
