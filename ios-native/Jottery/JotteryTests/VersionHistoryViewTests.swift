import SwiftUI
import Testing
import UIKit

@testable import Jottery

/// The version browser, by what VoiceOver finds there.
@MainActor
@Suite(.serialized)
struct VersionHistoryViewTests {

    // MARK: - Set up

    @MainActor
    private struct Shown {
        let state: AppState
        let window: UIWindow

        func close() {
            window.isHidden = true
            window.rootViewController = nil
        }

        var labels: [String] {
            Accessibility.elements(in: window).compactMap(\.accessibilityLabel)
        }

        func element(_ label: String) -> NSObject? {
            Accessibility.elements(in: window).first { $0.accessibilityLabel == label }
        }

        /// The entries of the list, the newest first.
        var entries: [NSObject] {
            Accessibility.elements(in: window).filter {
                $0.accessibilityTraits.contains(.button)
                    && $0.accessibilityLabel?.hasPrefix(L.versionHistoryDeviceOnly) == true
            }
        }

        /// Opens an entry, counted from the newest, and waits for its screen.
        func open(_ index: Int = 0) async throws {
            await waitUntil { entries.count > index }
            try #require(entries.count > index)
            #expect(entries[index].accessibilityActivate())
            #expect(await waitUntil { element(L.versionHistoryRestore) != nil }, "it opened")
        }
    }

    private func makeState() throws -> AppState {
        Accessibility.turnOn()
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        return state
    }

    private func show(_ noteId: String, in state: AppState) throws -> Shown {
        let note = try #require(state.displayedNote(id: noteId))
        let window = try DrawingPageHost.window(showing: UIHostingController(
            rootView: VersionHistoryView(note: note).environment(state)
        ))
        return Shown(state: state, window: window)
    }

    /// Give a note this text, and keep that in its history.
    private func keep(_ content: String, in noteId: String, _ state: AppState) throws {
        var note = try #require(try state.storedNote(id: noteId))
        note.content = content
        try state.saveNote(note)
        try state.keepCurrentVersion(ofNote: noteId)
    }

    // MARK: - The text of a version

    /// The owner's report: an entry opened to an empty screen.
    @Test func theFirstEntryTappedShowsItsText() async throws {
        let state = try makeState()
        let id = try #require(try state.createNote(content: "the first text", syntaxLanguage: "plain")).id
        try state.keepCurrentVersion(ofNote: id)
        try keep("the second text", in: id, state)
        let shown = try show(id, in: state)
        defer { shown.close() }

        try await shown.open()

        #expect(await waitUntil { shown.element("the second text") != nil })
    }
}
