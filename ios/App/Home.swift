import SwiftUI

/// What the list of received things is called. Several computers can drop to one iPhone, so it never has the name of one.
let droppedToYou = "Dropped to you"
let droppedEmpty = "What you drop on this iPhone from your computers appears here."

enum Route: Hashable {
    case settings, inbox, all, favorites, category(String)
}

/// The first page: what came last, what was sent to this phone, and the collections.
struct HomePage<SendMenu: View>: View {
    @ObservedObject var model: ShelfModel
    var open: (Route) -> Void
    var scan: () -> Void
    var show: (Clip) -> Void
    var showReceived: (Received) -> Void
    var newCollection: () -> Void
    var syncSettings: (String) -> Void
    @ViewBuilder var sendMenu: () -> SendMenu

    @Environment(\.dynamicTypeSize) private var typeSize
    @ScaledMetric(relativeTo: .subheadline) private var scale: CGFloat = 1
    @State private var asked = Set<String>()

    private let margin: CGFloat = 20
    /// Cards grow with the text up to here.
    private var grown: CGFloat { min(scale, 1.5) }
    private var hasLibrary: Bool { model.pairing != nil || model.hasLocalLibrary }
    private var received: Int { model.inbox.pending.count + model.inbox.received.count }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 30) {
                if model.pairing == nil { JoinCard(model: model, scan: scan).padding(.horizontal, margin) }
                if hasLibrary {
                    recent
                    if model.pairing != nil { inbox }
                    collections
                }
            }
            .padding(.top, 8)
            .padding(.bottom, 24)
        }
        .defaultScrollAnchor(model.demo?.contains("-end") == true ? .bottom : nil)
        .background(Theme.page.ignoresSafeArea())
        .refreshable { model.syncNow() }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            VStack(spacing: 10) {
                if let progress = model.progress { ProgressCard(progress: progress) }
                if model.pairing != nil { quickSend }
            }
            .padding(.horizontal, margin)
            .padding(.bottom, 8)
        }
        .navigationTitle("Slipstream")
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                ConnectionButton(model: model)
                Button { open(.settings) } label: { RoundToolbarIcon(symbol: "gearshape") }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Settings")
            }
        }
    }

    // MARK: - Recent

    private var recent: some View {
        let clips = model.home.recent
        return VStack(alignment: .leading, spacing: 13) {
            SectionTitle("Recent") { open(.all) }
                .padding(.horizontal, margin)
            if clips.isEmpty {
                QuietNote(symbol: "square.on.square",
                          text: "What you copy or add on your devices appears here.")
                    .padding(.horizontal, margin)
            } else {
                ScrollView(.horizontal, showsIndicators: false) {
                    LazyHStack(spacing: 10) {
                        ForEach(clips) { clip in
                            Button { show(clip) } label: { ClipCard(clip, in: model, size: .story) }
                                .buttonStyle(CardButtonStyle())
                                .frame(width: 150 * grown)
                        }
                    }
                    .scrollTargetLayout()
                }
                .defaultScrollAnchor(model.demo == "--screenshot-home-recent" ? .center : model.demo == "--screenshot-home-recent-2" ? .trailing : nil)
                .contentMargins(.horizontal, margin, for: .scrollContent)
                .scrollTargetBehavior(.viewAligned)
                // Two and a half cards fit, so that the row shows that it goes on.
                .frame(height: 186 * grown)
            }
        }
    }

    // MARK: - Sent to this phone

    private var inbox: some View {
        VStack(alignment: .leading, spacing: 13) {
            SectionTitle(droppedToYou) { open(.inbox) }
                .padding(.horizontal, margin)
            if received == 0 {
                QuietNote(symbol: "tray.and.arrow.down", text: droppedEmpty)
                    .padding(.horizontal, margin)
            } else {
                ScrollView(.horizontal, showsIndicators: false) {
                    LazyHStack(spacing: 10) {
                        ForEach(model.inbox.pending) { item in
                            PendingCard(item: item, asked: asked.contains(item.id) || model.inbox.approved.contains(item.id), small: true) {
                                asked.insert(item.id)
                                model.approve(item)
                            }
                            .frame(width: 108 * grown)
                        }
                        ForEach(model.inbox.received) { entry in
                            Button { showReceived(entry) } label: { ClipCard(entry, in: model, size: .small) }
                                .buttonStyle(CardButtonStyle())
                                .frame(width: 108 * grown)
                        }
                    }
                    .scrollTargetLayout()
                }
                .contentMargins(.horizontal, margin, for: .scrollContent)
                .scrollTargetBehavior(.viewAligned)
                .frame(height: 108 * grown)
            }
        }
    }

    // MARK: - Collections

    private var collections: some View {
        let home = model.home
        let columns = [GridItem(.adaptive(minimum: typeSize.isAccessibilitySize ? 280 : 138 * grown), spacing: 10)]
        return VStack(alignment: .leading, spacing: 13) {
            SectionTitle("Collections")
            LazyVGrid(columns: columns, spacing: 10) {
                place(.all, name: "All", symbol: "square.grid.2x2.fill", tint: Theme.ink2, count: home.counts.all)
                    .contextMenu {
                        if model.hasLocalLibrary { syncButton(LibraryState.allUID) }
                    }
                place(.favorites, name: "Favorites", symbol: "star.fill", tint: Theme.star, count: home.counts.favorites)
                ForEach(model.shelf.ordered) { category in
                    place(.category(category.id), name: category.name,
                          symbol: category.isExcludedFromAll ? "mic.fill" : "folder.fill",
                          tint: collectionDisplayColor(category.color) ?? Theme.ink2,
                          count: home.counts.byCategory[category.id] ?? 0,
                          lock: !category.isLocked ? nil : model.opened == nil ? PlaceTile.Lock.closed : PlaceTile.Lock.open)
                        .contextMenu {
                            if category.isLocked && model.opened != nil {
                                Button { model.lockNow() } label: { Label("Lock now", systemImage: "lock") }
                            }
                            if model.hasLocalLibrary { syncButton(category.id) }
                        }
                }
                Button(action: newCollection) {
                    PlaceTile(name: "New Collection", symbol: "plus", isNew: true)
                }
                .buttonStyle(CardButtonStyle())
            }
        }
        .padding(.horizontal, margin)
    }

    private func place(_ route: Route, name: String, symbol: String, tint: Color, count: Int,
                       lock: PlaceTile.Lock? = nil) -> some View {
        Button { open(route) } label: {
            PlaceTile(name: name, symbol: symbol, tint: tint, count: count, lock: lock)
        }
        .buttonStyle(CardButtonStyle())
        .contentShape(.contextMenuPreview, .rect(cornerRadius: Theme.cardRadius, style: .continuous))
    }

    private func syncButton(_ id: String) -> some View {
        Button { syncSettings(id) } label: { Label("Sync & Backup", systemImage: "arrow.triangle.2.circlepath") }
    }

    private var quickSend: some View {
        Menu(content: sendMenu) {
            Label("Quick Send", systemImage: "paperplane.fill")
                .font(.headline)
                .imageScale(.medium)
                .foregroundStyle(Theme.ink)
                .padding(.horizontal, 24)
                .frame(minHeight: 52)
                .background(.regularMaterial, in: Capsule())
                .overlay { Capsule().strokeBorder(Theme.ink.opacity(0.08), lineWidth: 0.5) }
                .shadow(color: .black.opacity(0.14), radius: 18, y: 6)
                .contentShape(Capsule())
        }
        .dynamicTypeSize(...DynamicTypeSize.accessibility2)
    }
}

/// A heading of a page. It leads to the whole of its section when there is more.
struct SectionTitle: View {
    var title: String
    var open: (() -> Void)?

    init(_ title: String, open: (() -> Void)? = nil) {
        self.title = title
        self.open = open
    }

    var body: some View {
        if let open {
            Button(action: open) {
                HStack(alignment: .firstTextBaseline, spacing: 5) {
                    label
                    Image(systemName: "chevron.right")
                        .font(.footnote.weight(.bold))
                        .foregroundStyle(Theme.ink3)
                        .accessibilityHidden(true)
                    Spacer(minLength: 0)
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .accessibilityAddTraits(.isHeader)
        } else {
            label.accessibilityAddTraits(.isHeader)
        }
    }

    private var label: some View {
        Text(title).font(.title2.weight(.bold)).foregroundStyle(Theme.ink).lineLimit(1)
    }
}

/// Says what will be here, without taking the place of it.
struct QuietNote: View {
    var symbol: String
    var text: String

    var body: some View {
        HStack(spacing: 14) {
            Image(systemName: symbol)
                .font(.title3.weight(.light))
                .foregroundStyle(Theme.ink2)
                .accessibilityHidden(true)
            Text(text)
                .font(.subheadline)
                .foregroundStyle(Theme.ink2)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(18)
        .background(Theme.card, in: .rect(cornerRadius: Theme.cardRadius, style: .continuous))
        .accessibilityElement(children: .combine)
    }
}

/// All, Favorites or a collection: its icon, its name and how much is in it.
struct PlaceTile: View {
    enum Lock { case closed, open }

    var name: String
    var symbol: String
    var tint: Color = Theme.ink2
    var count = 0
    var lock: Lock?
    var isNew = false

    @ScaledMetric(relativeTo: .subheadline) private var scale: CGFloat = 1
    private var grown: CGFloat { min(scale, 1.6) }

    var body: some View {
        HStack(spacing: 12) {
            Group {
                if let lock {
                    MetallicFileGlyph(symbol: lock == .open ? "lock.open" : "lock", size: 24 * grown)
                } else {
                    Image(systemName: symbol)
                        .font(.system(size: 18 * grown, weight: .regular))
                        .foregroundStyle(tint)
                }
            }
            .frame(width: 24 * grown)
            VStack(alignment: .leading, spacing: 1) {
                Text(name)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Theme.ink)
                    .lineLimit(isCounted ? 1 : 2)
                if isCounted {
                    Text(amount).font(.caption).foregroundStyle(Theme.ink2).lineLimit(1)
                }
            }
            .multilineTextAlignment(.leading)
            .minimumScaleFactor(isCounted ? 1 : 0.9)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(.leading, 14)
        .padding(.trailing, 8)
        .frame(height: 62 * grown)
        .background(Theme.card, in: .rect(cornerRadius: Theme.cardRadius, style: .continuous))
        .contentShape(.rect(cornerRadius: Theme.cardRadius, style: .continuous))
        .dynamicTypeSize(...DynamicTypeSize.accessibility2)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(spoken)
    }

    /// A locked collection does not say how much is in it.
    private var isCounted: Bool { lock == nil && !isNew }
    private var amount: String { count == 0 ? "Empty" : count == 1 ? "1 item" : "\(count) items" }

    private var spoken: String {
        if isNew { return name }
        if let lock { return "\(name), \(lock == .open ? "Unlocked" : "Locked")" }
        return "\(name), \(amount)"
    }
}

/// Before there is another device: how to get one, and Google for people who back up.
private struct JoinCard: View {
    @ObservedObject var model: ShelfModel
    var scan: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            Image(systemName: "qrcode.viewfinder")
                .font(.system(size: 34, weight: .regular))
                .foregroundStyle(Theme.brand)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 6) {
                Text("Join Your Devices")
                    .font(.title2.weight(.bold))
                    .foregroundStyle(Theme.ink)
                Text("Open Add a device in Slipstream on your computer, then scan the QR code.")
                    .font(.subheadline)
                    .foregroundStyle(Theme.ink2)
                    .fixedSize(horizontal: false, vertical: true)
            }
            VStack(alignment: .leading, spacing: 10) {
                Button(action: scan) {
                    Group {
                        if model.pairingInProgress {
                            HStack(spacing: 10) { ProgressView().tint(Theme.onInk); Text("Connecting…") }
                        } else {
                            Text("Scan the Code")
                        }
                    }
                    .frame(maxWidth: .infinity)
                }
                .buttonStyle(InkButtonStyle())
                .disabled(model.pairingInProgress)
                if model.cloudState.email == nil { google }
            }
        }
        .padding(20)
        .background(Theme.card, in: .rect(cornerRadius: 24, style: .continuous))
        .padding(.top, 4)
    }

    @ViewBuilder
    private var google: some View {
        Button {
            Task { await model.signInToCloud() }
        } label: {
            Group {
                if model.cloudState.signingIn {
                    HStack(spacing: 10) { ProgressView(); Text("Signing in…") }
                } else {
                    Label("Sign in with Google", systemImage: "icloud")
                }
            }
            .frame(maxWidth: .infinity)
        }
        .buttonStyle(QuietButtonStyle())
        .disabled(model.cloudState.signingIn)
        if !model.cloudState.status.isEmpty {
            Text(model.cloudState.status).font(.footnote).foregroundStyle(Theme.warning)
        }
        Text("Gets the collections you back up. Your files are stored in your Google Drive without additional encryption from Slipstream.")
            .font(.footnote)
            .foregroundStyle(Theme.ink2)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.top, 2)
    }
}

/// One transfer, or one batch of them.
struct ProgressCard: View {
    var progress: TransferProgress

    var body: some View {
        VStack(alignment: .leading, spacing: 9) {
            HStack(spacing: 10) {
                Text(progress.title).font(.subheadline.weight(.medium)).lineLimit(1)
                Spacer(minLength: 0)
                if progress.fraction == nil { ProgressView() }
            }
            if let fraction = progress.fraction { ProgressView(value: fraction) }
        }
        .tint(Theme.ink)
        .padding(.horizontal, 18)
        .padding(.vertical, 14)
        .background(.regularMaterial, in: .rect(cornerRadius: Theme.cardRadius, style: .continuous))
        .shadow(color: .black.opacity(0.10), radius: 14, y: 4)
        .id(progress.id)
        .accessibilityElement(children: .combine)
    }
}

/// Everything that was sent to this phone.
struct InboxPage: View {
    @ObservedObject var model: ShelfModel
    var show: (Received) -> Void
    @State private var asked = Set<String>()
    @ScaledMetric(relativeTo: .subheadline) private var scale: CGFloat = 1
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        ScrollView {
            if model.inbox.pending.isEmpty && model.inbox.received.isEmpty {
                ContentUnavailableView("Nothing Yet", systemImage: "tray.and.arrow.down",
                                       description: Text(droppedEmpty))
                    .padding(.top, 70)
            } else {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: typeSize.isAccessibilitySize ? 280 : 155), spacing: 12)], spacing: 12) {
                    ForEach(model.inbox.pending) { item in
                        PendingCard(item: item, asked: asked.contains(item.id) || model.inbox.approved.contains(item.id)) {
                            asked.insert(item.id)
                            model.approve(item)
                        }
                        .frame(height: 168 * min(scale, 1.5))
                    }
                    ForEach(model.inbox.received) { entry in
                        Button { show(entry) } label: { ClipCard(entry, in: model) }
                            .buttonStyle(CardButtonStyle())
                            .frame(height: 168 * min(scale, 1.5))
                    }
                }
                .padding(.horizontal, 20)
                .padding(.vertical, 12)
            }
        }
        .frame(maxWidth: .infinity)
        .background(Theme.page.ignoresSafeArea())
        .refreshable { model.syncNow() }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if let progress = model.progress {
                ProgressCard(progress: progress).padding(.horizontal, 20).padding(.bottom, 8)
            }
        }
        .navigationTitle(droppedToYou)
    }
}
