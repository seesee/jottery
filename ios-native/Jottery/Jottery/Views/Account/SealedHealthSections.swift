import SwiftUI

/// In Vault Health: what isn't in step with a sealed account, and what can be done about it.
struct SealedHealthSections: View {
    @Environment(AppState.self) private var appState
    let health: SealedHealth
    /// What came of the last button.
    @State private var said: AccountText?
    /// The one that is being fetched.
    @State private var fetching: UnverifiedItem?
    @State private var toReplace: UnverifiedItem?

    var body: some View {
        if let said {
            Section { Text(L.account(said)) }
                .onChange(of: said, initial: true) { _, said in AccessibilityNotification.Announcement(L.account(said)).post() }
        }

        if !health.unverified.isEmpty {
            Section {
                ForEach(health.unverified) { row in
                    VStack(alignment: .leading, spacing: 8) {
                        describe(row, reason: row.reason)
                        if let item = row.item { buttons(for: item, canReplace: row.canReplace) }
                    }
                }
            } header: {
                Text(L.account(.healthUnverifiedTitle))
            } footer: {
                // Today's sync sends what was changed here all the same
                if health.unverified.contains(where: { $0.item != nil }) { Text(L.account(.healthUnverifiedHint)) }
            }
            .confirmationDialog(
                L.account(.healthReplaceTitle),
                isPresented: Binding(get: { toReplace != nil }, set: { if !$0 { toReplace = nil } }),
                titleVisibility: .visible, presenting: toReplace
            ) { item in
                Button(L.account(.healthReplace)) { said = appState.account.replace(item) }
                Button(L.commonCancel, role: .cancel) {}
            } message: { _ in
                Text(L.account(.healthReplaceMessage))
            }
        }

        if !health.held.isEmpty {
            ForEach(Array(health.held.enumerated()), id: \.element.reason) { index, group in
                Section {
                    Text(L.account(group.reason)).font(.subheadline.bold())
                    ForEach(group.rows) { describe($0) }
                } header: {
                    if index == 0 { Text(L.account(.healthHeldTitle)) }
                } footer: {
                    if index == health.held.count - 1 { Text(L.account(.healthHeldHint)) }
                }
            }
        }

        if !health.lost.isEmpty {
            Section {
                ForEach(health.lost, id: \.id) { Text($0.title ?? String($0.id.prefix(8))) }
            } header: {
                Text(L.account(.healthLostTitle))
            } footer: {
                Text(L.account(.healthLostHint))
            }
        }

        if health.more > 0 {
            Section { Text(L.account(.healthMore, health.more)) }
        }
    }

    private func describe(_ row: SealedHealth.Row, reason: AccountText? = nil) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(row.title ?? String(row.id.prefix(8)))
            Text([AccountText(rawValue: "kind.\(row.kind)"), reason].compactMap(\.self).map { L.account($0) }.joined(separator: " · "))
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .accessibilityElement(children: .combine)
    }

    private func buttons(for item: UnverifiedItem, canReplace: Bool) -> some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 10) { buttonRow(for: item, canReplace: canReplace) }
            VStack(alignment: .leading, spacing: 8) { buttonRow(for: item, canReplace: canReplace) }
        }
        .disabled(fetching != nil)
    }

    @ViewBuilder
    private func buttonRow(for item: UnverifiedItem, canReplace: Bool) -> some View {
        Button {
            fetching = item
            said = nil
            Task {
                said = await appState.account.fetchAgain(item)
                fetching = nil
            }
        } label: {
            HStack(spacing: 6) {
                if fetching == item { ProgressView() }
                Text(L.account(.healthFetchAgain))
            }
        }
        .accountButton(isMain: false)
        if canReplace {
            Button(L.account(.healthReplace)) { toReplace = item }
                .accountButton(isMain: false)
        }
    }
}

/// Over an open note whose changes can't go up.
struct UnsentNotice: View {
    @Environment(AppState.self) private var appState

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Label(L.account(.noteUnsent), systemImage: "exclamationmark.triangle")
                .font(.footnote)
                .fixedSize(horizontal: false, vertical: true)
            Button(L.account(.noteSettle)) { appState.account.act(.openHealth) }
                .font(.footnote.bold())
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal)
        .padding(.vertical, 8)
        .background(.orange.opacity(0.15), ignoresSafeAreaEdges: .horizontal)
        // On a small screen nothing would be left of the note at the largest sizes
        .dynamicTypeSize(...DynamicTypeSize.accessibility1)
    }
}
