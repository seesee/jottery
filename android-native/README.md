# Jottery for Android

**Parked since December 2026.** This client is not in active development. It is
not built or tested for releases, its dependencies are not being updated, and it
is not kept in step with the web, iOS and TUI clients.

What that means in practice:

- `.github/workflows/android-tests.yml` runs only when started by hand. Nothing
  runs it on pull requests, and the release workflow doesn't wait for it.
- Dependabot has no entry for this directory.
- The cross-client rules in `docs/ARCHITECTURE.md` (search, titles, tags, import)
  moved on in December 2026 and this client did not follow. Its search test skips
  the fixture cases it doesn't implement (`SearchFixtureTest.kt`).
- The editor pages in `app/src/main/assets/` are copies of `webview-bundles/dist`
  and are no longer checked against it, so they will fall behind.

## Taking it up again

1. Bring the toolchain up to date. The Gradle, Kotlin and AndroidX updates
   current in December 2026 need `kotlinOptions { jvmTarget }` in
   `app/build.gradle.kts` moved to
   `kotlin { compilerOptions { jvmTarget.set(JvmTarget.JVM_17) } }`, and
   `compileSdk` raised from 35 to at least 37.1. okhttp 5 needs 37 as well.
2. Copy `webview-bundles/dist/*.html` over `app/src/main/assets/` and open the
   preview, calc and outliner editors on a device.
3. Bring search, titles, tags and import into line with the shared fixtures in
   `docs/`, and remove the skip list from `SearchFixtureTest.kt`.
4. Put back what was removed when it was parked: the pull-request triggers in
   `android-tests.yml`, the `android-tests` job in `build-multiarch.yml`, the
   check of the asset copies in `webview-bundles.yml`, and the Gradle entry in
   `.github/dependabot.yml`. The commit that parked it shows each one.

## Building

```bash
cd android-native
./gradlew :app:testDebugUnitTest
./gradlew :app:assembleRelease
```

Kotlin, Jetpack Compose and Room. It needs JDK 21 (Android Studio's bundled one
works: point `JAVA_HOME` at it). The version comes from the root `package.json`.
