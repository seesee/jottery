#!/usr/bin/env bash
# Fails if the release image would be built by a different Node major from the one
# the tests run on. .nvmrc sets the tests' version and the Dockerfile's node images
# set the release's. Run by .github/workflows/repo-checks.yml.
#
# Usage: scripts/check-node-version.sh [repo-dir]
set -euo pipefail

cd "${1:-.}"

tested=$(tr -d '[:space:]' < .nvmrc)
tested=${tested#v}
tested=${tested%%.*}  # 24.1.0 is Node 24

# One line per node stage: the tag's leading number
images=$(sed -n 's/^FROM \(--platform=[^ ]* \)\{0,1\}node:\([0-9][0-9]*\).*/\2/p' Dockerfile)

if [[ ! "$tested" =~ ^[0-9]+$ || -z "$images" ]]; then
  echo "Couldn't read the versions: .nvmrc [$tested], Dockerfile node images [$images]" >&2
  exit 1
fi

failures=0
while IFS= read -r image; do
  if [[ "$image" != "$tested" ]]; then
    echo "The Dockerfile builds with node:$image but .nvmrc says $tested" >&2
    failures=$((failures + 1))
  fi
done <<<"$images"

if (( failures > 0 )); then
  exit 1
fi

echo "The web client and dashboard build with Node $tested everywhere"
