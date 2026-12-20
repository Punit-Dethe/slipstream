import Foundation
import XCTest
@testable import Slipstream

final class LiveAgentTests: XCTestCase {
    struct Fixture: Decodable {
        var apiPort: Int
        var lanPort: Int
        var files: [String]
    }

    struct PairOffer: Decodable { var code: String }

    func testPairsSendsFileAndReceivesBatch() async throws {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "live-agent", withExtension: "json"))
        guard let fixture = try? JSONDecoder().decode(Fixture.self, from: Data(contentsOf: url)) else {
            throw XCTSkip("Run the iOS workflow to provision the isolated Rust agent.")
        }
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let disk = try Disk(root: root)
        let offerJSON = try await localAPI("pair", port: fixture.apiPort)
        let offer = try JSONDecoder().decode(PairOffer.self, from: offerJSON)
        var pairing = try XCTUnwrap(Pairing.parse(offer.code))
        pairing.port = fixture.lanPort
        pairing.addresses = ["127.0.0.1"]
        let (lan, enrolled) = try await Discovery().connect(pairing, name: "Test iPhone", enrollForGroup: false)
        let deviceID = try XCTUnwrap(enrolled.deviceID)
        XCTAssertNotNil(enrolled.token)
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

        _ = try await localAPI("send", port: fixture.apiPort, body: ["device_id": deviceID, "files": fixture.files])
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

    private func localAPI(_ path: String, port: Int, body: [String: Any]? = nil) async throws -> Data {
        let url = try XCTUnwrap(URL(string: "http://127.0.0.1:\(port)/api/\(path)"))
        var request = URLRequest(url: url, timeoutInterval: 5)
        if let body {
            request.httpMethod = "POST"
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONSerialization.data(withJSONObject: body)
        }
        let (data, response) = try await URLSession.shared.data(for: request)
        let code = (response as? HTTPURLResponse)?.statusCode
        XCTAssertEqual(code, 200)
        return data
    }
}
