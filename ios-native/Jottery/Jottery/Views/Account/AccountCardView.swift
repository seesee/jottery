import SwiftUI

/// Something about the synced account that the person has to know or decide: at the top of the note list, and in Settings.
struct AccountCardView: View {
    @Environment(AppState.self) private var appState
    let card: AccountCard

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label {
                Text(card.title.shown)
                    .font(.headline)
            } icon: {
                Image(systemName: symbol)
                    .foregroundStyle(colour)
            }
            .accessibilityAddTraits(.isHeader)

            ForEach(Array(card.body.enumerated()), id: \.offset) { _, words in
                Text(words.shown)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            }

            if !card.buttons.isEmpty {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 12) { buttons(isWide: false) }
                    VStack(spacing: 8) { buttons(isWide: true) }
                }
                .padding(.top, 4)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.vertical, 6)
        .accessibilityElement(children: .contain)
    }

    private func buttons(isWide: Bool) -> some View {
        ForEach(card.buttons, id: \.self) { button in
            let isMain = button == card.buttons.last
            Button {
                appState.account.act(button.deed)
            } label: {
                Text(L.account(button.label))
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: isWide ? .infinity : nil)
            }
            .accountButton(isMain: isMain)
        }
    }

    private var symbol: String {
        switch card.tone {
        case .info: "info.circle.fill"
        case .warning: "exclamationmark.triangle.fill"
        case .good: "checkmark.circle.fill"
        }
    }

    private var colour: Color {
        switch card.tone {
        case .info: .accentColor
        case .warning: .orange
        case .good: .green
        }
    }
}

/// The one that matters most, above the notes. It's read out as it comes.
struct AccountCardRow: View {
    @Environment(AppState.self) private var appState

    var body: some View {
        if let card = appState.account.topCard {
            Section {
                AccountCardView(card: card)
            }
            .selectionDisabled()
            .onChange(of: card.title, initial: true) { _, title in
                AccessibilityNotification.Announcement(title.shown).post()
            }
        }
    }
}

extension View {
    /// Bordered, so that in a row of a list only the button itself is pressed.
    func accountButton(isMain: Bool) -> some View { modifier(AccountButtonLook(isMain: isMain)) }
}

private struct AccountButtonLook: ViewModifier {
    @Environment(\.dynamicTypeSize) private var size
    let isMain: Bool

    func body(content: Content) -> some View {
        // Round ends cut into a label of several lines
        let shape = size.isAccessibilitySize ? ButtonBorderShape.roundedRectangle(radius: 20) : .automatic
        if isMain {
            content.buttonStyle(.borderedProminent).buttonBorderShape(shape)
        } else {
            content.buttonStyle(.bordered).buttonBorderShape(shape)
        }
    }
}
