import CryptoKit
import XCTest
@testable import Slipstream

final class HubTests: XCTestCase {
    private struct Fixtures: Decodable {
        struct Device: Decodable { let id, address: String }
        struct Sealed: Decodable { let from, plain, b: String; let to: String? }
        struct Keys: Decodable {
            struct Object: Decodable { let path, body: String }
            let objects: [Object]
            let chosen: String
        }
        let v: Int
        let key, room_secret, room, seal_key: String
        let devices: [Device]
        let sealed: [Sealed]
        let keys: Keys
        let members: Sealed
        let local_key: GroupHubKey
    }

    private func fixture() throws -> (Fixtures, HubKey) {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "hub", withExtension: "json"))
        let fixtures = try JSONDecoder().decode(Fixtures.self, from: Data(contentsOf: url))
        let valid = fixtures.keys.objects.compactMap { HubKey(path: $0.path, body: Data($0.body.utf8)) }
        return (fixtures, try XCTUnwrap(valid.max { $0.path < $1.path }))
    }

    func testSharedHubExamples() throws {
        let (fixture, key) = try fixture()
        XCTAssertEqual(fixture.v, 1)
        XCTAssertEqual(key.path, fixture.keys.chosen)
        XCTAssertEqual(key.bytes.base64EncodedString(), fixture.key)
        XCTAssertEqual(key.secret, fixture.room_secret)
        XCTAssertEqual(CloudWire.hash(key.secret), fixture.room)
        XCTAssertEqual(key.sealingKey.base64EncodedString(), fixture.seal_key)
        for device in fixture.devices { XCTAssertEqual(key.address(device.id), device.address) }
        let (path, body) = try HubKey.new(after: 2)
        let wrong = try XCTUnwrap(HubKey(path: path, body: body))
        XCTAssertEqual(HubKey.generation(path), 3)
        for message in fixture.sealed {
            let plain = Data(message.plain.utf8)
            let encoded = try XCTUnwrap(Data(base64Encoded: message.b))
            let nonce = try AES.GCM.Nonce(data: encoded.prefix(12))
            XCTAssertEqual(try key.seal(plain, from: message.from, to: message.to, nonce: nonce), message.b)
            XCTAssertEqual(key.open(message.b, from: message.from, to: message.to), plain)
            XCTAssertNil(key.open(message.b, from: fixture.devices[1].address, to: message.to))
            XCTAssertNil(key.open(message.b, from: message.from, to: message.to == nil ? fixture.devices[1].address : nil))
            XCTAssertNil(wrong.open(message.b, from: message.from, to: message.to))
        }
        let groupKey = try XCTUnwrap(HubKey(fixture.local_key))
        let groupBody = try XCTUnwrap(groupKey.open(fixture.members.b, from: fixture.members.from, to: nil))
        XCTAssertEqual(groupBody, Data(fixture.members.plain.utf8))
        let members = try JSONDecoder().decode(HubMessage.self, from: groupBody)
        XCTAssertEqual(members.k, "members")
        XCTAssertEqual(members.backup, false)
        XCTAssertNil(members.items)
        XCTAssertNil(members.collections)
        XCTAssertFalse(String(reflecting: fixture.local_key).contains(fixture.key))
        let bodies = fixture.keys.objects.map { HubKey(path: $0.path, body: Data($0.body.utf8)) != nil }
        XCTAssertEqual(bodies, [true, true, false, false, false])
        XCTAssertNil(HubClient.endpoint(""))
        XCTAssertNil(HubClient.endpoint("ws://example.invalid"))
        XCTAssertEqual(HubClient.endpoint("http://localhost:9999", allowLocal: true)?.absoluteString,
                       "ws://localhost:9999/v1/connect")
    }

    @MainActor
    func testTwoDevicesReceiveLiveRecordsAndDriveHealsLossOnReconnect() async throws {
        let (fixture, key) = try fixture()
        let endpoint = try XCTUnwrap(HubClient.endpoint("wss://example.invalid"))
        let fakeHub = FakeHub()
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let drive = try FakeDrive(root: root)
        let a = LibraryStore(disk: try Disk(root: root.appendingPathComponent("a")), writer: fixture.devices[0].id)
        let b = LibraryStore(disk: try Disk(root: root.appendingPathComponent("b")), writer: fixture.devices[1].id)
        let engineA = try CloudEngine(store: a, drive: drive.store(), account: "fake")
        let engineB = try CloudEngine(store: b, drive: drive.store(), account: "fake")
        _ = try await engineA.sync()
        _ = try await engineB.sync()
        let first = HubClient(url: endpoint, own: a.writer, connect: fakeHub.connect)
        let second = HubClient(url: endpoint, own: b.writer, connect: fakeHub.connect)
        let source = HubSync(client: first)
        let destination = HubSync(client: second, sleep: { _ in try await Task.sleep(for: .milliseconds(100)) })
        defer {
            first.update(active: false, key: nil)
            second.update(active: false, key: nil)
        }
        source.records = { try await engineA.liveRecords(after: $0) }
        var merged = 0
        destination.merge = { if (try? await engineB.mergeHubRecords($0)) == true { merged += 1 } }
        var checks = 0
        destination.checkDrive = { keys in
            _ = try? await engineB.sync()
            checks += 1
            return await engineB.missingHubKeys(keys)
        }
        first.update(active: true, key: key)
        second.update(active: true, key: key)
        try await waitFor { first.online.count == 1 && checks == 1 }

        let before = drive.changeRequests
        let revision = try a.revision()
        try createCollection("Live", in: a)
        source.localChange(after: revision)
        try await waitFor { merged == 1 }
        XCTAssertEqual(drive.changeRequests, before)
        XCTAssertTrue(try hasCollection("Live", in: b))
        XCTAssertTrue(drive.published.isEmpty)

        fakeHub.drop = true
        let next = try a.revision()
        try createCollection("After reconnect", in: a)
        source.localChange(after: next)
        _ = try await engineA.sync()
        XCTAssertFalse(try hasCollection("After reconnect", in: b))
        second.update(active: false, key: key)
        XCTAssertFalse(second.connected)
        XCTAssertTrue(second.online.isEmpty)
        fakeHub.drop = false
        second.update(active: true, key: key)
        try await waitFor { checks == 2 }
        XCTAssertTrue(try hasCollection("After reconnect", in: b))
        _ = try await engineB.sync(now: Date().addingTimeInterval(400))
        let cloudObjects = try await drive.store().list()
        XCTAssertEqual(cloudObjects.compactMap(\.key).filter { CloudStateKey($0) != nil }.count, 1)
        XCTAssertEqual(drive.published.count, 1)

        try createCollection("Drive look", in: a)
        _ = try await engineA.sync()
        let updatedObjects = try await drive.store().list()
        let updatedKey = try XCTUnwrap(updatedObjects.compactMap(\.key).first { CloudStateKey($0) != nil })
        let look = try JSONEncoder().encode(HubMessage(k: "look", keys: [updatedKey]))
        drive.holdChanges = true
        try await first.send(look)
        try await waitFor { checks == 3 }
        XCTAssertFalse(try hasCollection("Drive look", in: b))
        drive.holdChanges = false
        try await waitFor { try self.hasCollection("Drive look", in: b) }

        let receivedBefore = merged
        let frames = try await engineA.liveRecords(after: revision)
        let body = try XCTUnwrap(frames.first)
        let from = fixture.devices[0].address
        let target = fixture.devices[1].address
        let addressed = try key.seal(body, from: from, to: from)
        fakeHub.deliver(HubFrame(t: "msg", from: from, to: target, b: addressed), to: target)
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(merged, receivedBefore)
        second.update(active: false, key: nil)
        XCTAssertNil(second.key)
        try await waitFor { first.online.isEmpty }
    }

    @MainActor
    func testReconnectBackoffReplacedConnectionAndClock() async throws {
        let (fixture, key) = try fixture()
        let fake = FakeHub()
        fake.failures = 2
        fake.nowOffset = -12_000
        let url = try XCTUnwrap(HubClient.endpoint("https://example.invalid"))
        var delays: [Duration] = []
        let client = HubClient(url: url, own: fixture.devices[0].id, connect: fake.connect,
                               sleep: { delay in
            if delay < .seconds(15) {
                delays.append(delay)
                try await Task.sleep(for: .milliseconds(5))
            } else { try await Task.sleep(for: delay) }
        }, jitter: { $0 })
        defer { client.update(active: false, key: nil) }
        var offset: Int64?
        client.clockChanged = { offset = $0 }
        client.update(active: true, key: key)
        try await waitFor { client.connected }
        XCTAssertEqual(delays, [.seconds(1), .seconds(2)])
        XCTAssertLessThan(abs(try XCTUnwrap(offset) + 12_000), 1_000)
        fake.disconnect(address: fixture.devices[0].address, code: 4001)
        try await waitFor { !client.connected }
        XCTAssertEqual(fake.attempts, 3)
        fake.nowOffset = 1_000
        client.update(active: true, key: key, wake: true)
        try await waitFor { client.connected }
        XCTAssertEqual(fake.attempts, 4)
        XCTAssertEqual(offset, 0)
    }

    @MainActor
    func testHubWithholdsCloudOffAndPrivateItemsWithoutDeletingOnReceiver() async throws {
        let (fixture, _) = try fixture()
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let drive = try FakeDrive(root: root)
        let a = LibraryStore(disk: try Disk(root: root.appendingPathComponent("a")), writer: fixture.devices[0].id)
        let b = LibraryStore(disk: try Disk(root: root.appendingPathComponent("b")), writer: fixture.devices[1].id)
        try a.migrate()
        try b.migrate()
        let engineA = try CloudEngine(store: a, drive: drive.store(), account: "fake")
        let engineB = try CloudEngine(store: b, drive: drive.store(), account: "fake")

        let s1 = try a.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"On"}"#.utf8)))
        let onID = try XCTUnwrap(s1.ordered.first { $0.name == "On" }?.id)
        let s2 = try a.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Off"}"#.utf8)))
        let offID = try XCTUnwrap(s2.ordered.first { $0.name == "Off" }?.id)
        let s3 = try a.add([.text("Mixed")], category: offID)
        let mixedID = try XCTUnwrap(s3.items.values.first { $0.text == "Mixed" }?.id)
        _ = try a.edit(Mutation(path: "shelf/items/\(mixedID)/update",
                                body: try JSONSerialization.data(withJSONObject: ["add_category": onID])))

        // Sync initial state over LAN so B has both collections and mixed in both.
        var rest = try a.outgoing(after: 0)
        let (cols, items) = try a.nextPage(&rest)
        _ = try b.apply(LibraryPage(cursor: "lan.1", full: true, more: false, collections: cols, items: items),
                        from: "a", since: nil)

        // Turning Off cloud-off emits the collection record with cloud=false over the hub.
        let beforeCloudOff = try a.revision()
        _ = try a.edit(Mutation(path: "shelf/categories/\(offID)/update", body: Data(#"{"cloud":false}"#.utf8)))
        let cloudOffFrames = try await engineA.liveRecords(after: beforeCloudOff)
        XCTAssertEqual(cloudOffFrames.count, 1)
        let cloudOffMsg = try JSONDecoder().decode(HubMessage.self, from: try XCTUnwrap(cloudOffFrames.first))
        XCTAssertEqual(cloudOffMsg.collections?.first?.uid, offID)
        XCTAssertEqual(cloudOffMsg.collections?.first?.cloud?.v, false)
        _ = try await engineB.mergeHubRecords(cloudOffMsg)
        XCTAssertEqual(try b.shelf().categories[offID]?.isCloudBackedUp, false)

        // Adding an item only to Off produces no hub records.
        let beforeOffItem = try a.revision()
        _ = try a.add([.text("WiFi only")], category: offID)
        let offFrames = try await engineA.liveRecords(after: beforeOffItem)
        XCTAssertTrue(offFrames.isEmpty)

        // Editing mixed sends ONLY On membership over the hub, and B keeps both On and Off memberships.
        let beforeMixedEdit = try a.revision()
        _ = try a.edit(Mutation(path: "shelf/items/\(mixedID)/update", body: Data(#"{"title":"Updated"}"#.utf8)))
        let mixedFrames = try await engineA.liveRecords(after: beforeMixedEdit)
        let mixedMsg = try JSONDecoder().decode(HubMessage.self, from: try XCTUnwrap(mixedFrames.first))
        XCTAssertEqual(mixedMsg.items?.first?.uid, mixedID)
        XCTAssertEqual(mixedMsg.items?.first?.membership?.keys.sorted(), [onID])
        _ = try await engineB.mergeHubRecords(mixedMsg)
        XCTAssertEqual(try b.shelf().items[mixedID]?.custom_title, "Updated")
        XCTAssertEqual(Set(try b.shelf().items[mixedID]?.effectiveCategories ?? []), [onID, offID])

        // Private collection and its item never leave over the hub; receiver ignores hub edits to a local private collection.
        let beforePrivate = try a.revision()
        let sPriv = try a.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Secret","shared":false}"#.utf8)))
        let privID = try XCTUnwrap(sPriv.ordered.first { $0.name == "Secret" }?.id)
        _ = try a.add([.text("Private note")], category: privID)
        let privateFrames = try await engineA.liveRecords(after: beforePrivate)
        XCTAssertTrue(privateFrames.isEmpty)

        _ = try b.edit(Mutation(path: "shelf/categories/\(onID)/update", body: Data(#"{"shared":false}"#.utf8)))
        let beforeRename = try a.revision()
        _ = try a.edit(Mutation(path: "shelf/categories/\(onID)/update", body: Data(#"{"name":"Renamed"}"#.utf8)))
        let renameFrames = try await engineA.liveRecords(after: beforeRename)
        let renameMsg = try JSONDecoder().decode(HubMessage.self, from: try XCTUnwrap(renameFrames.first))
        _ = try await engineB.mergeHubRecords(renameMsg)
        XCTAssertEqual(try b.shelf().categories[onID]?.name, "On")
    }

    func testFastDeviceClockIsPulledBackWhenHubReportsOffset() throws {
        let priorOffset = SharedConfig.clockOffset
        defer { SharedConfig.clockOffset = priorOffset }
        SharedConfig.clockOffset = 0

        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let fast = LibraryStore(disk: try Disk(root: root.appendingPathComponent("fast")),
                                writer: String(repeating: "a", count: 64))
        let other = LibraryStore(disk: try Disk(root: root.appendingPathComponent("other")),
                                 writer: String(repeating: "b", count: 64))
        try fast.migrate()
        try other.migrate()

        let realTime = Date(timeIntervalSince1970: 1_750_000_000)
        let fastNow = realTime.addingTimeInterval(7_200)
        let s1 = try other.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Work"}"#.utf8)), now: realTime)
        let work = try XCTUnwrap(s1.ordered.first?.id)
        let s2 = try other.add([.text("Shared note")], category: work, now: realTime)
        let note = try XCTUnwrap(s2.items.values.first?.id)

        var outOther = try other.outgoing(after: 0)
        let (cols, items) = try other.nextPage(&outOther, limit: .max, maxBytes: .max / 2)
        _ = try fast.apply(LibraryPage(cursor: "1", full: true, more: false, collections: cols, items: items),
                           from: "other", since: nil)

        // While offline with a clock two hours ahead, an edit advances the stored clock to realTime + 2h.
        _ = try fast.add([.text("Offline note")], category: work, now: fastNow)

        // Hub reports that the local clock is two hours ahead.
        try fast.applyClockOffset(-7_200_000, now: fastNow)
        _ = try fast.edit(Mutation(path: "shelf/items/\(note)/update", body: Data(#"{"title":"From fast"}"#.utf8)),
                          now: fastNow)

        // Ten seconds later in real time, the other device edits the same note and must win.
        SharedConfig.clockOffset = 0
        _ = try other.edit(Mutation(path: "shelf/items/\(note)/update", body: Data(#"{"title":"Later on other"}"#.utf8)),
                           now: realTime.addingTimeInterval(10))

        var outFast = try fast.outgoing(after: 0)
        let (fastCols, fastItems) = try fast.nextPage(&outFast, limit: .max, maxBytes: .max / 2)
        _ = try other.apply(LibraryPage(cursor: "1", full: true, more: false, collections: fastCols, items: fastItems),
                            from: "fast", since: nil)
        var outOther2 = try other.outgoing(after: 0)
        let (otherCols2, otherItems2) = try other.nextPage(&outOther2, limit: .max, maxBytes: .max / 2)
        _ = try fast.apply(LibraryPage(cursor: "2", full: true, more: false, collections: otherCols2, items: otherItems2),
                           from: "other", since: "1")

        XCTAssertEqual(try other.shelf().items[note]?.custom_title, "Later on other")
        XCTAssertEqual(try fast.shelf().items[note]?.custom_title, "Later on other")
    }

    @MainActor
    func testAwaitKeyRetriesDriveLookUntilRotatedKeyArrives() async throws {
        let (fixture, key) = try fixture()
        let fake = FakeHub()
        let url = try XCTUnwrap(HubClient.endpoint("https://hub.example"))
        let client = HubClient(url: url, own: fixture.devices[0].id, connect: fake.connect,
                               sleep: { _ in try await Task.sleep(for: .milliseconds(10)) }, jitter: { $0 })
        let sync = HubSync(client: client, sleep: { _ in try await Task.sleep(for: .milliseconds(10)) })
        var checks = 0
        let secret = Data(repeating: 7, count: 32).base64EncodedString()
        let path = HubKey.prefix + "00000002-" + String(repeating: "2", count: 32) + ".json"
        let rotated = try XCTUnwrap(HubKey(path: path, body: Data("{\"v\":1,\"key\":\"\(secret)\"}".utf8)))
        var list = DeviceList()
        list.hub = key.groupKey
        sync.devices = { list }
        sync.checkDrive = { _ in
            checks += 1
            if checks >= 3 {
                client.update(active: true, key: rotated)
            }
            return []
        }
        client.update(active: true, key: key)
        try await waitFor { client.connected && checks == 1 }
        list.retired = RetiredKey(name: key.groupKey.name, since: 0)
        sync.awaitKey()
        try await waitFor { client.key == rotated }
        XCTAssertGreaterThanOrEqual(checks, 3)
        client.update(active: false, key: nil)
    }

    @MainActor
    func testTheKeyOfARemovedDeviceCarriesNoRecordsAndRemovesNobody() async throws {
        let (fixture, key) = try fixture()
        let fake = FakeHub()
        let url = try XCTUnwrap(HubClient.endpoint("https://hub.example"))
        let own = fixture.devices[0].id, other = fixture.devices[1].id
        func member(_ id: String, removedBy signer: String? = nil) -> DeviceMember {
            DeviceMember(id: id, kind: "computer", os: "macos", key: "", name: Field(v: "Mac", t: LibraryClock.at(1, 0, id)),
                         addrs: [], port: 0, added: .init(by: id, t: LibraryClock.at(1, 0, id), sig: "AAAA"),
                         removed: signer.map { DeviceMember.Removal(by: $0, t: LibraryClock.at(3, 0, $0), sig: "AAAA") })
        }
        let accounts = Dictionary(uniqueKeysWithValues: [own, other].map {
            ($0, DeviceAccount(v: String(repeating: "a", count: 64), t: LibraryClock.at(2, 0, $0)))
        })
        var list = DeviceList(records: [own: member(own), other: member(other)])
        list.accounts = accounts
        list.hub = key.groupKey
        let client = HubClient(url: url, own: own, connect: fake.connect)
        let peer = HubClient(url: url, own: other, connect: fake.connect)
        let sync = HubSync(client: client, sleep: { _ in try await Task.sleep(for: .milliseconds(10)) })
        defer {
            client.update(active: false, key: nil)
            peer.update(active: false, key: nil)
        }
        sync.own = own
        sync.devices = { list }
        var received: [HubMessage] = []
        sync.receiveDevices = { message, _ in received.append(message); return list }
        var merged = 0
        sync.merge = { _ in merged += 1 }
        sync.records = { _ in [Data(#"{"k":"records","collections":[],"items":[]}"#.utf8)] }
        var kinds: [String] = []
        peer.received = { message, _, _ in kinds.append(message.k) }
        func tell(_ message: HubMessage) async throws {
            try await peer.send(JSONEncoder().encode(message), to: key.address(own))
        }
        client.update(active: true, key: key)
        peer.update(active: true, key: key)
        try await waitFor { client.online.count == 1 && peer.online.count == 1 }
        try await tell(HubMessage(k: "members", members: [], backup: true))
        try await tell(HubMessage(k: "records", collections: [], items: []))
        try await waitFor { received.count == 1 && merged == 1 }
        sync.localChange(after: 0)
        try await waitFor { kinds.contains("records") }

        // Another device was removed, but the new key is not there yet.
        list.retired = RetiredKey(name: key.groupKey.name, since: 0)
        let before = kinds.filter { $0 == "records" }.count
        let left = String(repeating: "c", count: 64)
        try await tell(HubMessage(k: "records", collections: [], items: []))
        try await tell(HubMessage(k: "members", members: [member(own, removedBy: other), member(left, removedBy: left)],
                                  accounts: accounts, backup: true))
        try await waitFor { received.count == 2 }
        XCTAssertEqual(received[1].members?.map { $0.removed == nil }, [true, false])
        XCTAssertNil(received[1].accounts)
        XCTAssertEqual(merged, 1)
        // It still says that there is something new in Drive, but not what.
        sync.localChange(after: 0)
        try await Task.sleep(for: .milliseconds(50))
        sync.publish([CloudWire.blob + String(repeating: "0", count: 64)])
        try await waitFor { kinds.contains("look") }
        XCTAssertEqual(kinds.filter { $0 == "records" }.count, before)

        list.hub = GroupHubKey.next(after: list.hub)
        try await tell(HubMessage(k: "records", collections: [], items: []))
        try await waitFor { merged == 2 }
    }

    func testAKeyWithAnImplausibleNumberIsRemovedFromDrive() async throws {
        let (fixture, key) = try fixture()
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        do {
            try CloudKeychain.save(Data([1]), as: "hub-test")
            try CloudKeychain.remove("hub-test")
        } catch { throw XCTSkip("This simulator has no keychain") }
        let drive = try FakeDrive(root: root)
        let body = try key.body()
        try drive.seed(key.path, body)
        try drive.seed(HubKey.prefix + "ffffffff-" + String(repeating: "0", count: 32) + ".json", body)
        let store = drive.store()
        let keys = HubKeys(drive: store, directory: root, account: fixture.room)
        let objects = try await store.list()
        let (chosen, publication) = try await keys.sync(Dictionary(uniqueKeysWithValues: objects.map { ($0.id, $0) }))
        XCTAssertEqual(chosen, key)
        XCTAssertNil(publication)
        let left = try await store.list()
        XCTAssertEqual(left.compactMap(\.key).filter { HubKey.generation($0) != nil }, [key.path])
        try await keys.clear()
    }

    @MainActor
    private func waitFor(_ condition: () throws -> Bool) async throws {
        for _ in 0..<200 {
            if try condition() { return }
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTFail("Timed out waiting for hub test event")
    }

    private func createCollection(_ name: String, in store: LibraryStore) throws {
        let data = try JSONSerialization.data(withJSONObject: ["name": name, "client_id": UUID().uuidString])
        _ = try store.edit(Mutation(path: "shelf/categories", body: data))
    }

    private func hasCollection(_ name: String, in store: LibraryStore) throws -> Bool {
        var found = false
        try store.visitCloudRows(collections: true, collection: {
            if $0.visible, $0.name?.v == name { found = true }
        }, item: { _ in })
        return found
    }
}

@MainActor
private final class FakeHub {
    var failures = 0
    var attempts = 0
    var drop = false
    var nowOffset: Int64 = 0
    private var sockets: [String: Socket] = [:]

    func connect(_ request: URLRequest) -> any HubSocket {
        attempts += 1
        let address = request.value(forHTTPHeaderField: "X-Slipstream-Address") ?? ""
        let room = request.value(forHTTPHeaderField: "Authorization") ?? ""
        let socket = Socket(address: address, room: room, hub: self)
        if failures > 0 {
            failures -= 1
            socket.close()
            return socket
        }
        let others = sockets.values.filter { $0.room == room && $0.address != address }
        sockets[address] = socket
        socket.enqueue(HubFrame(t: "hello", v: 1,
            now: Int64(Date().timeIntervalSince1970 * 1_000) + nowOffset, online: others.map(\.address)))
        for other in others { other.enqueue(HubFrame(t: "on", id: address)) }
        return socket
    }

    func disconnect(address: String, code: Int) { sockets[address]?.finish(code: code) }

    func deliver(_ frame: HubFrame, to address: String) { sockets[address]?.enqueue(frame) }

    private func removed(_ socket: Socket) {
        guard sockets[socket.address] === socket else { return }
        sockets[socket.address] = nil
        for other in sockets.values where other.room == socket.room {
            other.enqueue(HubFrame(t: "off", id: socket.address))
        }
    }

    private final class Socket: HubSocket {
        let address, room: String
        weak var hub: FakeHub?
        var closeCode = 0
        private var pending: [String] = []
        private var reader: CheckedContinuation<String?, Error>?

        init(address: String, room: String, hub: FakeHub) { self.address = address; self.room = room; self.hub = hub }

        func enqueue(_ frame: HubFrame) {
            guard closeCode == 0, let packed = try? JSONEncoder().encode(frame) else { return }
            let text = String(decoding: packed, as: UTF8.self)
            if let reader {
                self.reader = nil
                reader.resume(returning: text)
            } else { pending.append(text) }
        }

        func receive() async throws -> String? {
            if closeCode != 0 { throw CancellationError() }
            if !pending.isEmpty { return pending.removeFirst() }
            return try await withCheckedThrowingContinuation { reader = $0 }
        }

        func send(_ text: String) async throws {
            guard let hub, !hub.drop else { return }
            var frame = try JSONDecoder().decode(HubFrame.self, from: Data(text.utf8))
            frame.from = address
            for socket in hub.sockets.values where socket.address != address && socket.room == room
                && (frame.to == nil || frame.to == socket.address) { socket.enqueue(frame) }
        }

        func ping(_ reply: @escaping (Bool) -> Void) { reply(closeCode == 0) }
        func close() { finish(code: 1001) }

        func finish(code: Int) {
            guard closeCode == 0 else { return }
            closeCode = code
            hub?.removed(self)
            let waiting = reader
            reader = nil
            waiting?.resume(throwing: CancellationError())
        }
    }
}
