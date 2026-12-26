# Ink drawings, step 1A: attachment prerequisites — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix the existing faults that would turn an edited drawing into a lost one: dead inline references after Keep Both and after a JSON export and import, and on iOS, attachment changes that don't advance the hash, blobs deleted while history needs them, restores that drop attachments, and no way to replace an attachment in one write.

**Architecture:** No new feature is visible to the user. Each client gains a reference-rewriting helper (web: new; iOS: the existing `NoteCombining.content(_:followingCopies:)`; TUI: new) and uses it wherever attachments are copied under new ids. iOS gains one atomic `replaceAttachment` that later drawing work will call; nothing calls it yet but tests.

**Tech Stack:** TypeScript and Vitest (web), Swift 6, GRDB and Swift Testing (iOS), Rust and `cargo test` (TUI).

**Spec:** `docs/superpowers/specs/2026-12-26-ink-drawings-design.md`, sections "How a drawing is saved", "Storage" and "Prerequisites" (1 to 5). Prerequisite 6 is a rule for the web canvas and moves to step 2; prerequisite 7 is step 1B, `2026-12-26-ink-drawings-1b-push-splitting.md`.

## Global Constraints

- No change to the sync protocol, the server, or any encrypted, hashed or wire format. The JSON export stays `version: "1.0"`; `id` is optional and additive.
- British English in code comments, strings and documents.
- Every new user-facing string goes into every locale file of its component (iOS: all 15 String Catalog languages).
- Tests assert real behaviour against real storage, and never sleep or depend on the wall clock. iOS tests poll.
- An `id` read from an import file is untrusted: not a UUID means absent.
- Don't edit `project.pbxproj`: Swift files are in synchronised folders.
- Android is parked: don't touch `android-native/`.
- Commit after each task with `BEADS_SYNC_BRANCH=track git commit`, ending the message with `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`. Never commit to `main`; the branch is `feature/ink-drawings`.
- Build tools that run long (xcodebuild, cargo) run in the background. The simulator destination in the test commands is `platform=iOS Simulator,name=iPhone 17`; if that simulator doesn't exist, pick an installed iPhone simulator and say which.

## Review Focus

1. **A note last edited by a released build, whose stored hash is stale, then has an attachment replaced.** The pre-swap snapshot must still be written: "already in history" compares attachment ids as well as the hash. Test in Task 9/10: `aStaleHashDoesNotHideAStateFromHistory`.
2. **An import file that repeats an attachment id, or whose note text refers to an id carried by a different note in the file.** The first stored attachment wins within a note; a reference to another note's attachment is left as written. Test in Tasks 3, 4, 5: one case each, asserting the text for both situations.
3. **Restoring a version while the vault is re-keying or the key changes during the fetch.** Must throw and change nothing. Test in Task 9: `aRestoreInterruptedByAReKeyChangesNothing`.
4. **Replacing an attachment on a locked or soft-deleted note.** Must throw and change nothing: a locked note is read-only everywhere else. Test in Task 10: `replacingAnAttachmentOnALockedOrDeletedNoteChangesNothing`.
5. **Attachment link syntax shown inside a code span or code block.** The rewrite doesn't parse Markdown, so it is rewritten too. Accepted: the id is dead either way. Test in Task 1 pins the behaviour so a later change is deliberate.

---

## Web: Keep Both

#### Findings
- `resolveKeepBoth` passes the decrypted server text straight to `noteService.createNote`; `copyServerAttachments` (`conflictService.ts:175-193`) discards the old-to-new id mapping.
- `findAttachment` also matches `attachment.data` and unhyphenated ids with a suffix (`<32hex>.png`). The rewrite keeps that form, and Keep Both maps both `id` and `data`.
- The existing Keep Both tests use real crypto, fake-indexeddb (`initTestDB`) and the `conflictOver` helper (`conflictService.test.ts`, from line 664).
- The pure function does not parse Markdown, so link syntax shown inside a code span is rewritten too.

### Task 1: Pure `rewriteAttachmentReferences`
**Files:** Modify: `src/lib/utils/attachmentMarkdown.ts` (append after line 13). Test: `src/lib/utils/attachmentMarkdown.test.ts`
**Interfaces:** Consumes: nothing. Produces: `export function rewriteAttachmentReferences(content: string, idMap: ReadonlyMap<string, string>): string`

- [ ] Step 1: Write the failing test. Add `rewriteAttachmentReferences` to the import from `./attachmentMarkdown`, then:

```ts
describe('rewriteAttachmentReferences', () => {
  const NEW = '9a8b7c6d-5e4f-4a3b-9c2d-1e0f9a8b7c6d';
  const bare = (id: string) => id.replace(/-/g, '');
  const ids = new Map([[ID, NEW]]);

  it('rewrites image and link targets, every time they appear', () => {
    const text = `![a \\[1\\]](attachment:${ID})\n[Attachment: b](attachment:${ID} "title")\n![c](<attachment:${ID}>)`;
    expect(rewriteAttachmentReferences(text, ids))
      .toBe(`![a \\[1\\]](attachment:${NEW})\n[Attachment: b](attachment:${NEW} "title")\n![c](<attachment:${NEW}>)`);
  });

  it('rewrites a reference-style link definition', () => {
    expect(rewriteAttachmentReferences(`![a][pic]\n\n[pic]: attachment:${ID}`, ids))
      .toBe(`![a][pic]\n\n[pic]: attachment:${NEW}`);
  });

  it('keeps the unhyphenated form and any suffix, so the reference still resolves', () => {
    const result = rewriteAttachmentReferences(`![a](attachment:${bare(ID)}.png)`, ids);
    expect(result).toBe(`![a](attachment:${bare(NEW)}.png)`);
    const copy = { ...attachment('image/png'), id: NEW, data: NEW };
    expect(renderMarkdown(result, { attachments: [copy], openLinksInNewTab: false }))
      .toContain(`data-attachment-id="${NEW}"`);
  });

  it('leaves the same id alone outside an attachment link target', () => {
    const text = `${ID}\nattachment:${ID}\n[x](https://example.com/${ID})\n[attachment:${ID}](note:abc)`;
    expect(rewriteAttachmentReferences(text, ids)).toBe(text);
  });

  it('leaves unknown ids and filenames alone', () => {
    const text = '![a](attachment:00000000-0000-4000-8000-000000000000) [b](attachment:report.pdf)';
    expect(rewriteAttachmentReferences(text, ids)).toBe(text);
  });
});
```

- [ ] Step 2: Run `npx vitest run src/lib/utils/attachmentMarkdown.test.ts`. Expected: FAIL with `rewriteAttachmentReferences is not a function`.
- [ ] Step 3: Implement `export function rewriteAttachmentReferences(content: string, idMap: ReadonlyMap<string, string>): string` in `src/lib/utils/attachmentMarkdown.ts`. Use one regex pass over `attachment:` targets that follow `](`, `](<` or a `[label]:` definition. Try an exact map lookup first, then an unhyphenated prefix match.
- [ ] Step 4: Run the same command. Expected: PASS.
- [ ] Step 5: Commit.

```bash
git add src/lib/utils/attachmentMarkdown.ts src/lib/utils/attachmentMarkdown.test.ts
git commit -m "fix(web): add a helper to rewrite attachment references" -m "Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>"
```

### Task 2: Keep Both rewrites the copy's references
**Files:** Modify: `src/lib/services/conflictService.ts` (lines 175-193 and 327-334, plus imports). Test: `src/lib/services/conflictService.test.ts` (`conflictOver` helper and `describe('Keep Both')`)
**Interfaces:** Consumes: `rewriteAttachmentReferences` from `../utils/attachmentMarkdown`. Produces: `async function copyServerAttachments(conflict: ConflictData): Promise<{ attachments: Attachment[]; idMap: Map<string, string> }>` (not exported)

- [ ] Step 1: Write the failing test. Give `conflictOver` a third parameter, `serverText = 'theirs'`, and use `serverContent: await encrypted(serverText)`. Inside `describe('Keep Both')` add:

```ts
const textOf = async (note: Note) => cryptoService.decryptText(JSON.parse(note.content), masterKey);

it('points the copy\'s text at its own attachments', async () => {
  const bare = attachmentId.replace(/-/g, '');
  await conflictOver([], [reference],
    `![a](attachment:${attachmentId}) [Attachment: a](attachment:${bare}) id ${attachmentId}`);
  await attachmentRepository.storeBlob(attachmentId, new Uint8Array([1]).buffer);

  const copy = await copyOf(await resolveKeepBoth(noteId));

  const newId = copy.attachments[0].id;
  expect(await textOf(copy)).toBe(
    `![a](attachment:${newId}) [Attachment: a](attachment:${newId.replace(/-/g, '')}) id ${attachmentId}`);
  expect(copy.contentHash).toBe(await cryptoService.computeContentHash(copy));
});

it('rewrites a reference made by blob key when that differs from the id', async () => {
  const blobKey = 'c0000000-0000-4000-8000-000000000040';
  await conflictOver([], [{ ...reference, data: blobKey }], `![a](attachment:${blobKey})`);
  await attachmentRepository.storeBlob(blobKey, new Uint8Array([1]).buffer);

  const copy = await copyOf(await resolveKeepBoth(noteId));

  expect(await textOf(copy)).toBe(`![a](attachment:${copy.attachments[0].id})`);
});
```

- [ ] Step 2: Run `npx vitest run src/lib/services/conflictService.test.ts`. Expected: FAIL in both new tests, because the copy's text still holds the old ids.
- [ ] Step 3: Implement the new `copyServerAttachments` return type in `src/lib/services/conflictService.ts`, mapping both `reference.id` and `reference.data` to the new id. In `resolveKeepBoth`, pass `rewriteAttachmentReferences(serverContent, idMap)` to `createNote`.
- [ ] Step 4: Run the test command below. Expected: PASS.
- [ ] Step 5: Commit.

```bash
git add src/lib/services/conflictService.ts src/lib/services/conflictService.test.ts
git commit -m "fix(web): keep attachment references working in a Keep Both copy" -m "Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>"
```

**Test command:** `npx vitest run src/lib/utils/attachmentMarkdown.test.ts src/lib/services/conflictService.test.ts`

## JSON export and import, all clients

The web task here consumes `rewriteAttachmentReferences` from Task 1.

#### Findings
- All three importers give every stored attachment a fresh id. Keep that: web and iOS replace while the old note still exists, and reusing its ids would overwrite its blobs. Every task below remaps references and never keeps the file's id.
- **TUI exception:** `newer` and `replace` go through `update_from_file`, which takes the file's text but keeps the vault's attachments and ignores the file's. Remapping alone wouldn't fix those modes, so Task 5 also brings in the referenced attachments the note lacks.
- `skip` leaves an existing note untouched. Web `replace` also skips a locked note; iOS and the TUI replace it. Neither changes here.
- A non-string `id` would fail the whole note on iOS and the whole file in the TUI, so both need lenient decoding.
- iOS helper to reuse: `NoteCombining.content(_:followingCopies:)` (`NoteCombining.swift:37`), already used by Keep Both. The TUI has no equivalent.
- An attachment that fails to import gets no map entry, so its reference stays as written. If a file repeats an id, the first stored attachment wins.
- TUI "export selected" (`tui/src/ui/operations/bulk.rs:144`) uses `export_note`, so it gets the field without a change.

### Task 3: Web: attachment ids in the JSON export, references follow on import
**Files:**
- Modify: `src/lib/types/models.ts` (355-362), `src/lib/services/exportService.ts` (imports 5-13, export 210-214, import 332-389)
- Test: `src/lib/services/exportService.test.ts`, `src/lib/services/exportService.import.test.ts` (`attachments` block, 203-233)

**Interfaces:**
- Consumes: `rewriteAttachmentReferences(content: string, idMap: ReadonlyMap<string, string>): string` from `src/lib/utils/attachmentMarkdown.ts` (must land first); `isUuid(value: unknown): value is string`
- Produces: `ExportAttachment { id?: string; filename: string; mimeType: string; data: string }`; `importNotes` signature unchanged

- [ ] Step 1: Write the failing tests

In `exportService.test.ts` (import `attachmentService` from `./attachmentService`):
```ts
describe('inline attachment references', () => {
  const NOTE_ID = 'a0000000-0000-4000-8000-000000000050';

  async function exportedNoteWithFile() {
    const attachment = await attachmentService.addAttachment(new File(['hello'], 'a.txt', { type: 'text/plain' }));
    await noteService.createNote(`see [a](attachment:${attachment.id})`, [], { id: NOTE_ID, attachments: [attachment] });
    return { attachment, data: JSON.parse(JSON.stringify(await exportAllNotes())) };
  }

  async function expectReferenceResolves(id: string) {
    const note = await noteService.getNote(id);
    expect(note?.attachments).toHaveLength(1);
    expect(note?.content).toBe(`see [a](attachment:${note?.attachments[0].id})`);
    expect(await (await attachmentService.getAttachmentData(note!.attachments[0])).text()).toBe('hello');
  }

  it('exports each attachment with its id', async () => {
    const { attachment, data } = await exportedNoteWithFile();
    expect(data.version).toBe('1.0');
    expect(data.notes[0].attachments[0].id).toBe(attachment.id);
  });

  it.each(['skip', 'replace', 'merge'] as const)('resolve after %s into a vault without the note', async (strategy) => {
    const { attachment, data } = await exportedNoteWithFile();
    await noteRepository.delete(NOTE_ID);
    await attachmentService.deleteAttachment(attachment);
    await importNotes(data, strategy);
    await expectReferenceResolves(NOTE_ID);
  });

  it.each(['skip', 'replace', 'merge'] as const)('resolve after %s into a vault with the note', async (strategy) => {
    const { data } = await exportedNoteWithFile();
    await importNotes(data, strategy);
    const notes = await noteRepository.getAll();
    expect(notes).toHaveLength(strategy === 'merge' ? 2 : 1);
    for (const note of notes) await expectReferenceResolves(note.id);
  });
});
```
In the `attachments` block of `exportService.import.test.ts`:
```ts
it.each([undefined, 42, 'not-a-uuid'])('leaves the text alone when the attachment id is %s', async (id) => {
  const content = '![a](attachment:not-a-uuid) ![b](attachment:42)';
  const result = await importNotes(file([exported({ content, attachments: [attachment({ id })] })]), 'skip');
  expect(result.errors).toEqual([]);
  expect(result.attachments).toBe(1);
  expect((await noteService.getNote(GOOD_ID))?.content).toBe(content);
});
```
- [ ] Step 2: Run `npx vitest run src/lib/services/exportService.test.ts src/lib/services/exportService.import.test.ts`; Expected: FAIL. The exported `id` is undefined, and the imported text still names the old id wherever the note is written. The `skip` with-note case and the invalid-id cases already pass, as regression guards.
- [ ] Step 3: Implement
  - `id?: string` on `ExportAttachment` in `models.ts`, commented as optional and absent from older files.
  - `convertNoteToExport` in `exportService.ts` writes `id: attachment.id`.
  - `importNotes` keeps a per-note `Map<string, string>`. Add an entry only after the attachment is stored, only if `isUuid(exportAttachment.id)`, and only if the key is new. Pass the rewritten content to `noteService.createNote`.
- [ ] Step 4: Run the same command, then `npm run check`; Expected: PASS
- [ ] Step 5: Commit
```
git add src/lib/types/models.ts src/lib/services/exportService.ts src/lib/services/exportService.test.ts src/lib/services/exportService.import.test.ts
git commit -m "fix(web): inline attachment references survive a JSON export and import" -m "Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>"
```

### Task 4: iOS: attachment ids in the JSON export, references follow on import
**Files:**
- Modify: `ios-native/Jottery/Jottery/Services/ExportService.swift` (98-102, 202-206), `ios-native/Jottery/Jottery/Services/ImportService.swift` (encryption 165-169, attachment loop 171-199)
- Test: `ios-native/Jottery/JotteryTests/ImportFormatTests.swift` (existing file, so no `project.pbxproj` change)

**Interfaces:**
- Consumes: `NoteCombining.content(_ content: String, followingCopies newIds: [String: String]) -> String`; `SyncValidation.isId(_ value: String) -> Bool`
- Produces: `ExportService.ExportAttachment { var id: String? = nil; let filename, mimeType, data: String }` with a lenient `init(from:)`; `importNotes` signatures unchanged

- [ ] Step 1: Write the failing tests, in `ImportFormatTests`, using its `makeServices()`
```swift
// MARK: - Inline attachment references

private func exportedNoteWithPicture(
    _ repo: NoteRepository, _ attachmentRepo: AttachmentRepository, _ key: SymmetricKey
) throws -> (noteId: String, attachmentId: String, export: ExportService.ExportData) {
    let id = CryptoService.generateUUID()
    let blob = try CryptoService.serializeEncryptedJSON(CryptoService.encrypt(Data("png".utf8), key: key))
    try attachmentRepo.storeBlob(id: id, mimeType: "image/png", size: 3, data: Data(blob.utf8))
    let ref = AttachmentRef(
        id: id, filename: try AttachmentFilename.encrypted("a.png", key: key), mimeType: "image/png", size: 3, data: id
    )
    let created = try repo.create(content: "![a](attachment:\(id))", attachments: [ref], key: key)
    let note = try #require(try repo.get(id: created.id, key: key))
    let url = FileManager.default.temporaryDirectory.appendingPathComponent("refs-\(UUID().uuidString).json")
    #expect(FileManager.default.createFile(atPath: url.path, contents: nil))
    defer { try? FileManager.default.removeItem(at: url) }
    try ExportService.writeExport(notes: [note], to: url, attachmentRepo: attachmentRepo, key: key)
    return (note.id, id, try ImportService.parse(Data(contentsOf: url)))
}

private func expectReferenceResolves(
    _ note: DecryptedNote, _ attachmentRepo: AttachmentRepository, _ key: SymmetricKey
) throws {
    #expect(note.attachments.count == 1)
    let ref = try #require(note.attachments.first)
    #expect(note.content == "![a](attachment:\(ref.id))")
    let blob = try #require(try attachmentRepo.getBlob(id: ref.id))
    let encrypted = try CryptoService.parseEncryptedJSON(String(decoding: blob, as: UTF8.self))
    #expect(try CryptoService.decrypt(encrypted, key: key) == Data("png".utf8))
}

@Test func anExportNamesEachAttachmentsId() throws {
    let (repo, attachmentRepo, key) = try makeServices()
    let (_, attachmentId, export) = try exportedNoteWithPicture(repo, attachmentRepo, key)
    #expect(export.version == "1.0")
    #expect(export.notes.first?.attachments.first?.id == attachmentId)
}

@Test(arguments: ImportService.Strategy.allCases)
func referencesResolveInAnEmptyVault(strategy: ImportService.Strategy) throws {
    let (source, sourceBlobs, key) = try makeServices()
    let (noteId, _, export) = try exportedNoteWithPicture(source, sourceBlobs, key)
    let (repo, attachmentRepo, _) = try makeServices()
    let result = try ImportService.importNotes(
        export, strategy: strategy, noteRepo: repo, attachmentRepo: attachmentRepo, key: key
    )
    #expect(result.imported == 1)
    try expectReferenceResolves(#require(try repo.get(id: noteId, key: key)), attachmentRepo, key)
}

@Test(arguments: ImportService.Strategy.allCases)
func referencesResolveInAVaultWithTheNote(strategy: ImportService.Strategy) throws {
    let (repo, attachmentRepo, key) = try makeServices()
    let (_, _, export) = try exportedNoteWithPicture(repo, attachmentRepo, key)
    _ = try ImportService.importNotes(
        export, strategy: strategy, noteRepo: repo, attachmentRepo: attachmentRepo, key: key
    )
    let notes = try repo.listActive(key: key)
    #expect(notes.count == (strategy == .merge ? 2 : 1))
    for note in notes { try expectReferenceResolves(note, attachmentRepo, key) }
}

@Test(arguments: ["", #""id": 42,"#, #""id": "not-a-uuid","#])
func anUnusableAttachmentIdCountsAsAbsent(idField: String) throws {
    let (repo, attachmentRepo, key) = try makeServices()
    let json = """
        {"version":"1.0","exportDate":"2026-01-01T00:00:00Z","notes":[{"id":"n1",
        "createdAt":"2026-01-01T00:00:00Z","modifiedAt":"2026-01-01T00:00:00Z",
        "content":"![a](attachment:not-a-uuid)","tags":[],"pinned":false,
        "attachments":[{\(idField)"filename":"a.png","mimeType":"image/png","data":"AAAA"}]}]}
        """
    let result = try ImportService.importNotes(
        ImportService.parse(Data(json.utf8)), strategy: .skip,
        noteRepo: repo, attachmentRepo: attachmentRepo, key: key
    )
    #expect(result.errors.isEmpty)
    let note = try #require(try repo.get(id: "n1", key: key))
    #expect(note.content == "![a](attachment:not-a-uuid)")
    #expect(note.attachments.count == 1)
}
```
- [ ] Step 2: Run the iOS test command; Expected: FAIL to compile, `ExportAttachment` has no member `id`. With only the property added, the reference tests fail on the old id in the text.
- [ ] Step 3: Implement
  - `var id: String? = nil` on `ExportAttachment`. Put `init(from decoder: Decoder) throws` in an extension, so the memberwise initialiser used by `AttachmentFilenameTests.swift:107` survives. A wrongly typed `id` decodes as nil; the other fields stay strict.
  - `exportAttachments` passes `id: ref.id`.
  - `importNote` moves content encryption below the attachment loop. Record old to new after each blob is stored, only if `SyncValidation.isId`, first entry winning. Encrypt `NoteCombining.content(exportNote.content, followingCopies: newIds)`, so the content hash covers the rewritten text.
- [ ] Step 4: Run the same command, then the full suite; Expected: PASS
- [ ] Step 5: Commit
```
git add ios-native/Jottery/Jottery/Services/ExportService.swift ios-native/Jottery/Jottery/Services/ImportService.swift ios-native/Jottery/JotteryTests/ImportFormatTests.swift
git commit -m "fix(ios): inline attachment references survive a JSON export and import" -m "Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>"
```

### Task 5: TUI: attachment ids in the JSON export, references follow on import
**Files:**
- Modify and test: `tui/src/export.rs` (`ExportAttachment` 106-114, `export_note` 148-155, `store_attachments` 292-332, `update_from_file` doc comment 334-337, `create_from_file` 354-386, update branch 435-439, tests from 469)

**Interfaces:**
- Consumes: `is_uuid(value: &str) -> bool`; `AttachmentRepository::{get, store}`
- Produces:
  - `ExportAttachment.id: Option<String>`
  - `fn uuid_or_none<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error>`
  - `fn rewrite_attachment_references(content: &str, new_ids: &HashMap<String, String>) -> String`
  - `fn store_attachments(repo: &AttachmentRepository<'_>, attachments: &[ExportAttachment], key: &[u8; 32]) -> (Vec<Attachment>, HashMap<String, String>, usize)`
  - `fn store_referenced(repo: &AttachmentRepository<'_>, local: &[Attachment], imported: &ExportNote, key: &[u8; 32]) -> (Vec<Attachment>, HashMap<String, String>, usize)`

- [ ] Step 1: Write the failing tests, in the existing `tests` module
```rust
const STRATEGIES: [ImportStrategy; 4] =
    [ImportStrategy::Newer, ImportStrategy::Skip, ImportStrategy::Replace, ImportStrategy::Merge];

/// A vault whose one note refers to its file, and that vault's export
fn vault_with_a_reference() -> (Database, [u8; 32], Note, NamedTempFile) {
    let id = uuid::Uuid::new_v4().to_string();
    let mut note = Note::new(format!("![a](attachment:{id})"));
    note.attachments.push(Attachment {
        id: id.clone(), filename: "a.png".to_string(), mime_type: "image/png".to_string(),
        size: 3, data: id.clone(), thumbnail_data: None,
    });
    let (db, key) = vault_with(&note);
    AttachmentRepository::new(db.connection()).store(&id, "a.png", "image/png", 3, b"png", &key).unwrap();
    let file = NamedTempFile::new().unwrap();
    export_notes(&db, &key, file.path(), true).unwrap();
    (db, key, note, file)
}

fn assert_reference_resolves(db: &Database, key: &[u8; 32], note: &Note) {
    assert_eq!(note.attachments.len(), 1);
    let id = &note.attachments[0].id;
    assert_eq!(note.content, format!("![a](attachment:{id})"));
    let (_, _, _, data) = AttachmentRepository::new(db.connection()).get(id, key).unwrap().unwrap();
    assert_eq!(data, b"png");
}

#[test]
fn an_export_names_each_attachments_id() {
    let (_db, _key, note, file) = vault_with_a_reference();
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(file.path()).unwrap()).unwrap();
    assert_eq!(json["version"], "1.0");
    assert_eq!(json["notes"][0]["attachments"][0]["id"], note.attachments[0].id.as_str());
}

#[test]
fn references_resolve_in_an_empty_vault() {
    for strategy in STRATEGIES {
        let (_source, key, note, file) = vault_with_a_reference();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        import_notes(&db, &key, file.path(), strategy).unwrap();
        let imported = NoteRepository::new(db.connection()).get(&note.id, &key).unwrap().unwrap();
        assert_reference_resolves(&db, &key, &imported);
    }
}

#[test]
fn references_resolve_in_a_vault_with_the_note() {
    for strategy in STRATEGIES {
        let (db, key, _, file) = vault_with_a_reference();
        import_notes(&db, &key, file.path(), strategy).unwrap();
        let notes = NoteRepository::new(db.connection()).list(false, &key).unwrap();
        assert_eq!(notes.len(), if strategy == ImportStrategy::Merge { 2 } else { 1 });
        for note in &notes {
            assert_reference_resolves(&db, &key, note);
        }
    }
}

/// The vault's note lost the file, or got it under another id from an earlier import
#[test]
fn an_updated_note_gets_the_file_its_new_text_refers_to_once() {
    for strategy in [ImportStrategy::Newer, ImportStrategy::Replace] {
        let (_source, key, note, file) = vault_with_a_reference();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        let repo = NoteRepository::new(db.connection());
        let mut bare = note.clone();
        bare.content = "No picture".to_string();
        bare.attachments.clear();
        bare.modified_at = note.modified_at - chrono::Duration::days(1);
        repo.create(&bare, &key).unwrap();

        for _ in 0..2 {
            let summary = import_notes(&db, &key, file.path(), strategy).unwrap();
            assert_eq!(summary.failed, 0);
            assert_reference_resolves(&db, &key, &repo.get(&note.id, &key).unwrap().unwrap());
        }
    }
}

#[test]
fn an_unusable_attachment_id_counts_as_absent() {
    for id in [None, Some(serde_json::json!(42)), Some(serde_json::json!("not-a-uuid"))] {
        let note = Note::new(String::new());
        let key = CryptoService::new().generate_master_key();
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        let mut attachment = serde_json::json!({ "filename": "a.png", "mimeType": "image/png", "data": BASE64.encode("png") });
        if let Some(id) = id {
            attachment["id"] = id;
        }
        let mut entry = exported(&note, "![a](attachment:not-a-uuid)", note.modified_at);
        entry["attachments"] = serde_json::json!([attachment]);
        let file = file_holding(serde_json::json!([entry]));

        let summary = import_notes(&db, &key, file.path(), ImportStrategy::Newer).unwrap();

        assert_eq!(summary, ImportSummary { created: 1, ..Default::default() });
        let stored = NoteRepository::new(db.connection()).get(&note.id, &key).unwrap().unwrap();
        assert_eq!(stored.content, "![a](attachment:not-a-uuid)");
        assert_eq!(stored.attachments.len(), 1);
    }
}
```
- [ ] Step 2: Run `cd tui && cargo test export::tests`; Expected: FAIL. The exported `id` is null, the empty-vault and merge cases keep the old id, and the updated note has 0 attachments. The invalid-id test passes already, as a guard.
- [ ] Step 3: Implement in `tui/src/export.rs`
  - `id` uses `#[serde(default, deserialize_with = "uuid_or_none", skip_serializing_if = "Option::is_none")]`. Read it as a `serde_json::Value`, so a wrong type gives `None` rather than failing the file. `export_note` writes `Some(attachment.id.clone())`.
  - `store_attachments` also returns the old-to-new map, first entry winning. `create_from_file` rewrites the content before `Note::new`.
  - `store_referenced` handles `newer` and `replace`. Consider only attachments with an `id` that the imported content refers to. If the local note lists that id, do nothing. If it holds a file with the same name, size and bytes, map to that one, so repeated imports add no duplicates. Otherwise store it under a new id.
  - The update branch calls `store_referenced`, rewrites `imported.content`, runs `update_from_file`, appends the new attachments to `local.attachments`, adds failures to `summary.failed`, then calls `repo.update`. Existing attachments stay, as today. Update the `update_from_file` doc comment.
- [ ] Step 4: Run `cd tui && cargo test --no-fail-fast` and `cargo clippy --locked --all-targets -- -D warnings`; Expected: PASS
- [ ] Step 5: Commit
```
git add tui/src/export.rs
git commit -m "fix(tui): inline attachment references survive a JSON export and import" -m "Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>"
```

### Task 6: Docs: the export's attachment id
**Files:** Modify: `README.md` (367, 370-374, 399, after 411), `CLAUDE.md` (121, 265), `docs/ARCHITECTURE.md` (96)

**Interfaces:** Consumes: the behaviour of Tasks 3-5 / Produces: none

- [ ] Step 1: Write the failing check (no test suite covers these docs)
```bash
grep -c '"id": "7c9e6679-7425-40de-944b-e07fc1f90ae7"' README.md
grep -c '`attachments` (optional `id`, `filename`, `mimeType`' README.md CLAUDE.md
grep -c 'attachment:<id>' README.md CLAUDE.md docs/ARCHITECTURE.md
```
- [ ] Step 2: Run it; Expected: FAIL, with a count of 0 for every file
- [ ] Step 3: Edit
  - `README.md` 370: add `"id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",` as the attachment's first field. Line 367: add `![diagram](attachment:7c9e6679-7425-40de-944b-e07fc1f90ae7)` to the example's `content`.
  - `README.md` 399: "`attachments` (optional `id`, `filename`, `mimeType`, and the file as base64 `data`; may be empty)".
  - `README.md` after 411: "Imported attachments can get new ids. When the file gives an attachment's `id`, `attachment:<id>` references in the note's text are changed to match. Files from older versions have no `id`, and import as before."
  - `CLAUDE.md` 265: "`attachments` (optional `id`, `filename`, `mimeType`, base64 `data`)".
  - `CLAUDE.md` 121 and `docs/ARCHITECTURE.md` 96: append "An importer that stores an attachment under a new id rewrites the note's `attachment:<id>` references; an `id` that isn't a UUID counts as absent."
- [ ] Step 4: Run the check again; Expected: PASS, every count at least 1
- [ ] Step 5: Commit
```
git add README.md CLAUDE.md docs/ARCHITECTURE.md
git commit -m "docs: the JSON export carries attachment ids" -m "Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>"
```

**Test command (web):** `npx vitest run src/lib/services/exportService.test.ts src/lib/services/exportService.import.test.ts`
**Test command (iOS):** `cd ios-native/Jottery && xcodebuild test -project Jottery.xcodeproj -scheme Jottery -destination 'platform=iOS Simulator,name=iPhone 17' -disableAutomaticPackageResolution -only-testing:JotteryTests/ImportFormatTests`
**Test command (TUI):** `cd tui && cargo test export::tests`

## iOS: attachment changes

#### Findings
- The content hash covers ciphertext, and every encryption uses a new IV. It also needs per-tag encryption, so hashing needs the vault key; `addAttachment`/`removeAttachment` must gain a `key:` parameter.
- **History can lose drawings today.** A version's key is `<noteId>:<note.version>`, and local edits don't advance `version` after the first. `createVersion` uses `save`, so a second snapshot between syncs overwrites the first. Restoring can overwrite the very version being restored. Task 9 fixes this, and Task 10 depends on it.
- Notes edited by today's builds can have a stale hash, so "a version with that hash exists" must also compare attachment ids.
- The server keeps the first version it receives for a key. If two devices use the same number, the loser's version stays on its own device.
- `SyncClient.fetchAttachment(id:)` exists. `VaultHealthService.repair` validates what it fetches but stores it at once, so restore needs that step split.
- `VersionHistoryView` is a sheet with no `ToastView`, so today's restore error appears behind it.
- An open editor still holding the old text would put `attachment:<oldId>` back on its next save. The later canvas work must refresh or flush the editor.
- `StubURLProtocol` and `HealthServer` hold static state. `HealthServer` is private to the serialised `VaultHealthTests`, so tests that fetch go there.

**Test command** (from `/Volumes/External/Users/chris/github/jottery/ios-native/Jottery`):
`xcodebuild test -project Jottery.xcodeproj -scheme Jottery -destination 'platform=iOS Simulator,name=iPhone 17' -disableAutomaticPackageResolution -only-testing:JotteryTests/AttachmentHistoryTests -only-testing:JotteryTests/AppStateAttachmentTests -only-testing:JotteryTests/ConflictAttachmentTests -only-testing:JotteryTests/SyncProtocolTests -only-testing:JotteryTests/VaultHealthTests -only-testing:JotteryTests/NoteEditorStaleStateTests -only-testing:JotteryTests/LocalisationCatalogTests`

Paths below are relative to `/Volumes/External/Users/chris/github/jottery/ios-native/Jottery/`; `git add` runs from there. End each commit message with `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`.

### Task 7: Attachment changes advance the content hash
**Files:**
- Create/Test: `JotteryTests/AttachmentHistoryTests.swift`
- Modify: `Jottery/Database/NoteRepository.swift` (152-265, 524-554)
- Modify: `Jottery/ViewModels/AppState.swift` (1531, 1606, 1622)
- Modify callers: `JotteryTests/ConflictAttachmentTests.swift` (112, 165, 197, 224), `JotteryTests/SyncProtocolTests.swift` (691), `JotteryTests/VaultHealthTests.swift` (231)

**Interfaces:**
- Consumes: `HashChainService.computeContentHash(…)`, `HashChainService.updateHashChain(currentHash:parentChain:keeping:)`
- Produces:
  - `func addAttachment(noteId: String, ref: AttachmentRef, key: SymmetricKey) throws`
  - `func removeAttachment(noteId: String, attachmentId: String, key: SymmetricKey) throws`
  - `func stampEdit(_ record: inout NoteRecord, key: SymmetricKey) throws` (on `NoteRepository`)

- [ ] Step 1: Write the failing test
```swift
import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

@MainActor
struct AttachmentHistoryTests {

    private func makeUnlockedState() throws -> AppState {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        return state
    }

    private func raw(_ id: String, in state: AppState) throws -> NoteRecord {
        try #require(try #require(state.noteRepo).getRaw(id: id))
    }

    private func attach(_ text: String, to id: String, in state: AppState) throws -> AttachmentRef {
        try #require(try state.addAttachment(
            to: id, data: Data(text.utf8), filename: "\(text).png", mimeType: "image/png"
        ))
    }

    /// As a push would leave it: nothing pending, and the server's version number.
    private func markSynced(_ id: String, version: Int, in state: AppState) throws {
        let hash = try raw(id, in: state).contentHash
        try #require(state.noteRepo).markSynced(
            id: id, syncedAt: Date().iso8601, serverVersion: version, pushedHash: hash
        )
    }

    private func expectEdit(from before: NoteRecord, to after: NoteRecord) throws {
        let chain = try JSONDecoder().decode([String].self, from: Data(#require(after.hashChain).utf8))
        #expect(after.contentHash != before.contentHash)
        #expect(after.parentHash == before.contentHash)
        #expect(chain.first == after.contentHash)
        #expect(chain.contains(try #require(before.contentHash)))
        #expect(after.syncHash == before.contentHash)
        #expect(after.needsSync)
    }

    @Test func addingAndRemovingAnAttachmentAdvanceTheHashChain() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "hello", tags: ["a"]))
        try markSynced(note.id, version: 1, in: state)
        let created = try raw(note.id, in: state)

        let ref = try attach("one", to: note.id, in: state)
        let added = try raw(note.id, in: state)
        try expectEdit(from: created, to: added)

        try markSynced(note.id, version: 2, in: state)
        try state.removeAttachment(from: note.id, attachmentId: ref.id)
        try expectEdit(from: added, to: raw(note.id, in: state))
    }
}
```
- [ ] Step 2: Run it; Expected: FAIL with `after.contentHash != before.contentHash`
- [ ] Step 3: Implement the three signatures in `NoteRepository.swift`. `stampEdit` treats the record's existing hash, chain and `needsSync` as the previous state, decrypts its tags, and applies the same rules as `update(_:key:)`, including `syncHash` and `modifiedAt`. `update` calls it too, so the two can't drift. Add and remove each read and write inside one `dbPool.write`, and do nothing if the note is missing. Update the listed callers.
- [ ] Step 4: Run; Expected: PASS
- [ ] Step 5: Commit
  - `git add Jottery/Database/NoteRepository.swift Jottery/ViewModels/AppState.swift JotteryTests/AttachmentHistoryTests.swift JotteryTests/ConflictAttachmentTests.swift JotteryTests/SyncProtocolTests.swift JotteryTests/VaultHealthTests.swift`
  - `fix(ios): advance the content hash when attachments change`

### Task 8: Keep a removed attachment's blob while anything references it
**Files:**
- Modify: `Jottery/Database/NoteRepository.swift` (`removeAttachment`; reuses `removeUnreferencedBlobs`, 332-345)
- Modify: `Jottery/ViewModels/AppState.swift` (1614-1629)
- Test: `JotteryTests/AttachmentHistoryTests.swift`

**Interfaces:**
- Consumes: `private static func removeUnreferencedBlobs(listedIn: [String], in: Database) throws`
- Produces: `removeAttachment(noteId:attachmentId:key:)` now also deletes the blob, in the same transaction, if nothing references it

- [ ] Step 1: Write the failing test
```swift
@Test func removingAnAttachmentKeepsABlobAVersionNeeds() throws {
    let state = try makeUnlockedState()
    let note = try #require(try state.createNote(content: "hello"))
    let ref = try attach("one", to: note.id, in: state)
    try state.keepCurrentVersion(ofNote: note.id)

    try state.removeAttachment(from: note.id, attachmentId: ref.id)

    #expect(try #require(state.attachmentRepo).hasBlob(id: ref.data))
}

@Test func removingAnAttachmentDeletesABlobNothingNeeds() throws {
    let state = try makeUnlockedState()
    let note = try #require(try state.createNote(content: "hello"))
    let ref = try attach("one", to: note.id, in: state)

    try state.removeAttachment(from: note.id, attachmentId: ref.id)

    #expect(try !#require(state.attachmentRepo).hasBlob(id: ref.data))
}
```
- [ ] Step 2: Run it; Expected: FAIL in the first test with `hasBlob` false (the second already passes and guards against leaks)
- [ ] Step 3: Implement in `NoteRepository.removeAttachment`: after updating the note, pass only the removed reference to `removeUnreferencedBlobs`. Delete the `deleteBlob` call from `AppState.removeAttachment`, keeping the thumbnail removal.
- [ ] Step 4: Run; Expected: PASS
- [ ] Step 5: Commit
  - `git add Jottery/Database/NoteRepository.swift Jottery/ViewModels/AppState.swift JotteryTests/AttachmentHistoryTests.swift`
  - `fix(ios): keep a removed attachment's file while a version needs it`

### Task 9: Restore a version's attachments, without losing history
**Files:**
- Modify: `Jottery/Database/VersionRepository.swift` (11-34)
- Modify: `Jottery/Database/AttachmentRepository.swift` (15-22)
- Modify: `Jottery/Database/NoteRepository.swift` (new method after `update`)
- Modify: `Jottery/Services/VaultHealthService.swift` (155-197)
- Modify: `Jottery/ViewModels/AppState.swift` (1752-1787, 2479-2502)
- Modify: `Jottery/Views/VersionHistoryView.swift` (12-78, 113-150)
- Modify: `Jottery/Extensions/Strings.swift` (492), `Jottery/Localizable.xcstrings`
- Test: `JotteryTests/AttachmentHistoryTests.swift`, `JotteryTests/VaultHealthTests.swift`, `JotteryTests/NoteEditorStaleStateTests.swift` (146: add `await`)

**Interfaces:**
- Consumes: `stampEdit(_:key:)`, `SyncClient.fetchAttachment(id:)`
- Produces:
  - `static func createVersion(from record: NoteRecord, reason: String, in db: Database) throws` (`VersionRepository`)
  - `static func storeBlob(id: String, mimeType: String, size: Int, data: Data, uploaded: Bool, in db: Database) throws` (`AttachmentRepository`)
  - `func restoreVersion(_ version: NoteVersionRecord, noteId: String, fetchedBlobs: [String: Data], key: SymmetricKey) throws` (`NoteRepository`; keyed by `AttachmentRef.data`)
  - `enum BlobFetch: Sendable, Equatable { case fetched(Data), notOnServer, unreadable, failed }` and `static func fetchBlob(attachmentId: String, blobId: String, client: SyncClient, key: SymmetricKey) async -> BlobFetch` (`VaultHealthService`)
  - `func restoreVersion(noteId: String, version: NoteVersionRecord) async throws` (`AppState`)
  - `AppStateError.versionAttachmentUnavailable(filename: String)`

- [ ] Step 1: Write the failing tests. In `AttachmentHistoryTests`:
```swift
@Test func restoringAVersionBringsBackItsAttachmentsAndKeepsBothStates() async throws {
    let state = try makeUnlockedState()
    let note = try #require(try state.createNote(content: "first"))
    let ref = try attach("one", to: note.id, in: state)
    try markSynced(note.id, version: 3, in: state)
    try state.keepCurrentVersion(ofNote: note.id)
    let versions = try #require(state.versionRepo)
    let version = try #require(try versions.getVersions(noteId: note.id).first)
    try state.removeAttachment(from: note.id, attachmentId: ref.id)
    let later = try attach("two", to: note.id, in: state)

    try await state.restoreVersion(noteId: note.id, version: version)

    let key = try #require(state.keyManager.masterKey)
    let restored = try #require(try state.noteRepo?.get(id: note.id, key: key))
    #expect(restored.content == "first")
    #expect(restored.attachments.map(\.id) == [ref.id])
    let history = try versions.getVersions(noteId: note.id)
    #expect(history.contains { $0.contentHash == version.contentHash })
    #expect(history.contains { $0.attachments.contains(later.id) })
    #expect(Set(history.map(\.versionKey)).count == history.count)
}
```
In `VaultHealthTests`:
```swift
/// A note whose only version names two files, neither on this device or on the note now.
private func versionWithMissingFiles(
    in state: AppState
) throws -> (noteId: String, version: NoteVersionRecord, refs: [AttachmentRef]) {
    let (note, first) = try noteWithAttachment(in: state, keepBlob: true)
    let second = try #require(try state.addAttachment(
        to: note.id, data: Data("second".utf8), filename: "second.txt", mimeType: "text/plain"
    ))
    try state.keepCurrentVersion(ofNote: note.id)
    let version = try #require(try state.versionRepo?.getVersions(noteId: note.id).last)
    for ref in [first, second] {
        try state.removeAttachment(from: note.id, attachmentId: ref.id)
        try state.attachmentRepo?.deleteBlob(id: ref.data)
    }
    return (note.id, version, [first, second])
}

@Test func restoringAVersionFetchesItsMissingFiles() async throws {
    let state = try await makeVault()
    let key = try #require(state.keyManager.masterKey)
    let (noteId, version, refs) = try versionWithMissingFiles(in: state)
    state.syncClient = makeClient()
    let blob = try serverBlob("from the server", key: key)
    for ref in refs {
        HealthServer.reply("GET", blobPath + ref.id, status: 200,
                           body: jsonBody(id: ref.id, data: blob.base64EncodedString()))
    }

    try await state.restoreVersion(noteId: noteId, version: version)

    let restored = try #require(try state.noteRepo?.get(id: noteId, key: key))
    #expect(restored.attachments.map(\.id) == refs.map(\.id))
    for ref in refs {
        #expect(try state.attachmentRepo?.getBlob(id: ref.data) == blob)
        #expect(try state.attachmentRepo?.getBlobToUpload(id: ref.data) == nil)
    }
}

@Test func aRestoreMissingOneFileChangesNothing() async throws {
    let state = try await makeVault()
    let key = try #require(state.keyManager.masterKey)
    let (noteId, version, refs) = try versionWithMissingFiles(in: state)
    state.syncClient = makeClient()
    let blob = try serverBlob("from the server", key: key)
    HealthServer.reply("GET", blobPath + refs[0].id, status: 200,
                       body: jsonBody(id: refs[0].id, data: blob.base64EncodedString()))
    let before = try TestVaults.snapshot(state)

    await #expect(throws: AppStateError.versionAttachmentUnavailable(filename: "second.txt")) {
        try await state.restoreVersion(noteId: noteId, version: version)
    }

    #expect(try TestVaults.snapshot(state) == before)
}
```
- [ ] Step 2: Run it; Expected: FAIL to compile on `versionAttachmentUnavailable`. With only that case added, FAIL because the restored list is still the later one, the original version is gone, and nothing is thrown.
- [ ] Step 3: Implement:
  - `VersionRepository.createVersion(from:reason:in:)`: skip only if any version of the note has the same non-nil hash and the same attachment ids. Otherwise insert, never overwrite, numbered `max(note.version, highest stored + 1)`, with `versionKey` to match. The existing instance method wraps it.
  - `VaultHealthService.fetchBlob`: the id, base64 and decryption checks from `repair`, without storing. `repair` calls it.
  - `NoteRepository.restoreVersion`: one transaction that snapshots the current record (`pre-restore`), stores the fetched blobs as uploaded, and applies the version's text, tags, attachment list (as stored, filenames encrypted) and today's display fields, then `stampEdit`.
  - `AppState.restoreVersion`: throw `vaultBusy` if re-keying. An unreadable attachment list throws. Fetch every missing blob before writing; no client or any result but `.fetched` throws `versionAttachmentUnavailable`, with the filename decrypted. After the awaits, throw `vaultBusy` if the key changed or a re-key began.
  - `VersionHistoryView`: restore in a `Task`, disable Restore while it runs, show `versionAttachmentUnavailable`'s own message (otherwise `L.errorCouldntRestoreVersion`), and overlay `ToastView()` as `RecycleBinView` does.
  - New string `error.versionAttachmentUnavailable`, accessor `L.errorVersionAttachmentUnavailable(_ filename: String)`: "Couldn't get “%@”, which this version needs. Nothing has changed." It must be added to all 15 String Catalog languages. The toast shows two lines, so keep translations short.
- [ ] Step 4: Run; Expected: PASS
- [ ] Step 5: Commit
  - `git add Jottery/Database/VersionRepository.swift Jottery/Database/AttachmentRepository.swift Jottery/Database/NoteRepository.swift Jottery/Services/VaultHealthService.swift Jottery/ViewModels/AppState.swift Jottery/Views/VersionHistoryView.swift Jottery/Extensions/Strings.swift Jottery/Localizable.xcstrings JotteryTests/AttachmentHistoryTests.swift JotteryTests/VaultHealthTests.swift JotteryTests/NoteEditorStaleStateTests.swift`
  - `fix(ios): restore a version's attachments with its text`

### Task 10: Replace an attachment in one write
**Files:**
- Create: `Jottery/Database/NoteRepository+ReplaceAttachment.swift`
- Modify: `Jottery/Database/AttachmentRepository.swift` (add `seal`)
- Modify: `Jottery/ViewModels/AppState.swift` (1543-1577: use `seal`; new method after `removeAttachment`)
- Test: `JotteryTests/AttachmentHistoryTests.swift`

**Interfaces:**
- Consumes: `stampEdit(_:key:)`, `VersionRepository.createVersion(from:reason:in:)`, `AttachmentRepository.storeBlob(…in:)`, `NoteCombining.content(_:followingCopies:)`
- Produces:
  - `static func seal(_ data: Data, filename: String, mimeType: String, key: SymmetricKey) throws -> (ref: AttachmentRef, blob: Data)` (`AttachmentRepository`)
  - `func replaceAttachment(noteId: String, attachmentId: String, data: Data, filename: String, mimeType: String, key: SymmetricKey) throws -> AttachmentRef` (`NoteRepository`; filename encrypted)
  - `enum ReplaceAttachmentError: Error, Equatable { case noteNotFound, attachmentNotFound }` (nested in `NoteRepository`)
  - `func replaceAttachment(in noteId: String, attachmentId: String, data: Data, filename: String, mimeType: String) throws -> AttachmentRef` (`AppState`; filename in the clear)

- [ ] Step 1: Write the failing tests
```swift
private func replace(_ ref: AttachmentRef, with text: String, on id: String, in state: AppState) throws -> AttachmentRef {
    try state.replaceAttachment(
        in: id, attachmentId: ref.id, data: Data(text.utf8), filename: "\(text).png", mimeType: "image/png"
    )
}

/// A synced note with two attachments, the first named twice in its text.
private func noteWithDrawing(in state: AppState) throws -> (id: String, drawing: AttachmentRef, other: AttachmentRef) {
    var note = try #require(try state.createNote(content: "x"))
    let drawing = try attach("one", to: note.id, in: state)
    let other = try attach("other", to: note.id, in: state)
    note.content = "![a](attachment:\(drawing.id))\n![b](attachment:\(other.id))\n![a](attachment:\(drawing.id))"
    try state.saveNote(note)
    try markSynced(note.id, version: 3, in: state)
    return (note.id, drawing, other)
}

@Test func replacingAnAttachmentSwapsListTextAndHashTogether() throws {
    let state = try makeUnlockedState()
    let (id, old, other) = try noteWithDrawing(in: state)
    let before = try raw(id, in: state)

    let new = try replace(old, with: "two", on: id, in: state)

    let key = try #require(state.keyManager.masterKey)
    let blobs = try #require(state.attachmentRepo)
    let note = try #require(try state.noteRepo?.get(id: id, key: key))
    #expect(new.id != old.id)
    #expect(new.filename == "two.png")
    #expect(note.attachments.map(\.id) == [new.id, other.id])
    #expect(note.content == "![a](attachment:\(new.id))\n![b](attachment:\(other.id))\n![a](attachment:\(new.id))")
    #expect(state.notes.first { $0.id == id }?.content == note.content)
    #expect(try !raw(id, in: state).attachments.contains("two.png"))
    try expectEdit(from: before, to: raw(id, in: state))

    let sealed = try CryptoService.parseEncryptedJSON(
        String(decoding: #require(try blobs.getBlob(id: new.data)), as: UTF8.self)
    )
    #expect(try CryptoService.decrypt(sealed, key: key) == Data("two".utf8))
    #expect(try blobs.hasBlob(id: old.data))
    let version = try #require(try state.versionRepo?.getVersions(noteId: id).last)
    #expect(version.contentHash == before.contentHash)
    #expect(version.content == before.content)
    #expect(version.attachments == before.attachments)
}

@Test func everyDrawingReplacedBetweenSyncsStaysInHistory() throws {
    let state = try makeUnlockedState()
    let (id, first, _) = try noteWithDrawing(in: state)
    let second = try replace(first, with: "two", on: id, in: state)
    let third = try replace(second, with: "three", on: id, in: state)
    _ = try replace(third, with: "four", on: id, in: state)

    let history = try #require(state.versionRepo).getVersions(noteId: id)
    for ref in [first, second, third] {
        #expect(history.contains { $0.attachments.contains(ref.id) })
        #expect(try #require(state.attachmentRepo).hasBlob(id: ref.data))
    }
}

@Test func aStateAlreadyInHistoryIsNotSnapshottedAgain() throws {
    let state = try makeUnlockedState()
    let (id, old, _) = try noteWithDrawing(in: state)
    try state.keepCurrentVersion(ofNote: id)
    let versions = try #require(state.versionRepo)
    let count = try versions.getVersions(noteId: id).count

    _ = try replace(old, with: "two", on: id, in: state)

    #expect(try versions.getVersions(noteId: id).count == count)
}

@Test func aReplaceThatFailsChangesNothing() throws {
    let state = try makeUnlockedState()
    let (id, old, _) = try noteWithDrawing(in: state)
    try TestVaults.execute(state, """
        CREATE TRIGGER refuse BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'refused'); END
    """, [])
    let before = try TestVaults.snapshot(state)

    #expect(throws: DatabaseError.self) { try replace(old, with: "two", on: id, in: state) }

    #expect(try TestVaults.snapshot(state) == before)
}

@Test func replacingAnAttachmentTheNoteLacksChangesNothing() throws {
    let state = try makeUnlockedState()
    let (id, old, _) = try noteWithDrawing(in: state)
    _ = try replace(old, with: "two", on: id, in: state)
    let before = try TestVaults.snapshot(state)

    #expect(throws: NoteRepository.ReplaceAttachmentError.attachmentNotFound) {
        try replace(old, with: "stale", on: id, in: state)
    }

    #expect(try TestVaults.snapshot(state) == before)
}
```
- [ ] Step 2: Run it; Expected: FAIL to compile with "value of type 'AppState' has no member 'replaceAttachment'"
- [ ] Step 3: Implement the signatures above.
  - Seal before the transaction. Read the note, snapshot it (reason `pre-replace`), store the blob and update the note inside one `dbPool.write`. Swap in place to keep list order; set `version` to 1 if it was 0, as `update` does; never delete the old blob.
  - `storeEncryptedAttachment` uses `seal`.
  - The `AppState` method throws `vaultBusy` if re-keying and `notInitialised` without a repository or key. It applies `AttachmentFilename.safe`, drops the old thumbnail and calls `refreshNoteFromStore`. It is synchronous on purpose: later callers save as the app locks or goes to the background.
- [ ] Step 4: Run; Expected: PASS
- [ ] Step 5: Commit
  - `git add Jottery/Database/NoteRepository+ReplaceAttachment.swift Jottery/Database/AttachmentRepository.swift Jottery/ViewModels/AppState.swift JotteryTests/AttachmentHistoryTests.swift`
  - `feat(ios): replace an attachment in one write, keeping the old one in history`
