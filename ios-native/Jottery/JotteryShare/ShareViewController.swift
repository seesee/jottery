import UIKit
import UniformTypeIdentifiers

/// Receives shared content from the system share sheet and stages it in
/// the app-group container. The main app converts staged items into
/// encrypted notes on its next unlocked run (`AppState.importSharedInboxItems`).
final class ShareViewController: UIViewController {

    private let label = UILabel()
    private let closeButton = UIButton(configuration: .borderedProminent())

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .clear

        // Minimal confirmation chrome — the work is quick, so a small
        // translucent card is shown while providers load.
        let card = UIVisualEffectView(effect: UIBlurEffect(style: .systemMaterial))
        card.layer.cornerRadius = 16
        card.clipsToBounds = true
        card.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(card)

        label.text = String(localized: "share.savingToJottery", defaultValue: "Saving to Jottery…")
        label.font = .preferredFont(forTextStyle: .headline)
        label.adjustsFontForContentSizeCategory = true
        label.numberOfLines = 0
        label.textAlignment = .center

        closeButton.configuration?.title = String(localized: "share.close", defaultValue: "Close")
        closeButton.isHidden = true
        closeButton.addAction(UIAction { [weak self] _ in self?.finish() }, for: .touchUpInside)

        let stack = UIStackView(arrangedSubviews: [label, closeButton])
        stack.axis = .vertical
        stack.spacing = 12
        stack.alignment = .center
        stack.translatesAutoresizingMaskIntoConstraints = false
        card.contentView.addSubview(stack)

        NSLayoutConstraint.activate([
            card.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            card.centerYAnchor.constraint(equalTo: view.centerYAnchor),
            card.widthAnchor.constraint(lessThanOrEqualTo: view.widthAnchor, constant: -48),
            stack.topAnchor.constraint(equalTo: card.contentView.topAnchor, constant: 20),
            stack.bottomAnchor.constraint(equalTo: card.contentView.bottomAnchor, constant: -20),
            stack.leadingAnchor.constraint(equalTo: card.contentView.leadingAnchor, constant: 24),
            stack.trailingAnchor.constraint(equalTo: card.contentView.trailingAnchor, constant: -24),
        ])

        Task { await ingestAndComplete() }
    }

    private func finish() {
        extensionContext?.completeRequest(returningItems: nil)
    }

    /// Stage what was shared and say how it went. A failure stays on screen, so
    /// nobody walks away thinking something was saved when it wasn't.
    private func ingestAndComplete() async {
        let staging: SharedInboxStore.Staging
        do {
            staging = try SharedInboxStore.begin()
        } catch {
            show(String(localized: "share.failed", defaultValue: "This couldn't be saved to Jottery."))
            return
        }

        let providers = (extensionContext?.inputItems ?? [])
            .compactMap { $0 as? NSExtensionItem }
            .flatMap { $0.attachments ?? [] }

        switch await SharedItemStager.stage(providers, in: staging) {
        case .nothing:
            finish()
        case .failed:
            show(String(localized: "share.failed", defaultValue: "This couldn't be saved to Jottery."))
        case .partlySaved:
            show(String(localized: "share.partlySaved", defaultValue: "Some of this couldn't be saved. The rest will be added next time you unlock Jottery."))
        case .saved:
            // It's unencrypted until the app next runs, which the user should know.
            label.text = String(localized: "share.saved", defaultValue: "Saved. It stays unencrypted on this device until you next unlock Jottery.")
            try? await Task.sleep(for: .seconds(2))
            finish()
        }
    }

    private func show(_ message: String) {
        label.text = message
        closeButton.isHidden = false
    }
}

// MARK: - The System's Providers

extension NSItemProvider: SharedItemProvider {

    func has(_ type: UTType) -> Bool {
        hasItemConformingToTypeIdentifier(type.identifier)
    }

    func withFile<T: Sendable>(of type: UTType, _ use: @escaping @Sendable (URL?) -> T) async -> T {
        await withCheckedContinuation { continuation in
            _ = loadFileRepresentation(forTypeIdentifier: type.identifier) { url, _ in
                // The temporary file is only valid inside this closure.
                continuation.resume(returning: use(url))
            }
        }
    }

    func url() async -> URL? {
        await withCheckedContinuation { continuation in
            _ = loadObject(ofClass: URL.self) { url, _ in
                continuation.resume(returning: url)
            }
        }
    }

    func text() async -> String? {
        await withCheckedContinuation { continuation in
            _ = loadObject(ofClass: String.self) { string, _ in
                continuation.resume(returning: string)
            }
        }
    }
}
