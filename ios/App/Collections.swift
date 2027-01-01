import SwiftUI

/// All, Favorites or a collection, as a row.
struct Place: Identifiable, Equatable {
    /// How many of them fit on the first page, All and Favorites included.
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

    /// What is at the end of the row.
    var detail: String {
        guard let count else { return isUnlocked ? "Unlocked" : "Locked" }
        return count == 0 ? "Empty" : "\(count)"
    }

    /// The same in words, for a screen reader.
    var spoken: String {
        guard let count, count > 0 else { return "\(name), \(detail)" }
        return "\(name), \(count == 1 ? "1 item" : "\(count) items")"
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

/// One under the other, in one group, the same on the first page and on the page with all of them.
struct PlaceList: View {
    @ObservedObject var model: ShelfModel
    var places: [Place]
    var open: (Route) -> Void
    var newCollection: () -> Void
    var syncSettings: (String) -> Void

    /// Without a collection of their own the list says how to get one.
    private var offersNew: Bool {
        !places.contains { place in
            if case .category = place.route { true } else { false }
        }
    }

    var body: some View {
        LazyVStack(spacing: 0) {
            ForEach(places) { place in
                Button { open(place.route) } label: { PlaceRow(place: place, divider: place.id != places.first?.id) }
                    .buttonStyle(RowButtonStyle())
                    .contextMenu { options(place) }
            }
            if offersNew {
                Button(action: newCollection) {
                    ListRow(name: "New Collection", divider: !places.isEmpty, leads: false) {
                        Image(systemName: "plus").font(.system(size: 17, weight: .medium)).foregroundStyle(Theme.ink2)
                    }
                }
                .buttonStyle(RowButtonStyle())
                .accessibilityLabel("New Collection")
            }
        }
        .background(Theme.card)
        .clipShape(.rect(cornerRadius: Theme.cardRadius, style: .continuous))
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

/// Its icon, its name and how much is in it. A locked one only says that it is locked.
private struct PlaceRow: View {
    var place: Place
    var divider: Bool

    var body: some View {
        ListRow(name: place.name, detail: place.detail, divider: divider) {
            if place.isLocked {
                MetallicFileGlyph(symbol: place.isUnlocked ? "lock.open" : "lock", size: 24)
            } else if place.symbol == "folder.fill" {
                CollectionFolder(tint: place.tint).frame(width: 27, height: 27)
            } else {
                Image(systemName: place.symbol).font(.system(size: 17)).foregroundStyle(place.tint)
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(place.spoken)
    }
}

/// A row of a group: an icon, a name, how much is behind it, and that it leads there.
private struct ListRow<Icon: View>: View {
    var name: String
    var detail: String?
    var divider = false
    var leads = true
    @ViewBuilder var icon: () -> Icon

    var body: some View {
        HStack(spacing: 0) {
            icon().frame(width: 22, height: 22)
            Text(name)
                .foregroundStyle(Theme.ink)
                .padding(.leading, 14)
                .padding(.trailing, 10)
                .frame(maxWidth: .infinity, alignment: .leading)
            if let detail {
                // The name gives way, not what is in it.
                Text(detail).foregroundStyle(Theme.ink2).padding(.trailing, 8).layoutPriority(1)
            }
            if leads { Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(Theme.ink3) }
        }
        .font(.body)
        .lineLimit(1)
        .padding(.horizontal, 16)
        .padding(.vertical, 11)
        .frame(minHeight: 52)
        .overlay(alignment: .top) {
            if divider { Divider().padding(.leading, 52) }
        }
        // Larger than this, nothing would be left of a name.
        .dynamicTypeSize(...DynamicTypeSize.accessibility2)
        .contentShape(.rect)
    }
}

/// A row stays where it is and turns darker, as in the lists of the system.
private struct RowButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label.background(Theme.ink.opacity(configuration.isPressed ? 0.08 : 0))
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
            PlaceList(model: model, places: model.places, open: open, newCollection: newCollection, syncSettings: syncSettings)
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
