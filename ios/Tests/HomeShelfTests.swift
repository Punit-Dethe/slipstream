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
        Set(home.recent.map(\.id)).union(home.glimpses.values.flatMap { $0 }.map(\.id))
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
        XCTAssertNil(home.glimpses["closed"])
        XCTAssertNil(home.counts.byCategory["closed"], "A locked collection does not say how much is in it")
        XCTAssertNil(home.glimpses[HomeShelf.favorites])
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

    func testGlimpsesAreTheNewestPicturesOfAPlace() {
        let home = HomeShelf(shelf([category("open")], (0..<9).map {
            clip("\($0)", kind: $0 == 8 ? "text" : "image", created: Int64($0), places: ["open"], picture: $0 != 7)
        }))
        XCTAssertEqual(home.glimpses["open"]?.map(\.id), (1..<7).reversed().prefix(HomeShelf.glimpseLimit).map(String.init))
        XCTAssertEqual(home.glimpses[LibraryState.allUID]?.count, HomeShelf.glimpseLimit)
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
        XCTAssertTrue(model.home.glimpses.values.flatMap { $0 }.allSatisfy { HomeShelf.mayShow($0, in: model.shelf) })
    }

    func testAges() {
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        func age(_ seconds: Int64) -> String { cardAge((1_800_000_000 - seconds) * 1000, now: now) }
        XCTAssertEqual(age(20), "Now")
        XCTAssertEqual(age(180), "3 min")
        XCTAssertEqual(age(7_300), "2 hr")
        XCTAssertEqual(age(90_000), "1 day")
        XCTAssertEqual(age(400_000), "4 days")
        XCTAssertEqual(cardAge(1_800_000_000 - 180, now: now), "3 min", "Quick Send counts in seconds")
        XCTAssertEqual(cardAge(0, now: now), "")
    }

    func testAPictureMeltsIntoItsOwnLowerEdge() throws {
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        let image = UIGraphicsImageRenderer(size: CGSize(width: 80, height: 80), format: format).image { context in
            UIColor.white.setFill()
            context.fill(CGRect(x: 0, y: 0, width: 80, height: 60))
            UIColor(hex: 0x102040).setFill()
            context.fill(CGRect(x: 0, y: 60, width: 80, height: 20))
        }
        let picture = CardPicture(try XCTUnwrap(image.cgImage))
        var red: CGFloat = 0, green: CGFloat = 0, blue: CGFloat = 0
        picture.melt.getRed(&red, green: &green, blue: &blue, alpha: nil)
        XCTAssertEqual(red, 0x10 / 255, accuracy: 0.03)
        XCTAssertEqual(green, 0x20 / 255, accuracy: 0.03)
        XCTAssertEqual(blue, 0x40 / 255, accuracy: 0.03)
        XCTAssertFalse(picture.darkInk)
    }

    func testLightIsTheDefault() {
        XCTAssertEqual(Appearance.light.scheme, .light)
        XCTAssertNil(Appearance.automatic.scheme)
        XCTAssertEqual(SharedConfig.appearance, .light)
    }
}
