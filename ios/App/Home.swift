import SwiftUI

/// What the list of received things is called. Several computers can drop to one iPhone, so it never has the name of one.
let droppedToYou = "Dropped to you"
let droppedEmpty = "What you drop on this iPhone from your computers appears here."

enum Route: Hashable {
    case settings, inbox, collections, all, favorites, category(String)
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

    @ScaledMetric(relativeTo: .subheadline) private var scale: CGFloat = 1
    @State private var asked = Set<String>()

    private let margin = Theme.pageMargin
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
                            .frame(width: 124 * grown)
                        }
                        ForEach(model.inbox.received) { entry in
                            Button { showReceived(entry) } label: { ClipCard(entry, in: model, size: .small) }
                                .buttonStyle(CardButtonStyle())
                                .frame(width: 124 * grown)
                        }
                    }
                    .scrollTargetLayout()
                }
                .contentMargins(.horizontal, margin, for: .scrollContent)
                .scrollTargetBehavior(.viewAligned)
                .frame(height: 124 * grown)
            }
        }
    }

    // MARK: - Collections

    private var collections: some View {
        let places = model.places
        return VStack(alignment: .leading, spacing: 13) {
            HStack(spacing: 0) {
                SectionTitle("Collections")
                Spacer(minLength: 8)
                NewCollectionButton(action: newCollection)
            }
            // The button is higher than a title, which would push the list away.
            .padding(.vertical, -8)
            PlaceList(model: model, places: Array(places.prefix(Place.homeLimit)), open: open, newCollection: newCollection,
                      syncSettings: syncSettings)
            if places.count > Place.homeLimit { viewMore.padding(.top, -9) }
        }
        .padding(.horizontal, margin)
    }

    private var viewMore: some View {
        Button { open(.collections) } label: {
            HStack(alignment: .firstTextBaseline, spacing: 5) {
                Text("View More").font(.subheadline.weight(.semibold)).foregroundStyle(Theme.ink)
                Image(systemName: "chevron.right").font(.caption2.weight(.bold)).foregroundStyle(Theme.ink3)
            }
            .frame(minHeight: 44)
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("View more collections")
    }

    private var quickSend: some View {
        Menu(content: sendMenu) {
            Label("Drop", systemImage: "paperplane.fill")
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

extension View {
    /// For a page opened from another one: its title stands in the bar, right of the way back. The bar stays the one of the
    /// system, so the swipe back and the spoken heading stay too.
    func titleBesideBack(_ title: String) -> some View {
        navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            // Without it the name of the page before would stand between the arrow and the title.
            .toolbarRole(.editor)
            .toolbar {
                // The system centres its own title. This one takes the whole width between the arrow and the buttons.
                ToolbarItem(placement: .principal) {
                    Text(title)
                        .font(.title3.weight(.bold))
                        .foregroundStyle(Theme.ink)
                        .lineLimit(1)
                        .dynamicTypeSize(...DynamicTypeSize.accessibility1)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .accessibilityAddTraits(.isHeader)
                }
            }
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
                .padding(.horizontal, Theme.pageMargin)
                .padding(.vertical, 12)
            }
        }
        .frame(maxWidth: .infinity)
        .background(Theme.page.ignoresSafeArea())
        .refreshable { model.syncNow() }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if let progress = model.progress {
                ProgressCard(progress: progress).padding(.horizontal, Theme.pageMargin).padding(.bottom, 8)
            }
        }
        .titleBesideBack(droppedToYou)
    }
}
