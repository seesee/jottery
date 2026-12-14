#!/usr/bin/env python3
"""Reports build tools that are pinned where Dependabot can't see them and have
fallen behind.

Dependabot reads manifests, not the version in a `cargo install` or `pipx install`
line, so these pins only move when someone moves them. This compares each with the
newest release that is at least a week old (the same wait Dependabot is given in
.github/dependabot.yml) and exits 1 if any is behind. Run weekly by
.github/workflows/dependency-audit.yml, which reports a failure in its issue.

Usage: scripts/check-tool-pins.py [repo-dir]
"""
import datetime
import json
import pathlib
import re
import sys
import urllib.request

ROOT = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else ".")
MIN_AGE = datetime.timedelta(days=7)
NOW = datetime.datetime.now(datetime.timezone.utc)

# name: (file, pattern whose first group is the version, where releases are listed)
PINS = {
    "cargo-chef": (
        "Dockerfile",
        r"cargo install cargo-chef --locked --version (\S+)",
        "crates.io",
    ),
    "cargo-audit": (
        ".github/workflows/dependency-audit.yml",
        r"cargo install cargo-audit --locked --version (\S+)",
        "crates.io",
    ),
    "cargo-zigbuild": (
        ".github/workflows/build-multiarch.yml",
        r"pipx install cargo-zigbuild==(\S+)",
        "crates.io",
    ),
    "zig": (
        ".github/workflows/build-multiarch.yml",
        r"ZIG_VERSION: (\S+)",
        "ziglang.org",
    ),
}

# Reported, but not a failure. Say why, and remove the entry when it no longer holds.
HELD = {
    # A new Zig can change the glibc stubs the Linux binaries are linked against.
    # Move it on purpose, with a release rehearsal, not because it is behind.
    "zig": "moved by hand, with a release rehearsal",
}


def fetch(url):
    request = urllib.request.Request(url, headers={"User-Agent": "tool-pin-check/1.0"})
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


def as_tuple(version):
    return tuple(int(part) for part in version.split("."))


def is_release(version):
    return re.fullmatch(r"\d+(\.\d+)*", version) is not None


def old_enough(timestamp):
    released = datetime.datetime.fromisoformat(timestamp.replace("Z", "+00:00"))
    if released.tzinfo is None:
        released = released.replace(tzinfo=datetime.timezone.utc)
    return NOW - released >= MIN_AGE


def newest_crate(name):
    versions = fetch(f"https://crates.io/api/v1/crates/{name}/versions")["versions"]
    candidates = [
        entry["num"]
        for entry in versions
        if not entry["yanked"] and is_release(entry["num"]) and old_enough(entry["created_at"])
    ]
    return max(candidates, key=as_tuple)


def newest_zig():
    index = fetch("https://ziglang.org/download/index.json")
    candidates = [
        version
        for version, entry in index.items()
        if is_release(version) and old_enough(entry["date"])
    ]
    return max(candidates, key=as_tuple)


def main():
    behind = 0
    for name, (path, pattern, source) in PINS.items():
        found = re.findall(pattern, (ROOT / path).read_text())
        if len(set(found)) != 1:
            print(f"Couldn't read one {name} version from {path}: found {found}", file=sys.stderr)
            return 2
        pinned = found[0]
        newest = newest_zig() if source == "ziglang.org" else newest_crate(name)

        if as_tuple(pinned) >= as_tuple(newest):
            print(f"ok      {name} {pinned} ({path})")
        elif name in HELD:
            print(f"held    {name} {pinned} ({path}): {newest} is out; {HELD[name]}")
        else:
            print(f"BEHIND  {name} {pinned} ({path}): {newest} is out")
            behind += 1

    if behind:
        print(f"{behind} pinned tool(s) are behind. Dependabot can't update these: change the version in the file named.")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
