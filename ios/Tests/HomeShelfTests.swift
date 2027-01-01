import SwiftUI
import XCTest
@testable import Slipstream

/// Nothing from a locked collection and no protected item may be on the first page (docs/LOCKED_COLLECTIONS.md).
final class HomeShelfTests: XCTestCase {
    private func category(_ id: String, locked: Bool = false, excluded: Bool = false) -> Slipstream.Category {
        Category(id: id, name: id, color: nil, order: 0, updated: 1, exclude_from_all: excluded, locked: locked)
    }

    private func clip(_ id: String, kind: String = "text", created: Int64 = 1, places: [String] = [], inAll: Bool? = true,
                      star: Bool = false, secret: String? = nil, opened: Bool? = nil, picture: Bool = false) -> Clip {
        Clip(id: id, kind: kind, category: places.first, text: "secret words of \(id)", size: 1, created: created, updated: 1,
             favorite: star, has_file: false, has_thumb: false, categories: places, inAll: inAll, secret: secret, opened: opened,
             picture: picture ? Data([1]) : nil)
    }

    private func shelf(_ categories: [Slipstream.Category], _ clips: [Clip]) -> Shelf {
        var shelf = Shelf()
        shelf.categories = Dictionary(uniqueKeysWithValues: categories.map { ($0.id, $0) })
        shelf.items = Dictionary(uniqueKeysWithValues: clips.map { ($0.id, $0) })
        return shelf
    }

    private func everything(on home: HomeShelf) -> Set<String> {
        Set(home.recent.map(\.id))
    }

    func testRecentIsTheNewestFirstAndEndsSomewhere() {
        let home = HomeShelf(shelf([], (0..<40).map { clip("\($0)", created: Int64($0)) }))
        XCTAssertEqual(home.recent.map(\.id), (28..<40).reversed().map(String.init))
        XCTAssertEqual(home.counts.all, 40)
        XCTAssertTrue(HomeShelf(Shelf()).recent.isEmpty)
        XCTAssertEqual(HomeShelf(shelf([], [clip("one")])).recent.count, 1)
    }

    func testNothingFromALockedCollectionIsShown() {
        let places = [category("open"), category("closed", locked: true)]
        let home = HomeShelf(shelf(places, [
            clip("fine", kind: "image", places: ["open"], picture: true),
            clip("inside", kind: "image", places: ["closed"], inAll: false, star: true, picture: true),
            // Another device has put it in a locked collection and it has not left the other places yet.
            clip("both", kind: "image", places: ["open", "closed"], star: true, picture: true)
        ]))
        XCTAssertEqual(everything(on: home), ["fine"])
        XCTAssertNil(home.counts.byCategory["closed"], "A locked collection does not say how much is in it")
    }

    func testALockedTileNeverSaysHowMuchIsInIt() {
        let sample = shelf([category("open"), category("closed", locked: true)], [clip("fine", places: ["open"]), clip("early", places: ["closed"])])
        let counts = HomeShelf(sample).counts
        let closed = Place.all([category("open"), category("closed", locked: true)], counts: counts, unlocked: false)
        XCTAssertEqual(closed.map(\.name), ["All", "Favorites", "open", "closed"])
        XCTAssertEqual(closed.map(\.detail).suffix(2), ["1 item", "Locked"])
        // Not even from counts that still have it.
        let early = Place.all([category("closed", locked: true)], counts: sample.counts(), unlocked: true)
        XCTAssertNil(early[2].count)
        XCTAssertEqual(early[2].detail, "Unlocked")
    }

    func testThereAreTwoColumnsOnEveryIPhone() {
        let widths: [CGFloat] = [343, 358, 370, 390, 400]
        for width in widths { XCTAssertEqual(PlaceGrid.columns(in: width), 2, "\(width)") }
        XCTAssertEqual(PlaceGrid.columns(in: 200), 1)
        XCTAssertEqual(PlaceGrid.columns(in: 780), 5)
    }

    func testNoProtectedItemIsShown() {
        let home = HomeShelf(shelf([category("open")], [
            clip("password", kind: LibraryContent.lockedKind, places: ["open"], secret: "password"),
            clip("sealed", kind: LibraryContent.lockedKind, places: ["open"]),
            clip("key", kind: "text", places: ["open"], star: true, secret: "api_key"),
            clip("picture", kind: "image", places: ["open"], secret: SecretKind.file, picture: true),
            clip("shown", kind: "image", places: ["open"], secret: SecretKind.file, opened: true, picture: true),
            clip("opened", kind: "text", places: ["open"], opened: true)
        ]))
        XCTAssertEqual(everything(on: home), [])
    }

    func testAnUnknownCollectionCouldBeALockedOne() {
        let home = HomeShelf(shelf([], [
            clip("early", places: ["not-here-yet"], inAll: false), clip("old", places: ["not-here-yet"], inAll: nil),
            clip("all", places: ["not-here-yet"], inAll: true)
        ]))
        XCTAssertEqual(everything(on: home), ["all"])
    }

    func testACollectionLeftOutOfAllStaysOutOfRecent() {
        let home = HomeShelf(shelf([category("dictation", excluded: true), category("open")], [
            clip("said", places: ["dictation"], inAll: false), clip("only here", places: ["open"], inAll: false), clip("in all")
        ]))
        XCTAssertEqual(Set(home.recent.map(\.id)), ["only here", "in all"])
        XCTAssertEqual(home.counts.byCategory["dictation"], 1)
    }

    func testTheConnectionInWords() {
        func status(_ state: ConnectionState, _ others: [(name: String, online: Bool)], drive: String? = nil, queued: Int = 0) -> ConnectionStatus? {
            ConnectionStatus(paired: true, state: state, others: others, drive: drive, queued: queued)
        }
        XCTAssertEqual(status(.connected, [("Studio PC", true)])?.spoken, "Studio PC, Online")
        XCTAssertEqual(status(.offline, [("Studio PC", false)], queued: 1)?.detail, "Offline · Waiting to send")
        XCTAssertEqual(status(.connecting, [("Studio PC", false)])?.tone, .connecting)
        let several = status(.connected, [("Studio PC", true), ("Laptop", false)], drive: "Up to date")
        XCTAssertEqual(several?.spoken, "Your devices, 1 of 2 online")
        XCTAssertEqual(several?.cloud, "Up to date")
        // Without another device there is only Google Drive, and without that there is nothing to say.
        XCTAssertEqual(status(.offline, [], drive: "Sign in again")?.cloudOnly, true)
        XCTAssertEqual(status(.offline, [], drive: "Sign in again")?.tone, .away)
        XCTAssertEqual(status(.offline, [])?.title, "No other device yet")
        XCTAssertNil(ConnectionStatus(paired: false, state: .needsPairing, others: [], drive: nil, queued: 0))
    }

    /// The state of the app while locked collections are open and a protected item is on the screen.
    @MainActor
    func testUnlockingBringsNothingOntoTheFirstPage() async throws {
        let model = ShelfModel(demo: "--screenshot-locked-open")
        let inside = try XCTUnwrap(model.opened).items
        XCTAssertFalse(inside.isEmpty)
        let hidden = Set(inside.keys).union(model.shelf.items.values.filter(\.isProtected).map(\.id))
        XCTAssertTrue(everything(on: model.home).isDisjoint(with: hidden))

        let sealed = try XCTUnwrap(model.shelf.items.values.first(where: \.isProtected))
        var shown = sealed
        shown.opened = true
        shown.text = "the words of it"
        model.shown = shown
        XCTAssertTrue(everything(on: model.home).isDisjoint(with: hidden))
        XCTAssertFalse(model.home.recent.isEmpty)

        let picture = await model.picture(of: sealed, pixels: 100)
        XCTAssertNil(picture)
        model.lockNow()
        XCTAssertTrue(everything(on: model.home).isDisjoint(with: hidden))
    }

    /// The picture for the app switcher is covered while something is open; the page itself is clean in any case.
    @MainActor
    func testTheFirstPageIsMadeOnlyFromTheReadableShelf() {
        let model = ShelfModel(demo: "--screenshot-locked")
        XCTAssertNil(model.opened)
        XCTAssertTrue(model.home.recent.allSatisfy { HomeShelf.mayShow($0, in: model.shelf) })
    }

    func testLightIsTheDefault() {
        XCTAssertEqual(Appearance.light.scheme, .light)
        XCTAssertNil(Appearance.automatic.scheme)
        XCTAssertEqual(SharedConfig.appearance, .light)
    }
}
