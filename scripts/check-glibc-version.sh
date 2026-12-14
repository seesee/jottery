#!/usr/bin/env bash
# Fails if a Linux binary needs a newer glibc than the one given, by reading the
# symbol versions it asks the dynamic linker for. Run on the Linux TUI binaries by
# .github/workflows/build-multiarch.yml: they are built to run on old distributions,
# and a toolchain change could raise the requirement without anything else failing.
# readelf reads any architecture's binary, so the arm ones are checked too.
#
# Usage: scripts/check-glibc-version.sh <max-version> <binary>...
set -euo pipefail

max=$1
shift
READELF=${READELF:-readelf}

failures=0
for binary in "$@"; do
  # Version needs look like "0x0010:   Name: GLIBC_2.17  Flags: none  Version: 3"
  needed=$("$READELF" --version-info --wide "$binary" \
    | { grep --only-matching --extended-regexp 'Name: GLIBC_[0-9.]+' || true; } \
    | sed 's/^Name: GLIBC_//' | sort --version-sort --unique | tail -n 1)

  if [[ -z "$needed" ]]; then
    echo "::error::Couldn't read any glibc version from $binary"
    failures=$((failures + 1))
    continue
  fi

  newest=$(printf '%s\n%s\n' "$needed" "$max" | sort --version-sort | tail -n 1)
  if [[ "$newest" != "$max" ]]; then
    echo "::error::$binary needs glibc $needed, newer than $max"
    failures=$((failures + 1))
  else
    echo "$binary needs glibc $needed (limit $max)"
  fi
done

if (( failures > 0 )); then
  exit 1
fi
