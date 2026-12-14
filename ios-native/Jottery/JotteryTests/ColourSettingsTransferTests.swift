import CryptoKit
import Foundation
import Testing

@testable import Jottery

/// Category names and tag colours travel in backups and JSON exports, in the
/// shape the web writes them: `settings.colorPalette` and `settings.tagColors`
/// (parity-05).
@MainActor
struct ColourSettingsTransferTests {

    private let password = "notes-password-correct-horse"

    /// `settings` as the web client writes it, in an export or a backup batch:
    /// the whole palette with its hex values, names only where given, and
    /// fields iOS has no use for.
    private let webSettings = """
    {
      "language": "en-GB",
      "theme": "dark",
      "colorPalette": {
        "red": { "light": "#FFE5E5", "dark": "#5C1A1A", "displayName": "Urgent" },
        "blue": { "light": "#E5F0FF", "dark": "#1A3A5C", "displayName": "Work Stuff" },
        "green": { "light": "#E5F5E5", "dark": "#1A4D1A" },
        "teal": { "light": "#E0FFFF", "dark": "#1A5C5C", "displayName": "Not a colour here" }
      },
      "tagColors": { "finance": "orange", "home": "green" }
    }
    """

    private var colours: NoteColourSettings {
        var colours = NoteColourSettings()
        colours.setCategoryName("Urgent", for: "red")
        colours.setColour("orange", forTag: "Finance")
        return colours
    }

    // MARK: - The shape

    @Test func webSettingsAreRead() throws {
        let transfer = try JSONDecoder().decode(ColourSettingsTransfer.self, from: Data(webSettings.utf8))

        let applied = transfer.applied(to: NoteColourSettings())

        #expect(applied.categoryNames == ["red": "Urgent", "blue": "Work Stuff"])
        #expect(applied.tagColours == ["finance": "orange", "home": "green"])
    }

    /// The web reads the palette whole, hex values included, so every colour
    /// goes out with the web's own values and only named ones carry a name.
    @Test func whatIsWrittenIsTheWholePaletteTheWebExpects() throws {
        let data = try JSONEncoder().encode(ColourSettingsTransfer(colours))
        let json = try #require(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        let palette = try #require(json["colorPalette"] as? [String: [String: String]])

        #expect(Set(palette.keys) == Set(NoteColourSettings.keys))
        #expect(palette["red"] == ["light": "#FFE5E5", "dark": "#5C1A1A", "displayName": "Urgent"])
        #expect(palette["gray"] == ["light": "#F0F0F0", "dark": "#2A2A2A"])
        #expect(json["tagColors"] as? [String: String] == ["finance": "orange"])
    }

    /// The web replaces its palette and tag colours with whatever a file holds,
    /// and the TUI clears the name of every colour a file lists without one. So
    /// a part with nothing in it must not be written at all.
    @Test func aPartWithNothingInItIsLeftOut() throws {
        var onlyTags = NoteColourSettings()
        onlyTags.setColour("orange", forTag: "finance")
        var onlyNames = NoteColourSettings()
        onlyNames.setCategoryName("Urgent", for: "red")

        let tags = try #require(try JSONSerialization.jsonObject(
            with: JSONEncoder().encode(ColourSettingsTransfer(onlyTags))) as? [String: Any])
        let names = try #require(try JSONSerialization.jsonObject(
            with: JSONEncoder().encode(ColourSettingsTransfer(onlyNames))) as? [String: Any])

        #expect(Set(tags.keys) == ["tagColors"])
        #expect(Set(names.keys) == ["colorPalette"])
        #expect(ColourSettingsTransfer(NoteColourSettings()).isEmpty)
        #expect(!ColourSettingsTransfer(onlyTags).isEmpty)
    }

    @Test func applyingMergesIntoWhatIsHere() throws {
        var here = NoteColourSettings()
        here.setCategoryName("Garden", for: "green")
        here.setCategoryName("Old name", for: "red")
        here.setColour("blue", forTag: "work")
        let transfer = try JSONDecoder().decode(ColourSettingsTransfer.self, from: Data(webSettings.utf8))

        let applied = transfer.applied(to: here)

        #expect(applied.categoryNames == ["red": "Urgent", "blue": "Work Stuff", "green": "Garden"])
        #expect(applied.tagColours == ["finance": "orange", "home": "green", "work": "blue"])
    }

    /// A palette or tag colours of a shape this client can't read take nothing
    /// else down with them.
    @Test func anUnreadablePartIsIgnored() throws {
        let odd = #"{"colorPalette": {"red": {"displayName": 7}}, "tagColors": ["not", "a", "map"]}"#
        let transfer = try JSONDecoder().decode(ColourSettingsTransfer.self, from: Data(odd.utf8))

        #expect(transfer.applied(to: NoteColourSettings()) == NoteColourSettings())
    }

    // MARK: - Backups

    private func temporaryFile(_ suffix: String) -> URL {
        FileManager.default.temporaryDirectory.appendingPathComponent("jottery-colours-\(UUID().uuidString).\(suffix)")
    }

    private func makeVault(colours: NoteColourSettings? = nil) async throws -> AppState {
        let state = try TestVaults.makeState()
        try await state.createVault(password: password)
        _ = try state.createNote(content: "a note", tags: ["finance"])
        if let colours {
            for (key, name) in colours.categoryNames { try state.setCategoryName(name, for: key) }
            for (tag, key) in colours.tagColours { try state.setTagColour(key, forTag: tag) }
        }
        return state
    }

    private func backup(of state: AppState) throws -> URL {
        let url = temporaryFile("jottery-backup")
        try BackupService.writeBackup(
            to: url,
            noteRepo: #require(state.noteRepo),
            attachmentRepo: #require(state.attachmentRepo),
            savedSearchRepo: #require(state.savedSearchRepo),
            encryptionRepo: #require(state.encryptionRepo),
            key: #require(state.keyManager.masterKey)
        )
        return url
    }

    @Test func aBackupCarriesTheColoursIntoAnotherVault() async throws {
        let source = try await makeVault(colours: colours)
        let url = try backup(of: source)
        defer { try? FileManager.default.removeItem(at: url) }
        let other = try await makeVault()
        try other.setCategoryName("Garden", for: "green")

        try await other.restoreBackup(from: url, password: password)

        #expect(other.noteColours.categoryNames == ["red": "Urgent", "green": "Garden"])
        #expect(other.noteColours.tagColours == ["finance": "orange"])
        // And they are stored, not only in memory.
        let stored = try ColourSettingsRepository(db: #require(other.db)).load(key: #require(other.keyManager.masterKey))
        #expect(stored == other.noteColours)
    }

    @Test func theSettingsBatchHoldsOnlyTheColours() async throws {
        let source = try await makeVault(colours: colours)
        let url = try backup(of: source)
        defer { try? FileManager.default.removeItem(at: url) }

        let result = try BackupService.restoreBackup(
            from: url,
            password: password,
            noteRepo: #require(source.noteRepo),
            versionRepo: #require(source.versionRepo),
            attachmentRepo: #require(source.attachmentRepo),
            savedSearchRepo: #require(source.savedSearchRepo),
            currentKey: #require(source.keyManager.masterKey)
        )

        let transfer = try #require(result.colours)
        #expect(transfer.applied(to: NoteColourSettings()) == colours)
        #expect(result.skipped == 0)
        // The summary counts what it always has: the settings batch is extra.
        let json = try #require(try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let batches = try #require(json["batches"] as? [[String: Any]])
        #expect(batches.filter { $0["type"] as? String == "settings" }.count == 1)
        #expect((json["summary"] as? [String: Int])?.keys.sorted() == ["attachments", "notes", "savedSearches", "versions"])
    }

    @Test func aFirstRunRestoreBringsTheColours() async throws {
        let source = try await makeVault(colours: colours)
        let url = try backup(of: source)
        defer { try? FileManager.default.removeItem(at: url) }
        let fresh = try TestVaults.makeState()

        try await fresh.restoreVault(fromBackup: url, password: password)

        #expect(fresh.noteColours == colours)
    }

    // MARK: - JSON export and import

    @Test func anExportCarriesTheColoursAndAnImportBringsThemBack() async throws {
        let source = try await makeVault(colours: colours)
        let url = temporaryFile("json")
        FileManager.default.createFile(atPath: url.path, contents: nil)
        defer { try? FileManager.default.removeItem(at: url) }
        try ExportService.writeExport(
            notes: source.notes, to: url, attachmentRepo: source.attachmentRepo,
            key: #require(source.keyManager.masterKey), colours: source.noteColours
        )

        let file = try ImportService.open(url)
        let parsed = try ImportService.parse(Data(contentsOf: url))

        #expect(file.settings?.applied(to: NoteColourSettings()) == colours)
        #expect(parsed.settings?.applied(to: NoteColourSettings()) == colours)
        #expect(parsed.notes.count == 1)
    }

    /// Importing such a file on the web or in the TUI would wipe the colours there.
    @Test func anExportFromAVaultWithNoColoursHasNoSettings() async throws {
        let source = try await makeVault()
        let url = temporaryFile("json")
        FileManager.default.createFile(atPath: url.path, contents: nil)
        defer { try? FileManager.default.removeItem(at: url) }
        try ExportService.writeExport(
            notes: source.notes, to: url, attachmentRepo: source.attachmentRepo,
            key: #require(source.keyManager.masterKey), colours: source.noteColours
        )

        let json = try #require(try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])

        #expect(json["notes"] != nil)
        #expect(json["settings"] == nil)
    }

    @Test func aWebExportsColoursAreImported() async throws {
        let state = try await makeVault()
        let url = temporaryFile("json")
        let json = """
        {
          "version": "1.0",
          "exportDate": "2026-12-01T10:00:00Z",
          "notes": [
            { "id": "web-note", "createdAt": "2026-11-01T10:00:00Z", "modifiedAt": "2026-11-01T10:00:00Z",
              "content": "from the web", "tags": ["finance"], "attachments": [], "pinned": false }
          ],
          "settings": \(webSettings)
        }
        """
        try Data(json.utf8).write(to: url)
        defer { try? FileManager.default.removeItem(at: url) }

        let file = try ImportService.open(url)
        try state.applyImportedColours(try #require(file.settings))

        #expect(state.noteColours.categoryNames == ["red": "Urgent", "blue": "Work Stuff"])
        #expect(state.noteColours.tagColours == ["finance": "orange", "home": "green"])
    }

    @Test func anExportWithoutSettingsStillOpens() throws {
        let url = temporaryFile("json")
        try Data(#"{"version": "1.0", "exportDate": "2026-12-01T10:00:00Z", "notes": []}"#.utf8).write(to: url)
        defer { try? FileManager.default.removeItem(at: url) }

        #expect(try ImportService.open(url).settings == nil)
    }
}
