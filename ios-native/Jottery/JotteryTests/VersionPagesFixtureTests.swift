import Foundation
import Testing

@testable import Jottery

/// docs/drawing-version-fixture.json, which web runs too: both clients have to mark the
/// same pages of a version as changed.
enum DrawingVersionFixture {
    struct File: Decodable {
        let cases: [Case]
    }

    struct Case: Decodable, Sendable, CustomTestStringConvertible {
        let name: String
        let text: String
        let before: String?
        let pages: [String]
        let changed: [Int]
        let removed: Int
        var testDescription: String { name }
    }

    static let file: File? = {
        // Up from this file to the repository root, which the simulator can read.
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let url = root.appendingPathComponent("docs/drawing-version-fixture.json")
        return (try? Data(contentsOf: url)).flatMap { try? JSONDecoder().decode(File.self, from: $0) }
    }()
}

struct VersionPagesFixtureTests {

    private static let plan = "3f2b8c14-9a6d-4e71-8b0f-2c5d7a1e9b43"
    private static let sketch = "a81d4e2f-5c37-4b9a-9f64-0e8b2d6c1a75"

    /// Guards the test below, which would pass with no cases.
    @Test func theFixtureIsLoaded() throws {
        #expect(try #require(DrawingVersionFixture.file).cases.count >= 17)
    }

    @Test(arguments: DrawingVersionFixture.file?.cases ?? [])
    func thePagesAreWhatTheFixtureSays(_ fixture: DrawingVersionFixture.Case) {
        let version = VersionPages(text: fixture.text, before: fixture.before)
        #expect(version.pages.map(\.attachmentId) == fixture.pages)
        #expect(version.pages.indices.filter { version.pages[$0].isChanged } == fixture.changed)
        #expect(version.changedCount == fixture.changed.count)
        #expect(version.removedCount == fixture.removed)
    }

    @Test func eachPageHasItsLabel() {
        let version = VersionPages(text: "![Floor \\[1\\]](attachment:\(Self.plan))", before: nil)
        #expect(version.pages.map(\.label) == ["Floor [1]"])
    }

    // MARK: - The pictures of a Markdown version, as the web's tests have them

    @Test func picturesAndDrawingsAreGivenInOrder() {
        let text = "![photo.jpg](attachment:\(Self.sketch))\n\nand ![drawing](attachment:\(Self.plan))"
        #expect(VersionPages.picturedIds(inMarkdown: text) == [Self.sketch, Self.plan])
    }

    @Test func aPlainLinkIsNoPicture() {
        #expect(VersionPages.picturedIds(inMarkdown: "[x](attachment:\(Self.plan))") == [])
    }

    @Test func aRepeatedIdIsGivenOnceWhateverItsCase() {
        let text = "![a](attachment:\(Self.plan)) ![b](attachment:\(Self.plan.uppercased()))"
        #expect(VersionPages.picturedIds(inMarkdown: text) == [Self.plan])
    }

    @Test func codeDrawsNothing() {
        let text = "```\n![a](attachment:\(Self.plan))\n```\n\n`![b](attachment:\(Self.sketch))`"
        #expect(VersionPages.picturedIds(inMarkdown: text) == [])
    }

    @Test func picturesInListsTablesAndLinksAreFound() {
        let third = "6e9c1b07-2d48-4f35-a7c2-91b4e0d8f356"
        let text = """
        - ![a](attachment:\(Self.plan))

        | h |
        |---|
        | ![b](attachment:\(Self.sketch)) |

        [![c](attachment:\(third))](https://example.org)
        """
        #expect(VersionPages.picturedIds(inMarkdown: text) == [Self.plan, Self.sketch, third])
    }

    @Test func anIdWithoutHyphensIsReadAsThePreviewDoes() {
        let bare = Self.plan.replacingOccurrences(of: "-", with: "")
        #expect(VersionPages.picturedIds(inMarkdown: "![a](attachment:\(bare).png)") == [Self.plan])
        #expect(VersionPages.picturedIds(inMarkdown: "![a](attachment:\(bare))") == [Self.plan])
    }

    @Test func aFilenameAndAPictureFromElsewhereNameNoId() {
        let text = "![a](attachment:photo.jpg) ![b](https://example.org/b.png)"
        #expect(VersionPages.picturedIds(inMarkdown: text) == [])
    }

    /// As shared text can have them: no name, or a Windows line ending.
    @Test func aPictureNeedsNoName() {
        let text = "text\r\n\r\n![](attachment:\(Self.plan))\r\n![](attachment:\(Self.sketch))"
        #expect(VersionPages.picturedIds(inMarkdown: text) == [Self.plan, Self.sketch])
    }
}
