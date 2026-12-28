import SwiftUI
import Testing
import UIKit

@testable import Jottery

/// The choices the conflict screen has, by what VoiceOver finds there.
@MainActor
@Suite(.serialized)
struct ConflictResolutionViewTests {

    static func conflict(offersBothDrawings: Bool, serverUnreadable: Bool = false) -> ConflictInfo {
        let page = DrawingNoteText.pageLine(label: "One", attachmentId: "6f1e0a52-3c1d-4b6e-9a70-0c5d2f7b8e11")
        return ConflictInfo(
            id: "note", localContent: page, localTags: [], localModifiedAt: "2026-01-01T00:00:00Z",
            localAttachments: [], serverContent: page, serverTags: [], serverModifiedAt: "2026-01-02T00:00:00Z",
            serverEncryptedContent: "", serverEncryptedTags: [], serverVersion: 1, serverAttachments: [],
            serverPinned: false, serverSyntaxLanguage: NoteType.drawing, serverWordWrap: nil, serverShowPreview: nil,
            serverContentHash: nil, serverParentHash: nil, serverHashChain: nil,
            offersBothDrawings: offersBothDrawings, serverUnreadable: serverUnreadable
        )
    }

    /// The choices on screen, in order, and the text that explains the new one.
    private func shown(_ conflict: ConflictInfo) async throws -> [String] {
        Accessibility.turnOn()
        let state = try TestVaults.makeState()
        let window = try DrawingPageHost.window(showing: UIHostingController(
            rootView: NavigationStack { ConflictDetailView(conflict: conflict) }.environment(state)
        ))
        defer {
            window.isHidden = true
            window.rootViewController = nil
        }
        let choices = [
            L.conflictKeepLocal, L.conflictKeepServer, L.conflictKeepBothDrawings,
            L.conflictKeepBothDrawingsDescription, L.conflictKeepBoth,
        ]
        func found() -> [String] {
            Accessibility.elements(in: window).compactMap(\.accessibilityLabel).filter(choices.contains)
        }
        #expect(await waitUntil { found().contains(L.conflictKeepBoth) })
        return found()
    }

    @Test func bothDrawingsAreOfferedBelowTheServersVersion() async throws {
        #expect(try await shown(Self.conflict(offersBothDrawings: true)) == [
            L.conflictKeepLocal, L.conflictKeepServer, L.conflictKeepBothDrawings,
            L.conflictKeepBothDrawingsDescription, L.conflictKeepBoth,
        ])
    }

    @Test func otherConflictsHaveTheThreeChoicesTheyHad() async throws {
        #expect(try await shown(Self.conflict(offersBothDrawings: false)) == [
            L.conflictKeepLocal, L.conflictKeepServer, L.conflictKeepBoth,
        ])
    }
}
