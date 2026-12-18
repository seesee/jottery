# Versioning Guide

Jottery uses semantic versioning (MAJOR.MINOR.PATCH) across all components.

## Release Types

- **Release Candidates**: `vX.Y.Z-rc.N` (e.g., `v1.0.0-rc.1`) - Feature-complete releases for testing
- **Stable Releases**: `vX.Y.Z` (e.g., `v1.0.0`) - Production-ready releases

## Version Display

### Web Client
- Version shown in Settings modal (bottom left corner)
- Console log on database initialization: `[Jottery Client vX.Y.Z]`
- Read from `package.json` at build time

### TUI Client
- Version shown in window title: `Jottery vX.Y.Z - Notes`
- Command line flag: `jottery --version`
- Read from `tui/Cargo.toml` at compile time

### Sync Server
- Logged at start-up: `Starting Jottery Sync Server vX.Y.Z`
- Read from `server/Cargo.toml` at compile time

### Admin Dashboard
- Version shown on the dashboard page
- Read from `admin/package.json` at build time

### iOS
- Version shown in Settings
- Read from `MARKETING_VERSION` in the Xcode project

## Release Process

### 1. Update Version Numbers

Use the provided script to update all version numbers consistently:

```bash
./scripts/set-version.sh 0.5.0
```

It first runs the web unit tests and type check, the TUI and server tests, the dashboard tests and type check, and the web end-to-end tests (skipped with `--skip-e2e`), and regenerates the server's `.sqlx` query cache. The server steps use a new database built from `server/migrations` (it needs `sqlx-cli`), not the one named in `server/.env`, which may be behind the migrations. It doesn't run the iOS or `webview-bundles` checks: run those yourself, or rely on the release workflow, which runs them before it publishes. Android is parked: nothing builds or tests it for a release, though the script still writes its version. Then it updates:
- `package.json` and `package-lock.json` (web client)
- `admin/package.json` and `admin/package-lock.json` (admin dashboard)
- `tui/Cargo.toml` and `tui/Cargo.lock` (TUI client)
- `server/Cargo.toml`, `server/Cargo.lock` and `server/.sqlx` (sync server)
- `docker-compose.yml` (the image tag Compose users get)
- `ios-native/Jottery/Jottery.xcodeproj/project.pbxproj` (iOS client)
- `android-native/app/build.gradle.kts` (Android client)

`webview-bundles/package.json` stays at 1.0.0 on purpose: the bundles are built into the iOS and Android apps, not released on their own.

iOS and Android share a build number, major×10000 + minor×100 + patch, because both stores need it to rise with every release. Version 1.3.1 is build 10301.

### 2. Review Changes

```bash
git diff
```

Verify the files have been updated correctly.

### 3. Commit on a Branch

Name the files, and don't use `git add -A`: the repository is public, and anything else in the working copy would be published with the release. `main` only receives merged pull requests.

```bash
git checkout -b release/v0.5.0
git add package.json package-lock.json admin/package.json admin/package-lock.json \
  docker-compose.yml tui/Cargo.toml tui/Cargo.lock \
  server/Cargo.toml server/Cargo.lock server/.sqlx \
  ios-native/Jottery/Jottery.xcodeproj/project.pbxproj \
  android-native/app/build.gradle.kts
git commit -m "jottery release v0.5.0"
git push -u origin release/v0.5.0
gh pr create --fill
```

### 4. Create Git Tag

Once the pull request is merged:

```bash
git checkout main && git pull
git tag v0.5.0
```

### 5. Push the Tag

```bash
git push origin v0.5.0
```

Pushing the tag starts `.github/workflows/build-multiarch.yml`. Every test suite must pass before the Docker image or GitHub release is published, so if one fails, nothing goes out. Fix it, or use "Re-run failed jobs" if it was a flaky run.

A tag with a hyphen, such as `v1.0.0-rc.1`, publishes a prerelease. It gets its own image tag, and `:latest` and the `/releases/latest` download links stay where they are.

To rehearse a release, run the workflow by hand from the Actions tab. It runs the tests, builds the binaries, builds and starts the Docker image for amd64 (`docker-check.yml`), and builds the image for every release platform (amd64, arm64 and arm/v7, which under emulation can take hours), but publishes nothing.

### Before Tagging

- Run the rehearsal above first, and wait for it to pass.
- If the release adds server migrations, back up the production database before deploying it. Some migrations can't be undone, and an older server refuses a database that a newer one has migrated, so going back to the previous image doesn't undo them.

## Version Sources

- **Web**: `package.json` version → `__APP_VERSION__` global (injected by Vite)
- **TUI**: `Cargo.toml` version → `env!("CARGO_PKG_VERSION")` macro
- **iOS**: `MARKETING_VERSION` and `CURRENT_PROJECT_VERSION` in the Xcode project
- **Android**: `versionName` and `versionCode` in `android-native/app/build.gradle.kts`

## Manual Updates

If you need to update versions manually:

### Web (package.json)
```json
{
  "version": "0.5.0"
}
```

### TUI (tui/Cargo.toml)
```toml
[package]
version = "0.5.0"
```

After manual updates, rebuild to see changes:
- Web: `npm run build`
- TUI: `cargo build --release`

## Compilers

`server/rust-toolchain.toml` and `tui/rust-toolchain.toml` pin the Rust compiler, so a release can be rebuilt from its tag. rustup installs the right one when you first run `cargo` in those directories.

Both pins have to match the `rust` image in the `Dockerfile`, so that the tests run on the compiler that builds the release. `scripts/check-rust-toolchain.sh`, run on every pull request by `repo-checks.yml`, fails if the three differ, so update them together.

## Current Versions

Run these commands to check current versions:

```bash
# Web client version
grep '"version"' package.json

# TUI client version  
grep '^version' tui/Cargo.toml

# Latest git tag
git describe --tags --abbrev=0
```
