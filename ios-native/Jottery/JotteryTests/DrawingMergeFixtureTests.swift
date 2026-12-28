import Foundation
import Testing

@testable import Jottery

/// docs/drawing-merge-fixture.json, which web runs too: a conflict over drawings has to
/// be resolved to the same note whichever client does it.
enum DrawingMergeFixture {
    struct File: Decodable {
        let drawingIds: [Ids]
        let merge: [Merge]
        let attachments: [Attachments]
        let differ: [Differ]
    }

    struct Attached: Decodable, Sendable {
        let drawings: [String]
        let others: [String]
    }

    /// A list of ids, or "all".
    struct DrawingIds: Decodable, Sendable {
        /// Nil for "all".
        let listed: Set<String>?

        var value: DrawingMerge.DrawingIds { listed.map(DrawingMerge.DrawingIds.only) ?? .all }

        init(from decoder: any Decoder) throws {
            let container = try decoder.singleValueContainer()
            if let word = try? container.decode(String.self) {
                guard word == "all" else {
                    throw DecodingError.dataCorruptedError(in: container, debugDescription: "neither a list nor all: \(word)")
                }
                listed = nil
            } else {
                listed = Set(try container.decode([String].self))
            }
        }
    }

    struct Ids: Decodable, Sendable, CustomTestStringConvertible {
        let name: String
        let ancestor: String?
        let attached: Attached
        let expected: [String]
        var testDescription: String { name }
    }

    struct Merge: Decodable, Sendable, CustomTestStringConvertible {
        let name: String
        let ancestor: String?
        let local: String
        let server: String
        let attached: Attached?
        let drawingIds: DrawingIds
        let expected: String
        var testDescription: String { name }
    }

    struct Attachments: Decodable, Sendable, CustomTestStringConvertible {
        let name: String
        let merged: String
        let local: String
        let server: String
        let localIds: [String]
        let serverIds: [String]
        let drawingIds: DrawingIds
        let expected: [String]
        var testDescription: String { name }
    }

    struct Differ: Decodable, Sendable, CustomTestStringConvertible {
        let name: String
        let local: String
        let server: String
        let drawingIds: DrawingIds
        let expected: Bool
        var testDescription: String { name }
    }

    static let file: File? = {
        // Up from this file to the repository root, which the simulator can read.
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let url = root.appendingPathComponent("docs/drawing-merge-fixture.json")
        return (try? Data(contentsOf: url)).flatMap { try? JSONDecoder().decode(File.self, from: $0) }
    }()
}

struct DrawingMergeFixtureTests {

    private func inAnyCase(_ ids: some Sequence<String>) -> Set<String> {
        Set(ids.map { $0.lowercased() })
    }

    /// Guards the tests below, which would pass with no cases.
    @Test func theFixtureIsLoaded() throws {
        let file = try #require(DrawingMergeFixture.file)
        #expect(file.drawingIds.count >= 8)
        #expect(file.merge.count >= 110)
        #expect(file.merge.count { $0.attached != nil } >= 3)
        #expect(file.attachments.count >= 20)
        #expect(file.differ.count >= 14)
    }

    @Test(arguments: DrawingMergeFixture.file?.drawingIds ?? [])
    func theDrawingsAreWhatTheFixtureSays(_ fixture: DrawingMergeFixture.Ids) {
        let ids = DrawingMerge.drawingIds(
            ancestor: fixture.ancestor, drawings: fixture.attached.drawings, others: fixture.attached.others
        )
        #expect(inAnyCase(ids) == inAnyCase(fixture.expected))
    }

    @Test(arguments: (DrawingMergeFixture.file?.merge ?? []).filter { $0.attached != nil })
    func theDrawingsOfAMergeFollowFromItsAttachments(_ fixture: DrawingMergeFixture.Merge) throws {
        let attached = try #require(fixture.attached)
        let ids = DrawingMerge.drawingIds(
            ancestor: fixture.ancestor, drawings: attached.drawings, others: attached.others
        )
        #expect(inAnyCase(ids) == inAnyCase(try #require(fixture.drawingIds.listed)))
    }

    @Test(arguments: DrawingMergeFixture.file?.merge ?? [])
    func theMergedTextIsWhatTheFixtureSays(_ fixture: DrawingMergeFixture.Merge) {
        let merged = DrawingMerge.text(
            local: fixture.local, server: fixture.server, ancestor: fixture.ancestor,
            drawingIds: fixture.drawingIds.value
        )
        // Swift takes two ways of writing a letter for the same text
        #expect(
            merged.unicodeScalars.elementsEqual(fixture.expected.unicodeScalars),
            "gave \(merged.debugDescription), not \(fixture.expected.debugDescription)"
        )
    }

    @Test(arguments: DrawingMergeFixture.file?.attachments ?? [])
    func theAttachmentsKeptAreWhatTheFixtureSays(_ fixture: DrawingMergeFixture.Attachments) {
        let kept = DrawingMerge.attachmentIds(
            merged: fixture.merged, local: fixture.local, server: fixture.server,
            localIds: fixture.localIds, serverIds: fixture.serverIds, drawingIds: fixture.drawingIds.value
        )
        #expect(kept == fixture.expected)
    }

    @Test(arguments: DrawingMergeFixture.file?.differ ?? [])
    func whetherTheDrawingsDifferIsWhatTheFixtureSays(_ fixture: DrawingMergeFixture.Differ) {
        let differ = DrawingMerge.differ(
            local: fixture.local, server: fixture.server, drawingIds: fixture.drawingIds.value
        )
        #expect(differ == fixture.expected)
    }
}
