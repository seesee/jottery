#!/usr/bin/env bash
# Fails unless the server's tests, the TUI's builds and the release image all use one
# compiler. server/rust-toolchain.toml and tui/rust-toolchain.toml each set one and
# the Dockerfile's rust image sets the third. Run on every pull request by
# .github/workflows/repo-checks.yml.
#
# Dependabot can't change all three at once: its docker update edits the Dockerfile
# and its rust-toolchain update edits the two toolchain files, so each of its pull
# requests fails here until it has the other's change. Merge one branch into the
# other, or make the missing edit by hand.
#
# Usage: scripts/check-rust-toolchain.sh [repo-dir]
set -euo pipefail

cd "${1:-.}"

channel() {
  sed -n 's/^channel = "\(.*\)"$/\1/p' "$1"
}

server=$(channel server/rust-toolchain.toml)
tui=$(channel tui/rust-toolchain.toml)
image=$(sed -n 's/^FROM \(--platform=[^ ]* \)\{0,1\}rust:\([^@ ]*\).*/\2/p' Dockerfile)
image=${image%%-*}  # 1.100.1-bookworm is Rust 1.100.1

if [[ -z "$server" || -z "$tui" || -z "$image" ]]; then
  echo "Couldn't read the versions: server [$server], tui [$tui], image [$image]" >&2
  exit 1
fi

if [[ "$server" != "$image" || "$tui" != "$image" ]]; then
  {
    echo "The Rust versions differ:"
    echo "  Dockerfile                  rust:$image"
    echo "  server/rust-toolchain.toml  $server"
    echo "  tui/rust-toolchain.toml     $tui"
    echo "Change all three together. In the Dockerfile that means the tag and its digest."
  } >&2
  exit 1
fi

echo "The server, the TUI and the image build with Rust $image"
