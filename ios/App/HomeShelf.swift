import Foundation

/// What the home page shows of the library: the newest items and the counts.
///
/// It is made only from what may be seen without an unlock. Nothing from a locked collection and no protected item gets
/// in here, also while they are open somewhere else in the app (docs/LOCKED_COLLECTIONS.md).
struct HomeShelf {
    static let recentLimit = 12

    private(set) var recent: [Clip] = []
    private(set) var counts = Shelf.Counts()

    init() {}

    init(_ shelf: Shelf) {
        counts = shelf.counts()
        let hidden = Set(shelf.categories.values.filter(\.isExcludedFromAll).map(\.id))
        recent = Array(shelf.items.values
            .filter { clip in
                // A collection that is left out of All stays out of the way here too.
                Self.mayShow(clip, in: shelf)
                    && (shelf.isInAll(clip, excluded: hidden) || clip.effectiveCategories.contains { !hidden.contains($0) })
            }
            .sorted { ($0.created, $0.id) > ($1.created, $1.id) }
            .prefix(Self.recentLimit))
        for category in shelf.categories.values where category.isLocked {
            counts.byCategory[category.id] = nil
        }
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
