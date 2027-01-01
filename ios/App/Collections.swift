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
    var syncSettings: (String) -> Void

    /// Two next to each other on every iPhone, more on a wider screen.
    private let columns = [GridItem(.adaptive(minimum: 135), spacing: 10)]

    var body: some View {
        LazyVGrid(columns: columns, spacing: 10) {
            ForEach(places) { place in
                Button { open(place.route) } label: { PlaceTile(place: place) }
                    .buttonStyle(CardButtonStyle())
                    .contentShape(.contextMenuPreview, .rect(cornerRadius: Theme.cardRadius, style: .continuous))
                    .contextMenu { options(place) }
            }
        }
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

    @ScaledMetric(relativeTo: .subheadline) private var scale: CGFloat = 1
    private var grown: CGFloat { min(scale, 1.35) }

    var body: some View {
        VStack(spacing: 1) {
            Color.clear.overlay {
                if place.isLocked {
                    MetallicFileGlyph(symbol: place.isUnlocked ? "lock.open" : "lock", size: 34 * grown)
                } else {
                    Image(systemName: place.symbol)
                        .font(.system(size: 27 * grown, weight: .regular))
                        .foregroundStyle(place.tint)
                }
            }
            Text(place.name)
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(Theme.ink)
                .layoutPriority(1)
            Text(place.detail)
                .font(.caption)
                .foregroundStyle(Theme.ink2)
                .layoutPriority(1)
        }
        .lineLimit(1)
        .frame(maxWidth: .infinity)
        .padding(.horizontal, 12)
        .padding(.top, 10)
        .padding(.bottom, 14)
        // As high as a dropped card.
        .frame(height: 124 * grown)
        .background(Theme.card, in: .rect(cornerRadius: Theme.cardRadius, style: .continuous))
        .contentShape(.rect(cornerRadius: Theme.cardRadius, style: .continuous))
        .dynamicTypeSize(...DynamicTypeSize.accessibility1)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(place.name), \(place.detail)")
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
            PlaceGrid(model: model, places: model.places, open: open, syncSettings: syncSettings)
                .padding(.horizontal, Theme.pageMargin)
                .padding(.vertical, 12)
        }
        .defaultScrollAnchor(model.demo?.hasSuffix("-end") == true ? .bottom : nil)
        .background(Theme.page.ignoresSafeArea())
        .refreshable { model.syncNow() }
        .navigationTitle("Collections")
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) { NewCollectionButton(action: newCollection) }
        }
    }
}
