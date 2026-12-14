#!/usr/bin/env bash
# Runs a built TUI binary far enough to show that it starts and that its database
# and encryption work on this platform: it imports a note into a new vault, exports
# the vault, and looks for the note. Used for the Windows binary, which nothing else
# runs, by .github/workflows/tui-tests.yml and build-multiarch.yml. Written for Git
# Bash as well as Linux and macOS.
#
# Usage: scripts/smoke-test-tui.sh <binary>
set -euo pipefail

binary=$1
# A throwaway vault's password, not a secret. In the environment because the binary
# warns about one on the command line.
export JOTTERY_PASSWORD=smoke-test-password

"$binary" --version

workdir=$(mktemp -d)
cat > "$workdir/notes.json" <<'JSON'
{"version":"1.0","exportDate":"2026-01-01T00:00:00Z","notes":[{"id":"7b1d2c5e-8f3a-4c6b-9d0e-1a2b3c4d5e6f","createdAt":"2026-01-01T10:00:00Z","modifiedAt":"2026-01-01T10:00:00Z","content":"smoke test note","tags":["smoke"],"attachments":[],"pinned":false}]}
JSON

"$binary" -d "$workdir/vault.db" import -i "$workdir/notes.json"
"$binary" -d "$workdir/vault.db" export -o "$workdir/out.json"

if ! grep --quiet 'smoke test note' "$workdir/out.json"; then
  echo "::error::$binary imported a note and then didn't export it"
  exit 1
fi

# The note is stored encrypted whichever database this build uses
if grep --quiet --text 'smoke test note' "$workdir/vault.db"; then
  echo "::error::$binary stored the note's text unencrypted"
  exit 1
fi

echo "$binary starts, and a note survives import and export"
