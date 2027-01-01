import SwiftUI

/// All, Favorites or a collection, as a tile.
struct Place: Identifiable, Equatable {
    /// How many of them fit on the first page, All and Favorites included: four rows of two.
    static let homeLimit = 8

    var route: Route
    var name: String
    var symbol: String
    var tint: Color
    /// Nil for a locked collection. How much is in it is part of what it hides.
    var count: Int?
    var isUnlocked = false

    var id: Route { route }
    var isLocked: Bool { count == nil }

    /// What is under the name.
    var detail: String {
        guard let count else { return isUnlocked ? "Unlocked" : "Locked" }
        return count == 0 ? "Empty" : count == 1 ? "1 item" : "\(count) items"
    }

    static func all(_ categories: [Category], counts: Shelf.Counts, unlocked: Bool) -> [Place] {
        [Place(route: .all, name: "All", symbol: "square.grid.2x2.fill", tint: Theme.ink2, count: counts.all),
         Place(route: .favorites, name: "Favorites", symbol: "star.fill", tint: Theme.star, count: counts.favorites)]
            + categories.map { category in
                Place(route: .category(category.id), name: category.name,
                      symbol: category.isExcludedFromAll ? "mic.fill" : "folder.fill",
                      tint: collectionDisplayColor(category.color) ?? Theme.ink2,
                      count: category.isLocked ? nil : counts.byCategory[category.id] ?? 0,
                      isUnlocked: category.isLocked && unlocked)
            }
    }
}

extension ShelfModel {
    var places: [Place] { Place.all(shelf.ordered, counts: home.counts, unlocked: opened != nil) }
}

/// The tiles, the same on the first page and on the page with all of them.
struct PlaceGrid: View {
    @ObservedObject var model: ShelfModel
    var places: [Place]
    var open: (Route) -> Void
    var newCollection: () -> Void
    var syncSettings: (String) -> Void

    @State private var width = UIScreen.main.bounds.width - 2 * Theme.pageMargin

    /// Two next to each other on every iPhone, more on a wider screen.
    nonisolated static func columns(in width: CGFloat) -> Int { max(1, Int((width + 10) / (135 + 10))) }

    var body: some View {
        let columns = Self.columns(in: width)
        LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 10), count: columns), spacing: 10) {
            ForEach(places) { place in
                Button { open(place.route) } label: { PlaceTile(place: place) }
                    .buttonStyle(CardButtonStyle())
                    .contentShape(.contextMenuPreview, .rect(cornerRadius: Theme.cardRadius, style: .continuous))
                    .contextMenu { options(place) }
            }
            // A place that would stay empty at the end offers a new one.
            if places.count % columns != 0 {
                Button(action: newCollection) { NewCollectionTile() }
                    .buttonStyle(CardButtonStyle())
            }
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
    }

    @ViewBuilder
    private func options(_ place: Place) -> some View {
        if place.isUnlocked {
            Button { model.lockNow() } label: { Label("Lock now", systemImage: "lock") }
        }
        if model.hasLocalLibrary, let id = syncID(place.route) {
            Button { syncSettings(id) } label: { Label("Sync & Backup", systemImage: "arrow.triangle.2.circlepath") }
        }
    }

    private func syncID(_ route: Route) -> String? {
        switch route {
        case .all: LibraryState.allUID
        case .category(let id): id
        default: nil
        }
    }
}

/// Its icon, and under it its name and how much is in it.
struct PlaceTile: View {
    var place: Place

    var body: some View {
        TileFrame { grown in
            if place.isLocked {
                MetallicFileGlyph(symbol: place.isUnlocked ? "lock.open" : "lock", size: 34 * grown)
            } else if place.symbol == "folder.fill" {
                CollectionFolder(tint: place.tint).frame(width: 38 * grown, height: 38 * grown)
            } else {
                Image(systemName: place.symbol)
                    .font(.system(size: 27 * grown, weight: .regular))
                    .foregroundStyle(place.tint)
            }
        } text: {
            VStack(spacing: 1) {
                Text(place.name).font(.subheadline.weight(.semibold)).foregroundStyle(Theme.ink)
                Text(place.detail).font(.caption).foregroundStyle(Theme.ink2)
            }
            .lineLimit(1)
        }
        .background(Theme.card, in: .rect(cornerRadius: Theme.cardRadius, style: .continuous))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(place.name), \(place.detail)")
    }
}

/// Fills the last place of the grid: a tile that is not there yet, so only its outline.
private struct NewCollectionTile: View {
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        TileFrame { grown in
            Image(systemName: "plus")
                .font(.system(size: 21 * grown, weight: .medium))
                .foregroundStyle(Theme.ink2)
        } text: {
            // As high as a name and a count, so that it stands on the line of the other names. Large text may use both lines.
            ZStack(alignment: .top) {
                VStack(spacing: 1) {
                    Text(" ").font(.subheadline.weight(.semibold))
                    Text(" ").font(.caption)
                }
                Text("New Collection")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Theme.ink2)
                    .multilineTextAlignment(.center)
                    .lineLimit(2)
            }
        }
        .overlay {
            RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous)
                .strokeBorder(Theme.ink.opacity(colorScheme == .dark ? 0.15 : 0.1), lineWidth: 1)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("New Collection")
    }
}

/// What the tiles share: an icon above its text, together in the middle.
private struct TileFrame<Icon: View, Label: View>: View {
    @ViewBuilder var icon: (CGFloat) -> Icon
    @ViewBuilder var text: () -> Label

    @ScaledMetric(relativeTo: .subheadline) private var scale: CGFloat = 1
    private var grown: CGFloat { min(scale, 1.35) }

    var body: some View {
        VStack(spacing: 0) {
            Color.clear.overlay { icon(grown) }
            text().layoutPriority(1)
        }
        .frame(maxWidth: .infinity)
        .padding(.horizontal, 12)
        .padding(.top, 8)
        .padding(.bottom, 18)
        // As high as a dropped card.
        .frame(height: 124 * grown)
        .contentShape(.rect(cornerRadius: Theme.cardRadius, style: .continuous))
        .dynamicTypeSize(...DynamicTypeSize.accessibility1)
    }
}

/// A folder with its back and, in front of it, its cover.
private struct CollectionFolder: View {
    var tint: Color

    var body: some View {
        Canvas { context, size in
            let s = min(size.width, size.height) / 24
            func box(_ left: CGFloat, _ top: CGFloat, _ right: CGFloat, _ bottom: CGFloat, _ radius: CGFloat) -> Path {
                Path(roundedRect: CGRect(x: left * s, y: top * s, width: (right - left) * s, height: (bottom - top) * s), cornerRadius: radius * s)
            }
            let cover = box(2.2, 9.6, 21.8, 19.8, 2.4)
            var back = box(2.2, 4.4, 11.2, 12, 2.2)
            back.addPath(box(2.2, 6.6, 21.8, 15, 2.2))
            context.drawLayer { layer in
                layer.clip(to: cover, options: .inverse)
                layer.fill(back, with: .color(tint.opacity(0.6)))
            }
            context.fill(cover, with: .color(tint))
        }
    }
}

/// Makes a collection, at the title of the collections.
struct NewCollectionButton: View {
    var action: () -> Void

    var body: some View {
        Button(action: action) {
            RoundToolbarIcon(symbol: "plus")
                .frame(minWidth: 44, alignment: .trailing)
                .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("New Collection")
    }
}

/// Every collection, for the ones that have more than the first page shows.
struct CollectionsPage: View {
    @ObservedObject var model: ShelfModel
    var open: (Route) -> Void
    var newCollection: () -> Void
    var syncSettings: (String) -> Void

    var body: some View {
        ScrollView {
            PlaceGrid(model: model, places: model.places, open: open, newCollection: newCollection, syncSettings: syncSettings)
                .padding(.horizontal, Theme.pageMargin)
                .padding(.vertical, 12)
        }
        .defaultScrollAnchor(model.demo?.hasSuffix("-end") == true ? .bottom : nil)
        .background(Theme.page.ignoresSafeArea())
        .refreshable { model.syncNow() }
        .titleBesideBack("Collections")
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) { NewCollectionButton(action: newCollection) }
        }
    }
}
