import SwiftUI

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
    @ScaledMetric(relativeTo: .title3) private var featureScale: CGFloat = 1
    @ScaledMetric(relativeTo: .subheadline) private var tileScale: CGFloat = 1
    @State private var asked = Set<String>()

    private let margin: CGFloat = 20
    private var hasLibrary: Bool { model.pairing != nil || model.hasLocalLibrary }
    private var received: Int { model.inbox.pending.count + model.inbox.received.count }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 30) {
                VStack(alignment: .leading, spacing: 20) {
                    if model.pairing != nil { status }
                    if model.pairing == nil { JoinCard(model: model, scan: scan) }
                }
                .padding(.horizontal, margin)
                if hasLibrary {
                    recent
                    if model.pairing != nil { inbox }
                    collections
                }
            }
            .padding(.top, 2)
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
            ToolbarItem(placement: .topBarTrailing) {
                Button { open(.settings) } label: { Image(systemName: "gearshape").accessibilityLabel("Settings") }
            }
        }
    }

    // MARK: - Header

    private var status: some View {
        Button { open(.settings) } label: {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 7) {
                    Circle()
                        .fill(isOnline ? Theme.online : Theme.ink3)
                        .frame(width: 7, height: 7)
                    Text(statusText).lineLimit(1)
                }
                if model.queued > 0 {
                    Label("Waiting to send", systemImage: "clock").imageScale(.small)
                }
            }
            .font(.subheadline)
            .foregroundStyle(Theme.ink2)
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityHint("Opens your devices in Settings")
    }

    private var onlineDevices: [DeviceMember] {
        guard let own = model.pairing?.deviceID else { return [] }
        return model.devices.wire.filter {
            $0.live && $0.id != own && !model.devices.setAside($0.id, own: own) && model.deviceOnline($0.id)
        }
    }

    private var isOnline: Bool { model.connected || (model.usesGroup && !onlineDevices.isEmpty) }

    private var statusText: String {
        if model.usesGroup {
            let online = onlineDevices
            if online.count == 1 { return "\(online[0].name.v) is online" }
            if online.count > 1 { return "\(online.count) devices online" }
            if model.connected { return "Online" }
            return model.connectionState == .offline ? "Your devices are offline" : model.connectionState.label
        }
        let name = model.pairing?.pcName ?? "Your computer"
        if model.connected { return "\(name) is online" }
        return model.connectionState == .offline ? "\(name) is offline" : model.connectionState.label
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
                    LazyHStack(spacing: 12) {
                        ForEach(clips) { clip in
                            Button { show(clip) } label: { ClipCard(clip, in: model, size: .feature) }
                                .buttonStyle(CardButtonStyle())
                                .containerRelativeFrame(.horizontal) { width, _ in
                                    clips.count == 1 ? min(width, 460) : min(width * 0.76, 320)
                                }
                        }
                    }
                    .scrollTargetLayout()
                }
                .contentMargins(.horizontal, margin, for: .scrollContent)
                .scrollTargetBehavior(.viewAligned)
                .frame(height: min(312 * featureScale, 400))
            }
        }
    }

    // MARK: - Sent to this phone

    private var inboxTitle: String {
        model.usesGroup ? "From Your Devices" : model.pairing?.pcName.map { "From \($0)" } ?? "From Computer"
    }

    private var inbox: some View {
        VStack(alignment: .leading, spacing: 13) {
            SectionTitle(inboxTitle) { open(.inbox) }
                .padding(.horizontal, margin)
            if received == 0 {
                QuietNote(symbol: "tray.and.arrow.down", text: "Things you send from your computer appear here.")
                    .padding(.horizontal, margin)
            } else {
                ScrollView(.horizontal, showsIndicators: false) {
                    LazyHStack(spacing: 10) {
                        ForEach(model.inbox.pending) { item in
                            PendingCard(item: item, asked: asked.contains(item.id) || model.inbox.approved.contains(item.id)) {
                                asked.insert(item.id)
                                model.approve(item)
                            }
                            .frame(width: 152 * min(tileScale, 1.4))
                        }
                        ForEach(model.inbox.received) { entry in
                            Button { showReceived(entry) } label: { ClipCard(entry, in: model) }
                                .buttonStyle(CardButtonStyle())
                                .frame(width: 152 * min(tileScale, 1.4))
                        }
                    }
                    .scrollTargetLayout()
                }
                .contentMargins(.horizontal, margin, for: .scrollContent)
                .scrollTargetBehavior(.viewAligned)
                .frame(height: 152 * min(tileScale, 1.4))
            }
        }
    }

    // MARK: - Collections

    private var collections: some View {
        let home = model.home
        let columns = [GridItem(.adaptive(minimum: typeSize.isAccessibilitySize ? 280 : 155), spacing: 12)]
        return VStack(alignment: .leading, spacing: 13) {
            SectionTitle("Collections")
            LazyVGrid(columns: columns, spacing: 12) {
                place(.all, name: "All", symbol: "square.grid.2x2.fill", tint: Theme.ink2, count: home.counts.all,
                      glimpses: home.glimpses[LibraryState.allUID] ?? [])
                    .contextMenu {
                        if model.hasLocalLibrary { syncButton(LibraryState.allUID) }
                    }
                place(.favorites, name: "Favorites", symbol: "star.fill", tint: Theme.star, count: home.counts.favorites,
                      glimpses: home.glimpses[HomeShelf.favorites] ?? [])
                ForEach(model.shelf.ordered) { category in
                    place(.category(category.id), name: category.name,
                          symbol: category.isExcludedFromAll ? "mic.fill" : "folder.fill",
                          tint: collectionDisplayColor(category.color) ?? Theme.ink2,
                          count: home.counts.byCategory[category.id] ?? 0,
                          glimpses: home.glimpses[category.id] ?? [],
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

    private func place(_ route: Route, name: String, symbol: String, tint: Color, count: Int, glimpses: [Clip],
                       lock: PlaceTile.Lock? = nil) -> some View {
        Button { open(route) } label: {
            PlaceTile(name: name, symbol: symbol, tint: tint, count: count, glimpses: glimpses, lock: lock,
                      attempt: "\(model.connected)-\(model.cloudState.thumbnails.count)",
                      load: { [weak model] in await model?.picture(of: $0, pixels: 320) })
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

/// All, Favorites or a collection: its newest pictures, its colour, its name and how much is in it.
struct PlaceTile: View {
    enum Lock { case closed, open }

    var name: String
    var symbol: String
    var tint: Color = Theme.ink2
    var count = 0
    var glimpses: [Clip] = []
    var lock: Lock?
    var isNew = false
    var attempt = ""
    var load: (Clip) async -> CardPicture? = { _ in nil }

    @State private var pictures: [CardPicture] = []
    @Environment(\.dynamicTypeSize) private var typeSize
    @ScaledMetric(relativeTo: .subheadline) private var scale: CGFloat = 1

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Group {
                if lock != nil {
                    centred { MetallicFileGlyph(symbol: lock == .open ? "lock.open" : "lock", size: 34) }
                } else if isNew {
                    centred { Image(systemName: symbol).font(.system(size: 26, weight: .light)).foregroundStyle(Theme.ink2) }
                } else if pictures.isEmpty {
                    centred { Image(systemName: symbol).font(.system(size: 30, weight: .regular)).foregroundStyle(tint) }
                } else {
                    mosaic
                }
            }
            .frame(maxHeight: .infinity)
            .padding([.horizontal, .top], 7)

            HStack(spacing: 6) {
                if !pictures.isEmpty, lock == nil {
                    Image(systemName: symbol).font(.caption).foregroundStyle(tint)
                }
                Text(name)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Theme.ink)
                    .lineLimit(typeSize.isAccessibilitySize ? 2 : 1)
                Spacer(minLength: 4)
                if lock == nil, count > 0 {
                    Text("\(count)").font(.footnote).foregroundStyle(Theme.ink2).monospacedDigit()
                }
            }
            .padding(.horizontal, 13)
            .padding(.vertical, 12)
        }
        .frame(maxWidth: .infinity)
        .frame(height: 146 * min(scale, 1.5))
        .background(Theme.card, in: .rect(cornerRadius: Theme.cardRadius, style: .continuous))
        .contentShape(.rect(cornerRadius: Theme.cardRadius, style: .continuous))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(spoken)
        .task(id: lock != nil ? "" : glimpses.map { "\($0.id)-\($0.updated)" }.joined(separator: " ") + attempt) {
            var found: [CardPicture] = []
            if lock == nil {
                for clip in glimpses where found.count < 3 {
                    if let picture = await load(clip) { found.append(picture) }
                    if Task.isCancelled { return }
                }
            }
            pictures = found
        }
    }

    private func centred(@ViewBuilder _ icon: () -> some View) -> some View {
        Color.clear.overlay { icon() }
    }

    /// One picture fills it, two share it, a third goes under the second.
    private var mosaic: some View {
        GeometryReader { geo in
            let gap: CGFloat = 2, side = (geo.size.width - gap) * (pictures.count == 2 ? 0.5 : 0.36)
            HStack(spacing: gap) {
                piece(pictures[0])
                if pictures.count > 1 {
                    VStack(spacing: gap) {
                        ForEach(1..<pictures.count, id: \.self) { piece(pictures[$0]) }
                    }
                    .frame(width: side)
                }
            }
        }
        .clipShape(.rect(cornerRadius: 12, style: .continuous))
    }

    private func piece(_ picture: CardPicture) -> some View {
        Color.clear
            .overlay { Image(uiImage: picture.image).resizable().scaledToFill() }
            .clipped()
    }

    private var spoken: String {
        if isNew { return name }
        if let lock { return "\(name), \(lock == .open ? "Unlocked" : "Locked")" }
        return "\(name), \(count == 1 ? "1 item" : "\(count) items")"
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
                                       description: Text("Things you send from your computer appear here."))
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
        .navigationTitle(model.usesGroup ? "From Your Devices" : model.pairing?.pcName.map { "From \($0)" } ?? "From Computer")
    }
}
