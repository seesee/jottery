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

    /// The choices on screen, in order.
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
            L.conflictKeepLocal, L.conflictKeepServer, L.conflictKeepBothDrawings, L.conflictKeepBoth,
        ]
        func found() -> [String] {
            Accessibility.elements(in: window).compactMap(\.accessibilityLabel).filter(choices.contains)
        }
        #expect(await waitUntil { found().contains(L.conflictKeepBoth) })
        return found()
    }

    @Test func bothDrawingsAreOfferedBelowTheServersVersion() async throws {
        #expect(try await shown(Self.conflict(offersBothDrawings: true)) == [
            L.conflictKeepLocal, L.conflictKeepServer, L.conflictKeepBothDrawings, L.conflictKeepBoth,
        ])
    }

    @Test func otherConflictsHaveTheThreeChoicesTheyHad() async throws {
        #expect(try await shown(Self.conflict(offersBothDrawings: false)) == [
            L.conflictKeepLocal, L.conflictKeepServer, L.conflictKeepBoth,
        ])
    }

    // MARK: - Room for the choices

    private static var choices: [String] {
        [L.conflictKeepLocal, L.conflictKeepServer, L.conflictKeepBothDrawings, L.conflictKeepBoth]
    }

    private func detail(
        _ size: CGSize, _ textSize: DynamicTypeSize, offersBothDrawings: Bool = true
    ) async throws -> UIWindow {
        Accessibility.turnOn()
        let state = try TestVaults.makeState()
        let conflict = Self.conflict(offersBothDrawings: offersBothDrawings)
        let window = try DrawingPageHost.window(showing: UIHostingController(
            rootView: NavigationStack { ConflictDetailView(conflict: conflict) }
                .dynamicTypeSize(textSize).environment(state)
        ))
        window.frame = CGRect(origin: .zero, size: size)
        window.layoutIfNeeded()
        #expect(await waitUntil { element(L.conflictKeepBoth, in: window) != nil })
        return window
    }

    private func close(_ window: UIWindow) {
        window.isHidden = true
        window.rootViewController = nil
    }

    private func element(_ label: String, in window: UIWindow) -> NSObject? {
        Accessibility.elements(in: window).first { $0.accessibilityLabel == label }
    }

    private func frame(_ label: String, in window: UIWindow) -> CGRect {
        element(label, in: window)?.accessibilityFrame ?? .null
    }

    private func scrollViews(in view: UIView) -> [UIScrollView] {
        ((view as? UIScrollView).map { [$0] } ?? []) + view.subviews.flatMap { scrollViews(in: $0) }
    }

    /// The frames follow once it has been laid out.
    private func scroll(_ view: UIScrollView, to y: CGFloat, in window: UIWindow) {
        view.contentOffset.y = y
        window.layoutIfNeeded()
    }

    /// The scroll view that takes this element along, if any does.
    private func scrollView(of label: String, in window: UIWindow) -> UIScrollView? {
        scrollViews(in: window).first { view in
            let (y, before) = (view.contentOffset.y, frame(label, in: window))
            defer { scroll(view, to: y, in: window) }
            scroll(view, to: y + 10, in: window)
            return abs(frame(label, in: window).minY - before.minY + 10) < 1
        }
    }

    /// Whether all of it can be on screen at once, clear of the bars, if need be by scrolling.
    private func canBeSeen(_ label: String, in window: UIWindow) -> Bool {
        let screen = window.convert(window.bounds, to: nil)
        let bar = navigationBar(in: window).map { $0.convert($0.bounds, to: nil).maxY } ?? 0
        let bottom = screen.maxY - window.safeAreaInsets.bottom
        let clear = CGRect(x: screen.minX, y: bar, width: screen.width, height: bottom - bar).insetBy(dx: 0, dy: -1)
        guard let view = scrollView(of: label, in: window) else { return clear.contains(frame(label, in: window)) }

        let offset = view.contentOffset.y
        defer { scroll(view, to: offset, in: window) }
        let furthest = max(0, view.contentSize.height - view.bounds.height + view.adjustedContentInset.bottom)
        let seen = view.convert(view.bounds, to: nil).intersection(clear).insetBy(dx: 0, dy: -1)
        return (stride(from: 0, to: furthest, by: 5) + [furthest]).contains { y in
            scroll(view, to: y, in: window)
            return seen.contains(frame(label, in: window))
        }
    }

    private func navigationBar(in view: UIView) -> UINavigationBar? {
        view as? UINavigationBar ?? view.subviews.lazy.compactMap { navigationBar(in: $0) }.first
    }

    private func expectEveryChoice(in window: UIWindow, size: CGSize, textSize: DynamicTypeSize) async throws {
        // With no end of room, nothing is squeezed
        let roomy = try await detail(CGSize(width: size.width, height: 5_000), textSize)
        defer { close(roomy) }
        for label in Self.choices {
            #expect(canBeSeen(label, in: window), "\(label) is out of reach")
            #expect(frame(label, in: window).height >= frame(label, in: roomy).height - 1, "\(label) is cut short")
        }
        let frames = Self.choices.map { frame($0, in: window) }
        for (above, below) in zip(frames, frames.dropFirst()) {
            #expect(above.maxY <= below.minY, "one choice is over another")
        }
    }

    /// The small phone, and one of the usual size.
    @Test(arguments: [CGSize(width: 375, height: 667), CGSize(width: 393, height: 852)], [
        DynamicTypeSize.large, .accessibility1, .accessibility3, .accessibility5,
    ])
    func everyChoiceCanBeReached(size: CGSize, textSize: DynamicTypeSize) async throws {
        let window = try await detail(size, textSize)
        defer { close(window) }
        try await expectEveryChoice(in: window, size: size, textSize: textSize)
    }

    /// As it's opened from the list, with the ways out of both screens.
    @Test func theWaysOutCanBeReachedInTheLargestText() async throws {
        Accessibility.turnOn()
        let size = CGSize(width: 375, height: 667)
        let state = try TestVaults.makeState()
        state.pendingConflicts = [Self.conflict(offersBothDrawings: true)]
        let window = try DrawingPageHost.window(showing: UIHostingController(
            rootView: ConflictResolutionView().dynamicTypeSize(.accessibility5).environment(state)
        ))
        defer { close(window) }
        window.frame = CGRect(origin: .zero, size: size)
        #expect(await waitUntil { element(L.versionHistoryDone, in: window) != nil })
        let screen = window.convert(window.bounds, to: nil)
        #expect(screen.contains(frame(L.versionHistoryDone, in: window)))

        let row = try #require(Accessibility.elements(in: window).first { $0.accessibilityLabel?.hasPrefix("One") == true })
        #expect(row.accessibilityActivate())
        #expect(await waitUntil { element(L.conflictKeepBoth, in: window) != nil && navigationBar(in: window)?.backItem != nil })
        let bar = try #require(navigationBar(in: window))
        #expect(await waitUntil {
            Accessibility.elements(in: bar).contains {
                $0.accessibilityTraits.contains(.button) && screen.contains($0.accessibilityFrame)
            }
        })
        #expect(await waitUntil { abs(frame(L.conflictKeepBoth, in: window).midX - screen.midX) < 1 }, "it has slid in")
        try await expectEveryChoice(in: window, size: size, textSize: .accessibility5)
    }

    /// Where they fit, they stand at the bottom of the screen and don't scroll.
    @Test(arguments: [true, false])
    func choicesThatFitDoNotScroll(offersBothDrawings: Bool) async throws {
        let window = try await detail(CGSize(width: 375, height: 667), .large, offersBothDrawings: offersBothDrawings)
        defer { close(window) }

        #expect(scrollView(of: L.conflictKeepBoth, in: window) == nil)
        let bottom = window.convert(window.bounds, to: nil).maxY - window.safeAreaInsets.bottom
        #expect(abs(bottom - 16 - frame(L.conflictKeepBoth, in: window).maxY) < 1)
    }

    @Test func voiceOverReadsTheDescriptionWithItsButton() async throws {
        let window = try await detail(CGSize(width: 375, height: 667), .large)
        defer { close(window) }

        #expect(element(L.conflictKeepBothDrawings, in: window)?.accessibilityHint == L.conflictKeepBothDrawingsDescription)
        #expect(element(L.conflictKeepBothDrawingsDescription, in: window) == nil, "or it would be read twice")
    }
}
