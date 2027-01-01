import Foundation
import XCTest
@testable import Slipstream

/// ACCOUNT_AND_ALL.md: folders, All with your devices, and switching Google accounts.
final class AllAndAccountTests: XCTestCase {
    private let writer = String(repeating: "a", count: 64)
    private let all = LibraryState.allUID

    // MARK: - Section 1: what All-only items send on each route

    func testAllOnlyItemsTravelOnlyOverTheLocalNetworkUntilAllIsBackedUp() throws {
        XCTAssertFalse(SyncRoute.lan.followsBackup)
        XCTAssertTrue(SyncRoute.drive.followsBackup)
        XCTAssertTrue(SyncRoute.hub.followsBackup)

        let author = String(repeating: "c", count: 16)
        let first = LibraryClock.at(1, 0, author), later = LibraryClock.at(2, 0, author)
        let uid = String(repeating: "1", count: 32)
        var state = LibraryState(replica: String(repeating: "b", count: 32))
        state.apply(LibraryPage(cursor: "1", full: true, more: false, collections: [], items: [
            Slipstream.LibraryItem(uid: uid, content: Field(v: LibraryContent(kind: "text", text: "Only in All"), t: first),
                                   membership: [all: Field(v: true, t: first)])
        ]), now: 10)
        let row = try XCTUnwrap(state.items[uid])

        // All is not backed up by default: the local network gets it, Drive and the hub get nothing.
        XCTAssertFalse(state.backedUp(all))
        XCTAssertEqual(state.outgoing(row, route: .lan)?.content?.v.text, "Only in All")
        XCTAssertEqual(state.outgoing(row, route: .lan)?.membership?.keys.sorted(), [all])
        XCTAssertNil(state.outgoing(row, route: .drive))
        XCTAssertNil(state.outgoing(row, route: .hub))
        XCTAssertTrue(state.isWithheldForCloud(row))

        // Someone turns All's backup on: Drive and the hub get it too.
        state.apply(LibraryPage(cursor: "2", full: false, more: false,
                                collections: [LibraryCollection(uid: all, cloud: Field(v: true, t: later))], items: []), now: 10)
        XCTAssertTrue(state.backedUp(all))
        XCTAssertEqual(state.outgoing(row, route: .drive)?.content?.v.text, "Only in All")
        XCTAssertEqual(state.outgoing(row, route: .hub)?.membership?.keys.sorted(), [all])
        XCTAssertNil(state.collections[all]?.name)
        XCTAssertNil(state.collections[all]?.sources)

        // All kept on this device: nothing about All-only items leaves, on any route.
        state.privateCollections = [all]
        XCTAssertNil(state.outgoing(row, route: .lan))
        XCTAssertNil(state.outgoing(row, route: .drive))
        XCTAssertNil(state.outgoing(row, route: .hub))
    }

    func testAllOnlyItemsReachDriveAndTheHubOnlyWhenAllIsBackedUp() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")), writer: writer)
        try store.migrate()
        let work = try category(store, "Work")
        let uid = try add(store, "Kept in All", to: work)
        _ = try edit(store, "shelf/items/\(uid)/update", ["remove_category": work])

        // Removed from its last collection, the item stays in All and goes over the local network with its words.
        let shelf = try store.shelf()
        XCTAssertEqual(shelf.items[uid]?.inAll, true)
        XCTAssertEqual(shelf.items[uid]?.effectiveCategories ?? [], [])
        let lanRow = try XCTUnwrap(lan(store).1.first { $0.uid == uid })
        XCTAssertEqual(lanRow.content?.v.text, "Kept in All")
        XCTAssertEqual(lanRow.membership?[all]?.v, true)
        XCTAssertEqual(lanRow.membership?[work]?.v, false)

        // Drive and the hub only learn it left Work: no words, no All membership.
        let engine = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        let driveRow = try XCTUnwrap(try driveItems(fake).first { $0.uid == uid })
        XCTAssertNil(driveRow.content)
        XCTAssertNil(driveRow.membership?[all])
        let hubBefore = try await hubItems(engine, after: 0)
        XCTAssertNil(hubBefore.first { $0.uid == uid }?.content)
        XCTAssertNil(hubBefore.first { $0.uid == uid }?.membership?[all])

        // Turning All's backup on sends All's record (no name) and the item with its words.
        let beforeOn = try store.revision()
        let turnedOn = try edit(store, "shelf/categories/all/update", ["cloud": true])
        XCTAssertTrue(turnedOn.isAllCloudBackedUp)
        XCTAssertTrue(turnedOn.isAllShared)
        XCTAssertNil(turnedOn.categories[all])
        let allRecord = try XCTUnwrap(lan(store).0.first { $0.uid == all })
        XCTAssertEqual(allRecord.cloud?.v, true)
        XCTAssertNil(allRecord.name)
        _ = try edit(store, "shelf/items/\(uid)/update", ["title": "Backed up"])
        let hubAfter = try await hubItems(engine, after: beforeOn)
        XCTAssertEqual(hubAfter.first { $0.uid == uid }?.content?.v.text, "Kept in All")
        _ = try await engine.sync()
        let backedUp = try XCTUnwrap(try driveItems(fake).first { $0.uid == uid })
        XCTAssertEqual(backedUp.content?.v.text, "Kept in All")
        XCTAssertEqual(backedUp.membership?[all]?.v, true)
        XCTAssertTrue(try driveCollections(fake).contains { $0.uid == all && $0.cloud?.v == true })
    }

    // MARK: - Section 0: place actions and Delete everywhere

    func testRemovingFromAllIsStampedAndReachesYourOtherDevices() throws {
        let (store, other) = try twoStores()
        let work = try category(store, "Work")
        let uid = try add(store, "Work note", to: work)
        let added = try XCTUnwrap(lan(store).1.first { $0.uid == uid })
        XCTAssertEqual(added.membership?.keys.sorted(), [all, work].sorted())

        let beforeRemove = try store.revision()
        let removed = try edit(store, "shelf/items/\(uid)/update", ["remove_category": all])
        XCTAssertEqual(removed.items[uid]?.inAll, false)
        XCTAssertEqual(removed.counts().all, 0)
        XCTAssertEqual(removed.places(of: try XCTUnwrap(removed.items[uid])), [work])
        let row = try XCTUnwrap(lan(store, after: beforeRemove).1.first { $0.uid == uid })
        XCTAssertEqual(row.membership?[all]?.v, false)
        XCTAssertGreaterThan(row.membership?[all]?.t ?? "", added.membership?[all]?.t ?? "")
        XCTAssertNotEqual(row.deleted?.v, true)

        let (cols, rows) = try lan(store)
        _ = try other.apply(LibraryPage(cursor: "1", full: true, more: false, collections: cols, items: rows),
                            from: "phone", since: nil)
        let seen = try other.shelf()
        XCTAssertEqual(seen.items[uid]?.inAll, false)
        XCTAssertEqual(seen.items[uid]?.effectiveCategories, [work])
        XCTAssertEqual(seen.counts().all, 0)
    }

    func testDeleteInAPlaceRemovesItFromThatPlaceOnly() throws {
        let store = try makeStore()
        let work = try category(store, "Work")
        let uid = try add(store, "Work note", to: work)

        // Delete inside the last collection: it stays in All.
        let fromWork = try edit(store, "shelf/items/\(uid)/delete", ["place": work])
        XCTAssertEqual(fromWork.items[uid]?.inAll, true)
        XCTAssertEqual(fromWork.items[uid]?.effectiveCategories ?? [], [])
        let kept = try XCTUnwrap(lan(store).1.first { $0.uid == uid })
        XCTAssertNotEqual(kept.deleted?.v, true)
        XCTAssertEqual(kept.membership?[work]?.v, false)

        // Then in All: it is in no place any more, so it is deleted with a stamp that syncs.
        let fromAll = try edit(store, "shelf/items/\(uid)/delete", ["place": all])
        XCTAssertNil(fromAll.items[uid])
        let gone = try XCTUnwrap(lan(store).1.first { $0.uid == uid })
        XCTAssertEqual(gone.deleted?.v, true)
        XCTAssertNil(gone.content)

        // Delete in All keeps it in its collections.
        let second = try add(store, "Second note", to: work)
        let outOfAll = try edit(store, "shelf/items/\(second)/delete", ["place": all])
        XCTAssertEqual(outOfAll.items[second]?.inAll, false)
        XCTAssertEqual(outOfAll.items[second]?.effectiveCategories, [work])
        XCTAssertNotEqual(try lan(store).1.first { $0.uid == second }?.deleted?.v, true)

        // An item captured into Grain was never in All: deleting it from Grain deletes it.
        let grain = try category(store, "Grain")
        let spoken = try add(store, "Spoken words", to: grain)
        XCTAssertEqual(try store.shelf().items[spoken]?.inAll, false)
        XCTAssertNil(try lan(store).1.first { $0.uid == spoken }?.membership?[all])
        let fromGrain = try edit(store, "shelf/items/\(spoken)/delete", ["place": grain])
        XCTAssertNil(fromGrain.items[spoken])
        XCTAssertEqual(try lan(store).1.first { $0.uid == spoken }?.deleted?.v, true)
    }

    func testItemsOfADeletedCollectionAreInAllAgain() throws {
        let author = String(repeating: "c", count: 16)
        func at(_ time: Int64) -> String { LibraryClock.at(time, 0, author) }
        let work = String(repeating: "2", count: 32), uid = String(repeating: "1", count: 32)
        var state = LibraryState(replica: String(repeating: "b", count: 32))
        state.apply(LibraryPage(cursor: "1", full: true, more: false,
                                collections: [LibraryCollection(uid: work, name: Field(v: "Work", t: at(1)))], items: [
            Slipstream.LibraryItem(uid: uid, content: Field(v: LibraryContent(kind: "text", text: "Filed"), t: at(1)),
                                   membership: [work: Field(v: true, t: at(1)), all: Field(v: false, t: at(2))])
        ]), now: 10)
        XCTAssertEqual(state.places(of: try XCTUnwrap(state.items[uid])), [work])

        state.apply(LibraryPage(cursor: "2", full: false, more: false,
                                collections: [LibraryCollection(uid: work, deleted: Field(v: true, t: at(3)))], items: []), now: 10)
        XCTAssertEqual(state.places(of: try XCTUnwrap(state.items[uid])), [all])
        XCTAssertEqual(state.shelf().items[uid]?.inAll, true)

        // Taking it out of All afterwards leaves it in no place.
        state.apply(LibraryPage(cursor: "3", full: false, more: false, collections: [],
                                items: [Slipstream.LibraryItem(uid: uid, membership: [all: Field(v: false, t: at(4))])]), now: 10)
        XCTAssertEqual(state.places(of: try XCTUnwrap(state.items[uid])), [])
    }

    func testAddingToACollectionAfterPreviousCollectionWasDeletedKeepsItemInAll() throws {
        let (store, other) = try twoStores()
        let work = try category(store, "Work")
        let ideas = try category(store, "Ideas")
        let uid = try add(store, "Returned to All", to: work)
        _ = try edit(store, "shelf/items/\(uid)/delete", ["place": all])
        _ = try edit(store, "shelf/categories/\(work)/delete")
        XCTAssertEqual(try store.shelf().items[uid]?.inAll, true)

        let afterAdd = try edit(store, "shelf/items/\(uid)/update", ["add_category": ideas])
        XCTAssertEqual(afterAdd.items[uid]?.inAll, true)
        XCTAssertEqual(afterAdd.items[uid]?.effectiveCategories, [ideas])

        let (cols, rows) = try lan(store)
        _ = try other.apply(LibraryPage(cursor: "1", full: true, more: false, collections: cols, items: rows),
                            from: "phone", since: nil)
        XCTAssertEqual(try other.shelf().items[uid]?.inAll, true)
        XCTAssertEqual(try other.shelf().items[uid]?.effectiveCategories, [ideas])
    }

    func testADeleteOnAnotherDeviceLeavesTheItemInAPrivateCollectionHere() throws {
        let (store, other) = try twoStores()
        func send(_ from: LibraryStore, to target: LibraryStore) throws {
            let (cols, rows) = try lan(from)
            _ = try target.apply(LibraryPage(cursor: "1", full: true, more: false, collections: cols, items: rows),
                                 from: UUID().uuidString, since: nil) // a whole library each time
        }
        func find(_ inStore: LibraryStore, _ text: String) throws -> Clip? {
            try inStore.shelf().items.values.first { $0.text == text }
        }
        let work = try category(other, "Work")
        let ideas = try category(other, "Ideas")
        let names = ["edit_star", "move_out", "add_shared", "reshare_col", "remove_last", "delete_col"]
        var oldIDs: [String: String] = [:]
        for name in names { oldIDs[name] = try add(other, name, to: work) }
        try send(other, to: store)
        let personal = try category(store, "Personal", ["shared": false])
        let personal2 = try category(store, "Personal2", ["shared": false])
        for name in ["edit_star", "move_out", "add_shared", "reshare_col", "remove_last"] {
            let uid = try XCTUnwrap(oldIDs[name])
            _ = try edit(store, "shelf/items/\(uid)/update", ["add_category": personal])
        }
        _ = try edit(store, "shelf/items/\(try XCTUnwrap(oldIDs["delete_col"]))/update", ["add_category": personal2])

        for name in names {
            let uid = try XCTUnwrap(oldIDs[name])
            _ = try other.edit(Mutation(path: "shelf/items/\(uid)/delete", body: nil), now: Date().addingTimeInterval(5))
        }
        // Deliver the delete twice over LAN and once through cloud merge.
        try send(other, to: store)
        try send(other, to: store)
        let (cloudCols, cloudItems) = try lan(other)
        try store.applyCloud(collections: cloudCols, items: cloudItems, identities: Set(cloudCols.map(\.uid)))

        var copies: [String: String] = [:]
        let shelfAfterDelete = try store.shelf()
        for name in names {
            let matches = shelfAfterDelete.items.values.filter { $0.text == name }
            XCTAssertEqual(matches.count, 1)
            let copy = try XCTUnwrap(matches.first)
            XCTAssertNotEqual(copy.id, oldIDs[name])
            XCTAssertEqual(copy.inAll, false)
            XCTAssertEqual(copy.effectiveCategories, [name == "delete_col" ? personal2 : personal])
            copies[name] = copy.id
        }
        try send(store, to: other)
        XCTAssertTrue(try other.shelf().items.isEmpty)

        // Edit and star stay private and never revive the deleted item on other.
        let editCopy = try XCTUnwrap(copies["edit_star"])
        _ = try edit(store, "shelf/items/\(editCopy)/update", ["title": "Private title", "favorite": true])
        try send(store, to: other)
        XCTAssertTrue(try other.shelf().items.isEmpty)

        // Leaving its last private collection ends it locally without touching other.
        let removeCopy = try XCTUnwrap(copies["remove_last"])
        XCTAssertNil(try edit(store, "shelf/items/\(removeCopy)/delete", ["place": personal]).items[removeCopy])
        try send(other, to: store)
        try send(store, to: other)
        XCTAssertNil(try find(store, "remove_last"))
        XCTAssertTrue(try other.shelf().items.isEmpty)

        // Deleting a private collection returns its copy to All locally without reviving anything on other.
        _ = try edit(store, "shelf/categories/\(personal2)/delete")
        let afterColDel = try XCTUnwrap(try find(store, "delete_col"))
        XCTAssertEqual(afterColDel.inAll, true)
        XCTAssertTrue(afterColDel.effectiveCategories.isEmpty)
        try send(store, to: other)
        XCTAssertTrue(try other.shelf().items.isEmpty)

        // Moving to shared Ideas sends only the copy in Ideas (not Work or All).
        let moveCopy = try XCTUnwrap(copies["move_out"])
        _ = try edit(store, "shelf/items/\(moveCopy)/update", ["category": ideas])
        try send(store, to: other)
        let otherMoved = try XCTUnwrap(try find(other, "move_out"))
        XCTAssertEqual(otherMoved.id, moveCopy)
        XCTAssertEqual(otherMoved.effectiveCategories, [ideas])
        XCTAssertEqual(otherMoved.inAll, false)

        // Adding to shared Ideas sends only the copy in Ideas (not Work or All).
        let addCopy = try XCTUnwrap(copies["add_shared"])
        _ = try edit(store, "shelf/items/\(addCopy)/update", ["add_category": ideas])
        try send(store, to: other)
        let otherAdded = try XCTUnwrap(try find(other, "add_shared"))
        XCTAssertEqual(otherAdded.id, addCopy)
        XCTAssertEqual(otherAdded.effectiveCategories, [ideas])
        XCTAssertEqual(otherAdded.inAll, false)

        // Sharing Personal sends only the remaining copies in Personal (not Work or All).
        _ = try edit(store, "shelf/categories/\(personal)/update", ["shared": true])
        try send(store, to: other)
        let resharedCopy = try XCTUnwrap(copies["reshare_col"])
        let otherReshared = try XCTUnwrap(try find(other, "reshare_col"))
        XCTAssertEqual(otherReshared.id, resharedCopy)
        XCTAssertEqual(otherReshared.effectiveCategories, [personal])
        XCTAssertEqual(otherReshared.inAll, false)
        let otherEdited = try XCTUnwrap(try find(other, "edit_star"))
        XCTAssertEqual(otherEdited.id, editCopy)
        XCTAssertEqual(otherEdited.custom_title, "Private title")
        XCTAssertTrue(otherEdited.favorite)
        XCTAssertEqual(otherEdited.effectiveCategories, [personal])
        XCTAssertEqual(otherEdited.inAll, false)
        XCTAssertNil(try find(other, "remove_last"))
        XCTAssertNil(try find(other, "delete_col"))
        XCTAssertEqual(try other.shelf().items.values.compactMap(\.text).sorted(),
                       ["add_shared", "edit_star", "move_out", "reshare_col"])
    }

    func testADeleteOnAnotherDeviceLeavesTheItemInAPrivateAllHere() throws {
        let (store, other) = try twoStores()
        func send(_ from: LibraryStore, to target: LibraryStore) throws {
            let (cols, rows) = try lan(from)
            _ = try target.apply(LibraryPage(cursor: "1", full: true, more: false, collections: cols, items: rows),
                                 from: UUID().uuidString, since: nil)
        }
        let work = try category(other, "Work")
        let clip = try add(other, "all private copy", to: work)
        try send(other, to: store)
        _ = try edit(store, "shelf/categories/all/update", ["shared": false])

        _ = try other.edit(Mutation(path: "shelf/items/\(clip)/delete", body: nil), now: Date().addingTimeInterval(5))
        try send(other, to: store)
        try send(other, to: store)
        XCTAssertNil(try store.shelf().items[clip])
        let copy = try XCTUnwrap(try store.shelf().items.values.first { $0.text == "all private copy" })
        XCTAssertNotEqual(copy.id, clip)
        XCTAssertEqual(copy.inAll, true)
        XCTAssertTrue(copy.effectiveCategories.isEmpty)

        // Starring in private All stays local; sharing All sends only the copy in All (not Work).
        _ = try edit(store, "shelf/items/\(copy.id)/update", ["favorite": true])
        try send(store, to: other)
        XCTAssertTrue(try other.shelf().items.isEmpty)

        _ = try edit(store, "shelf/categories/all/update", ["shared": true])
        try send(store, to: other)
        let otherCopy = try XCTUnwrap(try other.shelf().items.values.first { $0.text == "all private copy" })
        XCTAssertEqual(otherCopy.id, copy.id)
        XCTAssertEqual(otherCopy.inAll, true)
        XCTAssertTrue(otherCopy.effectiveCategories.isEmpty)
        XCTAssertTrue(otherCopy.favorite)
    }

    func testAddingDirectlyToPrivateCollectionKeepsItemOutOfAllAndPrivate() throws {
        let store = try makeStore()
        let personal = try category(store, "Personal", ["shared": false])
        let uid = try add(store, "Secret note", to: personal)
        let shelf = try store.shelf()
        XCTAssertEqual(shelf.items[uid]?.inAll, false)
        XCTAssertEqual(shelf.items[uid]?.effectiveCategories, [personal])
        let (cols, rows) = try lan(store)
        XCTAssertTrue(cols.isEmpty)
        XCTAssertTrue(rows.isEmpty)

        // Removing the item from its only private collection deletes it locally without leaking All.
        let afterRemove = try edit(store, "shelf/items/\(uid)/delete", ["place": personal])
        XCTAssertNil(afterRemove.items[uid])
        let (colsAfter, rowsAfter) = try lan(store)
        XCTAssertTrue(colsAfter.isEmpty)
        XCTAssertTrue(rowsAfter.isEmpty)
    }

    func testWithdrawingAnItemDoesNotRewindPrivateMembershipStamp() throws {
        var state = LibraryState(replica: String(repeating: "b", count: 32))
        let work = String(repeating: "1", count: 32)
        let personal = String(repeating: "2", count: 32)
        let uid = String(repeating: "3", count: 32)
        func at(_ ms: Int64) -> String { LibraryClock.at(ms, 0, writer) }
        state.privateCollections = [personal]
        _ = state.applyTracking(LibraryPage(cursor: "1", full: false, more: false,
                                            collections: [
                                                LibraryCollection(uid: work, name: Field(v: "Work", t: at(1)), deleted: Field(v: false, t: at(1))),
                                                LibraryCollection(uid: personal, name: Field(v: "Personal", t: at(1)), deleted: Field(v: false, t: at(1))),
                                            ],
                                            items: [Slipstream.LibraryItem(
                                                uid: uid,
                                                content: Field(v: LibraryContent(kind: "text", text: "secret"), t: at(1)),
                                                deleted: Field(v: false, t: at(1)),
                                                membership: [work: Field(v: true, t: at(1)), personal: Field(v: true, t: at(5))]
                                            )]), now: 10, local: true)
        state.apply(LibraryPage(cursor: "2", full: false, more: false, collections: [],
                                items: [Slipstream.LibraryItem(uid: uid, withdrawn: Field(v: true, t: at(9)))]), now: 10)
        XCTAssertNil(state.shelf().items[uid])
        XCTAssertEqual(state.items[uid]?.membership?[personal]?.t, at(5))
    }

    func testLeavingACollectionMadePrivateHereNeverDeletesAnotherDevicesItem() throws {
        let (store, other) = try twoStores()
        let work = try category(other, "Work")
        let uid = try add(other, "from the other phone", to: work)
        let ideas = try category(other, "Ideas")
        let second = try add(other, "second", to: work)
        // Drive does not say that the other device has them in All too.
        let (cols, rows) = try lan(other)
        let told = rows.map { row in
            var row = row
            row.membership?[all] = nil
            return row
        }
        try store.applyCloud(collections: cols.filter { $0.uid != all }, items: told, identities: Set(cols.map(\.uid)))
        _ = try edit(store, "shelf/categories/\(work)/update", ["shared": false])

        // Being only in a private collection here does not prove that no other device has it in All.
        let after = try edit(store, "shelf/items/\(uid)/delete", ["place": work])
        XCTAssertEqual(after.items[uid]?.inAll, true)
        _ = try edit(store, "shelf/items/\(second)/update", ["add_category": ideas])
        _ = try edit(store, "shelf/categories/\(work)/update", ["shared": true])
        var sent: [Slipstream.LibraryItem] = []
        try store.visitCloudRows(collections: false, collection: { _ in }, item: { sent.append($0) })
        XCTAssertFalse(sent.contains { $0.deleted?.v == true })
        let (_, network) = try lan(store)
        XCTAssertFalse(network.contains { $0.deleted?.v == true || $0.membership?[all] != nil })
        XCTAssertEqual(network.first { $0.uid == second }?.membership?.filter { $0.value.v }.keys.sorted(), [work, ideas].sorted())
    }

    func testDriveItemWithoutAllStaysOutOfAllAndSharingPrivateCollectionLeavesAllAbsent() throws {
        let (store, other) = try twoStores()
        let work = try category(other, "Work")
        let driveUID = try add(other, "from drive", to: work)
        let colDelUID = try add(other, "collection deleted", to: work)
        let toldUID = try add(other, "told all later", to: work)
        let (cols, rows) = try lan(other)
        let withoutAll = rows.map { row -> Slipstream.LibraryItem in
            var row = row
            row.membership?[all] = nil
            return row
        }
        try store.applyCloud(collections: cols.filter { $0.uid != all }, items: withoutAll,
                             identities: Set(cols.map(\.uid)))

        // Absent `all` stays out of All while in its collection, matching computers and Android.
        let initial = try store.shelf()
        XCTAssertEqual(initial.items[driveUID]?.inAll, false)
        XCTAssertEqual(initial.items[colDelUID]?.inAll, false)
        XCTAssertEqual(initial.items[toldUID]?.inAll, false)

        // Removing from the last known collection returns it to All locally without stamping deleted = true.
        let afterLeave = try edit(store, "shelf/items/\(driveUID)/delete", ["place": work])
        XCTAssertEqual(afterLeave.items[driveUID]?.inAll, true)
        let (_, lanAfterLeave) = try lan(store)
        XCTAssertNotEqual(lanAfterLeave.first { $0.uid == driveUID }?.deleted?.v, true)

        // When told `all: true` later (e.g. over LAN), it enters All.
        let toldRow = try XCTUnwrap(rows.first { $0.uid == toldUID })
        _ = try store.apply(LibraryPage(cursor: "lan.1", full: false, more: false, collections: [], items: [toldRow]),
                            from: "pc", since: nil)
        XCTAssertEqual(try store.shelf().items[toldUID]?.inAll, true)

        // Deleting the last collection returns remaining absent-all items to All.
        _ = try edit(store, "shelf/categories/\(work)/delete")
        XCTAssertEqual(try store.shelf().items[colDelUID]?.inAll, true)

        // Sharing a private collection leaves `all` absent, and removing the local item later deletes it.
        let personal = try category(store, "Personal", ["shared": false])
        let secret = try add(store, "private first", to: personal)
        _ = try edit(store, "shelf/categories/\(personal)/update", ["shared": true])
        XCTAssertEqual(try store.shelf().items[secret]?.inAll, false)
        let (_, sharedRows) = try lan(store)
        let sharedRow = try XCTUnwrap(sharedRows.first { $0.uid == secret })
        XCTAssertNil(sharedRow.membership?[all])
        XCTAssertNil(try edit(store, "shelf/items/\(secret)/delete", ["place": personal]).items[secret])
        XCTAssertEqual(try lan(store).1.first { $0.uid == secret }?.deleted?.v, true)
    }

    func testPendingDeletionProjectionAndUndoToastWordsMatchAndroid() {
        var shelf = Shelf()
        shelf.categories["work"] = Category(id: "work", name: "Work", color: "#1A2B45", order: 0, updated: 1)
        shelf.categories["ideas"] = Category(id: "ideas", name: "Ideas", color: "#1B3328", order: 1, updated: 1)
        let inBoth = Clip(id: "a", kind: "text", category: "work", text: "a", size: 1, created: 1, updated: 1,
                          favorite: false, has_file: false, has_thumb: false, categories: ["work"], inAll: true)
        let onlyWork = Clip(id: "b", kind: "text", category: "work", text: "b", size: 1, created: 2, updated: 2,
                            favorite: false, has_file: false, has_thumb: false, categories: ["work"], inAll: false)
        let twoCols = Clip(id: "c", kind: "text", category: "work", text: "c", size: 1, created: 3, updated: 3,
                           favorite: false, has_file: false, has_thumb: false, categories: ["work", "ideas"], inAll: false)
        shelf.items = ["a": inBoth, "b": onlyWork, "c": twoCols]

        XCTAssertEqual(PendingDeletion.toastMessage(clips: [inBoth], place: "work", in: shelf), "Removed")
        XCTAssertEqual(PendingDeletion.toastMessage(clips: [onlyWork], place: "work", in: shelf), "Deleted")
        XCTAssertEqual(PendingDeletion.toastMessage(clips: [inBoth], place: nil, in: shelf), "Deleted")
        XCTAssertEqual(PendingDeletion.toastMessage(clips: [inBoth, twoCols], place: "work", in: shelf), "2 removed")
        XCTAssertEqual(PendingDeletion.toastMessage(clips: [inBoth, twoCols], place: nil, in: shelf), "2 deleted")

        // Clear leaves starred and protected items alone.
        var kept = shelf
        kept.items["a"]?.favorite = true
        kept.items["c"]?.secret = "password"
        XCTAssertEqual(PendingDeletion.cleared("work", in: shelf).ids, ["a", "b", "c"])
        XCTAssertEqual(PendingDeletion.cleared("work", in: kept).ids, ["b"])
        XCTAssertEqual(PendingDeletion.cleared("work", in: kept).kept, 2)
        XCTAssertEqual(PendingDeletion.cleared("ideas", in: shelf).ids, ["c"])

        // Removing from non-last place hides only from that place without touching All.
        let removedWork = shelf.applying(PendingDeletion(target: .items(ids: ["a"], place: "work"), message: "Removed"))
        XCTAssertEqual(removedWork.items["a"]?.inAll, true)
        XCTAssertEqual(removedWork.items["a"]?.effectiveCategories ?? [], [])

        // Removing from last place hides item completely.
        let removedLast = shelf.applying(PendingDeletion(target: .items(ids: ["b"], place: "work"), message: "Deleted"))
        XCTAssertNil(removedLast.items["b"])

        // Deleting everywhere hides all selected items.
        let removedMulti = shelf.applying(PendingDeletion(target: .items(ids: ["a", "c"], place: nil), message: "2 deleted"))
        XCTAssertNil(removedMulti.items["a"])
        XCTAssertNil(removedMulti.items["c"])
        XCTAssertNotNil(removedMulti.items["b"])

        // Deleting a collection hides it and returns last-place items to All.
        let deletedCol = shelf.applying(PendingDeletion(target: .category(id: "work", name: "Work"), message: "Deleted"))
        XCTAssertNil(deletedCol.categories["work"])
        XCTAssertEqual(deletedCol.items["b"]?.inAll, true)
        XCTAssertEqual(deletedCol.items["b"]?.effectiveCategories ?? [], [])
        XCTAssertEqual(deletedCol.items["c"]?.inAll, false)
        XCTAssertEqual(deletedCol.items["c"]?.effectiveCategories, ["ideas"])
    }

    func testMirroredItemLeavingPrivateCollectionNeverDeletesOrStripsAll() throws {
        let disk = try Disk(root: try directory())
        var mirror = Shelf()
        mirror.categories["cat-work"] = Category(id: "cat-work", name: "Work", order: 1, updated: 1_000)
        let first = "it-000000000001-123456789abc"
        let second = "it-000000000002-123456789abd"
        mirror.items[first] = Clip(id: first, kind: "text", category: "cat-work", text: "from computer",
            size: 13, created: 1_000, updated: 1_000, favorite: false, has_file: false, has_thumb: false)
        mirror.items[second] = Clip(id: second, kind: "text", category: "cat-work", text: "second from computer",
            size: 20, created: 1_000, updated: 1_000, favorite: false, has_file: false, has_thumb: false)
        try disk.save(mirror, "shelf.json")
        let store = LibraryStore(disk: disk, writer: writer)
        try store.migrate()

        let ideas = try category(store, "Ideas")
        _ = try edit(store, "shelf/categories/cat-work/update", ["shared": false])

        // Timestamp-0 baseline meta_t is from the mirrored PC, not created here: leaving Work never deletes it,
        // and adding it to Ideas or sharing Work again never stamps all = false.
        let after = try edit(store, "shelf/items/\(first)/delete", ["place": "cat-work"])
        XCTAssertEqual(after.items[first]?.inAll, true)
        _ = try edit(store, "shelf/items/\(second)/update", ["add_category": ideas])
        _ = try edit(store, "shelf/categories/cat-work/update", ["shared": true])
        var sent: [Slipstream.LibraryItem] = []
        try store.visitCloudRows(collections: false, collection: { _ in }, item: { sent.append($0) })
        XCTAssertFalse(sent.contains { $0.deleted?.v == true })
        let (_, network) = try lan(store)
        XCTAssertFalse(network.contains { $0.deleted?.v == true || $0.membership?[all] != nil })
    }

    func testLeavingSharedCollectionOverDriveDoesNotEnterPrivateAll() throws {
        let (store, other) = try twoStores()
        _ = try edit(store, "shelf/categories/all/update", ["shared": false])
        let work = try category(other, "Work")
        let leaving = try add(other, "leaves work", to: work)
        let localLeave = try add(other, "removed here", to: work)
        let deletedCol = try category(other, "Gone")
        let inDeletedCol = try add(other, "gone collection", to: deletedCol)

        func sendDrive(_ from: LibraryStore, to target: LibraryStore) throws {
            let (cols, rows) = try lan(from)
            let stripped = rows.map { row -> Slipstream.LibraryItem in
                var row = row
                row.membership?[all] = nil
                return row
            }
            try target.applyCloud(collections: cols.filter { $0.uid != all }, items: stripped,
                                  identities: Set(cols.map(\.uid)))
        }

        try sendDrive(other, to: store)
        XCTAssertEqual(try store.shelf().items[leaving]?.inAll, false)
        XCTAssertEqual(try store.shelf().items[leaving]?.effectiveCategories, [work])

        // 1. Other device removes `leaving` from Work (keeping it in All there): Drive sends Work = false without All.
        _ = try other.edit(Mutation(path: "shelf/items/\(leaving)/delete",
                                    body: try JSONSerialization.data(withJSONObject: ["place": work])),
                           now: Date().addingTimeInterval(5))
        try sendDrive(other, to: store)
        XCTAssertEqual(try other.shelf().items[leaving]?.inAll, true)
        XCTAssertNil(try store.shelf().items[leaving])

        // 2. Other device deletes shared Gone: does not push `inDeletedCol` into private All here.
        _ = try other.edit(Mutation(path: "shelf/categories/\(deletedCol)/delete", body: nil),
                           now: Date().addingTimeInterval(6))
        try sendDrive(other, to: store)
        XCTAssertEqual(try other.shelf().items[inDeletedCol]?.inAll, true)
        XCTAssertNil(try store.shelf().items[inDeletedCol])

        // 3. Removing another device's Drive item from its last collection here while All is private hides it locally
        //    without stamping deleted = true (so the other device keeps it in All).
        _ = try edit(store, "shelf/items/\(localLeave)/delete", ["place": work])
        XCTAssertNil(try store.shelf().items[localLeave])
        try sendDrive(store, to: other)
        XCTAssertEqual(try other.shelf().items[localLeave]?.inAll, true)
        XCTAssertTrue(try other.shelf().items[localLeave]?.effectiveCategories.isEmpty == true)

        // 4. Deleting a local private collection still returns its own item to local private All.
        let personal = try category(store, "Personal", ["shared": false])
        let localSecret = try add(store, "stays local", to: personal)
        _ = try edit(store, "shelf/categories/\(personal)/delete")
        XCTAssertEqual(try store.shelf().items[localSecret]?.inAll, true)
        XCTAssertTrue(try store.shelf().items[localSecret]?.effectiveCategories.isEmpty == true)
    }

    func testAliasJoinWithDeletedRecordAndCollectionRemappingSplitPrivateCopyOnce() throws {
        let store = try makeStore()
        let remote = String(repeating: "b", count: 16)
        let t1 = LibraryClock.at(1_000, 0, remote)
        let t3 = LibraryClock.at(LibraryClock.wallTime() + 60_000, 0, remote)
        let work1 = String(repeating: "1", count: 32)
        let work2 = String(repeating: "0", count: 32)
        let deadUID = String(repeating: "2", count: 32)
        let liveUID = String(repeating: "3", count: 32)

        _ = try store.apply(LibraryPage(cursor: "1", full: false, more: false,
            collections: [
                LibraryCollection(uid: work1, name: Field(v: "Work", t: t1), deleted: Field(v: false, t: t1))
            ],
            items: [
                Slipstream.LibraryItem(uid: liveUID,
                    content: Field(v: LibraryContent(kind: "text", text: "keep privately"), t: t1),
                    deleted: Field(v: false, t: t1),
                    membership: [work1: Field(v: true, t: t1)],
                    origin: "PC", meta_t: t1, created: 1_000)
            ]), from: "pc", since: nil)
        let personal = try category(store, "Personal", ["shared": false])
        _ = try edit(store, "shelf/items/\(liveUID)/update", ["add_category": personal])
        _ = try store.apply(LibraryPage(cursor: "2", full: false, more: false, collections: [],
            items: [
                Slipstream.LibraryItem(uid: deadUID, deleted: Field(v: true, t: t3),
                    membership: [work1: Field(v: true, t: t1)])
            ]), from: "pc", since: "1")

        // 1. Alias join uniting liveUID (held in private Personal) with already-deleted deadUID splits once.
        let join = Slipstream.LibraryItem(uid: deadUID, deleted: Field(v: true, t: t3), aliases: [liveUID])
        _ = try store.apply(LibraryPage(cursor: "3", full: false, more: false, collections: [], items: [join]),
                            from: "pc", since: "2")
        _ = try store.apply(LibraryPage(cursor: "4", full: false, more: false, collections: [], items: [join]),
                            from: "pc", since: "3")

        // 2. Remapping work1 onto work2 afterwards must not split the copy a second time.
        _ = try store.apply(LibraryPage(cursor: "5", full: false, more: false,
            collections: [
                LibraryCollection(uid: work2, name: Field(v: "Work", t: t1), deleted: Field(v: false, t: t1),
                                  aliases: [work1])
            ], items: []), from: "pc", since: "4")

        let matches = try store.shelf().items.values.filter { $0.text == "keep privately" }
        XCTAssertEqual(matches.count, 1)
        let copy = try XCTUnwrap(matches.first)
        XCTAssertNotEqual(copy.id, liveUID)
        XCTAssertNotEqual(copy.id, deadUID)
        XCTAssertEqual(copy.inAll, false)
        XCTAssertEqual(copy.effectiveCategories, [personal])
        let (_, lanItems) = try lan(store)
        XCTAssertFalse(lanItems.contains { $0.uid == copy.id })
        var cloudItems: [Slipstream.LibraryItem] = []
        try store.visitCloudRows(collections: false, collection: { _ in }, item: { cloudItems.append($0) })
        XCTAssertFalse(cloudItems.contains { $0.uid == copy.id })
    }

    func testDeleteEverywhereStampsADeleteThatReachesYourOtherDevices() throws {
        let (store, other) = try twoStores()
        let work = try category(store, "Work")
        let ideas = try category(store, "Ideas")
        let uid = try add(store, "In three places", to: work)
        let both = try edit(store, "shelf/items/\(uid)/update", ["add_category": ideas])
        let places = both.places(of: try XCTUnwrap(both.items[uid]))
        XCTAssertEqual(places.first, all)
        XCTAssertEqual(Set(places), [all, work, ideas])
        let first = try lan(store)
        _ = try other.apply(LibraryPage(cursor: "1", full: true, more: false, collections: first.0, items: first.1),
                            from: "phone", since: nil)
        XCTAssertNotNil(try other.shelf().items[uid])

        let beforeDelete = try store.revision()
        let deleted = try edit(store, "shelf/items/\(uid)/delete")
        XCTAssertNil(deleted.items[uid])
        let (_, rows) = try lan(store, after: beforeDelete)
        let row = try XCTUnwrap(rows.first { $0.uid == uid })
        XCTAssertEqual(row.deleted?.v, true)
        XCTAssertNil(row.content)
        _ = try other.apply(LibraryPage(cursor: "2", full: false, more: false, collections: [], items: rows),
                            from: "phone", since: "1")
        XCTAssertNil(try other.shelf().items[uid])
    }

    // MARK: - Section 1: All's two switches

    func testAllKeptOnThisDeviceSendsNothingAndIgnoresIncomingAllOnlyItems() throws {
        let store = try makeStore()
        let work = try category(store, "Work")
        let uid = try add(store, "Kept here", to: work)
        _ = try edit(store, "shelf/items/\(uid)/update", ["remove_category": work])

        let beforePrivate = try store.revision()
        let turnedOff = try edit(store, "shelf/categories/all/update", ["shared": false])
        XCTAssertFalse(turnedOff.isAllShared)
        XCTAssertFalse(turnedOff.isAllCloudBackedUp)
        XCTAssertEqual(try store.revision(), beforePrivate)
        // Only the removal from Work leaves; nothing about All, no words.
        let row = try XCTUnwrap(lan(store).1.first { $0.uid == uid })
        XCTAssertNil(row.content)
        XCTAssertNil(row.membership?[all])

        // Incoming All-only items are ignored; items also in a synced collection still arrive through it.
        let remote = String(repeating: "b", count: 16)
        let stamp = LibraryClock.at(LibraryClock.wallTime() + 60_000, 0, remote)
        let allOnly = String(repeating: "7", count: 32), inWork = String(repeating: "8", count: 32)
        _ = try store.apply(LibraryPage(cursor: "pc.1", full: false, more: false, collections: [], items: [
            Slipstream.LibraryItem(uid: allOnly, content: Field(v: LibraryContent(kind: "text", text: "All only"), t: stamp),
                                   membership: [all: Field(v: true, t: stamp)]),
            Slipstream.LibraryItem(uid: inWork, content: Field(v: LibraryContent(kind: "text", text: "Also in Work"), t: stamp),
                                   membership: [all: Field(v: true, t: stamp), work: Field(v: true, t: stamp)])
        ]), from: "pc", since: nil)
        let shelf = try store.shelf()
        XCTAssertNil(shelf.items[allOnly])
        XCTAssertEqual(shelf.items[inWork]?.effectiveCategories, [work])

        // Turning it back on sends what is in All again, freshly stamped.
        let beforeShare = try store.revision()
        let shared = try edit(store, "shelf/categories/all/update", ["shared": true])
        XCTAssertTrue(shared.isAllShared)
        let reshared = try XCTUnwrap(lan(store, after: beforeShare).1.first { $0.uid == uid })
        XCTAssertEqual(reshared.membership?[all]?.v, true)
        XCTAssertEqual(reshared.content?.v.text, "Kept here")
    }

    func testAllIsNeverRenamedRecolouredOrDeleted() throws {
        let store = try makeStore()
        let before = try store.revision()
        _ = try edit(store, "shelf/categories/all/update", ["name": "Everything", "color": "#111111"])
        _ = try edit(store, "shelf/categories/all/delete")
        XCTAssertEqual(try store.revision(), before)
        XCTAssertNil(try store.shelf().categories[all])
        XCTAssertTrue(try lan(store).0.isEmpty)

        // Incoming `all` records can only update `cloud` and `drive_removed`, never turn All into a category.
        let stamp = LibraryClock.at(10, 0, String(repeating: "b", count: 16))
        let other = String(repeating: "2", count: 32)
        var state = LibraryState(replica: String(repeating: "c", count: 32))
        state.apply(LibraryPage(cursor: "1", full: true, more: false, collections: [
            LibraryCollection(uid: all, name: Field(v: "Everything", t: stamp), color: Field(v: "#111111", t: stamp),
                              order: Field(v: 1, t: stamp), deleted: Field(v: true, t: stamp),
                              cloud: Field(v: true, t: stamp), aliases: [other])
        ], items: []), now: 10)
        XCTAssertNil(state.collections[all]?.name)
        XCTAssertNil(state.collections[all]?.color)
        XCTAssertNil(state.collections[all]?.order)
        XCTAssertNil(state.collections[all]?.deleted)
        XCTAssertNil(state.collections[all]?.aliases)
        XCTAssertEqual(state.collections[all]?.cloud?.v, true)
        XCTAssertTrue(state.shelf().categories.isEmpty)
    }

    func testCloudSendRulesMatchComputerForAllDeletesMixedDeletesAndUnknownCollections() throws {
        let author = String(repeating: "c", count: 16)
        let t1 = LibraryClock.at(1, 0, author), t2 = LibraryClock.at(2, 0, author), t3 = LibraryClock.at(3, 0, author)
        let work = String(repeating: "1", count: 32), unknown = String(repeating: "2", count: 32)
        let allOnly = String(repeating: "3", count: 32), movedDel = String(repeating: "4", count: 32)
        let pendingCol = String(repeating: "5", count: 32)
        var state = LibraryState(replica: String(repeating: "b", count: 32))
        state.apply(LibraryPage(cursor: "1", full: true, more: false, collections: [
            LibraryCollection(uid: work, name: Field(v: "Work", t: t1))
        ], items: [
            Slipstream.LibraryItem(uid: allOnly, content: Field(v: LibraryContent(kind: "text", text: "All only"), t: t1),
                                   deleted: Field(v: true, t: t2), membership: [all: Field(v: true, t: t1)]),
            Slipstream.LibraryItem(uid: movedDel, content: Field(v: LibraryContent(kind: "text", text: "Left work"), t: t1),
                                   deleted: Field(v: true, t: t3),
                                   membership: [work: Field(v: false, t: t2), all: Field(v: true, t: t1)]),
            Slipstream.LibraryItem(uid: pendingCol, content: Field(v: LibraryContent(kind: "text", text: "Unknown col"), t: t1),
                                   membership: [unknown: Field(v: true, t: t1)])
        ]), now: 10)

        // 1. Deleting an All-only item when All was never backed up sends nothing to Drive or the hub.
        let allOnlyRow = try XCTUnwrap(state.items[allOnly])
        XCTAssertNil(state.outgoing(allOnlyRow, route: .drive))
        XCTAssertNil(state.outgoing(allOnlyRow, route: .hub))
        XCTAssertEqual(state.outgoing(allOnlyRow, route: .lan)?.deleted?.v, true)

        // 2. Deleting an item that already left its backed-up collection sends a bare delete without memberships.
        let movedDelRow = try XCTUnwrap(state.items[movedDel])
        let driveDel = try XCTUnwrap(state.outgoing(movedDelRow, route: .drive))
        XCTAssertEqual(driveDel.deleted?.v, true)
        XCTAssertNil(driveDel.membership)
        XCTAssertNil(driveDel.content)
        XCTAssertNil(state.outgoing(movedDelRow, route: .hub)?.membership)

        // 3. An item whose collection has not arrived yet is withheld from cloud routes until the collection arrives.
        let pendingRow = try XCTUnwrap(state.items[pendingCol])
        XCTAssertNil(state.outgoing(pendingRow, route: .drive))
        XCTAssertNil(state.outgoing(pendingRow, route: .hub))
        XCTAssertEqual(state.outgoing(pendingRow, route: .lan)?.content?.v.text, "Unknown col")

        // Once the collection arrives as backup-on, it becomes eligible on Drive and the hub.
        state.apply(LibraryPage(cursor: "2", full: false, more: false, collections: [
            LibraryCollection(uid: unknown, name: Field(v: "Arrived", t: t1))
        ], items: []), now: 10)
        XCTAssertEqual(state.outgoing(pendingRow, route: .drive)?.content?.v.text, "Unknown col")
        XCTAssertEqual(state.outgoing(pendingRow, route: .hub)?.content?.v.text, "Unknown col")
    }

    // MARK: - Section 2: first sign-in combines

    func testJoiningByNameWithDifferentBackupTurnsBackupOff() throws {
        let author = String(repeating: "c", count: 16)
        let time = LibraryClock.at(1, 0, author)
        let mine = String(repeating: "1", count: 32), theirs = String(repeating: "2", count: 32)
        func join(mine mineCloud: Bool?, theirs theirCloud: Bool?) -> LibraryCollection? {
            var state = LibraryState(replica: String(repeating: "b", count: 32))
            state.apply(LibraryPage(cursor: "1", full: true, more: false, collections: [
                LibraryCollection(uid: mine, name: Field(v: "Ideas", t: time), cloud: mineCloud.map { Field(v: $0, t: time) })
            ], items: []), now: 10)
            state.applyTracking(LibraryPage(cursor: "", full: true, more: false, collections: [
                LibraryCollection(uid: theirs, name: Field(v: "Ideas", t: time), cloud: theirCloud.map { Field(v: $0, t: time) })
            ], items: []), now: 10, cloudCollections: [theirs])
            XCTAssertEqual(state.collections.count, 1)
            return state.collections[mine]
        }

        let offThere = try XCTUnwrap(join(mine: nil, theirs: false))
        XCTAssertEqual(offThere.cloud?.v, false)
        XCTAssertGreaterThan(offThere.cloud?.t ?? "", time)
        XCTAssertEqual(offThere.aliases, [theirs])

        let offHere = try XCTUnwrap(join(mine: false, theirs: nil))
        XCTAssertEqual(offHere.cloud?.v, false)
        XCTAssertGreaterThan(offHere.cloud?.t ?? "", time)

        // The same switch on both sides stamps nothing.
        let bothOn = try XCTUnwrap(join(mine: nil, theirs: true))
        XCTAssertEqual(bothOn.cloud?.v, true)
        XCTAssertEqual(bothOn.cloud?.t, time)
        XCTAssertNil(try XCTUnwrap(join(mine: nil, theirs: nil)).cloud)
        XCTAssertEqual(try XCTUnwrap(join(mine: false, theirs: false)).cloud?.t, time)
    }

    // MARK: - Section 3: switching Google accounts

    func testOnlyAnotherAccountCountsAsASwitch() {
        XCTAssertFalse(AccountMemory.isSwitch(last: nil, to: "account-1"))
        XCTAssertFalse(AccountMemory.isSwitch(last: AccountMemory.digest("account-1"), to: "account-1"))
        XCTAssertTrue(AccountMemory.isSwitch(last: AccountMemory.digest("account-1"), to: "account-2"))
        XCTAssertNotEqual(AccountMemory.digest("account-1"), "account-1")
        XCTAssertEqual(AccountMemory.digest("account-1").count, 64)
    }

    func testDeferredSignInDoesNotSaveCredentialUntilPersisted() async throws {
        let fake = try FakeDrive(root: try directory())
        let auth = GoogleAuthorization(client: "test-client", verifier: "verifier", state: "state")
        let drive = fake.store(signedIn: false)
        let signedIn = try await drive.completeSignIn(auth, code: "123", persist: false)
        XCTAssertEqual(signedIn.email, "test@example.invalid")
        XCTAssertTrue(fake.savedAccounts.isEmpty)
        try await drive.persistAccount()
        XCTAssertEqual(fake.savedAccounts.map(\.id), [signedIn.id])
    }

    func testUnsyncedChangesCountWhatNoOtherDeviceHas() throws {
        let store = try makeStore()
        let work = try category(store, "Work")
        _ = try add(store, "One", to: work)
        _ = try add(store, "Two", to: work)
        XCTAssertEqual(try store.unsyncedChanges(), 3)

        let taken = try store.revision()
        try store.changeProgress("pc") { $0.pushed = taken }
        XCTAssertEqual(try store.unsyncedChanges(), 0)

        _ = try add(store, "Three", to: work)
        XCTAssertEqual(try store.unsyncedChanges(), 1)
        // Written to Drive completely, it is with your devices too.
        XCTAssertEqual(try store.unsyncedChanges(driveRevision: try store.revision()), 0)

        // Changes that came from another device are not this device's to lose.
        let remote = String(repeating: "b", count: 16)
        let stamp = LibraryClock.at(LibraryClock.wallTime() + 60_000, 0, remote)
        _ = try store.apply(LibraryPage(cursor: "pc.1", full: false, more: false, collections: [], items: [
            Slipstream.LibraryItem(uid: String(repeating: "9", count: 32),
                                   content: Field(v: LibraryContent(kind: "text", text: "From the computer"), t: stamp),
                                   membership: [work: Field(v: true, t: stamp)])
        ]), from: "pc", since: nil)
        XCTAssertEqual(try store.unsyncedChanges(), 1)
    }

    func testCopyKeepsEverythingIncludingPrivateCollectionsAndFiles() throws {
        let root = try directory()
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("old")), writer: writer)
        try store.migrate()
        let secret = try category(store, "Secret", ["shared": false])
        let work = try category(store, "Work", ["cloud": false])
        _ = try edit(store, "shelf/categories/all/update", ["shared": false])
        let note = try add(store, "Private words", to: secret)
        let source = root.appendingPathComponent("photo.bin")
        let bytes = Data((0..<4_096).map { UInt8($0 % 251) })
        try bytes.write(to: source)
        let hash = try fileDigest(source).sha
        _ = try store.add([.file(source, name: "photo.bin", mime: "application/octet-stream")], category: work)
        let photo = try XCTUnwrap(try store.shelf().items.values.first { $0.blobHash == hash }?.id)

        let copy = try CopyArchive.write(store, device: "Test iPhone", in: root, now: Date(timeIntervalSince1970: 1_000))
        XCTAssertEqual(copy.lastPathComponent, CopyArchive.fileName(Date(timeIntervalSince1970: 1_000)))
        let manifest = try CopyArchive.manifest(copy)
        XCTAssertEqual(manifest.format, "slipstream-copy")
        XCTAssertEqual(manifest.v, 1)
        XCTAssertEqual(manifest.device, "Test iPhone")
        XCTAssertEqual(manifest.created, 1_000_000)
        XCTAssertEqual(Set(manifest.privateCollections), [secret, all])
        XCTAssertEqual(manifest.files, [CopyArchive.Manifest.File(sha256: hash, path: "files/" + hash, size: 4_096)])
        XCTAssertEqual(Set(manifest.items.map(\.uid)), [note, photo])
        let archive = try ZipReader(copy)
        let manifestJSON = try XCTUnwrap(try archive.data(CopyArchive.manifestName, limit: 1 << 20))
        let fields = try XCTUnwrap(try JSONSerialization.jsonObject(with: manifestJSON) as? [String: Any])
        XCTAssertNotNil(fields["private"])
        XCTAssertNil(fields["privateCollections"])

        // Restored on a fresh library: the same collections, switches, items and file.
        let fresh = LibraryStore(disk: try Disk(root: root.appendingPathComponent("new")),
                                 writer: String(repeating: "d", count: 64))
        try fresh.migrate()
        try CopyArchive.restore(copy, into: fresh)
        let shelf = try fresh.shelf()
        XCTAssertEqual(shelf.categories[secret]?.name, "Secret")
        XCTAssertEqual(shelf.categories[secret]?.isShared, false)
        XCTAssertEqual(shelf.categories[work]?.isCloudBackedUp, false)
        XCTAssertFalse(shelf.isAllShared)
        XCTAssertEqual(shelf.items[note]?.text, "Private words")
        XCTAssertEqual(shelf.items[photo]?.blobHash, hash)
        let restoredFile = try XCTUnwrap(fresh.localFile(hash))
        XCTAssertEqual(try Data(contentsOf: restoredFile), bytes)
        XCTAssertTrue(try fresh.isPrivateCategory(secret))
        // Private collections and All-only items stay on this device after the restore too.
        XCTAssertFalse(try lan(fresh).1.contains { $0.uid == note })
    }

    func testCopyLeavesOutADamagedFileAndRefusesANewerFormat() throws {
        let root = try directory()
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("old")), writer: writer)
        try store.migrate()
        let work = try category(store, "Work")
        let source = root.appendingPathComponent("file.bin")
        try Data(repeating: 7, count: 512).write(to: source)
        let hash = try fileDigest(source).sha
        _ = try store.add([.file(source, name: "file.bin", mime: "application/octet-stream")], category: work)
        let manifest = try CopyArchive.manifest(try CopyArchive.write(store, device: "Test iPhone", in: root))

        let damaged = root.appendingPathComponent("damaged.zip")
        let writerZip = try ZipWriter(damaged)
        try writerZip.add(CopyArchive.manifestName, data: try JSONEncoder().encode(manifest))
        try writerZip.add("files/" + hash, data: Data(repeating: 8, count: 512))
        try writerZip.finish()
        let fresh = LibraryStore(disk: try Disk(root: root.appendingPathComponent("new")),
                                 writer: String(repeating: "d", count: 64))
        try fresh.migrate()
        try CopyArchive.restore(damaged, into: fresh)
        XCTAssertNotNil(try fresh.shelf().items.values.first { $0.blobHash == hash })
        XCTAssertNil(fresh.localFile(hash))

        let newer = root.appendingPathComponent("newer.zip")
        let newerZip = try ZipWriter(newer)
        try newerZip.add(CopyArchive.manifestName, data: Data(#"{"format":"slipstream-copy","v":2}"#.utf8))
        try newerZip.finish()
        XCTAssertThrowsError(try CopyArchive.manifest(newer)) { error in
            XCTAssertEqual(error as? CopyArchive.Failure, .unsupported)
        }
        let notACopy = root.appendingPathComponent("not-a-copy.zip")
        try Data("not a zip".utf8).write(to: notACopy)
        XCTAssertThrowsError(try CopyArchive.manifest(notACopy)) { error in
            XCTAssertEqual(error as? CopyArchive.Failure, .unreadable)
        }
    }

    func testFailedCopyRestoreKeepsExistingLibraryAndFilesIntact() throws {
        let root = try directory()
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")), writer: writer)
        try store.migrate()
        let work = try category(store, "Work")
        let unsentSource = root.appendingPathComponent("unsent.bin")
        let unsentBytes = Data([1, 2, 3, 4])
        try unsentBytes.write(to: unsentSource)
        let unsentHash = try fileDigest(unsentSource).sha
        let confirmedSource = root.appendingPathComponent("confirmed.bin")
        let confirmedBytes = Data([5, 6, 7, 8])
        try confirmedBytes.write(to: confirmedSource)
        let confirmedHash = try fileDigest(confirmedSource).sha
        _ = try store.add([
            .file(unsentSource, name: "unsent.bin", mime: "application/octet-stream"),
            .file(confirmedSource, name: "confirmed.bin", mime: "application/octet-stream")
        ], category: work)
        try store.confirm(confirmedHash)

        let stamp = LibraryClock.at(100, 0, writer)
        let replacementHash = String(repeating: "9", count: 64)
        let replacement = LibraryStore.CopyContents(
            collections: [LibraryCollection(uid: String(repeating: "4", count: 32), name: Field(v: "Other", t: stamp))],
            items: [Slipstream.LibraryItem(
                uid: String(repeating: "5", count: 32),
                content: Field(v: LibraryContent(kind: "file", name: "big.bin", mime: "application/octet-stream",
                                                 size: 1024, sha256: replacementHash), t: stamp),
                membership: [String(repeating: "4", count: 32): Field(v: true, t: stamp)]
            )],
            privateCollections: []
        )

        XCTAssertThrowsError(try store.restore(replacement) { _, _ in
            throw LANError(status: 0, code: "storage")
        })
        XCTAssertEqual(try store.shelf().categories[work]?.name, "Work")
        XCTAssertEqual(try Data(contentsOf: try XCTUnwrap(store.localFile(unsentHash))), unsentBytes)
        XCTAssertEqual(try Data(contentsOf: try XCTUnwrap(store.localFile(confirmedHash))), confirmedBytes)
    }

    func testZipReaderReadsWhatTheWriterWrote() throws {
        let root = try directory()
        let source = root.appendingPathComponent("source.bin")
        let large = Data((0..<200_000).map { UInt8(truncatingIfNeeded: $0 &* 31) })
        try large.write(to: source)
        let file = root.appendingPathComponent("test.zip")
        let zipWriter = try ZipWriter(file)
        try zipWriter.add("small.txt", data: Data("hello".utf8))
        try zipWriter.add("folder/large.bin", file: source)
        try zipWriter.finish()

        let reader = try ZipReader(file)
        XCTAssertEqual(try reader.data("small.txt", limit: 100), Data("hello".utf8))
        XCTAssertNil(try reader.data("missing.txt", limit: 100))
        let target = root.appendingPathComponent("out.bin")
        XCTAssertTrue(try reader.extract("folder/large.bin", to: target))
        XCTAssertEqual(try Data(contentsOf: target), large)
        XCTAssertFalse(try reader.extract("missing.bin", to: root.appendingPathComponent("none.bin")))
        XCTAssertEqual(ZipCRC.of(Data("123456789".utf8)), 0xCBF43926)
    }

    // MARK: - Section 4: turning backup off

    func testRemoveFromDriveDropsTheCollectionAndItsItemsFromDriveState() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")), writer: writer)
        try store.migrate()
        let work = try category(store, "Work")
        let ideas = try category(store, "Ideas")
        let onlyWork = try add(store, "Only in Work", to: work)
        let both = try add(store, "In Work and Ideas", to: work)
        _ = try edit(store, "shelf/items/\(both)/update", ["add_category": ideas])
        let engine = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        XCTAssertTrue(try driveItems(fake).contains { $0.uid == onlyWork })
        // A second device with something of its own in the collection.
        let other = LibraryStore(disk: try Disk(root: root.appendingPathComponent("tablet")), writer: String(repeating: "d", count: 64))
        try other.migrate()
        let otherEngine = try CloudEngine(store: other, drive: fake.store(), account: "account")
        _ = try await otherEngine.sync()
        let fromOther = try add(other, "From the tablet", to: work)
        _ = try await otherEngine.sync()
        _ = try await engine.sync()
        XCTAssertTrue(try driveItems(fake).contains { $0.uid == fromOther })

        // "Keep what's in Drive" removes nothing.
        _ = try edit(store, "shelf/categories/\(work)/update", ["cloud": false])
        XCTAssertTrue(try store.driveRemovals().isEmpty)
        _ = try await engine.sync()
        XCTAssertEqual(try driveItems(fake).first { $0.uid == onlyWork }?.content?.v.text, "Only in Work")

        // "Remove it from Drive": the collection, its memberships and items in no other backed-up place leave Drive.
        _ = try edit(store, "shelf/categories/\(work)/update", ["cloud": true])
        _ = try edit(store, "shelf/categories/\(work)/update", ["cloud": false, "drive": "remove"])
        XCTAssertEqual(try store.driveRemovals(), [work])
        _ = try await engine.sync()
        XCTAssertFalse(try driveItems(fake).contains { $0.uid == onlyWork })
        // The other device drops what it wrote itself once it hears of the choice, and keeps its own copy.
        _ = try await otherEngine.sync()
        XCTAssertEqual(try other.driveRemovals(), [work])
        XCTAssertFalse(try driveItems(fake).contains { $0.uid == fromOther })
        XCTAssertEqual(try other.shelf().items[fromOther]?.effectiveCategories, [work])
        // Drive keeps only the choice itself, without a name.
        let left = try driveCollections(fake).filter { $0.uid == work }
        XCTAssertFalse(left.isEmpty)
        XCTAssertTrue(left.allSatisfy { $0.name == nil && $0.color == nil && $0.removedFromDrive })
        let kept = try XCTUnwrap(try driveItems(fake).first { $0.uid == both })
        XCTAssertEqual(kept.membership?.keys.sorted(), [ideas])
        // Nothing is deleted on the device, and the local network still has everything.
        XCTAssertEqual(try store.shelf().items[onlyWork]?.effectiveCategories, [work])
        XCTAssertTrue(try lan(store).1.contains { $0.uid == onlyWork && $0.content != nil })

        // Turning backup on again ends it.
        _ = try edit(store, "shelf/categories/\(work)/update", ["cloud": true])
        XCTAssertTrue(try store.driveRemovals().isEmpty)
    }

    func testRemovalFromDriveReachesADeviceThatKeepsTheCollectionPrivate() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")), writer: writer)
        try store.migrate()
        let other = LibraryStore(disk: try Disk(root: root.appendingPathComponent("tablet")), writer: String(repeating: "d", count: 64))
        try other.migrate()
        let work = try category(store, "Work")
        let item = try add(store, "Only in Work", to: work)
        let engine = try CloudEngine(store: store, drive: fake.store(), account: "account")
        let otherEngine = try CloudEngine(store: other, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        _ = try await otherEngine.sync()
        _ = try edit(store, "shelf/categories/\(work)/update", ["shared": false])
        _ = try await engine.sync()
        XCTAssertTrue(try driveItems(fake).contains { $0.uid == item })

        _ = try edit(other, "shelf/categories/\(work)/update", ["cloud": false, "drive": "remove"])
        _ = try await otherEngine.sync()
        _ = try await engine.sync()
        XCTAssertFalse(try driveItems(fake).contains { $0.uid == item })
        XCTAssertFalse(try driveCollections(fake).contains { $0.name != nil })
        // It stays private and whole on the phone.
        XCTAssertEqual(try store.shelf().items[item]?.effectiveCategories, [work])
    }

    func testBackupSwitchForAllReachesADeviceThatKeepsAllPrivateBeforeAllHasARow() throws {
        let store = try makeStore()
        _ = try edit(store, "shelf/categories/all/update", ["shared": false])
        XCTAssertFalse(try store.shelf().isAllShared)

        let remote = String(repeating: "b", count: 16)
        let t1 = LibraryClock.at(LibraryClock.wallTime() + 10_000, 0, remote)
        let t2 = LibraryClock.at(LibraryClock.wallTime() + 20_000, 0, remote)
        _ = try store.apply(LibraryPage(cursor: "pc.1", full: false, more: false, collections: [
            LibraryCollection(uid: all, cloud: Field(v: true, t: t1))
        ], items: []), from: "pc", since: nil)
        XCTAssertFalse(try store.shelf().isAllShared)
        XCTAssertTrue(try store.shelf().isAllCloudBackedUp)

        _ = try store.apply(LibraryPage(cursor: "pc.2", full: false, more: false, collections: [
            LibraryCollection(uid: all, cloud: Field(v: false, t: t2), drive_removed: Field(v: true, t: t2))
        ], items: []), from: "pc", since: "pc.1")
        XCTAssertFalse(try store.shelf().isAllShared)
        XCTAssertFalse(try store.shelf().isAllCloudBackedUp)
        XCTAssertEqual(try store.driveRemovals(), [all])
        XCTAssertTrue(try lan(store).0.isEmpty)
    }

    func testRowsKeptFromThePreviousDriveFileLoseRemovedCollections() {
        let time = LibraryClock.at(1, 0, String(repeating: "c", count: 16))
        let removed = String(repeating: "1", count: 32), other = String(repeating: "2", count: 32)
        let item = String(repeating: "3", count: 32)
        let content = Field(v: LibraryContent(kind: "text", text: "words"), t: time)
        let removedSet: Set<String> = [removed]

        XCTAssertNil(CloudEngine.keeping(.collection(LibraryCollection(uid: removed, name: Field(v: "Work", t: time))),
                                         without: removedSet))
        if case .collection(let row)? = CloudEngine.keeping(.collection(LibraryCollection(uid: other)), without: removedSet) {
            XCTAssertEqual(row.uid, other)
        } else { XCTFail("Another collection is kept") }

        let mixed = Slipstream.LibraryItem(uid: item, content: content,
                                           membership: [removed: Field(v: true, t: time), other: Field(v: true, t: time)])
        if case .item(let row)? = CloudEngine.keeping(.item(mixed), without: removedSet) {
            XCTAssertEqual(row.membership?.keys.sorted(), [other])
            XCTAssertEqual(row.content?.v.text, "words")
        } else { XCTFail("An item in another collection is kept") }

        let onlyRemoved = Slipstream.LibraryItem(uid: item, content: content, membership: [removed: Field(v: true, t: time)])
        XCTAssertNil(CloudEngine.keeping(.item(onlyRemoved), without: removedSet))

        let deleted = Slipstream.LibraryItem(uid: item, deleted: Field(v: true, t: time),
                                             membership: [removed: Field(v: true, t: time)])
        if case .item(let row)? = CloudEngine.keeping(.item(deleted), without: removedSet) {
            XCTAssertNil(row.membership)
            XCTAssertEqual(row.deleted?.v, true)
        } else { XCTFail("A delete is kept") }
    }

    // MARK: - Drive records accept All

    func testDriveRecordsAcceptAllAsAPlace() throws {
        let time = LibraryClock.at(1, 0, String(repeating: "c", count: 16))
        let item = String(repeating: "3", count: 32)
        XCTAssertNoThrow(try CloudRecord.collection(LibraryCollection(uid: all, cloud: Field(v: true, t: time))).validate())
        XCTAssertNoThrow(try CloudRecord.item(Slipstream.LibraryItem(uid: item, membership: [all: Field(v: true, t: time)])).validate())
        XCTAssertThrowsError(try CloudRecord.item(Slipstream.LibraryItem(uid: item,
            membership: ["everything": Field(v: true, t: time)])).validate())
        XCTAssertThrowsError(try CloudRecord.item(Slipstream.LibraryItem(uid: item,
            membership: [all: Field(v: true, t: time)],
            keys: ["all/text:" + String(repeating: "a", count: 64)])).validate())
        XCTAssertThrowsError(try CloudRecord.collection(LibraryCollection(uid: "everything")).validate())
    }

    // MARK: - Helpers

    private func directory() throws -> URL {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: root) }
        return root
    }

    private func makeStore() throws -> LibraryStore {
        let store = LibraryStore(disk: try Disk(root: try directory()), writer: writer)
        try store.migrate()
        return store
    }

    private func twoStores() throws -> (LibraryStore, LibraryStore) {
        let other = LibraryStore(disk: try Disk(root: try directory()), writer: String(repeating: "f", count: 64))
        try other.migrate()
        return (try makeStore(), other)
    }

    private func edit(_ store: LibraryStore, _ path: String, _ body: [String: Any]? = nil) throws -> Shelf {
        let data = try body.map { try JSONSerialization.data(withJSONObject: $0) }
        return try store.edit(Mutation(path: path, body: data))
    }

    private func category(_ store: LibraryStore, _ name: String, _ extra: [String: Any] = [:]) throws -> String {
        var body = extra
        body["name"] = name
        let shelf = try edit(store, "shelf/categories", body)
        return try XCTUnwrap(shelf.ordered.first { $0.name == name }?.id)
    }

    private func add(_ store: LibraryStore, _ text: String, to category: String) throws -> String {
        let shelf = try store.add([.text(text)], category: category)
        return try XCTUnwrap(shelf.items.values.first { $0.text == text }?.id)
    }

    private func lan(_ store: LibraryStore, after revision: Int64 = 0) throws -> ([LibraryCollection], [Slipstream.LibraryItem]) {
        var rest = try store.outgoing(after: revision)
        return try store.nextPage(&rest, limit: .max, maxBytes: .max / 2)
    }

    private func hubItems(_ engine: CloudEngine, after revision: Int64) async throws -> [Slipstream.LibraryItem] {
        let frames = try await engine.liveRecords(after: revision)
        var items: [Slipstream.LibraryItem] = []
        for frame in frames {
            items += try JSONDecoder().decode(HubMessage.self, from: frame).items ?? []
        }
        return items
    }

    private func driveItems(_ fake: FakeDrive) throws -> [Slipstream.LibraryItem] {
        try fake.ownRecords().compactMap { record in
            if case .item(let row) = record { return row }
            return nil
        }
    }

    private func driveCollections(_ fake: FakeDrive) throws -> [LibraryCollection] {
        try fake.ownRecords().compactMap { record in
            if case .collection(let row) = record { return row }
            return nil
        }
    }
}
