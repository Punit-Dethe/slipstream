import CryptoKit
import Network
import Security
import XCTest
@testable import Slipstream

final class ProtocolTests: XCTestCase {
    private let key = Data(0..<32)

    private func encoded(_ data: Data) -> String {
        data.base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }

    // Use the PC's literal QR prefix so the fixture catches a change to the wire format.
    private func code(_ json: String) -> String { "cloudwind://pair/" + encoded(Data(json.utf8)) }

    func testFileNamesDropDirectionControls() {
        XCTAssertEqual(safeName("invoice\u{202E}fdp.exe"), "invoicefdp.exe")
        XCTAssertEqual(safeName("\u{2066}a:b\u{200F}.txt"), "a_b.txt")
        let long = safeName(String(repeating: "\u{5831}", count: 150) + ".pdf")
        XCTAssertLessThanOrEqual(long.utf8.count, 180)
        XCTAssertTrue(long.hasSuffix("\u{5831}.pdf"))
        XCTAssertEqual(safeName(String(repeating: "x", count: 300) + ".pdf").count, 120)
    }

    func testLegacyBearerVector() throws {
        let pair = try XCTUnwrap(Pairing.parse(code("""
            {"key":"\(encoded(key))","fp":"\(String(repeating: "a", count: 64))","port":47615,"url":"obsolete"}
            """)))
        XCTAssertEqual(pair.bearer, "a705ba1efe81f5e88a6bde701f73204c7dade81427253c5881607ff21720cbcc")
        XCTAssertEqual(pair.port, 47615)
    }

    func testCompactPairingVector() throws {
        let f = encoded(Data(repeating: 0xab, count: 32))
        let t = encoded(Data(repeating: 0xcd, count: 16))
        let pair = try XCTUnwrap(Pairing.parse(code("""
            {"v":2,"f":"\(f)","t":"\(t)","n":"Studio PC","a":"wKgBBQoAAAI"}
            """)))
        XCTAssertEqual(pair.addresses, ["192.168.1.5", "10.0.0.2"])
        XCTAssertEqual(pair.fingerprint, String(repeating: "ab", count: 32))
        XCTAssertEqual(pair.offer, t)
        XCTAssertEqual(pair.pcName, "Studio PC")
        XCTAssertNil(pair.bearer)
        XCTAssertNil(Pairing.parse(code("{\"v\":2,\"f\":\"\(f)\",\"t\":\"\(t)\",\"a\":\"AQI\"}")))
        XCTAssertNil(Pairing.parse("hello"))
    }

    func testChaChaEmptyVector() throws {
        let key = SymmetricKey(data: Data(repeating: 0, count: 32))
        let nonce = try ChaChaPoly.Nonce(data: Data(repeating: 0, count: 12))
        let box = try ChaChaPoly.seal(Data(), using: key, nonce: nonce)
        XCTAssertEqual(hex(box.tag), "4eb972c9a8fb3a1b382bb4d36f5ffad1")
    }

    func testHChaChaPublishedVector() {
        let nonce = Data([0, 0, 0, 9, 0, 0, 0, 74, 0, 0, 0, 0, 49, 65, 89, 39])
        XCTAssertEqual(hex(LegacyFrame.hChaCha(key, nonce)),
                       "82413b4227b27bfed30e42508a877d73a0f9e4d58a74a853c12ec41326d3ecdc")
    }

    func testRustFrameAndTamper() throws {
        let file = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "rust", withExtension: "cwnd"))
        let cipher = try Data(contentsOf: file)
        let (meta, data) = try LegacyFrame.decode(cipher, key: key)
        XCTAssertEqual(meta.name, "fixture ü.jpg")
        XCTAssertEqual(meta.modified, 1_700_000_000)
        XCTAssertEqual(data, Data((0..<1000).map { UInt8($0 * 31 % 251) }))
        var corrupt = cipher
        corrupt[corrupt.count / 2] ^= 1
        XCTAssertThrowsError(try LegacyFrame.decode(corrupt, key: key))
        XCTAssertThrowsError(try LegacyFrame.decode(Data(cipher.dropLast(80)), key: key))
    }

    func testBatchMetadataAndLossyOutbox() throws {
        let body = """
        {"items":[
        {"id":"00000000000000000000000000000002","kind":"file","name":"photo.jpg","size":12345,"created":2,
         "batch_id":"00000000000000000000000000000003","batch_total":2,"batch_bytes":12350},
        {"id":"00000000000000000000000000000001","kind":"text","text":"hello","size":5,"created":1},
        {"id":"CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC","kind":"link","text":"https://example.com/x","created":3},
        {"id":"wrong","kind":"file","size":5,"created":1}, {"kind":"future"}]}
        """
        let items = try JSONDecoder().decode(OutboxListing.self, from: Data(body.utf8)).validItems
        XCTAssertEqual(items.map(\.kind), ["text", "file", "link"])
        XCTAssertEqual(items.last?.size, 0)
        XCTAssertEqual(items.last?.id, String(repeating: "c", count: 32))
        XCTAssertTrue(try JSONDecoder().decode(OutboxListing.self, from: Data(#"{"v":1}"#.utf8)).validItems.isEmpty)
        let batch = try XCTUnwrap(items.first(where: { $0.kind == "file" })?.batch)
        XCTAssertEqual(batch.total_items, 2)
        XCTAssertEqual(batch.fields["batch_bytes"], "12350")
        var progress = BatchProgress()
        XCTAssertEqual(progress.before(items[1], legacy: batch).fraction, 0)
        progress.finish(items[0], legacy: batch)
        XCTAssertEqual(progress.before(items[1], legacy: batch).fraction, 5.0 / 12350.0)
    }

    func testAndroidShareNormalizationVectors() {
        XCTAssertEqual(normalizedShare("\"Cool Title\" - https://example.com/post.").text, "https://example.com/post")
        XCTAssertEqual(normalizedShare("<https://example.com/wrapped>").text, "https://example.com/wrapped")
        XCTAssertEqual(normalizedShare("See (https://en.wikipedia.org/wiki/Rust_(programming_language)).").text,
                       "https://en.wikipedia.org/wiki/Rust_(programming_language)")
        XCTAssertEqual(normalizedShare("Compare https://a.com and https://b.com").kind, "text")
        XCTAssertEqual(normalizedShare("fun greet() {\n  return 42;\n}").kind, "code")
        XCTAssertEqual(normalizedShare("git clone https://example.com/repo.git").kind, "code")
        XCTAssertEqual(normalizedShare("  #0A84FF  ").text, "#0A84FF")
        XCTAssertEqual(normalizedShare("  Remember to buy milk  ").text, "  Remember to buy milk  ")
    }

    func testOutboxReceiptAndSizePolicy() throws {
        let item = OutboxItem(id: String(repeating: "a", count: 32), kind: "file", name: "../photo.jpg",
                              size: 100 * 1024 * 1024 + 1, created: 1)
        var inbox = Inbox()
        inbox.reconcile([item])
        XCTAssertTrue(item.isLarge)
        XCTAssertEqual(inbox.pending.map(\.id), [item.id])
        inbox.approved.insert(item.id)
        let entry = Received(item: item, filename: safeName(item.name))
        inbox.record(entry)
        inbox.record(entry)
        XCTAssertEqual(inbox.received.map(\.id), [item.id])
        XCTAssertEqual(entry.filename, "photo.jpg")
        XCTAssertNotNil(inbox.delivered[item.id])
        XCTAssertTrue(inbox.pending.isEmpty)
        XCTAssertTrue(inbox.approved.isEmpty)
    }

    func testOutgoingQueuePreservesBatchAndJobIDs() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let disk = try Disk(root: root)
        let job = try disk.enqueue([.text("hello"), .text("Title\nhttps://example.com")])
        let reloaded = try XCTUnwrap(disk.queued().first)
        XCTAssertEqual(reloaded.id, job.id)
        XCTAssertEqual(reloaded.items.map(\.id), job.items.map(\.id))
        XCTAssertEqual(reloaded.items.last?.name, "Shared link.txt")
        XCTAssertEqual(reloaded.batch?.total_bytes, 24)
        XCTAssertEqual(reloaded.batch?.total_items, 2)
    }

    func testDiscoverySubnetBounds() throws {
        let address = try XCTUnwrap(Subnet.parse("192.168.7.22"))
        let subnet = Subnet(address: address, mask: 0xffff0000)
        let known = try XCTUnwrap(Subnet.parse("192.168.2.19"))
        let candidates = subnet.candidates(known: [known])
        XCTAssertEqual(candidates.count, 253)
        XCTAssertEqual(candidates.prefix(2).map(Subnet.format), ["192.168.7.1", "192.168.7.19"])
        XCTAssertFalse(candidates.contains(address))
        XCTAssertNil(Subnet.parse("192.168.01.10"))
    }

    func testAChangedWifiAddressChangesThePathWithoutRenamingTheInterface() throws {
        let first = Subnet(address: try XCTUnwrap(Subnet.parse("192.168.1.5")), mask: 0xffffff00)
        let second = Subnet(address: try XCTUnwrap(Subnet.parse("192.168.1.6")), mask: 0xffffff00)
        XCTAssertNotEqual(PhoneNetworkPath(status: .satisfied, interfaces: ["en0"], subnets: [first], wifi: true),
                          PhoneNetworkPath(status: .satisfied, interfaces: ["en0"], subnets: [second], wifi: true))
    }

    func testShelfFullSnapshotThenDeletedCategory() throws {
        var shelf = Shelf()
        let full = """
        {"cursor":"epoch.1","full":true,"more":false,"categories":[{"id":"ideas","name":"Ideas","order":1,"updated":1}],
        "items":[],"deleted":{"categories":[],"items":[]}}
        """
        let delta = """
        {"cursor":"epoch.2","full":false,"more":false,"categories":[],"items":[],
        "deleted":{"categories":["ideas"],"items":[]}}
        """
        shelf.apply(try JSONDecoder().decode(Changes.self, from: Data(full.utf8)))
        XCTAssertEqual(shelf.ordered.map(\.id), ["ideas"])
        shelf.apply(try JSONDecoder().decode(Changes.self, from: Data(delta.utf8)))
        XCTAssertTrue(shelf.ordered.isEmpty)
        XCTAssertEqual(shelf.cursor, "epoch.2")
    }

    func testMDNSTxtMatchingAndCandidateOrdering() throws {
        let pin = String(repeating: "0123456789abcdef", count: 4)
        let other = String(repeating: "fedcba9876543210", count: 4)

        XCTAssertTrue(MDNSMatch.matchesTXT(["id": pin, "v": "1"], pinnedFingerprint: pin))
        XCTAssertTrue(MDNSMatch.matchesTXT(["ID": " \(pin.uppercased()) "], pinnedFingerprint: pin))
        XCTAssertFalse(MDNSMatch.matchesTXT(["id": other], pinnedFingerprint: pin))
        XCTAssertFalse(MDNSMatch.matchesTXT(["id": "short"], pinnedFingerprint: pin))
        XCTAssertFalse(MDNSMatch.matchesTXT(["v": "1"], pinnedFingerprint: pin))

        XCTAssertEqual(MDNSMatch.extractIPv4(Data([192, 168, 1, 44])), "192.168.1.44")
        XCTAssertNil(MDNSMatch.extractIPv4(Data([127, 0, 0, 1])))
        XCTAssertNil(MDNSMatch.extractIPv4(Data([8, 8, 8, 8])))
        XCTAssertNil(MDNSMatch.extractIPv4(Data([192, 168, 1])))

        let phoneIP = try XCTUnwrap(Subnet.parse("192.168.1.50"))
        let subnet = Subnet(address: phoneIP, mask: 0xffffff00)
        let ordered = MDNSMatch.orderCandidates(
            mdns: [
                LANEndpoint(host: "10.0.0.5", port: 47616),
                LANEndpoint(host: "192.168.1.50", port: 47616),
                LANEndpoint(host: "192.168.1.88", port: 47616)
            ],
            storedHosts: ["192.168.1.20", "192.168.1.50", "172.16.0.9"],
            defaultPort: 47615,
            subnets: [subnet]
        )
        XCTAssertEqual(ordered, [
            LANEndpoint(host: "192.168.1.88", port: 47616),
            LANEndpoint(host: "10.0.0.5", port: 47616),
            LANEndpoint(host: "192.168.1.20", port: 47615),
            LANEndpoint(host: "172.16.0.9", port: 47615)
        ])
    }

    func testConnectionBackoffAndStateTransitions() {
        let schedule = (0...8).map { ConnectionPolicy.backoffSeconds(attempt: $0, jitterUnit: 0.0) }
        XCTAssertEqual(schedule, [0.5, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 60.0, 60.0])
        XCTAssertEqual(ConnectionPolicy.backoffSeconds(attempt: 0, jitterUnit: 1.0), 0.6, accuracy: 0.0001)
        XCTAssertEqual(ConnectionPolicy.backoffSeconds(attempt: 8, jitterUnit: 1.0), 60.0, accuracy: 0.0001)
        XCTAssertEqual(ConnectionPolicy.backoffSeconds(attempt: 8, jitterUnit: 1.0, longest: 8.0), 8.0, accuracy: 0.0001)

        XCTAssertEqual(ConnectionPolicy.reduce(.offline, event: .startConnect), .connecting)
        XCTAssertEqual(ConnectionPolicy.reduce(.connecting, event: .connected), .connected)
        XCTAssertEqual(ConnectionPolicy.reduce(.connected, event: .disconnected), .offline)
        XCTAssertEqual(ConnectionPolicy.reduce(.offline, event: .foregrounded), .connecting)
        XCTAssertEqual(ConnectionPolicy.reduce(.offline, event: .mdnsFound), .connecting)
        XCTAssertEqual(ConnectionPolicy.reduce(.offline, event: .networkChanged), .connecting)
        XCTAssertEqual(ConnectionPolicy.reduce(.connected, event: .revoked), .needsPairing)
        XCTAssertEqual(ConnectionPolicy.reduce(.needsPairing, event: .mdnsFound), .needsPairing)
        XCTAssertTrue(ConnectionPolicy.resetsBackoff(.mdnsFound))
        XCTAssertTrue(ConnectionPolicy.resetsBackoff(.networkChanged))
        XCTAssertTrue(ConnectionPolicy.resetsBackoff(.foregrounded))
        XCTAssertFalse(ConnectionPolicy.resetsBackoff(.offline))
    }

    func testDownloadResumePolicyAndEventDecoding() throws {
        let sha = String(repeating: "a", count: 64)
        XCTAssertEqual(
            DownloadResumePolicy.decide(
                statusCode: 206, offset: 100, expectedSize: 250, expectedEtag: sha,
                contentRange: "bytes 100-249/250", responseEtag: "\"\(sha.uppercased())\""
            ),
            .append(offset: 100)
        )
        XCTAssertEqual(
            DownloadResumePolicy.decide(
                statusCode: 206, offset: 100, expectedSize: 250, expectedEtag: sha,
                contentRange: "bytes 0-249/250", responseEtag: "\"\(sha)\""
            ),
            .invalidResume
        )
        XCTAssertEqual(
            DownloadResumePolicy.decide(
                statusCode: 206, offset: 100, expectedSize: 250, expectedEtag: sha,
                contentRange: "bytes 100-249/250", responseEtag: "\"\(String(repeating: "b", count: 64))\""
            ),
            .invalidResume
        )
        XCTAssertEqual(
            DownloadResumePolicy.decide(
                statusCode: 200, offset: 100, expectedSize: 250, expectedEtag: sha,
                contentRange: nil, responseEtag: nil
            ),
            .overwrite
        )

        let combined = try JSONDecoder().decode(LANEvent.self, from: Data("""
            {"v":1,"generation":"10","kind":"both","kinds":["outbox","shelf"],"outbox_generation":"7","shelf_cursor":"ep.5"}
            """.utf8))
        XCTAssertTrue(combined.hasOutbox)
        XCTAssertTrue(combined.hasShelf)
        XCTAssertFalse(combined.isLegacy)

        let legacy = try JSONDecoder().decode(LANEvent.self, from: Data("""
            {"v":1,"generation":"11"}
            """.utf8))
        XCTAssertTrue(legacy.isLegacy)
        XCTAssertFalse(legacy.hasOutbox)
        XCTAssertFalse(legacy.hasShelf)
    }

    func testMultiCategoryMirrorCountsLegacyMigrationAndDeletes() throws {
        // Legacy shelf.json without `categories` key decodes and falls back to `category`.
        let legacyClipJSON = """
            {"id":"i-old","kind":"text","category":"ideas","text":"legacy","size":6,"created":1,"updated":1,
             "favorite":false,"has_file":false,"has_thumb":false}
            """
        let legacyClip = try JSONDecoder().decode(Clip.self, from: Data(legacyClipJSON.utf8))
        XCTAssertNil(legacyClip.categories)
        XCTAssertEqual(legacyClip.effectiveCategories, ["ideas"])
        XCTAssertTrue(legacyClip.isInCategory("ideas"))

        var shelf = Shelf()
        let snapshot = """
        {"cursor":"ep.1","full":true,"more":false,
         "categories":[
           {"id":"ideas","name":"Ideas","order":0,"updated":1},
           {"id":"work","name":"Work","order":1,"updated":1},
           {"id":"grain","name":"Grain","order":2,"updated":1,"exclude_from_all":true}
         ],
         "items":[
           {"id":"i-shared","kind":"file","category":"ideas","categories":["ideas","work"],"name":"a.pdf",
            "size":100,"created":1,"updated":1,"favorite":false,"has_file":true,"has_thumb":false},
           {"id":"i-mixed","kind":"text","category":"grain","categories":["grain","work"],"text":"keep",
            "size":4,"created":2,"updated":2,"favorite":false,"has_file":false,"has_thumb":false},
           {"id":"i-grain","kind":"text","category":"grain","categories":["grain"],"text":"only grain",
            "size":10,"created":3,"updated":3,"favorite":false,"has_file":false,"has_thumb":false}
         ],
         "deleted":{"categories":[],"items":[]}}
        """
        let fullRemoved = shelf.apply(try JSONDecoder().decode(Changes.self, from: Data(snapshot.utf8)))
        XCTAssertTrue(fullRemoved.isEmpty)
        XCTAssertEqual(shelf.categoryCount("ideas"), 1)
        XCTAssertEqual(shelf.categoryCount("work"), 2)
        XCTAssertEqual(shelf.categoryCount("grain"), 2)
        XCTAssertFalse(shelf.isExcludedFromAll(try XCTUnwrap(shelf.items["i-mixed"]), excluded: ["grain"]))
        XCTAssertTrue(shelf.isExcludedFromAll(try XCTUnwrap(shelf.items["i-grain"]), excluded: ["grain"]))

        // Deleting `ideas` keeps `i-shared` in `work` and does NOT mark it for cache cleanup.
        let deleteIdeas = """
        {"cursor":"ep.2","full":false,"more":false,"categories":[],"items":[],
         "deleted":{"categories":["ideas"],"items":[]}}
        """
        let removed1 = shelf.apply(try JSONDecoder().decode(Changes.self, from: Data(deleteIdeas.utf8)))
        XCTAssertTrue(removed1.isEmpty)
        XCTAssertEqual(shelf.items["i-shared"]?.category, "work")
        XCTAssertEqual(shelf.items["i-shared"]?.effectiveCategories, ["work"])

        // Deleting `work` removes `i-shared` (0 collections left) and marks ONLY `i-shared` for cleanup.
        let deleteWork = """
        {"cursor":"ep.3","full":false,"more":false,"categories":[],"items":[],
         "deleted":{"categories":["work"],"items":[]}}
        """
        let removed2 = shelf.apply(try JSONDecoder().decode(Changes.self, from: Data(deleteWork.utf8)))
        XCTAssertEqual(removed2, ["i-shared"])
        XCTAssertNil(shelf.items["i-shared"])
        XCTAssertEqual(shelf.items["i-mixed"]?.effectiveCategories, ["grain"])
    }

    func testPairingStoreQueryRespectsAccessGroupFlag() {
        let fallback = PairingStore.query(account: "phone-signing-key", includeAccessGroup: false)
        XCTAssertEqual(fallback[kSecAttrAccount as String] as? String, "phone-signing-key")
        XCTAssertNil(fallback[kSecAttrAccessGroup as String])
        let grouped = PairingStore.query(includeAccessGroup: true)
        XCTAssertEqual(grouped[kSecAttrAccessGroup as String] as? String, SharedConfig.keychainGroup)
    }
}
