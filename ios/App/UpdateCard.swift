import SwiftUI

/// What is new, with Perch on top.
struct UpdateCard: View {
    @ObservedObject var updates: Updates
    var still = false
    @Environment(\.openURL) private var openURL
    @State private var words: CGFloat = 420
    @State private var actions: CGFloat = 150

    var body: some View {
        if let newer = updates.newer {
            ScrollView {
                VStack(spacing: 0) {
                    Perch(size: 124, still: still)
                        .padding(.top, 44)
                    Text("Perch \(newer.version) is here")
                        .font(.title2.bold())
                        .multilineTextAlignment(.center)
                        .accessibilityAddTraits(.isHeader)
                        .padding(.top, 24)
                        .padding(.bottom, 26)
                    VStack(alignment: .leading, spacing: 18) {
                        ForEach(Array(newer.notes.enumerated()), id: \.offset) { _, note in
                            VStack(alignment: .leading, spacing: 3) {
                                Text(note.title).font(.callout.weight(.semibold))
                                Text(note.text).font(.subheadline).foregroundStyle(Theme.ink2)
                            }
                            .accessibilityElement(children: .combine)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.bottom, 20)
                }
                .foregroundStyle(Theme.ink)
                .padding(.horizontal, 28)
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { words = $0 }
            }
            .scrollBounceBehavior(.basedOnSize)
            .safeAreaInset(edge: .bottom, spacing: 0) {
                VStack(spacing: 6) {
                    Text("You install it the same way as the first time.")
                        .font(.footnote)
                        .foregroundStyle(Theme.ink2)
                        .multilineTextAlignment(.center)
                        .padding(.bottom, 8)
                    Button {
                        updates.open = false
                        openURL(URL(string: Updates.site + "/latest")!)
                    } label: {
                        Text("Get it").frame(maxWidth: .infinity)
                    }
                    .buttonStyle(InkButtonStyle())
                    Button { updates.open = false } label: {
                        Text("Later")
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(Theme.ink2)
                            .frame(maxWidth: .infinity, minHeight: 44)
                            .contentShape(.rect)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 20)
                .padding(.top, 8)
                .padding(.bottom, 4)
                .background(Theme.page)
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { actions = $0 }
            }
            .presentationDetents([.height(words + actions)])
            .presentationDragIndicator(.visible)
            .presentationCornerRadius(28)
            .presentationBackground(Theme.page)
        }
    }
}

/// The place of updates in the settings.
struct UpdateSection: View {
    @ObservedObject var updates: Updates
    /// It could not look.
    @State private var failed = false

    var body: some View {
        Section("Updates") {
            if let newer = updates.newer {
                Button { updates.show() } label: {
                    HStack {
                        Text("Update to \(newer.version)").fontWeight(.semibold)
                        Spacer()
                        Image(systemName: "chevron.right")
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(.tertiary)
                    }
                }
            } else {
                Button {
                    Task {
                        failed = await !updates.look()
                        if updates.newer != nil { updates.show() }
                    }
                } label: {
                    LabeledContent(updates.upToDate ? "Up to date" : "Perch \(Updates.own)") {
                        Text(updates.looking ? "Looking…" : "Look now").foregroundStyle(.secondary)
                    }
                }
                .disabled(updates.looking)
            }
            Toggle("Look for updates", isOn: $updates.automatic)
        }
        .alert("Couldn't look for updates", isPresented: $failed) {
            Button("OK") {}
        } message: { Text("Try again later.") }
    }
}

/// Looks while the app is on screen and shows the card, by itself once per version when only the home page is there.
struct UpdateHost: ViewModifier {
    @ObservedObject var updates: Updates
    var atHome: Bool
    var demo: String?
    @Environment(\.scenePhase) private var scenePhase

    func body(content: Content) -> some View {
        content
            .task(id: scenePhase) {
                while scenePhase == .active, demo == nil {
                    guard (try? await Task.sleep(for: .seconds(60))) != nil else { return }
                    await updates.lookIfDue()
                }
            }
            .task(id: atHome && scenePhase == .active && demo == nil && updates.isNews) {
                if atHome, scenePhase == .active, demo == nil { await updates.announce() }
            }
            .sheet(isPresented: $updates.open) { UpdateCard(updates: updates, still: demo != nil) }
    }
}
