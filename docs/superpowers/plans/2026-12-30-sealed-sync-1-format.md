# Sealed Sync 1: Format and Rules Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Web, iOS and the TUI can each seal and open synced items, files and the sync key, and decide what to do with a pulled item, identically.

**Architecture:** Two JSON fixtures in `docs/` are the contract. Each client gets one module for the format and one for the pull rules, both pure: no database, no network, no clock. Nothing in the apps calls them yet.

**Tech Stack:** TypeScript with Web Crypto and Vitest; Rust with `aes-gcm`, `hmac`, `sha2`, `pbkdf2`; Swift 6 with CryptoKit, CommonCrypto and Swift Testing; Node's `node:crypto` for the generator.

**Spec:** `docs/superpowers/specs/2026-12-30-sealed-sync-design.md`, sections "Keys", "Sealed items", "How a client applies a pull", "Joining".

## Global Constraints

- British English in comments and documents. Comments say why, not what.
- Tests never sleep or read the wall clock. Randomness is injected only where a fixture needs it, through functions marked for tests.
- No new dependency in any client. HKDF in the TUI is two HMAC calls (Task 3).
- `project.pbxproj` isn't edited: new Swift files are picked up by the synchronised groups.
- `android-native/` isn't touched.
- Never commit to `main`. Branch `feature/sealed-sync-1-format`. Commit messages end with the session's attribution line.
- No existing function changes behaviour.

### The format, exactly

`LF` is byte `0x0A`; joined strings are UTF-8 with no trailing `LF`. **b64** is standard base64 with padding; **b64url** has no padding.

| Value | Definition |
|---|---|
| HKDF | HKDF-SHA256, salt empty (32 zero bytes in the extract step), info as given |
| `sealKey` | HKDF(syncKey, `jottery/2/seal`), 32 bytes |
| `revKey` | HKDF(syncKey, `jottery/2/rev`), 32 bytes |
| `keyId` | b64url(HKDF(syncKey, `jottery/2/id`), 16 bytes) |
| Envelope | `0x02` ‖ nonce (12) ‖ AES-256-GCM ciphertext ‖ tag (16) |
| Item additional data | `jottery/2` LF kind LF id LF rev |
| File additional data | `jottery/2` LF `blob` LF id |
| `rev` | b64url(first 16 bytes of HMAC-SHA256(revKey, kind LF id LF token)), kind being `note` or `search` |
| New token | b64url of 16 random bytes |
| Token for an old item without a hash | b64url(first 16 bytes of HMAC-SHA256(revKey, `legacy` LF kind LF id LF date)), the date exactly as stored |
| Wrapped key | JSON `{"v":2,"kdf":"pbkdf2-sha256","iterations":n,"salt":b64,"iv":b64,"ciphertext":b64}`; exactly this text, compared byte for byte when unwrapping; key is PBKDF2-HMAC-SHA256(password as UTF-8, salt, n) |
| Wrapped key additional data | `jottery/2/key` LF userId LF generation in decimal |

Wrapping uses 1,000,000 iterations and a new 32-byte salt. Unwrapping accepts 100,000 to 10,000,000. A `kind`, `id`, `rev`, token or date holding an `LF` is an error, never sealed or opened.

## Review Focus

- An envelope shorter than 29 bytes, empty, or with a first byte other than `0x02`: a refusal, never a crash (Swift slices and Rust indexing can both trap). Fixture `refused` cases, Tasks 1–4.
- An id in upper case, as iOS writes them: sealed and opened exactly as given, never folded. Fixture item case, Task 1.
- An iteration count from the server of 0, -1, 1.5, 99,999 or 4,000,000,000: refused before any derivation starts, so a server can't freeze a client. Fixture `wrappedRefused`, Task 1.
- A password with accents or emoji: the same bytes in all three clients, with no Unicode normalisation. Fixture wrapped case, Task 1.
- A file of zero bytes and one of 10 MB: both round-trip. Tasks 2–4.

---

### Task 1: The format fixture

**Files:**
- Create: `scripts/sealed-item-fixture.mjs`
- Create: `docs/sealed-item-fixture.json` (its output)
- Create: `src/test/sealedItemFixture.test.ts`

**Interfaces:**
- Produces: `docs/sealed-item-fixture.json`:

```ts
{
  syncKey: b64, sealKey: b64, revKey: b64, keyId: b64url,
  items:   { name, kind, id, token, rev, nonce: b64, body: string /* exact JSON text */, sealed: b64 }[],
  blobs:   { name, id, nonce: b64, bytes: b64, sealed: b64 }[],
  revs:    { name, kind, id, token, rev }[],
  legacyTokens: { name, kind, id, date, token }[],
  wrapped: { name, password, userId, generation, blob: string }[],
  refused: { name, kind, id, rev, sealed: b64 }[],          // kind "blob" means a file; rev is then ""
  wrappedRefused: { name, password, userId, generation, blob: string }[]
}
```

- [ ] **Step 1: Write `scripts/sealed-item-fixture.mjs`**, using only `node:crypto` and `node:fs`, so that the fixture comes from none of the clients. Fixed inputs: `syncKey` is bytes `00`…`1f`; nonces are 12 bytes of `a0`, `a1`, … in order of use; the wrapping salt is 32 bytes of `5a`. `--check` compares with the committed file and exits 1 if they differ. Wrapped cases use 100,000 iterations, but for one at 1,000,000.
  - `items`: a full note with every field of the spec's body, with text `Café ☕ 🖋\n# Title` and an unknown field `"later": {"a": 1}`; a note with an upper-case id; a version with the old id `<uuid>:5`; a saved search; a deletion.
  - `blobs`: zero bytes; the 256 byte values in order.
  - `refused`, each made from the full note or second file by changing one thing: another id; kind `version`; another rev; last byte flipped; nonce byte flipped; first byte `0x01`; empty; 28 bytes long; a file opened under another id; a file opened as an item.
  - `wrapped`: an ASCII password; `pässwörd 🔑` with a composed `ä`; generation 12.
  - `wrappedRefused`: wrong password; the same password with a decomposed `ä`; another user id; generation 2 for a key wrapped at 1; `v` 1; `kdf` `argon2id`; iterations 0, -1, 1.5, 99999 and 4000000000; a blob that isn't JSON.
- [ ] **Step 2: Run** `node scripts/sealed-item-fixture.mjs && node scripts/sealed-item-fixture.mjs --check`. Expected: the file is written, then `sealed-item-fixture.json is up to date`.
- [ ] **Step 3: Write `src/test/sealedItemFixture.test.ts`**, which runs the generator with `--check` through `execFileSync(process.execPath, …)`:

```ts
it('is what the generator writes', () => {
  expect(run('--check')).toContain('up to date');
});
```

- [ ] **Step 4: Run** `npx vitest run src/test/sealedItemFixture.test.ts`. Expected: PASS. Change one character of the fixture, run again, expect FAIL, and undo the change.
- [ ] **Step 5: Commit** `test: a shared fixture for sealed items`

### Task 2: The format on web

**Files:**
- Create: `src/lib/services/sealedFormat.ts`, `src/lib/services/sealedFormat.test.ts`
- Modify: `src/lib/utils/base64.ts` (add `toBase64Url`, `fromBase64Url`), `src/lib/utils/base64.test.ts`

**Interfaces:**
- Consumes: Task 1's fixture.
- Produces:

```ts
export type RevisionKind = 'note' | 'search';
export interface SyncKeys { seal: CryptoKey; rev: CryptoKey; keyId: string }   // both keys non-extractable
export interface ItemName { kind: string; id: string; rev: string }
export class SealedDataError extends Error {}                                   // the only error these throw
export function generateSyncKey(): Uint8Array;
export function deriveSyncKeys(syncKey: Uint8Array): Promise<SyncKeys>;
export function newToken(): string;
export function legacyToken(keys: SyncKeys, kind: string, id: string, date: string): Promise<string>;
export function revisionId(keys: SyncKeys, kind: RevisionKind, id: string, token: string): Promise<string>;
export function sealItem(keys: SyncKeys, name: ItemName, body: string, nonce?: Uint8Array): Promise<Uint8Array>;
export function openItem(keys: SyncKeys, name: ItemName, sealed: Uint8Array): Promise<string>;
export function sealBlob(keys: SyncKeys, id: string, bytes: Uint8Array, nonce?: Uint8Array): Promise<Uint8Array>;
export function openBlob(keys: SyncKeys, id: string, sealed: Uint8Array): Promise<Uint8Array>;
export function wrapSyncKey(syncKey: Uint8Array, password: string, userId: string, generation: number): Promise<string>;
export function unwrapSyncKey(blob: string, password: string, userId: string, generation: number): Promise<Uint8Array>;
```

- [ ] **Step 1: Write the failing tests.** One `it.each` per fixture list: derived keys and `keyId` (derive as raw bits in the test, since `SyncKeys` can't be exported); `sealItem` and `sealBlob` with the fixture's nonce give `sealed` exactly; `openItem` and `openBlob` give the input back; `revs`, `legacyTokens`; `unwrapSyncKey` gives `syncKey`; every `refused` and `wrappedRefused` case rejects with `SealedDataError`. Then:

```ts
it('uses a new nonce each time', async () => {
  expect(await sealItem(keys, name, 'x')).not.toEqual(await sealItem(keys, name, 'x'));
});
it('refuses a line feed in a name', async () => {
  await expect(sealItem(keys, { ...name, id: 'a\nb' }, 'x')).rejects.toThrow(SealedDataError);
});
it('wraps so that it can be unwrapped, with a new salt each time', …);   // salts differ, both open
it('refuses a bad iteration count without deriving', …);                 // spy on crypto.subtle.deriveKey/deriveBits: not called
it('round-trips 10 MB', …);
```

- [ ] **Step 2: Run** `npx vitest run src/lib/services/sealedFormat.test.ts`. Expected: FAIL, module not found.
- [ ] **Step 3: Implement.** `TextEncoder` for all text; `TextDecoder` with `{ fatal: true }` in `openItem`, its failure being a `SealedDataError`. Unwrapping checks every field's type before deriving.
- [ ] **Step 4: Run** the same command, then `npm run check`. Expected: PASS, 0 errors.
- [ ] **Step 5: Commit** `feat(web): seal and open synced items`

### Task 3: The format in the TUI

**Files:**
- Create: `tui/src/crypto/sealed.rs` (tests inside, as elsewhere)
- Modify: `tui/src/crypto/mod.rs`

**Interfaces:**
- Consumes: Task 1's fixture, by `include_str!("../../../docs/sealed-item-fixture.json")`.
- Produces:

```rust
pub struct SyncKeys { /* seal, rev: Zeroizing<[u8; 32]> */ }
impl SyncKeys {
    pub fn derive(sync_key: &[u8; 32]) -> Self;
    pub fn key_id(&self) -> &str;
    pub fn revision_id(&self, kind: RevisionKind, id: &str, token: &str) -> Result<String, SealedDataError>;
    pub fn legacy_token(&self, kind: &str, id: &str, date: &str) -> Result<String, SealedDataError>;
    pub fn seal_item(&self, name: &ItemName<'_>, body: &str) -> Result<Vec<u8>, SealedDataError>;
    pub fn open_item(&self, name: &ItemName<'_>, sealed: &[u8]) -> Result<String, SealedDataError>;
    pub fn seal_blob(&self, id: &str, bytes: &[u8]) -> Result<Vec<u8>, SealedDataError>;
    pub fn open_blob(&self, id: &str, sealed: &[u8]) -> Result<Vec<u8>, SealedDataError>;
}
pub enum RevisionKind { Note, Search }
pub struct ItemName<'a> { pub kind: &'a str, pub id: &'a str, pub rev: &'a str }
#[derive(Debug, thiserror::Error)] pub enum SealedDataError { InvalidName, Unreadable, UnsupportedKey, WrongPassword }
pub fn generate_sync_key() -> Zeroizing<[u8; 32]>;
pub fn new_token() -> String;
pub fn wrap_sync_key(sync_key: &[u8; 32], password: &str, user_id: &str, generation: u64) -> Result<String, SealedDataError>;
pub fn unwrap_sync_key(blob: &str, password: &str, user_id: &str, generation: u64) -> Result<Zeroizing<[u8; 32]>, SealedDataError>;
```

- [ ] **Step 1: Write the failing tests**, the same cases as Task 2, Step 1, one test per fixture list, the case's `name` in every assertion message. Sealing with a given nonce goes through a private `seal_with_nonce` that `seal_item` and `seal_blob` call.
- [ ] **Step 2: Run** `cd tui && cargo test sealed`. Expected: it doesn't compile, `SyncKeys` missing.
- [ ] **Step 3: Implement.** Every output is at most 32 bytes, so HKDF is `prk = HMAC(key = [0; 32], syncKey)`, then `HMAC(prk, info ‖ 0x01)`, cut to length. Don't use `CryptoService::derive_key` for unwrapping: it silently raises a low count. `mod sealed` carries `#![allow(dead_code)]` with the comment `// Nothing calls this until sealed sync is switched on (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md)`; plan 3 removes it.
- [ ] **Step 4: Run** `cargo test sealed && cargo clippy --locked --all-targets -- -D warnings`. Expected: PASS, no warnings.
- [ ] **Step 5: Commit** `feat(tui): seal and open synced items`

### Task 4: The format on iOS

**Files:**
- Create: `ios-native/Jottery/Jottery/Crypto/SealedFormat.swift`
- Create: `ios-native/Jottery/JotteryTests/SealedItemFixtureTests.swift`

**Interfaces:**
- Consumes: Task 1's fixture, found from `#filePath` as `NoteTitleFixtureTests.swift` does.
- Produces:

```swift
struct SyncKeys: Sendable {
    let keyId: String
    init(syncKey: Data) throws
    func revisionId(_ kind: RevisionKind, id: String, token: String) throws -> String
    func legacyToken(kind: String, id: String, date: String) throws -> String
    func sealItem(_ name: ItemName, body: String) throws -> Data
    func openItem(_ name: ItemName, _ sealed: Data) throws -> String
    func sealBlob(id: String, _ bytes: Data) throws -> Data
    func openBlob(id: String, _ sealed: Data) throws -> Data
    static func newToken() -> String
}
enum RevisionKind: String, Sendable { case note, search }
struct ItemName: Sendable, Equatable { let kind, id, rev: String }
enum SealedDataError: Error, Equatable { case invalidName, unreadable, unsupportedKey, wrongPassword }
enum WrappedSyncKey {
    static func generate() -> Data
    static func wrap(_ syncKey: Data, password: String, userId: String, generation: Int) throws -> String
    static func unwrap(_ blob: String, password: String, userId: String, generation: Int) throws -> Data
}
```

- [ ] **Step 1: Write the failing tests**: the cases of Task 2, Step 1, as `@Test(arguments:)` over each fixture list, plus one that opens an envelope taken as a slice of a larger `Data`, whose indices don't start at 0.
- [ ] **Step 2: Run**, from `ios-native/Jottery`: `xcodebuild test -project Jottery.xcodeproj -scheme Jottery -destination 'platform=iOS Simulator,name=iPhone 17' -disableAutomaticPackageResolution -only-testing:JotteryTests/SealedItemFixtureTests`. Expected: build fails, `SyncKeys` not found.
- [ ] **Step 3: Implement** with CryptoKit's `HKDF<SHA256>`, `HMAC<SHA256>` and `AES.GCM`. Don't use `CryptoService.deriveKey` for unwrapping, because it silently raises a low count; share its CommonCrypto call through a private helper that takes the count as given. Decode `iterations` as `Double` and require a whole number in range before converting it.
- [ ] **Step 4: Run** the same command. Expected: PASS.
- [ ] **Step 5: Commit** `feat(ios): seal and open synced items`

### Task 5: The pull rules: fixture and web

**Files:**
- Create: `docs/sync-rules-fixture.json`
- Create: `src/lib/services/pullRules.ts`, `src/lib/services/pullRules.test.ts`

**Interfaces:**
- Produces:

```ts
export type LocalItem =
  | { state: 'none' }
  | { state: 'live'; token: string | null; chain: string[]; unsent: boolean; onlyBinned: boolean; deletedElsewhere: boolean }
  | { state: 'deleted'; token: string; chain: string[] };   // this device deleted it for good
export type RemoteItem =
  | { state: 'unverified' }                                         // didn't open or validate
  | { state: 'absent' }                                             // only after a complete pull, when joining
  | { state: 'live' | 'gone'; token: string; chain: string[] };
export type PullAction =
  | 'ignore'         // nothing to do
  | 'report'         // keep the local copy, tell the user
  | 'take'           // store the server's copy
  | 'push'           // keep the local copy and mark it unsent
  | 'conflict'
  | 'delete'         // carry out the deletion, by the client's own rules
  | 'rebase'         // put the unsent edit on top of the deletion, then push
  | 'resendDeletion';
export function decidePull(local: LocalItem, remote: RemoteItem): PullAction;
```

- The fixture is `{ cases: { name, local: LocalItem, remote: RemoteItem, action: PullAction }[] }`. `chain` starts with the item's own token.

The rules, first match wins. "L in R" means the local token is in the remote chain.

| # | Local | Remote | When | Action |
|---|---|---|---|---|
| 1 | any | unverified | | report |
| 2 | none | absent, gone | | ignore |
| 3 | none | live | | take |
| 4 | deleted | absent, gone | | ignore |
| 5 | deleted | live | L in R | take |
| 6 | deleted | live | R in L | resendDeletion |
| 7 | deleted | live | otherwise | take |
| 8 | live | absent | `deletedElsewhere`, no unsent edit | ignore |
| 9 | live | absent | otherwise | push |
| 10 | live | live | tokens equal, not `unsent` | take |
| 11 | live | live, gone | tokens equal | ignore |
| 12 | live | live | L in R | take |
| 13 | live | gone | L in R, an unsent edit | rebase |
| 14 | live | gone | L in R | delete |
| 15 | live | live, gone | R in L, `deletedElsewhere`, no unsent edit | ignore |
| 16 | live | live, gone | R in L | push |
| 17 | live | gone | an unsent edit | rebase |
| 18 | live | gone | otherwise | delete |
| 19 | live | live | `unsent` | conflict |
| 20 | live | live | otherwise | take |

"An unsent edit" is `unsent` and not `onlyBinned`.

- `unsent`: this device has something of this note that no server has accepted. That includes a note never accepted at all, and the local side of a conflict that isn't settled yet, whatever the client's own "needs sync" flag says. Restoring a backup doesn't by itself make anything unsent, but a note the backup records as unsent stays so.
- `onlyBinned`: the note is in the bin, and putting it there is the only unsent change. False for a note never accepted or in conflict, and for one taken out of the bin, which is an edit.
- `deletedElsewhere`: this device carried out another device's deletion but still holds the note, in the bin. Its token and chain are then the deletion's. It stays when the user restores the note, or refuses the deletion, so it doesn't mean that the note is in the bin. Cleared when the server accepts a change to the note, or a live revision is taken. Such a note is never pushed without an unsent edit.
- Carrying out `delete` leaves nothing unsent on a note that is still held: `unsent` and `onlyBinned` become false, `deletedElsewhere` becomes true, and its token and chain become the deletion's. The fixture's two cases with only a binning unsent on such a note (rows 8 and 15) are therefore defensive.
- `push` first gives a note without a token its legacy token, made from its id and date, so that two devices holding the same old note agree.
- When joining, every unsent note has been given a new token before it is compared, so an equal token with something unsent (row 11) means a push whose reply was lost.
- Row 10 matters when joining: a bin, pin or flag from before the upgrade may differ under an equal hash. Later it changes nothing.
- Row 15: whoever deleted the note sends the deletion again by row 6. This device may hold the note because its guard against mass deletion doubted it, so it does neither.
- A deletion waiting from before the upgrade has no token. Joining settles it by date and never brings it here.

- [ ] **Step 1: Write the fixture**: at least one case for each row, and also: L in R and R in L together, live (take); a local token of null, unsent (conflict) and not (take); a note only binned here and edited elsewhere (conflict); a server replaying the live note a sent deletion covers (row 6); a server replaying a deletion the user's restore has since built on (row 16); A pins and unpins with new tokens while B holds the pin (row 12, take).
- [ ] **Step 2: Write the failing test**: `it.each` over the cases, and one that every row's action appears in the fixture.
- [ ] **Step 3: Run** `npx vitest run src/lib/services/pullRules.test.ts`. Expected: FAIL, module not found.
- [ ] **Step 4: Implement `decidePull`** in the table's order. **Run** again. Expected: PASS.
- [ ] **Step 5: Commit** `feat(web): decide what a pulled item does, by a shared fixture`

### Task 6: The pull rules in the TUI and iOS

**Files:**
- Create: `tui/src/pull_rules.rs`; modify `tui/src/main.rs` (`mod pull_rules;`)
- Create: `ios-native/Jottery/Jottery/Services/PullRules.swift`, `ios-native/Jottery/JotteryTests/PullRulesFixtureTests.swift`

**Interfaces:**
- Consumes: Task 5's fixture and table.
- Produces: `pub fn decide_pull(local: &LocalItem, remote: &RemoteItem) -> PullAction` in Rust, `enum PullRules { static func decide(local: LocalItem, remote: RemoteItem) -> PullAction }` in Swift. Both have enums with the same cases and field names as Task 5's types in the language's own case, decodable from the fixture by its `state` tag.

- [ ] **Step 1: Write both failing tests**, running every case.
- [ ] **Step 2: Run** `cargo test pull_rules` and the iOS command of Task 4 with `PullRulesFixtureTests`. Expected: neither compiles.
- [ ] **Step 3: Implement both.** The Rust module carries the same `dead_code` allowance and comment as Task 3.
- [ ] **Step 4: Run** both again. Expected: PASS.
- [ ] **Step 5: Commit** `feat(tui, ios): the shared pull rules`

### Task 7: Documents and the whole suite

**Files:**
- Modify: `docs/ARCHITECTURE.md` (table under "Shared contracts"), `CLAUDE.md` ("Shared fixtures"), `TESTING.md`, comments in `.github/workflows/tui-tests.yml` and `ios-tests.yml` that list the fixtures

- [ ] **Step 1: Add both fixtures** to each list, saying which suites run them, how to regenerate the first, and that no released client uses the format yet. The workflows' `docs/*-fixture.json` path already matches.
- [ ] **Step 2: Run everything at once, in separate terminals:** `npm run test:run && npm run check`; `cd tui && cargo test --no-fail-fast`; the full iOS suite (`-only-testing:JotteryTests`). Expected: all pass.
- [ ] **Step 3: Commit** `docs: the sealed sync fixtures`, push, and open a pull request to `main`.
