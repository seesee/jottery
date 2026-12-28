import Foundation
import Testing

@testable import Jottery

/// docs/ink-fixture, which web's suite runs too, so that the clients agree on which
/// files can be edited. Here through the shipped page, with the compression library
/// that is bundled in it.
enum InkFixture {
    struct File: Decodable {
        let cases: [Case]
    }

    struct Case: Decodable, Sendable, CustomTestStringConvertible {
        let file: String
        let expect: String
        let strokes: Int?
        var testDescription: String { file }
    }

    private static let folder = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent().deletingLastPathComponent()
        .appendingPathComponent("docs/ink-fixture")

    static let cases: [Case] = data("cases.json").flatMap { try? JSONDecoder().decode(File.self, from: $0) }?.cases ?? []

    static func data(_ name: String) -> Data? {
        try? Data(contentsOf: folder.appendingPathComponent(name))
    }
}

@MainActor
@Suite(.serialized)
struct InkFixtureTests {

    @Test func theFixtureIsLoaded() {
        let files = InkFixture.cases.map(\.file)
        #expect(files.count >= 23)
        // Those that depend on the library
        for file in ["trailing-stream.ink.png", "preset-dictionary.ink.png", "byte-order-mark.ink.png"] {
            #expect(files.contains(file))
        }
    }

    @Test func everyFileIsWhatTheFixtureSays() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }

        for (index, item) in InkFixture.cases.enumerated() {
            let expected: DrawingMessage.Kind = switch item.expect {
            case "drawing": .drawing
            case "newer": .newer
            default: .plain
            }
            let token = "\(index)"
            try await page.open(token, bytes: try #require(InkFixture.data(item.file)))
            #expect(await page.next() == [.opened(token: token, kind: expected)], "\(item.file)")

            // With one more stroke, it's saved with all it had
            guard let strokes = item.strokes else { continue }
            try await page.host.stroke()
            try await page.host.run("bridge.requestSave({token:'\(token)',reason:'done'})")
            guard case .saved(_, let bytes) = await page.next(2).last else {
                Issue.record("\(item.file) wasn't saved")
                continue
            }
            #expect(try InkInFile.read(DrawingFile.decode(bytes)).strokes.count == strokes + 1, "\(item.file)")
        }
    }
}
