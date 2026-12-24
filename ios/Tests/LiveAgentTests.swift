import Foundation
import XCTest
@testable import Slipstream

final class LiveAgentTests: XCTestCase {
    struct Fixture: Decodable {
        var apiPort: Int
        var apiToken: String
        var lanPort: Int
        var files: [String]
    }

    struct AddCard: Decodable { var qr: String }

    func testPairsSendsFileAndReceivesBatch() async throws {
        let fixture = try loadFixture()
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let disk = try Disk(root: root)
        let cardJSON = try await localAPI("peers/add/open", fixture: fixture, body: ["fresh": true])
        let card = try JSONDecoder().decode(AddCard.self, from: cardJSON)
        var pairing = try XCTUnwrap(Pairing.parse(card.qr))
        pairing.port = fixture.lanPort
        pairing.addresses = ["127.0.0.1"]
        let (lan, enrolled) = try await Discovery().connect(pairing, name: "Test iPhone", enrollForGroup: true)
        defer {
            if let groupDisk = try? Disk(pairing: enrolled) {
                try? FileManager.default.removeItem(at: groupDisk.root)
            }
        }
        _ = try await localAPI("peers/add/close", fixture: fixture, body: [:])
        let deviceID = try XCTUnwrap(enrolled.deviceID)
        XCTAssertEqual(enrolled.group, true)
        XCTAssertEqual(lan.host, "127.0.0.1")

        let outgoing = root.appendingPathComponent("synthetic-upload.bin")
        try Data([0, 10, 100, 200]).write(to: outgoing)
        let job = try disk.enqueue([.file(outgoing, name: outgoing.lastPathComponent, mime: "application/octet-stream")])
        let failures = try await Transfers.drain(disk, over: lan)
        XCTAssertTrue(failures.isEmpty)
        XCTAssertTrue(try disk.queued().isEmpty)
        let item = try XCTUnwrap(job.items.first)
        let receipt = try await lan.data("plan", method: "POST", json: ["items": [[
            "id": item.id, "sha256": item.sha256, "size": item.size, "delivery": "quick", "client_id": item.id
        ]]])
        let plan = try XCTUnwrap(JSONSerialization.jsonObject(with: receipt) as? [String: Any])
        XCTAssertEqual(plan["have"] as? [String], [item.id])

        _ = try await localAPI("send", fixture: fixture, body: ["device_id": deviceID, "files": fixture.files])
        var items: [OutboxItem] = []
        for _ in 0..<30 {
            let data = try await lan.data("outbox", query: ["wait": "0"])
            items = try JSONDecoder().decode(OutboxListing.self, from: data).validItems
            if items.count == 2 { break }
            try await Task.sleep(for: .milliseconds(200))
        }
        XCTAssertEqual(items.count, 2)
        let batch = try XCTUnwrap(items.first?.batch)
        XCTAssertEqual(batch.total_items, 2)
        XCTAssertEqual(batch.total_bytes, 8)
        var inbox = Inbox()
        for item in items {
            XCTAssertEqual(item.batch, batch)
            let entry = try await Receiver.receive(item, disk: disk, lan: lan)
            let file = try XCTUnwrap(disk.receivedFile(entry))
            XCTAssertEqual(try Data(contentsOf: file), Data(item.name == "from-pc-a.bin" ? "AAAA".utf8 : "BBBB".utf8))
            inbox.record(entry)
            try disk.save(inbox, "inbox.json")
            try await lan.data("outbox/\(item.id)/ack", method: "POST")
        }
        let final = try await lan.data("outbox")
        XCTAssertTrue(try JSONDecoder().decode(OutboxListing.self, from: final).validItems.isEmpty)
    }

    func testGroupJoinSessionExchangeAndBidirectionalCollectionSync() async throws {
        let fixture = try loadFixture()
        let identity = try PhoneIdentity.load()

        // 1. Join the computer's device group through /lan/v1/pair using an open Add a device card.
        let card = try JSONDecoder().decode(AddCard.self, from: await localAPI("peers/add/open", fixture: fixture, body: ["fresh": true]))
        var pairing = try XCTUnwrap(Pairing.parse(card.qr))
        pairing.port = fixture.lanPort
        pairing.addresses = ["127.0.0.1"]
        let (groupLAN, enrolled) = try await Discovery().connect(pairing, name: "Live Group iPhone", enrollForGroup: true)
        _ = try await localAPI("peers/add/close", fixture: fixture, body: [:])
        let disk = try Disk(pairing: enrolled)
        defer { try? FileManager.default.removeItem(at: disk.root) }

        XCTAssertEqual(enrolled.group, true)
        XCTAssertNil(enrolled.token)
        XCTAssertEqual(enrolled.deviceID, identity.id)
        XCTAssertEqual(groupLAN.host, "127.0.0.1")

        // 2. Open a signed session and exchange the device list; digests must match afterwards.
        let groupStore = GroupStore(disk: disk)
        let session = try await groupLAN.sessionCredentials()
        XCTAssertFalse(session.token.isEmpty)
        let exchanged = try await groupLAN.exchangeDevices(groupStore, force: true, isCurrent: { true })
        XCTAssertEqual(exchanged.digest, session.members)
        XCTAssertEqual(exchanged.records[identity.id]?.live, true)
        XCTAssertEqual(exchanged.records[enrolled.fingerprint]?.live, true)

        // 3. Signed profile rename propagates to the computer and digests stay equal.
        try groupStore.change { try $0.rename("Live Renamed iPhone", identity: identity) }
        let afterRename = try await groupLAN.exchangeDevices(groupStore, force: true, isCurrent: { true })
        let freshSession = try await groupLAN.sessionCredentials(failedToken: session.token)
        XCTAssertEqual(afterRename.digest, freshSession.members)
        XCTAssertEqual(afterRename.records[identity.id]?.name.v, "Live Renamed iPhone")

        // 4. Sync a collection item both ways against the real Rust agent.
        let catData = try await groupLAN.data("shelf/categories", method: "POST", json: [
            "client_id": UUID().uuidString, "name": "Live Shared"
        ])
        let pcCat = try JSONDecoder().decode(Category.self, from: catData)
        _ = try await groupLAN.data("shelf/items", method: "POST", json: [
            "client_id": UUID().uuidString, "category": pcCat.id, "kind": "text", "text": "From computer to phone"
        ])

        let store = LibraryStore(disk: disk, writer: identity.id)
        try store.migrate()
        let pulled = try await GroupSync.sync(store, with: groupLAN, isCurrent: { true })
        XCTAssertTrue(pulled)

        let phoneShelf = try store.shelf()
        let syncedCat = try XCTUnwrap(phoneShelf.ordered.first { $0.name == "Live Shared" })
        let syncedPCItem = try XCTUnwrap(phoneShelf.items.values.first { $0.text == "From computer to phone" })
        XCTAssertTrue(syncedPCItem.isInCategory(syncedCat.id))

        _ = try store.add([.text("From phone to computer")], category: syncedCat.id)
        let photo = disk.root.appendingPathComponent("from-phone.bin")
        try Data(repeating: 7, count: 200_000).write(to: photo)
        _ = try store.add([.file(photo, name: "from-phone.bin", mime: "application/octet-stream")], category: syncedCat.id)
        XCTAssertEqual(try store.unsent().count, 1)
        let starBody = try JSONSerialization.data(withJSONObject: ["favorite": true])
        _ = try store.edit(Mutation(path: "shelf/items/\(wireEncode(syncedPCItem.id))/update", body: starBody))
        _ = try await GroupSync.sync(store, with: groupLAN, isCurrent: { true })

        var pcShelf = Shelf()
        var cursor: String?
        repeat {
            var query = ["wait": "0"]
            if let cursor { query["since"] = cursor }
            let changes = try JSONDecoder().decode(Changes.self, from: await groupLAN.data("shelf/changes", query: query))
            pcShelf.apply(changes)
            cursor = changes.more ? changes.cursor : nil
        } while cursor != nil

        let fromPhoneOnPC = try XCTUnwrap(pcShelf.items.values.first { $0.text == "From phone to computer" })
        XCTAssertTrue(fromPhoneOnPC.isInCategory(pcCat.id))
        XCTAssertEqual(pcShelf.items.values.first { $0.name == "from-phone.bin" }?.size, 200_000)
        XCTAssertTrue(try store.unsent().isEmpty)
        let starredOnPC = try XCTUnwrap(pcShelf.items.values.first { $0.text == "From computer to phone" })
        XCTAssertTrue(starredOnPC.favorite)

        // Repeated sync with no changes must stop echoing.
        let echoed = try await GroupSync.sync(store, with: groupLAN, isCurrent: { true })
        XCTAssertFalse(echoed)

        // 5. Removing the phone on the computer invalidates its session with 401 removed.
        _ = try await localAPI("peers/\(identity.id)/remove", fixture: fixture, body: [:])
        do {
            _ = try await groupLAN.data("hello")
            XCTFail("Expected 401 removed after computer removed this iPhone")
        } catch let error as LANError {
            XCTAssertEqual(error.status, 401)
            XCTAssertEqual(error.code, "removed")
        }
    }

    private func loadFixture() throws -> Fixture {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "live-agent", withExtension: "json"))
        guard let fixture = try? JSONDecoder().decode(Fixture.self, from: Data(contentsOf: url)) else {
            throw XCTSkip("Run the iOS workflow to provision the isolated Rust agent.")
        }
        return fixture
    }

    private func localAPI(_ path: String, fixture: Fixture, body: [String: Any]? = nil) async throws -> Data {
        let url = try XCTUnwrap(URL(string: "http://127.0.0.1:\(fixture.apiPort)/api/\(path)"))
        var request = URLRequest(url: url, timeoutInterval: 5)
        request.setValue(fixture.apiToken, forHTTPHeaderField: "X-Slipstream-Token")
        if let body {
            request.httpMethod = "POST"
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONSerialization.data(withJSONObject: body)
        }
        let (data, response) = try await URLSession.shared.data(for: request)
        let code = (response as? HTTPURLResponse)?.statusCode
        XCTAssertTrue(code == 200 || code == 204, "unexpected HTTP status: \(String(describing: code))")
        return data
    }
}
