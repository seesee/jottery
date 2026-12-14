import Testing

@testable import Jottery

/// Tags keep the case they were typed in, and two tags that differ only in case
/// are the same tag, on every client (parity-03).
struct TagCaseTests {

    @Test func aTypedTagKeepsItsCase() {
        #expect(TagList.adding(["Work"], to: []) == ["Work"])
        #expect(TagList.adding(["t:Project Plan"], to: ["home"]) == ["home", "t:Project Plan"])
    }

    @Test func aTagDifferingOnlyInCaseIsAlreadyThere() {
        #expect(TagList.adding(["work"], to: ["Work"]) == ["Work"])
        #expect(TagList.adding(["WORK"], to: ["work"]) == ["work"])
        #expect(TagList.adding(["Café"], to: ["CAFÉ"]) == ["CAFÉ"])
    }

    /// Bulk add takes several at once; the first spelling of a repeated one wins.
    @Test func bulkAddingSkipsRepeatsInAnyCase() {
        #expect(TagList.adding(["Work", "work", "Home"], to: ["home"]) == ["home", "Work"])
    }

    @Test func blankTagsAreNotAdded() {
        #expect(TagList.adding(["", "  "], to: ["a"]) == ["a"])
    }

    @Test func containsIgnoresCase() {
        #expect(TagList.contains(["Work"], "work"))
        #expect(!TagList.contains(["Work"], "works"))
    }
}
