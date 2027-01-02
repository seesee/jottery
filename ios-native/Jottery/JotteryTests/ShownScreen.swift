import SwiftUI
import Testing
import UIKit

@testable import Jottery

/// Whichever dialogue about the account is open, as in its sheet.
struct OpenDialogue: View {
    @Environment(AppState.self) private var appState
    @State private var last = AccountDialogue.move

    var body: some View {
        AccountDialogueView(dialogue: appState.account.dialogue ?? last, account: appState.account)
    }
}

/// A screen of the app in a window of its own, as somebody with VoiceOver has it: what it says, and what can be pressed.
@MainActor
final class ShownScreen {
    private let window: UIWindow

    /// SwiftUI only says what is on the screen once something asks for it, as VoiceOver or a UI test does.
    private static let listens: Void = {
        guard let library = dlopen("/usr/lib/libAccessibility.dylib", RTLD_LAZY), let found = dlsym(library, "_AXSSetAutomationEnabled") else { return }
        unsafeBitCast(found, to: (@convention(c) (Int32) -> Void).self)(1)
    }()

    init(_ view: some View, app: AppState, size: CGSize = CGSize(width: 440, height: 4_000)) throws {
        Self.listens
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        window = UIWindow(windowScene: scene)
        window.frame = CGRect(origin: .zero, size: size)
        window.rootViewController = UIHostingController(rootView: view.environment(app))
        window.isHidden = false
        window.layoutIfNeeded()
    }

    func close() {
        window.isHidden = true
        window.rootViewController = nil
    }

    private var elements: [NSObject] {
        window.layoutIfNeeded()
        var found: [NSObject] = []
        var seen: Set<ObjectIdentifier> = []
        func visit(_ object: NSObject) {
            guard seen.insert(ObjectIdentifier(object)).inserted else { return }
            if object.isAccessibilityElement { found.append(object) }
            let inside = object.accessibilityElements?.compactMap { $0 as? NSObject } ?? []
            (inside + ((object as? UIView)?.subviews ?? [])).forEach(visit)
        }
        visit(window)
        return found
    }

    /// Every label, in the order of the screen.
    var texts: [String] { elements.compactMap { $0.accessibilityLabel?.nonEmpty } }

    /// The labels of what can be pressed now.
    var buttons: [String] {
        elements.filter { $0.accessibilityTraits.contains(.button) && !$0.accessibilityTraits.contains(.notEnabled) }
            .compactMap { $0.accessibilityLabel?.nonEmpty }
    }

    /// Every label with this in it.
    func says(_ text: AccountText) -> Bool { texts.contains { $0.contains(L.account(text)) } }

    /// Wait for it to say so, which takes a few rounds of the run loop, and says what it shows instead if it doesn't.
    func shows(
        _ what: Comment, sourceLocation: SourceLocation = #_sourceLocation, _ condition: (ShownScreen) -> Bool
    ) async {
        for _ in 1...500 {
            if condition(self) { return }
            try? await Task.sleep(for: .milliseconds(20))
        }
        Issue.record("not shown: \(what). The screen has \(texts), and the buttons \(buttons)", sourceLocation: sourceLocation)
    }

    func shows(_ texts: AccountText..., sourceLocation: SourceLocation = #_sourceLocation) async {
        await shows("\(texts)", sourceLocation: sourceLocation) { screen in texts.allSatisfy(screen.says) }
    }

    /// Press it as soon as it can be.
    func presses(_ label: AccountText, sourceLocation: SourceLocation = #_sourceLocation) async throws {
        await shows("the button \(label)", sourceLocation: sourceLocation) { $0.buttons.contains(L.account(label)) }
        try press(L.account(label), sourceLocation: sourceLocation)
    }

    /// Type into the first password field.
    func type(_ text: String, sourceLocation: SourceLocation = #_sourceLocation) throws {
        func fields(_ view: UIView) -> [UITextField] { ((view as? UITextField).map { [$0] } ?? []) + view.subviews.flatMap(fields) }
        let field = try #require(fields(window).first { $0.isSecureTextEntry }, "no field in \(texts)", sourceLocation: sourceLocation)
        field.text = text
        field.sendActions(for: .editingChanged)
    }

    /// Answer the question that is over the screen. Its buttons can't be activated: they wait for a touch.
    func answers(_ label: String, sourceLocation: SourceLocation = #_sourceLocation) async throws {
        func question() -> UIAlertController? {
            var top = window.rootViewController
            while let next = top?.presentedViewController { top = next }
            return top as? UIAlertController
        }
        await shows("the question with \(label)", sourceLocation: sourceLocation) { _ in
            question().map { $0.actions.contains { $0.title == label } && !$0.isBeingPresented } ?? false
        }
        let asked = try #require(question(), sourceLocation: sourceLocation)
        let action = try #require(asked.actions.first { $0.title == label }, sourceLocation: sourceLocation)
        let handler = (action.value(forKey: "handler") as AnyObject?).map {
            unsafeBitCast($0, to: (@convention(block) (UIAlertAction) -> Void).self)
        }
        handler?(action)
        await withCheckedContinuation { done in asked.dismiss(animated: false) { done.resume() } }
    }

    /// Press the one that says so.
    func press(_ label: String, sourceLocation: SourceLocation = #_sourceLocation) throws {
        let button = try #require(
            elements.first { $0.accessibilityTraits.contains(.button) && $0.accessibilityLabel == label }, "no \(label) in \(texts)",
            sourceLocation: sourceLocation
        )
        _ = button.accessibilityActivate()
    }
}
