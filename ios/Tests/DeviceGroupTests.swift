import CryptoKit
import Foundation
import XCTest
@testable import Slipstream

final class DeviceGroupTests: XCTestCase {
    func testSharedLibraryMergeFixtures() throws {
        struct Fixture: Decodable {
            struct Case: Decodable {
                struct Expected: Decodable {
                    let clock: LibraryClock
                    let collections: [LibraryCollection]
                    let items: [Slipstream.LibraryItem]
                    let collection_count, visible_item_count, history_item_count: Int
                }
                let name: String
                let starting: LibraryPage
                let pages: [LibraryPage]
                let expected: Expected
            }
            let cases: [Case]
        }
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "collection_merge", withExtension: "json"))
        let fixture = try JSONDecoder().decode(Fixture.self, from: Data(contentsOf: url))
        for scenario in fixture.cases {
            var state = LibraryState(replica: "01234567890123456789012345678901")
            for page in [scenario.starting] + scenario.pages {
                state.apply(page, now: 1_713_691_951_104)
            }
            let expected = scenario.expected
            XCTAssertEqual(state.clock, expected.clock, scenario.name)
            XCTAssertEqual(state.collections.values.sorted { $0.uid < $1.uid }, expected.collections, scenario.name)
            XCTAssertEqual(state.items.values.map(\.wire).sorted { $0.uid < $1.uid }, expected.items, scenario.name)
            let shelf = state.shelf()
            XCTAssertEqual(shelf.categories.count, expected.collection_count, scenario.name)
            XCTAssertEqual(shelf.items.values.filter { !$0.effectiveCategories.isEmpty }.count, expected.visible_item_count, scenario.name)
            XCTAssertEqual(shelf.items.values.filter { $0.effectiveCategories.isEmpty }.count, expected.history_item_count, scenario.name)
        }
    }

    func testRandomizedOfflineConvergence() throws {
        struct Random {
            var seed: UInt64
            mutating func next(_ limit: Int) -> Int {
                seed = seed &* 2_862_933_555_777_941_757 &+ 3_037_000_493
                return Int((seed >> 32) % UInt64(limit))
            }
        }
        let wall: Int64 = 1_713_691_951_104
        let category = String(repeating: "a", count: 32)
        let otherCategory = String(repeating: "c", count: 32)
        let item = String(repeating: "b", count: 32)
        let start = LibraryClock.at(wall, 0, "0000000000000000")
        let base = LibraryPage(cursor: "", full: true, more: false,
            collections: [LibraryCollection(uid: category, name: Field(v: "Ideas", t: start)),
                          LibraryCollection(uid: otherCategory, name: Field(v: "Work", t: start))],
            items: [Slipstream.LibraryItem(uid: item, content: Field(v: LibraryContent(kind: "text", text: "Note"), t: start),
                                membership: [category: Field(v: true, t: start)])])
        for seed in 1...30 {
            var random = Random(seed: UInt64(seed))
            var devices = (1...4).map { index -> LibraryState in
                var device = LibraryState(replica: String(format: "%032x", index))
                device.apply(base, now: wall)
                return device
            }
            var sent: [LibraryPage] = []
            var idealText = "Note"
            var idealTitle: String?
            var idealFavorite = false
            var idealDeleted = false
            var idealMembership = [category: true, otherCategory: false]
            for step in 1...100 {
                let actor = random.next(devices.count)
                let time = wall + Int64(step * 1_000 + random.next(100) - 50)
                let writer = String(format: "%016x", actor + 1)
                let stamp = devices[actor].clock.stamp(writer: writer, now: time)
                var edit = Slipstream.LibraryItem(uid: item)
                idealDeleted = false
                switch random.next(5) {
                case 0:
                    idealTitle = "Title \(step)"
                    edit.title = Field(v: idealTitle, t: stamp)
                case 1:
                    idealFavorite = random.next(2) == 0
                    edit.favorite = Field(v: idealFavorite, t: stamp)
                case 2:
                    idealDeleted = true
                    edit.deleted = Field(v: true, t: stamp)
                case 3:
                    idealText = "Changed \(step)"
                    edit.content = Field(v: LibraryContent(kind: "text", text: idealText), t: stamp)
                default:
                    let target = random.next(2) == 0 ? category : otherCategory
                    let present = random.next(2) == 0
                    idealMembership[target] = present
                    edit.membership = [target: Field(v: present, t: stamp)]
                }
                let page = LibraryPage(cursor: "", full: false, more: false, collections: [], items: [edit])
                sent.append(page)
                devices[actor].apply(page, now: time)
                for receiver in devices.indices where receiver % 2 == actor % 2 && random.next(2) == 0 {
                    devices[receiver].apply(sent[random.next(sent.count)], now: time)
                }
            }
            for index in devices.indices {
                var reordered = sent
                while !reordered.isEmpty {
                    let page = reordered.remove(at: random.next(reordered.count))
                    devices[index].apply(page, now: wall)
                    devices[index].apply(page, now: wall)
                }
                XCTAssertEqual(devices[index].items, devices[0].items)
                let actual = devices[index].shelf().items[item]
                if idealDeleted {
                    XCTAssertNil(actual, "seed \(seed), device \(index)")
                } else {
                    XCTAssertEqual(actual?.text, idealText, "seed \(seed), device \(index)")
                    XCTAssertEqual(actual?.custom_title, idealTitle, "seed \(seed), device \(index)")
                    XCTAssertEqual(actual?.favorite, idealFavorite, "seed \(seed), device \(index)")
                    XCTAssertEqual(Set(actual?.effectiveCategories ?? []), Set(idealMembership.filter(\.value).keys))
                }
            }
        }
    }

    func testFarFutureStampOnlyAdvancesTheEditedObject() throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        let writer = String(repeating: "a", count: 64)
        let remote = String(repeating: "b", count: 64)
        let store = LibraryStore(disk: disk, writer: writer)
        try store.migrate()
        let now = LibraryClock.wallTime()
        let future = LibraryClock.at(now + 400 * 86_400_000, 0xffff, remote)
        let normal = LibraryClock.at(now, 0, remote)
        let collection = String(repeating: "1", count: 32)
        let first = String(repeating: "2", count: 32)
        let second = String(repeating: "3", count: 32)
        let page = LibraryPage(cursor: "incoming", full: true, more: false,
            collections: [LibraryCollection(uid: collection, name: Field(v: "Ideas", t: normal))],
            items: [Slipstream.LibraryItem(uid: first, content: Field(v: LibraryContent(kind: "text", text: "First"), t: future),
                                membership: [collection: Field(v: true, t: normal)]),
                    Slipstream.LibraryItem(uid: second, content: Field(v: LibraryContent(kind: "text", text: "Second"), t: normal),
                                membership: [collection: Field(v: true, t: normal)])])
        XCTAssertTrue(try store.apply(page, from: remote, since: nil))
        let body = try JSONSerialization.data(withJSONObject: ["favorite": true])
        for id in [first, second] {
            _ = try store.edit(Mutation(path: "shelf/items/\(id)/update", body: body))
        }
        let (_, _, items) = try store.outgoing(after: 0)
        let edited = try XCTUnwrap(items.first { $0.uid == first })
        XCTAssertEqual(edited.content?.t, future)
        XCTAssertEqual(stampMillis(edited.favorite?.t), stampMillis(future) + 1)
        let unrelated = try XCTUnwrap(items.first { $0.uid == second })
        XCTAssertLessThan(unrelated.favorite?.t ?? "", future)
        _ = try store.edit(Mutation(path: "shelf/items/\(first)/delete"))
        XCTAssertNil(try store.shelf().items[first])
    }

    func testMembershipChangesLeavePayloadStampsAloneAndHoldHistoryEdits() throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        let writer = String(repeating: "a", count: 64)
        let store = LibraryStore(disk: disk, writer: writer)
        try store.migrate()
        let time = LibraryClock.at(LibraryClock.wallTime(), 0, writer)
        let first = String(repeating: "1", count: 32)
        let second = String(repeating: "2", count: 32)
        let item = String(repeating: "3", count: 32)
        let page = LibraryPage(cursor: "incoming", full: true, more: false,
            collections: [LibraryCollection(uid: first, name: Field(v: "Ideas", t: time)),
                          LibraryCollection(uid: second, name: Field(v: "Work", t: time))],
            items: [Slipstream.LibraryItem(uid: item, content: Field(v: LibraryContent(kind: "text", text: "Original"), t: time),
                                title: Field(v: nil, t: time), membership: [first: Field(v: true, t: time)])])
        _ = try store.apply(page, from: "desktop", since: nil)
        func edit(_ fields: [String: Any]) throws -> Shelf {
            try store.edit(Mutation(path: "shelf/items/\(item)/update", body: JSONSerialization.data(withJSONObject: fields)))
        }
        _ = try edit(["add_category": second])
        let shared = try XCTUnwrap(store.outgoing(after: 0).2.first)
        XCTAssertEqual(shared.content?.t, time)
        XCTAssertEqual(shared.title?.t, time)
        XCTAssertEqual(shared.membership?[first]?.t, time)
        XCTAssertGreaterThan(shared.membership?[second]?.t ?? "", time)
        _ = try edit(["remove_category": second])
        _ = try edit(["remove_category": first])
        let titleView = try edit(["title": "Local History edit"])
        XCTAssertEqual(titleView.items[item]?.custom_title, "Local History edit")
        let history = try XCTUnwrap(store.outgoing(after: 0).2.first)
        XCTAssertNil(history.content)
        XCTAssertNil(history.title)
        XCTAssertEqual(history.membership?[first]?.v, false)
        XCTAssertEqual(history.membership?[second]?.v, false)
        _ = try edit(["add_category": first])
        let promoted = try XCTUnwrap(store.outgoing(after: 0).2.first)
        XCTAssertEqual(promoted.title?.v, "Local History edit")
        XCTAssertGreaterThan(promoted.title?.t ?? "", time)
        XCTAssertLessThan(promoted.title?.t ?? "", promoted.membership?[first]?.t ?? "")
        XCTAssertEqual(promoted.content?.t, time)
    }

    func testPairingSignaturesAndRemoval() throws {
        let root = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let phone = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let joining = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let time = LibraryClock.wallTime()
        let stamp = LibraryClock.at(time, 0, root.id)
        func record(_ identity: PhoneIdentity, kind: String, signer: PhoneIdentity) throws -> DeviceMember {
            var record = DeviceMember(id: identity.id, kind: kind, os: kind == "phone" ? "ios" : "macos",
                key: identity.publicKey.base64EncodedString(), name: Field(v: "Device", t: stamp),
                addrs: [], port: 47615, added: .init(by: signer.id, t: stamp, sig: ""))
            record.added.sig = try signer.sign(record.additionMessage)
            return record
        }
        let server = try record(root, kind: "computer", signer: root)
        let own = try record(phone, kind: "phone", signer: root)
        var list = DeviceList()
        try list.acceptPairing([server], selfRecord: own, serverID: server.id, phoneID: phone.id)
        let previous = list.digest
        let phoneAdded = try record(joining, kind: "phone", signer: phone)
        list.merge([phoneAdded], sender: phone.id)
        XCTAssertNil(list.records[joining.id])
        var tampered = try record(joining, kind: "phone", signer: root)
        tampered.added.sig = own.added.sig
        list.merge([tampered], sender: root.id)
        XCTAssertNil(list.records[joining.id])
        XCTAssertEqual(previous, list.digest)

        let valid = try record(joining, kind: "phone", signer: root)
        list.merge([valid], sender: joining.id)
        XCTAssertNil(list.records[joining.id])
        list.merge([valid], sender: root.id)
        XCTAssertEqual(list.records[joining.id], valid)
        list.remove(joining.id, writer: own.id)
        XCTAssertEqual(list.records[joining.id]?.live, false)
        list.merge([valid], sender: root.id)
        XCTAssertEqual(list.records[joining.id]?.live, false)
        var forwarded = DeviceList(records: [root.id: server])
        forwarded.merge(list.wire, sender: root.id)
        XCTAssertEqual(forwarded.digest, list.digest)
    }

    func testSessionRenewalAndRemoval() async throws {
        let session = ComputerSession()
        let now = Date(timeIntervalSince1970: 100)
        let first = try await session.credentials(now: now) {
            SessionReply(token: "first", expires_in: 120, members: "")
        }
        let cached = try await session.credentials(now: now.addingTimeInterval(59)) {
            XCTFail("Renewed while the session was still valid")
            return SessionReply(token: "unexpected", expires_in: 120, members: "")
        }
        XCTAssertEqual(first.token, cached.token)
        let renewed = try await session.credentials(now: now.addingTimeInterval(60)) {
            SessionReply(token: "renewed", expires_in: 120, members: "")
        }
        XCTAssertEqual(renewed.token, "renewed")
        do {
            _ = try await session.credentials(failedToken: renewed.token, now: now.addingTimeInterval(61)) {
                throw LANError(status: 401, code: "removed")
            }
            XCTFail("Expected removal")
        } catch let error as LANError { XCTAssertEqual(error.code, "removed") }
    }

    func testMigrationWithPendingOfflineEdits() throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        var mirror = Shelf()
        mirror.categories["cat-ideas"] = Category(id: "cat-ideas", name: "Ideas", order: 1, updated: 1_000)
        let item = "it-000000000001-123456789abc"
        mirror.items[item] = Clip(id: item, kind: "text", category: "cat-ideas", text: "Old note",
            size: 8, created: 1_000, updated: 1_000, favorite: false, has_file: false, has_thumb: false)
        try disk.save(mirror, "shelf.json")
        let body = try JSONSerialization.data(withJSONObject: ["favorite": true])
        try disk.enqueue([], mutation: Mutation(path: "shelf/items/\(item)/update", body: body),
                         created: Date(timeIntervalSince1970: 2))
        try disk.enqueue([.text("Offline note")], category: "cat-ideas", created: Date(timeIntervalSince1970: 3))
        let store = LibraryStore(disk: disk, writer: String(repeating: "a", count: 64))
        try store.migrate()
        try store.migrate()
        let shelf = try store.shelf()
        XCTAssertEqual(shelf.items.count, 2)
        XCTAssertEqual(shelf.items[item]?.favorite, true)
        XCTAssertTrue(try disk.queued().isEmpty)
        let (_, _, rows) = try store.outgoing(after: 0)
        XCTAssertEqual(stampMillis(rows.first(where: { $0.uid == item })?.favorite?.t), 2_000)
        XCTAssertTrue(rows.contains { $0.content?.v.text == "Offline note" && stampMillis($0.content?.t) == 3_000 })
    }

    func testAppAndExtensionTransactionsShareOneLibrary() async throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        let writer = String(repeating: "a", count: 64)
        let app = LibraryStore(disk: disk, writer: writer)
        let sharedDisk = try Disk(root: disk.root)
        let share = LibraryStore(disk: sharedDisk, writer: writer)
        try app.migrate()
        let body = try JSONSerialization.data(withJSONObject: ["name": "Ideas"])
        let initial = try app.edit(Mutation(path: "shelf/categories", body: body))
        let id = try XCTUnwrap(initial.ordered.first?.id)
        try await withThrowingTaskGroup(of: Void.self) { group in
            for index in 0..<30 {
                group.addTask {
                    let store = index.isMultiple(of: 2) ? app : share
                    _ = try store.add([.text("Note \(index)")], category: id)
                }
            }
            try await group.waitForAll()
        }
        XCTAssertEqual(try app.shelf().items.count, 30)
        XCTAssertEqual(try share.shelf().items.count, 30)
        XCTAssertTrue(try disk.queued().isEmpty)
    }

    func testOpaqueCursorsAreIndependentAndFullPagesMerge() throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        let writer = String(repeating: "a", count: 64)
        let store = LibraryStore(disk: disk, writer: writer)
        try store.migrate()
        let body = try JSONSerialization.data(withJSONObject: ["name": "Local"])
        _ = try store.edit(Mutation(path: "shelf/categories", body: body))
        let stamp = LibraryClock.at(1_713_691_951_104, 0, writer)
        let id = String(repeating: "b", count: 32)
        let page = LibraryPage(cursor: "page/one+1:", full: true, more: false,
            collections: [LibraryCollection(uid: id, name: Field(v: "Remote", t: stamp))], items: [])
        XCTAssertTrue(try store.apply(page, from: "A", since: nil))
        let revision = try store.revision()
        XCTAssertFalse(try store.apply(page, from: "B", since: nil))
        XCTAssertEqual(try store.revision(), revision)
        XCTAssertEqual(Set(try store.shelf().ordered.map(\.name)), ["Local", "Remote"])

        let delta = LibraryPage(cursor: "delta-opaque?", full: false, more: false, collections: [], items: [])
        XCTAssertFalse(try store.apply(delta, from: "A", since: page.cursor))
        XCTAssertEqual(try store.progress("A").pull, delta.cursor)
        XCTAssertEqual(try store.progress("B").pull, page.cursor)
    }

    private func makeDisk() throws -> Disk {
        try Disk(root: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
    }
}
