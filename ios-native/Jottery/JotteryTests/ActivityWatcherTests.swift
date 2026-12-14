import SwiftUI
import Testing
import UIKit

@testable import Jottery

/// Auto-lock counts from the last thing the user did. Any touch is something
/// (parity-06): reading and scrolling used not to count, so a one-minute
/// timeout locked the app while it was in use.
@MainActor
@Suite(.serialized)
struct ActivityWatcherTests {

    private final class Count {
        var value = 0
    }

    /// A key manager whose last activity was long enough ago to lock.
    private func overdueManager() -> KeyManager {
        let manager = KeyManager()
        manager.unlockWithKeyData(Data(repeating: 1, count: 32))
        manager.autoLockTimeout = 60
        manager.recordActivity(at: .now - .seconds(61))
        return manager
    }

    private func host(_ view: some View) throws -> UIWindow {
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: view)
        window.makeKeyAndVisible()
        window.layoutIfNeeded()
        return window
    }

    private func recognizer(on window: UIWindow) -> ActivityRecognizer? {
        window.gestureRecognizers?.lazy.compactMap { $0 as? ActivityRecognizer }.first
    }

    @Test func aTouchPutsOffTheLock() throws {
        let manager = overdueManager()
        defer { manager.lock() }
        let window = try host(Text("note").background { ActivityWatcher { manager.recordActivity() } })
        defer { window.isHidden = true }
        let recognizer = try #require(recognizer(on: window))

        recognizer.touchesBegan([], with: UIEvent())
        manager.checkAutoLock()

        #expect(manager.isUnlocked)
    }

    @Test func withoutATouchTheLockStillComes() throws {
        let manager = overdueManager()
        let window = try host(Text("note").background { ActivityWatcher { manager.recordActivity() } })
        defer { window.isHidden = true }
        _ = try #require(recognizer(on: window))

        manager.checkAutoLock()

        #expect(!manager.isUnlocked)
    }

    @Test func everyKindOfInputCounts() {
        let count = Count()
        let recognizer = ActivityRecognizer { count.value += 1 }

        recognizer.touchesBegan([], with: UIEvent())
        #expect(count.value == 1)
        recognizer.touchesMoved([], with: UIEvent())
        #expect(count.value == 2, "a long drag")
        recognizer.pressesBegan([], with: UIPressesEvent())
        #expect(count.value == 3, "a hardware key")
        _ = recognizer.shouldReceive(UIEvent())
        #expect(count.value == 4, "a pointer's scroll never becomes a touch")
    }

    @Test func typingIntoAFieldCounts() throws {
        let count = Count()
        let window = try host(Text("note").background { ActivityWatcher { count.value += 1 } })
        defer { window.isHidden = true }
        _ = try #require(recognizer(on: window))

        NotificationCenter.default.post(name: UITextField.textDidChangeNotification, object: UITextField())
        #expect(count.value == 1)
        NotificationCenter.default.post(name: UITextView.textDidChangeNotification, object: UITextView())
        #expect(count.value == 2)
    }

    /// It watches. Anything it held back or cancelled would be a touch the app lost.
    @Test func itTakesNothingFromWhatWasTouched() {
        let recognizer = ActivityRecognizer {}
        let tap = UITapGestureRecognizer()

        #expect(!recognizer.cancelsTouchesInView)
        #expect(!recognizer.delaysTouchesBegan)
        #expect(!recognizer.delaysTouchesEnded)
        #expect(!recognizer.canPrevent(tap))
        #expect(!recognizer.canBePrevented(by: tap))
        #expect(recognizer.gestureRecognizer(recognizer, shouldRecognizeSimultaneouslyWith: tap))
    }

    @Test func itLeavesWithItsView() throws {
        let window = try host(Text("note").background { ActivityWatcher {} })
        defer { window.isHidden = true }
        #expect(recognizer(on: window) != nil)

        window.rootViewController = UIViewController()
        window.layoutIfNeeded()

        #expect(recognizer(on: window) == nil)
    }

    @Test func theAppWatchesItsMainView() throws {
        let state = try TestVaults.makeState()
        let window = try host(MainView().environment(state))
        defer { window.isHidden = true }

        #expect(recognizer(on: window) != nil)
    }
}
