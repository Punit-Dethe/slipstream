import CryptoKit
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
}
