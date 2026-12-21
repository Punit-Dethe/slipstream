import AuthenticationServices
import CryptoKit
import XCTest
import zlib
@testable import Slipstream

final class CloudTests: XCTestCase {
    private struct Fixture: Decodable {
        let key, gzip, fingerprint, swift_json: String
    }

    private func directory() throws -> URL {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: root) }
        return root
    }

    private func fixtures() throws -> [Fixture] {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "cloud_state", withExtension: "json"))
        return try JSONDecoder().decode([Fixture].self, from: Data(contentsOf: url))
    }

    private func bytes(_ hex: String) -> Data {
        var result = Data()
        var i = hex.startIndex
        while i < hex.endIndex {
            let j = hex.index(i, offsetBy: 2)
            result.append(UInt8(hex[i..<j], radix: 16)!)
            i = j
        }
        return result
    }

    func testRustAndSwiftStateAgree() throws {
        let root = try directory()
        let input = root.appendingPathComponent("input.gz")
        let output = root.appendingPathComponent("output.gz")
        for fixture in try fixtures() {
            let key = try XCTUnwrap(CloudStateKey(fixture.key))
            try bytes(fixture.gzip).write(to: input)
            var records: [CloudRecord] = []
            try CloudWire.read(input, key: key) { records.append($0) }
            XCTAssertEqual(records.count, 1)
            XCTAssertEqual(try records.first?.fingerprint(), fixture.fingerprint)
            try CloudWire.write(output, key: key, device: String(repeating: "a", count: 64)) { append in
                for record in records { try append(record) }
            }
            let stream = try XCTUnwrap(gzopen(output.path, "rb"))
            defer { gzclose(stream) }
            var buffer = [UInt8](repeating: 0, count: 4096)
            let count = buffer.withUnsafeMutableBytes { gzread(stream, $0.baseAddress, 4096) }
            XCTAssertGreaterThan(count, 0)
            let json = String(decoding: buffer.prefix(max(0, Int(count))), as: UTF8.self)
            XCTAssertEqual(json.split(separator: "\n").last.map(String.init), fixture.swift_json)
            var roundtrip: [String] = []
            try CloudWire.read(output, key: key) { roundtrip.append(try $0.fingerprint()) }
            XCTAssertEqual(roundtrip, [fixture.fingerprint])
            var damaged = try Data(contentsOf: output)
            damaged.append(0)
            try damaged.write(to: output)
            XCTAssertThrowsError(try CloudWire.read(output, key: key) { _ in })
        }
    }

    func testGooglePermissionsAndRevokedRefresh() async throws {
        let auth = GoogleAuthorization(client: "123.apps.googleusercontent.com", verifier: "verifier", state: "state")
        XCTAssertThrowsError(try auth.code(XCTUnwrap(URL(string: "\(auth.redirect)?state=wrong&code=123"))))
        XCTAssertThrowsError(try auth.code(XCTUnwrap(URL(string: "\(auth.redirect)?state=state&error=access_denied")))) {
            XCTAssertEqual($0 as? CloudError, .permission)
        }
        XCTAssertEqual(try auth.code(XCTUnwrap(URL(string: "\(auth.redirect)?state=state&code=123"))), "123")
        XCTAssertFalse(GoogleAuthorization.hasScope("email openid"))
        let cancelled = NSError(domain: ASWebAuthenticationSessionError.errorDomain,
                                code: ASWebAuthenticationSessionError.Code.canceledLogin.rawValue)
        XCTAssertEqual(GoogleSignIn.callbackError(cancelled), .cancelled)
        let fake = try FakeDrive(root: directory())
        fake.tokenScope = ""
        let signIn = fake.store(signedIn: false)
        do {
            _ = try await signIn.completeSignIn(auth, code: "123")
            XCTFail("Consent without Drive scope succeeded")
        } catch { XCTAssertEqual(error as? CloudError, .permission) }
        fake.tokenScope = GoogleAuthorization.scope
        let account = try await signIn.completeSignIn(auth, code: "123")
        XCTAssertEqual(account.email, "test@example.invalid")
        fake.revoked = true
        do {
            _ = try await fake.store().list()
            XCTFail("Revoked refresh token succeeded")
        } catch { XCTAssertEqual(error as? CloudError, .signInAgain) }
    }

    func testRestoreFromThreeWritersAndMergeMoveEditDelete() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        for fixture in try fixtures() { try fake.seed(fixture.key, bytes(fixture.gzip)) }
        let disk = try Disk(root: root.appendingPathComponent("phone"))
        let library = LibraryStore(disk: disk, writer: String(repeating: "e", count: 64))
        let engine = try CloudEngine(store: library, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        let initial = try library.shelf()
        let item = try XCTUnwrap(initial.items.values.first)
        XCTAssertEqual(initial.ordered.map(\.name), ["Ideas / 📝"])
        XCTAssertEqual(item.text, "line one\nline two / 📝")
        XCTAssertEqual(initial.items.count, 1)
        XCTAssertEqual(fake.published.count, 0)
        XCTAssertEqual(fake.startRequests, 1)
        _ = try await engine.sync()
        XCTAssertEqual(fake.startRequests, 1)
        XCTAssertEqual(fake.published.count, 0)

        let edited = try library.edit(Mutation(path: "shelf/items/\(item.id)/update",
                                               body: Data(#"{"title":"Renamed on iPhone"}"#.utf8)))
        XCTAssertEqual(edited.items[item.id]?.custom_title, "Renamed on iPhone")
        let withCategory = try library.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Moved"}"#.utf8)))
        let destination = try XCTUnwrap(withCategory.ordered.first { $0.name == "Moved" })
        _ = try library.edit(Mutation(path: "shelf/items/\(item.id)/update",
                                      body: try JSONSerialization.data(withJSONObject: ["category": destination.id])))
        fake.holdChanges = true
        _ = try await engine.sync()
        let writes = fake.published.count
        XCTAssertEqual(writes, 2)
        fake.lagListing = true
        fake.expireCheckpoint = true
        _ = try await engine.sync()
        XCTAssertEqual(fake.published.count, writes)
        XCTAssertEqual(fake.startRequests, 2)
        _ = try library.edit(Mutation(path: "shelf/items/\(item.id)/delete", body: nil))
        _ = try await engine.sync()
        let current = try fake.ownRecords()
        XCTAssertFalse(current.contains { record in
            if case .item(let row) = record { return row.content?.v.text != nil || row.title?.v != nil }
            return false
        })
        XCTAssertTrue(current.contains { record in
            if case .item(let row) = record { return row.uid == item.id && row.deleted?.v == true }
            return false
        })
        XCTAssertTrue(try library.shelf().items.isEmpty)
    }

    func testProtectedAndHistoryPayloadsStayLocal() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let library = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")),
                                   writer: String(repeating: "e", count: 64))
        try library.migrate()
        let stamp = LibraryClock.at(1000, 0, library.writer)
        let uid = CloudWire.id()
        let collection = LibraryCollection(uid: uid, name: Field(v: "Shared", t: stamp))
        let secret = Field(v: LibraryContent(kind: "text", text: "protected payload"), t: stamp)
        let history = LibraryItem(uid: CloudWire.id(), content: Field(v: LibraryContent(kind: "text", text: "history payload"), t: stamp))
        let protected = LibraryItem(uid: CloudWire.id(), content: secret, withdrawn: Field(v: true, t: stamp),
                                    membership: [uid: Field(v: true, t: stamp)])
        try library.applyCloud(collections: [collection], items: [history, protected], identities: [uid])
        _ = try await CloudEngine(store: library, drive: fake.store(), account: "account").sync()
        for case .item(let item) in try fake.ownRecords() {
            XCTAssertNil(item.content)
            XCTAssertNotEqual(item.uid, history.uid)
        }
    }

    func testUnreadableStateDoesNotBlockRestoreOrGetDeleted() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let unreadable = CloudStateKey(writer: CloudWire.id(), bucket: 64).path
        try fake.seed(unreadable, Data("unreadable".utf8))
        for fixture in try fixtures() { try fake.seed(fixture.key, bytes(fixture.gzip)) }
        let library = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")),
                                   writer: String(repeating: "e", count: 64))
        let drive = fake.store()
        let result = try await CloudEngine(store: library, drive: drive, account: "account").sync()
        let retained = try await drive.list(key: unreadable)
        XCTAssertTrue(result.unreadable)
        XCTAssertEqual(retained.count, 1)
        XCTAssertEqual(try library.shelf().items.count, 1)
    }

    func testLANRelayWaitsAndChecksTheFeedBeforeUploading() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let fixtures = try fixtures()
        let collection = fixtures[0]
        let incoming = fixtures[1]
        try fake.seed(collection.key, bytes(collection.gzip))
        let library = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")),
                                   writer: String(repeating: "e", count: 64))
        let engine = try CloudEngine(store: library, drive: fake.store(), account: "account")
        let start = Date(timeIntervalSince1970: 1000)
        _ = try await engine.sync(now: start)
        let record = try JSONDecoder().decode(CloudRecord.self, from: Data(incoming.swift_json.utf8))
        guard case .item(var item) = record else { return XCTFail("Expected item fixture") }
        _ = try library.apply(LibraryPage(cursor: "first", full: true, more: false, collections: [], items: [item]),
                              from: "lan", since: nil)
        let waiting = try await engine.sync(now: start)
        XCTAssertEqual(waiting.wake, start.addingTimeInterval(300))
        XCTAssertTrue(fake.published.isEmpty)
        try fake.seed(incoming.key, bytes(incoming.gzip), changed: true)
        _ = try await engine.sync(now: start.addingTimeInterval(301))
        XCTAssertTrue(fake.published.isEmpty)

        item.uid = CloudWire.id()
        item.content?.v.text = "Another note"
        _ = try library.apply(LibraryPage(cursor: "second", full: false, more: false, collections: [], items: [item]),
                              from: "lan", since: "first")
        _ = try await engine.sync(now: start.addingTimeInterval(302))
        XCTAssertTrue(fake.published.isEmpty)
        _ = try await engine.sync(now: start.addingTimeInterval(602))
        XCTAssertEqual(fake.published.count, 1)
    }

    func testInlineCloudTextCompletesAnExistingLANRecord() throws {
        let root = try directory()
        let library = LibraryStore(disk: try Disk(root: root), writer: String(repeating: "e", count: 64))
        try library.migrate()
        let uid = CloudWire.id()
        let item = CloudWire.id()
        let stamp = LibraryClock.at(1000, 0, library.writer)
        let collection = LibraryCollection(uid: uid, name: Field(v: "Shared", t: stamp))
        let text = String(repeating: "a", count: 65_537)
        let sha = CloudWire.hash(text)
        var row = LibraryItem(uid: item, content: Field(v: LibraryContent(kind: "text", size: 65_537, sha256: sha), t: stamp),
                              membership: [uid: Field(v: true, t: stamp)])
        _ = try library.apply(LibraryPage(cursor: "first", full: true, more: false, collections: [collection], items: [row]),
                              from: "lan-computer", since: nil)
        row.content = Field(v: LibraryContent(kind: "text", text: text), t: stamp)
        try library.applyCloud(collections: [], items: [row], identities: [uid])
        XCTAssertEqual(try library.shelf().items[item]?.text, text)
    }

    func testDownloadRecognizesDrivePermissionErrors() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let drive = fake.store()
        let data = Data([1, 2, 3])
        let key = CloudWire.blob + hex(SHA256.hash(data: data))
        try fake.seed(key, data)
        let objects = try await drive.list(key: key)
        let object = try XCTUnwrap(objects.first)
        fake.mediaError = "insufficientPermissions"
        let target = root.appendingPathComponent("partial")

        do {
            try await drive.download(object, to: target, maximum: 3)
            XCTFail("Expected Drive to ask for sign-in again")
        } catch { XCTAssertEqual(error as? CloudError, .signInAgain) }
        XCTAssertEqual(fake.mediaFailures, 1)
        XCTAssertEqual(fileSize(target), 0)
    }

    func testResumableUploadAndBoundedRanges() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let input = root.appendingPathComponent("large")
        let output = root.appendingPathComponent("large-received")
        let chunk = Data(repeating: 29, count: Int(DriveStore.uploadChunk))
        XCTAssertTrue(FileManager.default.createFile(atPath: input.path, contents: nil))
        let writer = try FileHandle(forWritingTo: input)
        for _ in 0..<10 { try writer.write(contentsOf: chunk) }
        try writer.close()
        let digest = try fileDigest(input)
        let key = CloudWire.blob + digest.sha
        fake.cutUpload = true
        do {
            _ = try await fake.store().put(key, file: input, size: digest.size, sha: digest.sha, directory: root)
            XCTFail("Upload should have lost its connection")
        } catch { XCTAssertEqual((error as? URLError)?.code, .networkConnectionLost) }
        let resumed = fake.store()
        let object = try await resumed.put(key, file: input, size: digest.size, sha: digest.sha, directory: root)
        XCTAssertEqual(fake.probes, 1)
        XCTAssertEqual(fake.largestChunk, Int(DriveStore.uploadChunk))
        XCTAssertEqual(fake.published.count, 1)
        try chunk.write(to: output)
        let resumeOffset = DriveStore.uploadChunk + DriveStore.downloadRange
        fake.cutDownloadAt = resumeOffset
        do {
            try await resumed.download(object, to: output, maximum: digest.size)
            XCTFail("The next range should have lost its connection")
        } catch { XCTAssertEqual((error as? URLError)?.code, .networkConnectionLost) }
        XCTAssertEqual(fileSize(output), resumeOffset)
        try await resumed.download(object, to: output, maximum: digest.size)
        XCTAssertEqual(try fileDigest(output).sha, digest.sha)
        XCTAssertEqual(fake.largestRange, Int(DriveStore.downloadRange))
        XCTAssertEqual(fake.ranges.first, "bytes=\(DriveStore.uploadChunk)-\(resumeOffset - 1)")
        XCTAssertEqual(fake.ranges.dropFirst().prefix(2).map { $0 }, Array(repeating:
            "bytes=\(resumeOffset)-\(resumeOffset + DriveStore.downloadRange - 1)", count: 2))
    }

    func testThreeSmallUploadsInParallelAndOneFailureDoesNotBlockTheOthers() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let (library, hashes) = try makeFiles(root, count: 3, bytes: 2048)
        let engine = try CloudEngine(store: library, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        fake.delayBlobUploads = 0.2
        fake.failedBlob = hashes[0]
        let result = try await engine.backupFiles(wifi: true)
        XCTAssertEqual(fake.maxBlobUploads, 3)
        XCTAssertEqual(fake.idRequests, 1)
        XCTAssertEqual(fake.blobSearches, 0)
        XCTAssertEqual(result.blobs, Set(hashes.dropFirst()))
        XCTAssertTrue(FileManager.default.fileExists(atPath: library.awaiting(hashes[0]).path))
    }

    func testQuotaIsReservedBeforeStartingParallelUploads() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let (library, hashes) = try makeFiles(root, count: 3, bytes: 2048)
        let engine = try CloudEngine(store: library, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        fake.quota = CloudEngine.diskReserve + 4096
        fake.delayBlobUploads = 0.2
        let result = try await engine.backupFiles(wifi: true)
        XCTAssertEqual(fake.maxBlobUploads, 2)
        XCTAssertEqual(result.blobs.intersection(hashes).count, 2)
        XCTAssertEqual(result.overLimit, 1)
    }

    func testSignOutDuringAnUploadKeepsTheOnlyCopyOnThePhone() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let (library, hashes) = try makeFiles(root, count: 1, bytes: 2048)
        let drive = fake.store()
        let engine = try CloudEngine(store: library, drive: drive, account: "account")
        _ = try await engine.sync()
        fake.delayBlobUploads = 5
        let started = expectation(description: "Upload is waiting for Drive response")
        fake.onBlobUpload = { started.fulfill() }
        let upload = Task { try await engine.backupFiles(wifi: true) }
        await fulfillment(of: [started], timeout: 3)
        upload.cancel()
        await drive.invalidate()
        do { _ = try await upload.value; XCTFail("Signed-out upload completed") }
        catch { XCTAssertTrue(error is CancellationError || (error as? URLError)?.code == .cancelled) }
        XCTAssertTrue(FileManager.default.fileExists(atPath: library.awaiting(hashes[0]).path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: library.blob(hashes[0]).path))
    }

    @MainActor
    func testPollingRunsOnlyOnScreenWithAMissingComputer() async throws {
        let timer = CloudPoll(interval: .milliseconds(20))
        var ticks = 0
        timer.update(active: true, signedIn: true, allComputersConnected: true) { ticks += 1 }
        try await Task.sleep(for: .milliseconds(70))
        XCTAssertEqual(ticks, 0)
        let checked = expectation(description: "Drive check")
        checked.assertForOverFulfill = false
        timer.update(active: true, signedIn: true, allComputersConnected: false) {
            ticks += 1
            if ticks == 1 { checked.fulfill() }
        }
        await fulfillment(of: [checked], timeout: 2)
        timer.update(active: true, signedIn: true, allComputersConnected: true) { ticks += 1 }
        let connected = ticks
        try await Task.sleep(for: .milliseconds(70))
        XCTAssertEqual(ticks, connected)
        timer.update(active: false, signedIn: true, allComputersConnected: false) { ticks += 1 }
        let before = ticks
        try await Task.sleep(for: .milliseconds(70))
        XCTAssertEqual(ticks, before)
    }

    private func makeFiles(_ root: URL, count: Int, bytes: Int) throws -> (LibraryStore, [String]) {
        let library = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")),
                                   writer: String(repeating: "e", count: 64))
        try library.migrate()
        let shelf = try library.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Files"}"#.utf8)))
        let category = try XCTUnwrap(shelf.ordered.first?.id)
        var hashes: [String] = []
        for index in 0..<count {
            let path = root.appendingPathComponent("file-\(index)")
            try Data(repeating: UInt8(index), count: bytes).write(to: path)
            hashes.append(try fileDigest(path).sha)
            _ = try library.add([.file(path, name: path.lastPathComponent, mime: "application/octet-stream")], category: category)
        }
        return (library, hashes)
    }

    func testOnlyCopyWaitsForMatchingDriveChecksum() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let library = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")),
                                   writer: String(repeating: "e", count: 64))
        try library.migrate()
        let shelf = try library.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Files"}"#.utf8)))
        let source = root.appendingPathComponent("source")
        try Data([1, 2, 3, 4]).write(to: source)
        _ = try library.add([.file(source, name: "source", mime: "application/octet-stream")],
                            category: try XCTUnwrap(shelf.ordered.first?.id))
        let hash = try fileDigest(source).sha
        let engine = try CloudEngine(store: library, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        fake.wrongUploadChecksum = true
        _ = try await engine.backupFiles(wifi: true)
        XCTAssertTrue(FileManager.default.fileExists(atPath: library.awaiting(hash).path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: library.blob(hash).path))
        fake.wrongUploadChecksum = false
        let resumed = try CloudEngine(store: library, drive: fake.store(), account: "account")
        _ = try await resumed.sync()
        _ = try await resumed.backupFiles(wifi: true)
        XCTAssertFalse(FileManager.default.fileExists(atPath: library.awaiting(hash).path))
        XCTAssertEqual(try fileDigest(library.blob(hash)).sha, hash)
    }
}

final class FakeDrive {
    struct Entry {
        var metadata: [String: Any]
        let path: URL
    }

    let root: URL
    var tokenScope = GoogleAuthorization.scope
    var revoked = false
    var lagListing = false
    var holdChanges = false
    var expireCheckpoint = false
    var cutUpload = false
    var cutDownloadAt: Int64?
    var mediaError: String?
    var mediaFailures = 0
    var wrongUploadChecksum = false
    var startRequests = 0
    var probes = 0
    var largestChunk = 0
    var largestRange = 0
    var ranges: [String] = []
    var published: [String] = []
    var changeRequests = 0
    var quota: Int64 = 15_000_000_000
    var idRequests = 0
    var blobSearches = 0
    var failedBlob: String?
    var delayBlobUploads: Double = 0
    var onBlobUpload: (() -> Void)?
    private let transferLock = NSLock()
    private var blobUploads = 0
    private var peakBlobUploads = 0
    var maxBlobUploads: Int { transferLock.withLock { peakBlobUploads } }
    private var next = 0
    private var entries: [String: Entry] = [:]
    private var staged: [String: Entry] = [:]
    private var events: [[String: Any]] = []
    private var sessions: [String: String] = [:]
    private let sessionLock = NSLock()

    init(root: URL) throws {
        self.root = root
        try seed("@folder", Data(), mime: "application/vnd.google-apps.folder")
        try seed("@readme", Data())
    }

    func store(signedIn: Bool = true) -> DriveStore {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [FakeDriveProtocol.self]
        FakeDriveProtocol.register(self)
        let storage = DriveStore.SessionStorage(
            read: { [self] id in sessionLock.withLock { sessions[id] } },
            save: { [self] id, url in sessionLock.withLock { sessions[id] = url } },
            remove: { [self] id in sessionLock.withLock { sessions[id] = nil } }
        )
        return DriveStore(client: "test-client", account: signedIn ? .init(id: "account", email: "test@example.invalid", refresh: "test-refresh") : nil,
                          configuration: config, uploadSessions: storage, saveCredentials: { _ in })
    }

    private func id() -> String { next += 1; return "test-\(next)" }

    func startBlob() -> Double {
        transferLock.withLock {
            blobUploads += 1
            peakBlobUploads = max(peakBlobUploads, blobUploads)
        }
        onBlobUpload?()
        return delayBlobUploads
    }

    func finishBlob() { transferLock.withLock { blobUploads -= 1 } }

    func seed(_ key: String, _ data: Data, mime: String = "application/octet-stream", changed: Bool = false) throws {
        let id = id()
        let file = root.appendingPathComponent(id)
        try data.write(to: file)
        let metadata: [String: Any] = ["id": id, "appProperties": ["s": "slipstream-v1", "k": key], "mimeType": mime,
                                      "size": String(data.count), "sha256Checksum": hex(SHA256.hash(data: data)),
                                      "modifiedTime": "2026-12-21T00:00:00Z"]
        entries[id] = Entry(metadata: metadata, path: file)
        if changed { events.append(["fileId": id, "file": metadata]) }
    }

    func ownRecords() throws -> [CloudRecord] {
        var result: [CloudRecord] = []
        for id in published {
            guard let entry = entries[id], let key = (entry.metadata["appProperties"] as? [String: String])?["k"],
                  let parsed = CloudStateKey(key) else { continue }
            try CloudWire.read(entry.path, key: parsed) { result.append($0) }
        }
        return result
    }

    private func body(_ request: URLRequest) throws -> Data {
        if let data = request.httpBody { return data }
        guard let stream = request.httpBodyStream else { return Data() }
        stream.open()
        defer { stream.close() }
        var data = Data()
        let capacity = 64 * 1024
        var buffer = [UInt8](repeating: 0, count: capacity)
        while true {
            let count = stream.read(&buffer, maxLength: capacity)
            if count == 0 { return data }
            guard count > 0 else { throw CloudError.invalid }
            data.append(contentsOf: buffer.prefix(count))
        }
    }

    private func complete(_ entry: Entry) throws -> [String: Any] {
        let digest = try fileDigest(entry.path)
        var entry = entry
        entry.metadata["size"] = String(digest.size)
        entry.metadata["modifiedTime"] = "2026-12-21T00:00:00Z"
        let id = entry.metadata["id"] as! String
        entry.metadata["sha256Checksum"] = digest.sha
        if !wrongUploadChecksum {
            entries[id] = entry
            published.append(id)
            events.append(["fileId": id, "file": entry.metadata])
        } else { entry.metadata["sha256Checksum"] = String(repeating: "0", count: 64) }
        return entry.metadata
    }

    func reply(_ request: URLRequest) throws -> (Int, [String: String], Data) {
        func json(_ value: [String: Any], status: Int = 200) throws -> (Int, [String: String], Data) {
            (status, ["Content-Type": "application/json"], try JSONSerialization.data(withJSONObject: value))
        }
        let url = try XCTUnwrap(request.url)
        let query = Dictionary(uniqueKeysWithValues:
            (URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems ?? []).map { ($0.name, $0.value ?? "") })
        let path = url.path
        let method = request.httpMethod ?? "GET"
        if path == "/token" {
            if revoked { return try json(["error": "invalid_grant"], status: 400) }
            return try json(["access_token": "test-access", "refresh_token": "test-refresh", "expires_in": 3600, "scope": tokenScope])
        }
        if path.hasSuffix("/about") {
            return try json(["user": ["emailAddress": "test@example.invalid", "permissionId": "account"],
                             "storageQuota": ["limit": String(quota), "usage": "0"]])
        }
        if path.hasSuffix("/changes/startPageToken") {
            startRequests += 1
            return try json(["startPageToken": String(events.count)])
        }
        if path.hasSuffix("/changes") {
            changeRequests += 1
            if expireCheckpoint {
                expireCheckpoint = false
                return try json([:], status: 410)
            }
            let after = Int(query["pageToken"] ?? "") ?? 0
            return try json(["newStartPageToken": String(holdChanges ? after : events.count),
                             "changes": holdChanges ? [] : Array(events.dropFirst(after))])
        }
        if path.hasSuffix("/generateIds") {
            idRequests += 1
            return try json(["ids": (0..<(Int(query["count"] ?? "") ?? 1)).map { _ in self.id() }])
        }
        if path == "/drive/v3/files", method == "GET" {
            let filter = query["q"] ?? ""
            if filter.contains(CloudWire.blob) { blobSearches += 1 }
            let objects = entries.values.filter { entry in
                let key = (entry.metadata["appProperties"] as? [String: String])?["k"] ?? ""
                if lagListing && key.hasPrefix(CloudStateKey.prefix) { return false }
                return !filter.contains("key='k'") || filter.contains("value='\(key)'")
            }
            return try json(["files": objects.map(\.metadata)])
        }
        if path == "/upload/drive/v3/files", method == "POST" {
            let data = try body(request)
            if query["uploadType"] == "resumable" {
                let metadata = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
                let id = try XCTUnwrap(metadata["id"] as? String)
                let file = root.appendingPathComponent(id)
                XCTAssertTrue(FileManager.default.createFile(atPath: file.path, contents: nil))
                staged[id] = Entry(metadata: metadata, path: file)
                return (200, ["Location": "https://www.googleapis.com/upload/test/\(id)"], Data())
            }
            let metadataDelimiter = Data("\r\n\r\n".utf8)
            let first = try XCTUnwrap(data.range(of: metadataDelimiter))
            let bodyHeader = try XCTUnwrap(data.range(of: Data("\r\nContent-Type: ".utf8), in: first.upperBound..<data.endIndex))
            let boundary = try XCTUnwrap(data.range(of: Data("\r\n--".utf8), in: first.upperBound..<bodyHeader.lowerBound))
            let bodyStart = try XCTUnwrap(data.range(of: metadataDelimiter, in: bodyHeader.lowerBound..<data.endIndex))
            let bodyEnd = try XCTUnwrap(data.range(of: Data("\r\n--".utf8), options: .backwards))
            let metadata = try XCTUnwrap(JSONSerialization.jsonObject(with: data[first.upperBound..<boundary.lowerBound]) as? [String: Any])
            let key = (metadata["appProperties"] as? [String: String])?["k"] ?? ""
            if key == CloudWire.blob + (failedBlob ?? "") { return (400, ["X-Test-Blob": "1"], Data()) }
            let id = try XCTUnwrap(metadata["id"] as? String)
            let file = root.appendingPathComponent(id)
            try data[bodyStart.upperBound..<bodyEnd.lowerBound].write(to: file)
            let (status, headers, result) = try json(complete(Entry(metadata: metadata, path: file)))
            return (status, key.hasPrefix(CloudWire.blob) ? headers.merging(["X-Test-Blob": "1"]) { _, value in value } : headers, result)
        }
        let id = url.lastPathComponent
        if path.hasPrefix("/upload/test/"), method == "PUT" {
            let entry = try XCTUnwrap(staged[id])
            let range = request.value(forHTTPHeaderField: "Content-Range") ?? ""
            let total = Int64(range.split(separator: "/").last ?? "") ?? 0
            if range.hasPrefix("bytes */") { probes += 1 }
            else {
                let chunk = try body(request)
                largestChunk = max(largestChunk, chunk.count)
                let writer = try FileHandle(forWritingTo: entry.path)
                _ = try writer.seekToEnd()
                try writer.write(contentsOf: chunk)
                try writer.close()
                if cutUpload { cutUpload = false; throw URLError(.networkConnectionLost) }
            }
            let count = fileSize(entry.path)
            if count == total { return try json(complete(entry)) }
            return (308, count == 0 ? [:] : ["Range": "bytes=0-\(count - 1)"], Data())
        }
        guard let entry = entries[id] else { return try json([:], status: 404) }
        if method == "DELETE" {
            entries[id] = nil
            events.append(["fileId": id, "removed": true])
            return (204, [:], Data())
        }
        if query["alt"] != "media" { return try json(entry.metadata) }
        if let mediaError {
            mediaFailures += 1
            return try json(["error": ["errors": [["reason": mediaError]]]], status: 403)
        }
        if let range = request.value(forHTTPHeaderField: "Range") {
            ranges.append(range)
            let numbers = range.dropFirst(6).split(separator: "-").compactMap { Int64($0) }
            guard numbers.count == 2 else { throw CloudError.invalid }
            if cutDownloadAt == numbers[0] { cutDownloadAt = nil; throw URLError(.networkConnectionLost) }
            let file = try FileHandle(forReadingFrom: entry.path)
            defer { try? file.close() }
            let count = Int(numbers[1] - numbers[0] + 1)
            largestRange = max(largestRange, count)
            try file.seek(toOffset: UInt64(numbers[0]))
            let data = try file.read(upToCount: count) ?? Data()
            return (206, ["Content-Range": "bytes \(numbers[0])-\(numbers[1])/\(fileSize(entry.path))"], data)
        }
        return (200, [:], try Data(contentsOf: entry.path))
    }
}

private final class FakeDriveProtocol: URLProtocol {
    private static let lock = NSLock()
    private static weak var store: FakeDrive?
    private let completionLock = NSLock()
    private var stopped = false
    private var pending: FakeDrive?

    static func register(_ store: FakeDrive) {
        lock.withLock { self.store = store }
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        do {
            let (store, reply) = try Self.lock.withLock {
                let store = try XCTUnwrap(Self.store)
                return (store, try store.reply(request))
            }
            let (status, headers, data) = reply
            let response = try XCTUnwrap(HTTPURLResponse(url: XCTUnwrap(request.url), statusCode: status,
                                                         httpVersion: "HTTP/1.1", headerFields: headers))
            if headers["X-Test-Blob"] != nil, store.delayBlobUploads > 0 {
                let delay = store.startBlob()
                let scheduled = completionLock.withLock {
                    guard !stopped else { return false }
                    pending = store
                    return true
                }
                if scheduled {
                    DispatchQueue.global().asyncAfter(deadline: .now() + delay) { self.deliver(response, data) }
                } else { store.finishBlob() }
            } else { deliver(response, data) }
        } catch { client?.urlProtocol(self, didFailWithError: error) }
    }

    private func deliver(_ response: HTTPURLResponse, _ data: Data) {
        guard complete() else { return }
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        if !data.isEmpty { client?.urlProtocol(self, didLoad: data) }
        client?.urlProtocolDidFinishLoading(self)
    }

    private func complete() -> Bool {
        completionLock.withLock {
            guard !stopped else { return false }
            stopped = true
            pending?.finishBlob()
            pending = nil
            return true
        }
    }

    override func stopLoading() { _ = complete() }
}
