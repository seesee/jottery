import Foundation
import Testing
import UniformTypeIdentifiers

@testable import Jottery

/// What the share extension does with what it is handed. It ran only inside the
/// extension's view controller, untested (ios-17), and copied a file of any size
/// into unencrypted storage for the app to refuse later (ios-11).
@MainActor
struct SharedItemStagerTests {

    /// A provider that offers one kind of thing, or fails to hand it over.
    private struct Provider: SharedItemProvider {
        var types: [UTType]
        var file: URL?
        var link: URL?
        var string: String?

        func has(_ type: UTType) -> Bool { types.contains { $0.conforms(to: type) } }
        func withFile<T: Sendable>(of type: UTType, _ use: @escaping @Sendable (URL?) -> T) async -> T { use(file) }
        func url() async -> URL? { link }
        func text() async -> String? { string }
    }

    private func makeRoot() throws -> URL {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("shared-stager-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        return root
    }

    private func file(named name: String, bytes: Int, in root: URL) throws -> URL {
        let sources = root.appendingPathComponent("sources", isDirectory: true)
        try FileManager.default.createDirectory(at: sources, withIntermediateDirectories: true)
        let url = sources.appendingPathComponent(name)
        #expect(FileManager.default.createFile(atPath: url.path, contents: nil))
        // Sized without being written, so a file over the limit costs nothing.
        let handle = try FileHandle(forWritingTo: url)
        try handle.truncate(atOffset: UInt64(bytes))
        try handle.close()
        return url
    }

    private func staged(in root: URL) -> [(directory: URL, manifest: SharedInboxStore.Manifest)] {
        SharedInboxStore.pendingItems(in: root)
    }

    @Test func textLinksAndFilesBecomeOneItem() async throws {
        let root = try makeRoot()
        let picture = try file(named: "photo.png", bytes: 3, in: root)
        let document = try file(named: "report.pdf", bytes: 5, in: root)
        let staging = try SharedInboxStore.begin(in: root)

        let outcome = await SharedItemStager.stage([
            Provider(types: [.png], file: picture),
            Provider(types: [.fileURL], file: document),
            Provider(types: [.url], link: URL(string: "https://example.com/page")),
            Provider(types: [.plainText], string: "first"),
            Provider(types: [.plainText], string: "second"),
        ], in: staging)

        #expect(outcome == .saved)
        let item = try #require(staged(in: root).first)
        #expect(item.manifest.text == "first\nsecond")
        #expect(item.manifest.urls == ["https://example.com/page"])
        #expect(item.manifest.files.map(\.filename) == ["photo.png", "report.pdf"])
        #expect(item.manifest.files.map(\.storedName) == ["file-0.png", "file-1.pdf"])
        #expect(item.manifest.files.map(\.mimeType) == ["image/png", "application/pdf"])
    }

    /// A web page shared from Safari offers a link and its title as text.
    @Test func aProviderIsTakenAsTheFirstKindItOffers() async throws {
        let root = try makeRoot()
        let staging = try SharedInboxStore.begin(in: root)

        let outcome = await SharedItemStager.stage([
            Provider(types: [.url, .plainText], link: URL(string: "https://example.com"), string: "Example"),
        ], in: staging)

        #expect(outcome == .saved)
        let item = try #require(staged(in: root).first)
        #expect(item.manifest.urls == ["https://example.com"])
        #expect(item.manifest.text == nil)
    }

    @Test func whatCouldBeSavedIsAndTheRestIsOwnedUpTo() async throws {
        let root = try makeRoot()
        let staging = try SharedInboxStore.begin(in: root)

        let outcome = await SharedItemStager.stage([
            Provider(types: [.png], file: nil),
            Provider(types: [.url], link: nil),
            Provider(types: [.plainText], string: "kept"),
        ], in: staging)

        #expect(outcome == .partlySaved)
        #expect(staged(in: root).first?.manifest.text == "kept")
    }

    @Test func whenNothingCouldBeSavedNothingIsLeftBehind() async throws {
        let root = try makeRoot()
        let staging = try SharedInboxStore.begin(in: root)

        let outcome = await SharedItemStager.stage([
            Provider(types: [.png], file: nil),
            Provider(types: [.plainText], string: nil),
        ], in: staging)

        #expect(outcome == .failed)
        #expect(staged(in: root).isEmpty)
        #expect(!FileManager.default.fileExists(atPath: staging.directory.path))
    }

    @Test func somethingJotteryDoesntTakeIsNotAFailure() async throws {
        let root = try makeRoot()
        let staging = try SharedInboxStore.begin(in: root)

        let outcome = await SharedItemStager.stage([Provider(types: [.contact])], in: staging)

        #expect(outcome == .nothing)
        #expect(!FileManager.default.fileExists(atPath: staging.directory.path))
    }

    // MARK: - Size (ios-11)

    @Test func aFileOverTheLimitIsNotCopied() throws {
        let root = try makeRoot()
        let film = try file(named: "film.mov", bytes: AttachmentLimits.maxBytes + 1, in: root)
        let staging = try SharedInboxStore.begin(in: root)

        #expect(throws: SharedInboxStore.StagingError.tooLarge) {
            _ = try staging.add(copying: film, index: 0, filename: "film.mov", mimeType: "video/quicktime")
        }
        #expect(try FileManager.default.contentsOfDirectory(atPath: staging.directory.path).isEmpty)
    }

    @Test func aFileAtTheLimitIsCopied() throws {
        let root = try makeRoot()
        let large = try file(named: "large.bin", bytes: AttachmentLimits.maxBytes, in: root)
        let staging = try SharedInboxStore.begin(in: root)

        let staged = try staging.add(copying: large, index: 0, filename: "large.bin", mimeType: "application/octet-stream", protect: { _ in })

        #expect(FileManager.default.fileExists(atPath: staging.directory.appendingPathComponent(staged.storedName).path))
    }

    /// The extension used to say "Saved", and the app to say "too large" at the
    /// next unlock, with the film sitting unencrypted in between.
    @Test func aFilmSharedWithANoteIsLeftOutAndSaidSo() async throws {
        let root = try makeRoot()
        let film = try file(named: "film.mov", bytes: AttachmentLimits.maxBytes + 1, in: root)
        let staging = try SharedInboxStore.begin(in: root)

        let outcome = await SharedItemStager.stage([
            Provider(types: [.fileURL], file: film),
            Provider(types: [.plainText], string: "the caption"),
        ], in: staging)

        #expect(outcome == .partlySaved)
        let item = try #require(staged(in: root).first)
        #expect(item.manifest.files.isEmpty)
        #expect(try FileManager.default.contentsOfDirectory(atPath: item.directory.path) == ["manifest.json"])
    }

    @Test func aFilmSharedAloneIsNotSaved() async throws {
        let root = try makeRoot()
        let film = try file(named: "film.mov", bytes: AttachmentLimits.maxBytes + 1, in: root)
        let staging = try SharedInboxStore.begin(in: root)

        let outcome = await SharedItemStager.stage([Provider(types: [.fileURL], file: film)], in: staging)

        #expect(outcome == .failed)
        #expect(staged(in: root).isEmpty)
    }
}
