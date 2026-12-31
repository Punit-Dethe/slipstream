import Foundation

/// What the home page shows of the library: the newest items, the counts and the pictures on the collection tiles.
///
/// It is made only from what may be seen without an unlock. Nothing from a locked collection and no protected item gets
/// in here, also while they are open somewhere else in the app (docs/LOCKED_COLLECTIONS.md).
struct HomeShelf {
    static let recentLimit = 12
    /// More than a tile shows, because a picture may not have reached this phone yet.
    static let glimpseLimit = 6
    /// The key of Favorites in `glimpses`. All uses `LibraryState.allUID`, a collection its own ID.
    static let favorites = "favorites"

    private(set) var recent: [Clip] = []
    private(set) var counts = Shelf.Counts()
    private(set) var glimpses: [String: [Clip]] = [:]

    init() {}

    init(_ shelf: Shelf) {
        counts = shelf.counts()
        let hidden = Set(shelf.categories.values.filter(\.isExcludedFromAll).map(\.id))
        let newest = shelf.items.values
            .filter { Self.mayShow($0, in: shelf) }
            .sorted { ($0.created, $0.id) > ($1.created, $1.id) }
        for clip in newest {
            let inAll = shelf.isInAll(clip, excluded: hidden)
            let places = clip.effectiveCategories
            // A collection that is left out of All stays out of the way here too.
            if recent.count < Self.recentLimit, inAll || places.contains(where: { !hidden.contains($0) }) {
                recent.append(clip)
            }
            guard Self.hasPicture(clip) else { continue }
            if inAll { add(clip, to: LibraryState.allUID) }
            if clip.favorite { add(clip, to: Self.favorites) }
            for place in places { add(clip, to: place) }
        }
        for category in shelf.categories.values where category.isLocked {
            glimpses[category.id] = nil
            counts.byCategory[category.id] = nil
        }
    }

    private mutating func add(_ clip: Clip, to place: String) {
        guard glimpses[place, default: []].count < Self.glimpseLimit else { return }
        glimpses[place, default: []].append(clip)
    }

    static func mayShow(_ clip: Clip, in shelf: Shelf) -> Bool {
        guard !clip.isProtected, !clip.isOpened, clip.kind != LibraryContent.lockedKind else { return false }
        return clip.effectiveCategories.allSatisfy { id in
            guard let category = shelf.categories[id] else {
                // Its collection has not arrived yet and could be a locked one. Those items are never in All.
                return clip.inAll == true
            }
            return !category.isLocked
        }
    }

    static func hasPicture(_ clip: Clip) -> Bool {
        guard clip.picture != nil || clip.has_thumb || clip.blobHash != nil else { return false }
        if clip.kind == "link" { return clip.image_kind == "preview" && (clip.picture != nil || clip.has_thumb) }
        return clip.kind == "image" || clip.mime?.hasPrefix("image/") == true || clip.mime?.hasPrefix("video/") == true
    }
}
