import SwiftUI
import UIKit
import UIKit.UIGestureRecognizerSubclass

// MARK: - Activity for Auto-Lock

/// Sees every touch, key press and pointer scroll in a window and takes none of
/// them. Auto-lock counts from the last thing the user did, and reading a note,
/// scrolling the list or working through Settings is using the app (parity-06):
/// before this, only opening a note or editing one counted, so a short timeout
/// locked the app under the user's finger.
final class ActivityRecognizer: UIGestureRecognizer, UIGestureRecognizerDelegate {
    private let onActivity: () -> Void

    init(onActivity: @escaping () -> Void) {
        self.onActivity = onActivity
        super.init(target: nil, action: nil)
        // It only watches: every touch still reaches what was touched, at once.
        cancelsTouchesInView = false
        delaysTouchesBegan = false
        delaysTouchesEnded = false
        requiresExclusiveTouchType = false
        delegate = self
    }

    /// Asked for every event the window gets, a pointer's scroll and hover too.
    override func shouldReceive(_ event: UIEvent) -> Bool {
        onActivity()
        return super.shouldReceive(event)
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        onActivity()
    }

    /// One long drag is still someone there.
    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent) {
        onActivity()
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent) {
        state = .failed
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent) {
        state = .failed
    }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent) {
        onActivity()
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent) {
        state = .failed
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent) {
        state = .failed
    }

    // It never recognises anything, and must not hold up anything that does.
    override func canPrevent(_ preventedGestureRecognizer: UIGestureRecognizer) -> Bool { false }
    override func canBePrevented(by preventingGestureRecognizer: UIGestureRecognizer) -> Bool { false }

    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer,
        shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
    ) -> Bool {
        true
    }
}

/// Puts an `ActivityRecognizer` on whatever window this is shown in. Sheets and
/// alerts are in the same window, so one of these at the root covers them. The
/// on-screen keyboard is not, so typing into any text field counts by its
/// change notification.
struct ActivityWatcher: UIViewRepresentable {
    let onActivity: () -> Void

    func makeUIView(context: Context) -> WatcherView {
        WatcherView(onActivity: onActivity)
    }

    func updateUIView(_ view: WatcherView, context: Context) {}

    final class WatcherView: UIView {
        private let onActivity: () -> Void
        private let recognizer: ActivityRecognizer

        init(onActivity: @escaping () -> Void) {
            self.onActivity = onActivity
            recognizer = ActivityRecognizer(onActivity: onActivity)
            super.init(frame: .zero)
            isUserInteractionEnabled = false
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { nil }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            recognizer.view?.removeGestureRecognizer(recognizer)
            stopObserving()
            guard let window else { return }
            window.addGestureRecognizer(recognizer)
            for name in [UITextField.textDidChangeNotification, UITextView.textDidChangeNotification] {
                NotificationCenter.default.addObserver(self, selector: #selector(textChanged), name: name, object: nil)
            }
        }

        @objc private func textChanged() {
            onActivity()
        }

        private func stopObserving() {
            NotificationCenter.default.removeObserver(self)
        }
    }
}
