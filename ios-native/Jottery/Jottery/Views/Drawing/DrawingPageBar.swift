import SwiftUI

/// Over the canvas of a Drawing note: which page it is, the ways to the others, and Done.
struct DrawingPageBar: View {
    let session: DrawingSession
    let pages: DrawingPages

    private var place: String { L.drawingPageOf(pages.current + 1, pages.pages.count) }

    var body: some View {
        HStack(spacing: 4) {
            step(.previous, L.drawingPreviousPage, "chevron.left")
            Text(place)
                .font(.subheadline.monospacedDigit())
                .lineLimit(1)
                .minimumScaleFactor(0.6)
                .accessibilityAddTraits(.updatesFrequently)
            step(.next, L.drawingNextPage, "chevron.right")
            step(.add, L.drawingAddPage, "plus")

            Spacer(minLength: 8)

            if session.errorMessage != nil {
                Button(L.inkCancel) { session.cancel() }
                    .frame(minHeight: 44)
                    .padding(.trailing, 12)
            }
            Button {
                Task { await session.done() }
            } label: {
                Text(L.inkPageLabels["done"] ?? "")
                    .fontWeight(.semibold)
                    .frame(minWidth: 44, minHeight: 44)
                    .contentShape(Rectangle())
            }
        }
        .padding(.horizontal, 12)
        // As the page's own toolbar, below it
        .background { Color(uiColor: .drawingBar).ignoresSafeArea(edges: [.top, .horizontal]) }
        .dynamicTypeSize(...DynamicTypeSize.accessibility1)
        .onChange(of: pages.current) { _, _ in
            UIAccessibility.post(notification: .announcement, argument: place)
        }
    }

    private func step(_ step: DrawingSession.Step, _ label: String, _ symbol: String) -> some View {
        Button {
            session.turn(step)
        } label: {
            Image(systemName: symbol)
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .disabled(!session.canTurn(step))
        .accessibilityLabel(label)
    }
}

private extension UIColor {
    /// That of `#toolbar-frame` in draw.css.
    static let drawingBar = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0x1F / 255, green: 0x29 / 255, blue: 0x37 / 255, alpha: 1) : .white
    }
}
