import CryptoKit
import XCTest
@testable import Slipstream

@MainActor
final class UpdatesTests: XCTestCase {
    private let ours = P256.Signing.PrivateKey()
    private var ourKey: String { ours.publicKey.x963Representation.base64EncodedString() }
    private var pages: [String: Data] = [:]
    private var asked = 0
    private var now = Date(timeIntervalSince1970: 1_800_000_000)
    private let suite = "updates-tests"

    override func setUp() async throws { UserDefaults().removePersistentDomain(forName: suite) }
    override func tearDown() async throws { UserDefaults().removePersistentDomain(forName: suite) }

    private func fixture(_ name: String, _ type: String) throws -> Data {
        try Data(contentsOf: XCTUnwrap(Bundle(for: Self.self).url(forResource: name, withExtension: type)))
    }

    private func sign(_ body: Data) throws -> String { try ours.signature(for: body).derRepresentation.base64EncodedString() }

    private func manifest(format: Int = 1, version: String = "1.2.3", notes: [(String, String)] = [("Title", "One sentence.")]) throws -> Data {
        try JSONSerialization.data(withJSONObject: [
            "format": format, "version": version, "later": true, "notes": notes.map { ["title": $0.0, "text": $0.1] }
        ] as [String: Any])
    }

    private func read(_ body: Data) throws -> UpdateManifest? {
        UpdateManifest.read(body, signature: try sign(body), key: ourKey)
    }

    func testTheSharedExampleIsReadAndNothingElse() throws {
        let body = try fixture("update", "json")
        let signature = String(decoding: try fixture("update.json", "sig"), as: UTF8.self)
        let key = String(decoding: try fixture("public-key", "txt"), as: UTF8.self)
        let update = try XCTUnwrap(UpdateManifest.read(body, signature: signature, key: key))
        XCTAssertEqual(update.version, "9.8.7")
        XCTAssertEqual(update.notes.map(\.title), ["Updates by themselves", "A nicer goodbye"])
        for at in [0, body.count / 2, body.count - 1] {
            var changed = body
            changed[at] ^= 1
            XCTAssertNil(UpdateManifest.read(changed, signature: signature, key: key))
        }
        XCTAssertNil(UpdateManifest.read(body, signature: signature))
        XCTAssertNil(UpdateManifest.read(body, signature: signature, key: ourKey))
        XCTAssertNil(UpdateManifest.read(body, signature: "", key: key))
        XCTAssertNil(UpdateManifest.read(body, signature: "not base64", key: key))
    }

    func testASignedFileStillHasToBeAsAgreed() throws {
        XCTAssertNotNil(try read(manifest()))
        XCTAssertNil(try read(manifest(format: 2)))
        for version in ["1.2", "1.2.3.4", "1.2.x", "v1.2.3", "1.02.3", "1.2.3-beta", "1.+2.3", ""] {
            XCTAssertNil(try read(manifest(version: version)), version)
        }
        XCTAssertNil(try read(manifest(notes: [])))
        XCTAssertNotNil(try read(manifest(notes: Array(repeating: ("a", "b"), count: 6))))
        XCTAssertNil(try read(manifest(notes: Array(repeating: ("a", "b"), count: 7))))
        XCTAssertNotNil(try read(manifest(notes: [(String(repeating: "ä", count: 40), String(repeating: "🙂", count: 140))])))
        XCTAssertNil(try read(manifest(notes: [(String(repeating: "a", count: 41), "b")])))
        XCTAssertNil(try read(manifest(notes: [("a", String(repeating: "b", count: 141))])))
    }

    func testOnlyUp() {
        XCTAssertTrue(UpdateManifest.isNewer("0.2.5", than: "0.2.4"))
        XCTAssertTrue(UpdateManifest.isNewer("0.2.10", than: "0.2.9"))
        XCTAssertTrue(UpdateManifest.isNewer("1.0.0", than: "0.99.99"))
        XCTAssertFalse(UpdateManifest.isNewer("0.2.4", than: "0.2.4"))
        XCTAssertFalse(UpdateManifest.isNewer("0.2.3", than: "0.2.4"))
    }

    private func release(_ version: String) throws {
        let body = try manifest(version: version)
        pages = ["update.json": body, "update.json.sig": Data(try sign(body).utf8)]
    }

    private func updates() -> Updates {
        Updates(defaults: UserDefaults(suiteName: suite)!, own: "0.2.3", key: ourKey, clock: { self.now }, fetch: { url in
            try await MainActor.run {
                self.asked += 1
                guard let page = self.pages[url.lastPathComponent] else { throw URLError(.notConnectedToInternet) }
                return page
            }
        })
    }

    func testItLooksOnceADayAndOnlyIfWanted() async throws {
        try release("0.2.5")
        let updates = updates()
        updates.automatic = false
        await updates.lookIfDue()
        XCTAssertEqual(asked, 0)
        updates.automatic = true
        await updates.lookIfDue()
        XCTAssertEqual(updates.newer?.version, "0.2.5")
        now += 23 * 3600
        await updates.lookIfDue()
        await self.updates().lookIfDue()
        XCTAssertEqual(asked, 2)
        now += 2 * 3600
        await updates.lookIfDue()
        XCTAssertEqual(asked, 4)
        // The clock was wrong and is set back.
        now -= 400 * 24 * 3600
        await updates.lookIfDue()
        XCTAssertEqual(asked, 6)
    }

    func testEachVersionComesByItselfOnce() async throws {
        try release("0.2.5")
        let updates = updates()
        XCTAssertFalse(updates.isNews)
        _ = await updates.look()
        XCTAssertTrue(updates.isNews)
        updates.show()
        XCTAssertTrue(updates.open)
        updates.open = false
        XCTAssertFalse(updates.isNews)
        // It stays in the settings, also after the next start.
        let later = self.updates()
        XCTAssertEqual(later.newer?.version, "0.2.5")
        XCTAssertFalse(later.isNews)
        try release("0.2.6")
        _ = await later.look()
        XCTAssertTrue(later.isNews)
        later.automatic = false
        XCTAssertFalse(later.isNews)
    }

    func testTheSameVersionAndNoAnswer() async throws {
        try release("0.2.3")
        let updates = updates()
        let looked = await updates.look()
        XCTAssertTrue(looked)
        XCTAssertNil(updates.newer)
        XCTAssertTrue(updates.upToDate)
        pages = [:]
        let offline = await updates.look()
        XCTAssertFalse(offline)
        XCTAssertFalse(updates.looking)
    }
}
