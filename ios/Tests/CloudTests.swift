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
        let presentationFailed = NSError(domain: ASWebAuthenticationSessionError.errorDomain,
                                         code: ASWebAuthenticationSessionError.Code.presentationContextNotProvided.rawValue)
        XCTAssertEqual(GoogleSignIn.callbackError(presentationFailed), .signInFailed)
        XCTAssertEqual(GoogleSignIn.callbackError(nil), .signInFailed)
        XCTAssertEqual(CloudError.signInFailed.localizedDescription, "Couldn’t open Google sign-in. Try again.")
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

    func testNewNetworkRetriesFileBeforeTheOldDeadline() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let (library, hashes) = try makeFiles(root, count: 1, bytes: 2048)
        let engine = try CloudEngine(store: library, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        fake.failedBlob = hashes[0]
        let failed = try await engine.backupFiles(wifi: true)
        XCTAssertFalse(failed.blobs.contains(hashes[0]))

        fake.failedBlob = nil
        await engine.networkChanged()
        let recovered = try await engine.backupFiles(wifi: true)
        XCTAssertTrue(recovered.blobs.contains(hashes[0]))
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

    func testCloudOffWithholdsItemsAndFilesRetainsExistingDriveDataAndDoesNotDeleteOnReceive() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let writerA = String(repeating: "e", count: 64)
        let writerB = String(repeating: "f", count: 64)
        let storeA = LibraryStore(disk: try Disk(root: root.appendingPathComponent("a")), writer: writerA)
        let storeB = LibraryStore(disk: try Disk(root: root.appendingPathComponent("b")), writer: writerB)
        try storeA.migrate()
        try storeB.migrate()

        let s1 = try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"LocalOnly"}"#.utf8)))
        let offID = try XCTUnwrap(s1.ordered.first { $0.name == "LocalOnly" }?.id)
        let s2 = try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"BackedUp"}"#.utf8)))
        let onID = try XCTUnwrap(s2.ordered.first { $0.name == "BackedUp" }?.id)
        let s3 = try storeA.add([.text("Already in Drive")], category: offID)
        let existingID = try XCTUnwrap(s3.items.values.first { $0.text == "Already in Drive" }?.id)

        let engineA = try CloudEngine(store: storeA, drive: fake.store(), account: "account")
        _ = try await engineA.sync()
        XCTAssertTrue(try fake.ownRecords().contains {
            if case .item(let row) = $0 { return row.uid == existingID }
            return false
        })

        // Turn off Drive backup for LocalOnly: collection record goes to Drive, existing Drive item stays there.
        _ = try storeA.edit(Mutation(path: "shelf/categories/\(offID)/update", body: Data(#"{"cloud":false}"#.utf8)))
        let writesBeforeOff = fake.published.count
        _ = try await engineA.sync()
        XCTAssertEqual(fake.published.count, writesBeforeOff + 1)
        let recordsAfterOff = try fake.ownRecords()
        XCTAssertTrue(recordsAfterOff.contains {
            if case .collection(let row) = $0 { return row.uid == offID && row.cloud?.v == false }
            return false
        })
        XCTAssertTrue(recordsAfterOff.contains {
            if case .item(let row) = $0 { return row.uid == existingID && row.content?.v.text == "Already in Drive" }
            return false
        })

        // Add new items while cloud is off: off-only text & file are withheld, mixed goes with only BackedUp membership.
        let s4 = try storeA.add([.text("WiFi only note")], category: offID)
        let offOnlyID = try XCTUnwrap(s4.items.values.first { $0.text == "WiFi only note" }?.id)
        let fileURL = root.appendingPathComponent("wifi-only.bin")
        try Data([10, 20, 30, 40]).write(to: fileURL)
        let fileHash = try fileDigest(fileURL).sha
        let s5 = try storeA.add([.file(fileURL, name: "wifi-only.bin", mime: "application/octet-stream")], category: offID)
        let offFileID = try XCTUnwrap(s5.items.values.first { $0.blobHash == fileHash }?.id)
        let s6 = try storeA.add([.text("Mixed item")], category: offID)
        let mixedID = try XCTUnwrap(s6.items.values.first { $0.text == "Mixed item" }?.id)
        _ = try storeA.edit(Mutation(path: "shelf/items/\(mixedID)/update",
                                     body: try JSONSerialization.data(withJSONObject: ["add_category": onID])))
        // Also place a cloud-on item in the exact same shard bucket as existingID to test shard rewrite retention.
        let targetBucket = CloudWire.bucket(existingID)
        var sameBucketID = CloudWire.id()
        while sameBucketID == existingID || CloudWire.bucket(sameBucketID) != targetBucket {
            sameBucketID = CloudWire.id()
        }
        let sameBucketStamp = LibraryClock.at(LibraryClock.wallTime() + 1_000, 1, writerA)
        let sameBucketItem = LibraryItem(uid: sameBucketID,
                                         content: Field(v: LibraryContent(kind: "text", text: "Same bucket live"), t: sameBucketStamp),
                                         membership: [onID: Field(v: true, t: sameBucketStamp)])
        try storeA.applyCloud(collections: [], items: [sameBucketItem], identities: [])

        _ = try await engineA.sync()
        let backupResult = try await engineA.backupFiles(wifi: true)
        XCTAssertFalse(backupResult.blobs.contains(fileHash))
        let driveRecords = try fake.ownRecords()
        XCTAssertFalse(driveRecords.contains {
            if case .item(let row) = $0 { return row.uid == offOnlyID || row.uid == offFileID }
            return false
        })
        let mixedInDrive = driveRecords.compactMap { record -> Slipstream.LibraryItem? in
            if case .item(let row) = record, row.uid == mixedID { return row }
            return nil
        }.first
        XCTAssertEqual(mixedInDrive?.membership?.keys.sorted(), [onID])
        // Existing item previously in Drive is still retained even after its shard was rewritten with sameBucketID.
        XCTAssertTrue(driveRecords.contains {
            if case .item(let row) = $0 { return row.uid == existingID }
            return false
        })
        XCTAssertTrue(driveRecords.contains {
            if case .item(let row) = $0 { return row.uid == sameBucketID }
            return false
        })

        // Device B received everything over LAN first, then syncs from Drive: missing items/memberships never delete locally.
        var outgoingA = try storeA.outgoing(after: 0)
        let (lanCols, lanItems) = try storeA.nextPage(&outgoingA)
        _ = try storeB.apply(LibraryPage(cursor: "lan.1", full: true, more: false, collections: lanCols, items: lanItems),
                             from: "deviceA", since: nil)
        let engineB = try CloudEngine(store: storeB, drive: fake.store(), account: "account")
        _ = try await engineB.sync()
        let shelfB = try storeB.shelf()
        XCTAssertEqual(shelfB.categories[offID]?.isCloudBackedUp, false)
        XCTAssertEqual(shelfB.items[offOnlyID]?.text, "WiFi only note")
        XCTAssertEqual(Set(shelfB.items[mixedID]?.effectiveCategories ?? []), [offID, onID])

        // Turning cloud back on uploads the withheld items and file to Drive.
        _ = try storeA.edit(Mutation(path: "shelf/categories/\(offID)/update", body: Data(#"{"cloud":true}"#.utf8)))
        _ = try await engineA.sync()
        let resumedResult = try await engineA.backupFiles(wifi: true)
        XCTAssertTrue(resumedResult.blobs.contains(fileHash))
        let finalRecords = try fake.ownRecords()
        XCTAssertTrue(finalRecords.contains {
            if case .item(let row) = $0 { return row.uid == offOnlyID && row.content?.v.text == "WiFi only note" }
            return false
        })
        XCTAssertTrue(finalRecords.contains {
            if case .item(let row) = $0 { return row.uid == offFileID }
            return false
        })
    }

    func testPrivateCollectionNeverUploadsToDriveAndIgnoresDriveUpdates() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")),
                                 writer: String(repeating: "e", count: 64))
        try store.migrate()

        let created = try store.edit(Mutation(path: "shelf/categories",
                                              body: Data(#"{"name":"PrivateOnly","shared":false}"#.utf8)))
        let secretID = try XCTUnwrap(created.ordered.first?.id)
        _ = try store.add([.text("Never leaves")], category: secretID)

        let engine = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        XCTAssertTrue(fake.published.isEmpty)

        // Seed a shared collection, back it up, then turn it private: Drive keeps old copy and ignores Drive edits.
        let s = try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Shared"}"#.utf8)))
        let sharedID = try XCTUnwrap(s.ordered.first { $0.name == "Shared" }?.id)
        _ = try store.add([.text("Shared item")], category: sharedID)
        _ = try await engine.sync()
        let publishedCount = fake.published.count
        XCTAssertEqual(publishedCount, 2)

        _ = try store.edit(Mutation(path: "shelf/categories/\(sharedID)/update", body: Data(#"{"shared":false}"#.utf8)))
        _ = try store.edit(Mutation(path: "shelf/categories/\(sharedID)/update", body: Data(#"{"name":"Local Rename"}"#.utf8)))
        _ = try await engine.sync()
        XCTAssertEqual(fake.published.count, publishedCount)

        // Another writer publishes a newer rename to Drive for the same collection: ignored locally while private.
        let remoteWriter = CloudWire.id()
        let key = CloudStateKey(writer: remoteWriter, bucket: CloudStateKey.collections)
        let file = root.appendingPathComponent("remote-col.gz")
        let futureStamp = LibraryClock.at(LibraryClock.wallTime() + 60_000, 1, String(repeating: "b", count: 16))
        try CloudWire.write(file, key: key, device: String(repeating: "b", count: 64)) { append in
            try append(.collection(LibraryCollection(uid: sharedID, name: Field(v: "Remote Rename", t: futureStamp))))
        }
        try fake.seed(key.path, Data(contentsOf: file), changed: true)
        _ = try await engine.sync()
        XCTAssertEqual(try store.shelf().categories[sharedID]?.name, "Local Rename")
    }

    func testDriveRateLimitAndSignInRetriesDistinguishErrors() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let auth = GoogleAuthorization(client: "123.apps.googleusercontent.com", verifier: "verifier", state: "state")

        // Drive rate limit (403 userRateLimitExceeded, 403 rateLimitExceeded, 429) -> .rateLimited.
        let rateLimits: [(Int, String?)] = [(403, "userRateLimitExceeded"), (403, "rateLimitExceeded"), (429, nil)]
        for (status, reason) in rateLimits {
            fake.filesError = (status, reason)
            do {
                _ = try await fake.store(retryScale: 0.001).list()
                XCTFail("Expected rate limit error for \(status) \(reason ?? "")")
            } catch {
                XCTAssertEqual(error as? CloudError, .rateLimited)
                XCTAssertEqual(error.localizedDescription, "Google Drive is busy. Perch will try again shortly.")
            }
        }

        // Real Drive outage (503) -> .unavailable.
        fake.filesError = (503, nil)
        do {
            _ = try await fake.store(retryScale: 0.001).list()
            XCTFail("Expected unavailable error for 503")
        } catch {
            XCTAssertEqual(error as? CloudError, .unavailable)
            XCTAssertEqual(error.localizedDescription, "Google Drive is temporarily unavailable.")
        }
        fake.filesError = nil

        // During sign-in, transient rate limits on /about are retried longer (up to 6 attempts) so sign-in succeeds.
        fake.aboutError = (429, nil, 4)
        let account = try await fake.store(signedIn: false, retryScale: 0.001).completeSignIn(auth, code: "123")
        XCTAssertEqual(account.email, "test@example.invalid")
        XCTAssertEqual(fake.aboutRequests, 5)

        // Persistent rate limit during sign-in ends in .rateLimited after 6 attempts.
        fake.aboutRequests = 0
        fake.aboutError = (403, "userRateLimitExceeded", 10)
        do {
            _ = try await fake.store(signedIn: false, retryScale: 0.001).completeSignIn(auth, code: "123")
            XCTFail("Expected persistent rate limit to fail sign-in with .rateLimited")
        } catch {
            XCTAssertEqual(error as? CloudError, .rateLimited)
            XCTAssertEqual(fake.aboutRequests, 6)
        }
    }

    private func lanOutgoing(_ store: LibraryStore, after revision: Int64) throws -> ([LibraryCollection], [Slipstream.LibraryItem]) {
        var rest = try store.outgoing(after: revision)
        var collections: [LibraryCollection] = []
        var items: [Slipstream.LibraryItem] = []
        while !rest.isEmpty {
            let (cols, rows) = try store.nextPage(&rest)
            collections.append(contentsOf: cols)
            items.append(contentsOf: rows)
        }
        return (collections, items)
    }

    private func hubRecords(_ engine: CloudEngine, after revision: Int64) async throws -> ([LibraryCollection], [Slipstream.LibraryItem]) {
        let frames = try await engine.liveRecords(after: revision)
        var collections: [LibraryCollection] = []
        var items: [Slipstream.LibraryItem] = []
        let decoder = JSONDecoder()
        for frame in frames {
            let message = try decoder.decode(HubMessage.self, from: frame)
            collections.append(contentsOf: message.collections ?? [])
            items.append(contentsOf: message.items ?? [])
        }
        return (collections, items)
    }

    private func driveItems(_ fake: FakeDrive) throws -> [Slipstream.LibraryItem] {
        try fake.ownRecords().compactMap { record in
            if case .item(let row) = record { return row }
            return nil
        }
    }

    /// Items made here are in All too, and All syncs over the local network on its own (ACCOUNT_AND_ALL.md
    /// section 1). Tests of the collections' send rules keep All on this device so they see only those rules.
    private func keepAllOnThisDevice(_ store: LibraryStore) throws {
        _ = try store.edit(Mutation(path: "shelf/categories/all/update", body: Data(#"{"shared":false}"#.utf8)))
    }

    private func driveCollections(_ fake: FakeDrive) throws -> [LibraryCollection] {
        try fake.ownRecords().compactMap { record in
            if case .collection(let row) = record { return row }
            return nil
        }
    }

    func testSendRulesDeletedAndProtectedInBackupOffCollection() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let writer = String(repeating: "e", count: 64)
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")), writer: writer)
        try store.migrate()

        let s1 = try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"LocalOnly"}"#.utf8)))
        let offID = try XCTUnwrap(s1.ordered.first?.id)
        let s2 = try store.add([.text("Delete me"), .text("Protect me")], category: offID)
        let delID = try XCTUnwrap(s2.items.values.first { $0.text == "Delete me" }?.id)
        let protID = try XCTUnwrap(s2.items.values.first { $0.text == "Protect me" }?.id)

        let engine = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        XCTAssertEqual(Set(try driveItems(fake).map(\.uid)), [delID, protID])

        // Turn backup off; while live, existing Drive rows stay retained.
        _ = try store.edit(Mutation(path: "shelf/categories/\(offID)/update", body: Data(#"{"cloud":false}"#.utf8)))
        _ = try await engine.sync()
        XCTAssertEqual(try driveItems(fake).first { $0.uid == delID }?.content?.v.text, "Delete me")
        XCTAssertEqual(try driveItems(fake).first { $0.uid == protID }?.content?.v.text, "Protect me")

        // Delete one item and protect the other while only in the backup-off collection.
        let beforeAction = try store.revision()
        _ = try store.edit(Mutation(path: "shelf/items/\(delID)/delete", body: nil))
        let protStamp = LibraryClock.at(LibraryClock.wallTime() + 1_000, 1, writer)
        try store.applyCloud(collections: [],
                             items: [Slipstream.LibraryItem(uid: protID, withdrawn: Field(v: true, t: protStamp))],
                             identities: [])

        // LAN: backup-off collection is still shared, so both send suppression with membership and no payload.
        let (_, lanItems) = try lanOutgoing(store, after: beforeAction)
        let lanDel = try XCTUnwrap(lanItems.first { $0.uid == delID })
        let lanProt = try XCTUnwrap(lanItems.first { $0.uid == protID })
        XCTAssertEqual(lanDel.deleted?.v, true)
        XCTAssertNil(lanDel.content)
        XCTAssertEqual(lanDel.membership?[offID]?.v, true)
        XCTAssertEqual(lanProt.withdrawn?.v, true)
        XCTAssertNil(lanProt.content)
        XCTAssertEqual(lanProt.membership?[offID]?.v, true)

        // Hub: bare records (uid + deleted/withdrawn, no content, no memberships).
        let (_, hubItems) = try await hubRecords(engine, after: beforeAction)
        let hubDel = try XCTUnwrap(hubItems.first { $0.uid == delID })
        let hubProt = try XCTUnwrap(hubItems.first { $0.uid == protID })
        XCTAssertEqual(hubDel.deleted?.v, true)
        XCTAssertNil(hubDel.content)
        XCTAssertNil(hubDel.title)
        XCTAssertNil(hubDel.membership)
        XCTAssertEqual(hubProt.withdrawn?.v, true)
        XCTAssertNil(hubProt.content)
        XCTAssertNil(hubProt.title)
        XCTAssertNil(hubProt.membership)

        // Drive: bare records replace the old plaintext rows; old rows are never retained.
        _ = try await engine.sync()
        let itemsInDrive = try driveItems(fake)
        let driveDel = try XCTUnwrap(itemsInDrive.first { $0.uid == delID })
        let driveProt = try XCTUnwrap(itemsInDrive.first { $0.uid == protID })
        XCTAssertEqual(driveDel.deleted?.v, true)
        XCTAssertNil(driveDel.content)
        XCTAssertNil(driveDel.title)
        XCTAssertNil(driveDel.membership)
        XCTAssertEqual(driveProt.withdrawn?.v, true)
        XCTAssertNil(driveProt.content)
        XCTAssertNil(driveProt.title)
        XCTAssertNil(driveProt.membership)

        // An item created and deleted while backup-off (never in Drive) does not upload a Drive row.
        let s3 = try store.add([.text("Never backed up")], category: offID)
        let neverID = try XCTUnwrap(s3.items.values.first { $0.text == "Never backed up" }?.id)
        _ = try store.edit(Mutation(path: "shelf/items/\(neverID)/delete", body: nil))
        _ = try await engine.sync()
        XCTAssertFalse(try driveItems(fake).contains { $0.uid == neverID })
    }

    func testSendRulesDeletedInPreviouslySharedPrivateCollection() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")),
                                 writer: String(repeating: "e", count: 64))
        try store.migrate()
        try keepAllOnThisDevice(store)

        let s1 = try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"WasShared"}"#.utf8)))
        let colID = try XCTUnwrap(s1.ordered.first?.id)
        let s2 = try store.add([.text("Was in Drive")], category: colID)
        let itemID = try XCTUnwrap(s2.items.values.first?.id)

        let engine = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await engine.sync()

        // Make private: existing collection and live item stay in Drive (R8).
        _ = try store.edit(Mutation(path: "shelf/categories/\(colID)/update", body: Data(#"{"shared":false}"#.utf8)))
        _ = try await engine.sync()
        XCTAssertEqual(try driveItems(fake).first { $0.uid == itemID }?.content?.v.text, "Was in Drive")

        // Delete item while only in the private collection.
        let beforeDelete = try store.revision()
        _ = try store.edit(Mutation(path: "shelf/items/\(itemID)/delete", body: nil))

        // LAN: stays quiet while the collection is private.
        let (lanCols, lanItems) = try lanOutgoing(store, after: beforeDelete)
        XCTAssertTrue(lanCols.isEmpty)
        XCTAssertTrue(lanItems.isEmpty)

        // Hub: sends bare delete record (no content, no memberships).
        let (_, hubItems) = try await hubRecords(engine, after: beforeDelete)
        let hubDel = try XCTUnwrap(hubItems.first { $0.uid == itemID })
        XCTAssertEqual(hubDel.deleted?.v, true)
        XCTAssertNil(hubDel.content)
        XCTAssertNil(hubDel.title)
        XCTAssertNil(hubDel.membership)

        // Drive: replaces old plaintext row with bare delete record while keeping the private collection row.
        _ = try await engine.sync()
        let driveDel = try XCTUnwrap(try driveItems(fake).first { $0.uid == itemID })
        XCTAssertEqual(driveDel.deleted?.v, true)
        XCTAssertNil(driveDel.content)
        XCTAssertNil(driveDel.title)
        XCTAssertNil(driveDel.membership)
        XCTAssertTrue(try driveCollections(fake).contains { $0.uid == colID })

        // An item created and deleted in a never-shared private collection never uploads to Drive.
        let sPriv = try store.edit(Mutation(path: "shelf/categories",
                                            body: Data(#"{"name":"NeverShared","shared":false}"#.utf8)))
        let neverSharedID = try XCTUnwrap(sPriv.ordered.first { $0.name == "NeverShared" }?.id)
        let sPrivItem = try store.add([.text("Local secret")], category: neverSharedID)
        let localSecretID = try XCTUnwrap(sPrivItem.items.values.first { $0.text == "Local secret" }?.id)
        _ = try store.edit(Mutation(path: "shelf/items/\(localSecretID)/delete", body: nil))
        _ = try await engine.sync()
        XCTAssertFalse(try driveItems(fake).contains { $0.uid == localSecretID })
    }

    func testSendRulesMoveOutOfBackupOnIntoBackupOffAndPrivate() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")),
                                 writer: String(repeating: "e", count: 64))
        try store.migrate()
        try keepAllOnThisDevice(store)

        let sA = try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"On"}"#.utf8)))
        let onID = try XCTUnwrap(sA.ordered.first { $0.name == "On" }?.id)
        let sOff = try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Off","cloud":false}"#.utf8)))
        let offID = try XCTUnwrap(sOff.ordered.first { $0.name == "Off" }?.id)
        let sPriv = try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Priv","shared":false}"#.utf8)))
        let privID = try XCTUnwrap(sPriv.ordered.first { $0.name == "Priv" }?.id)

        let added = try store.add([.text("Move to off"), .text("Move to priv")], category: onID)
        let offItemID = try XCTUnwrap(added.items.values.first { $0.text == "Move to off" }?.id)
        let privItemID = try XCTUnwrap(added.items.values.first { $0.text == "Move to priv" }?.id)

        let engine = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await engine.sync()

        // 1. Move from backup-on A into backup-off B.
        let beforeMoveOff = try store.revision()
        _ = try store.edit(Mutation(path: "shelf/items/\(offItemID)/update",
                                    body: try JSONSerialization.data(withJSONObject: ["category": offID])))

        let (_, lanOffItems) = try lanOutgoing(store, after: beforeMoveOff)
        let lanOff = try XCTUnwrap(lanOffItems.first { $0.uid == offItemID })
        XCTAssertEqual(lanOff.content?.v.text, "Move to off")
        XCTAssertEqual(lanOff.membership?[onID]?.v, false)
        XCTAssertEqual(lanOff.membership?[offID]?.v, true)

        let (_, hubOffItems) = try await hubRecords(engine, after: beforeMoveOff)
        let hubOff = try XCTUnwrap(hubOffItems.first { $0.uid == offItemID })
        XCTAssertNil(hubOff.content)
        XCTAssertNil(hubOff.title)
        XCTAssertEqual(hubOff.membership?.keys.sorted(), [onID])
        XCTAssertEqual(hubOff.membership?[onID]?.v, false)

        _ = try await engine.sync()
        let driveOff = try XCTUnwrap(try driveItems(fake).first { $0.uid == offItemID })
        XCTAssertNil(driveOff.content)
        XCTAssertNil(driveOff.title)
        XCTAssertEqual(driveOff.membership?.keys.sorted(), [onID])
        XCTAssertEqual(driveOff.membership?[onID]?.v, false)

        // 2. Move from backup-on A into private B.
        let beforeMovePriv = try store.revision()
        _ = try store.edit(Mutation(path: "shelf/items/\(privItemID)/update",
                                    body: try JSONSerialization.data(withJSONObject: ["category": privID])))

        let (_, lanPrivItems) = try lanOutgoing(store, after: beforeMovePriv)
        let lanPriv = try XCTUnwrap(lanPrivItems.first { $0.uid == privItemID })
        XCTAssertNil(lanPriv.content)
        XCTAssertNil(lanPriv.title)
        XCTAssertEqual(lanPriv.membership?.keys.sorted(), [onID])
        XCTAssertEqual(lanPriv.membership?[onID]?.v, false)

        let (_, hubPrivItems) = try await hubRecords(engine, after: beforeMovePriv)
        let hubPriv = try XCTUnwrap(hubPrivItems.first { $0.uid == privItemID })
        XCTAssertNil(hubPriv.content)
        XCTAssertNil(hubPriv.title)
        XCTAssertEqual(hubPriv.membership?.keys.sorted(), [onID])
        XCTAssertEqual(hubPriv.membership?[onID]?.v, false)

        _ = try await engine.sync()
        let drivePriv = try XCTUnwrap(try driveItems(fake).first { $0.uid == privItemID })
        XCTAssertNil(drivePriv.content)
        XCTAssertNil(drivePriv.title)
        XCTAssertEqual(drivePriv.membership?.keys.sorted(), [onID])
        XCTAssertEqual(drivePriv.membership?[onID]?.v, false)
    }

    func testSendRulesMixedItemRepublishedAndCoveredCheckIgnoresWithheld() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let storeA = LibraryStore(disk: try Disk(root: root.appendingPathComponent("a")),
                                  writer: String(repeating: "e", count: 64))
        try storeA.migrate()
        try keepAllOnThisDevice(storeA)

        let s1 = try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"On"}"#.utf8)))
        let onID = try XCTUnwrap(s1.ordered.first { $0.name == "On" }?.id)
        let s2 = try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Off"}"#.utf8)))
        let offID = try XCTUnwrap(s2.ordered.first { $0.name == "Off" }?.id)
        let s3 = try storeA.add([.text("Mixed note")], category: onID)
        let mixedID = try XCTUnwrap(s3.items.values.first?.id)
        _ = try storeA.edit(Mutation(path: "shelf/items/\(mixedID)/update",
                                     body: try JSONSerialization.data(withJSONObject: ["add_category": offID])))

        let engineA = try CloudEngine(store: storeA, drive: fake.store(), account: "account")
        _ = try await engineA.sync()
        XCTAssertEqual(try driveItems(fake).first { $0.uid == mixedID }?.membership?.keys.sorted(), [onID, offID].sorted())

        // Turning Off backup-off causes our republish to drop the old backup-off membership from Drive.
        _ = try storeA.edit(Mutation(path: "shelf/categories/\(offID)/update", body: Data(#"{"cloud":false}"#.utf8)))
        _ = try await engineA.sync()
        let driveMixed = try XCTUnwrap(try driveItems(fake).first { $0.uid == mixedID })
        XCTAssertEqual(driveMixed.membership?.keys.sorted(), [onID])
        XCTAssertEqual(driveMixed.content?.v.text, "Mixed note")

        // LAN still sends both memberships; Hub sends only the backup-on membership.
        let (_, lanItems) = try lanOutgoing(storeA, after: 0)
        XCTAssertEqual(lanItems.first { $0.uid == mixedID }?.membership?.keys.sorted(), [onID, offID].sorted())
        let beforeTitle = try storeA.revision()
        _ = try storeA.edit(Mutation(path: "shelf/items/\(mixedID)/update", body: Data(#"{"title":"Mixed title"}"#.utf8)))
        let (_, hubItems) = try await hubRecords(engineA, after: beforeTitle)
        XCTAssertEqual(hubItems.first { $0.uid == mixedID }?.membership?.keys.sorted(), [onID])

        // A fresh device restoring from Drive sees the mixed item in On only.
        _ = try await engineA.sync()
        let fresh = LibraryStore(disk: try Disk(root: root.appendingPathComponent("fresh")),
                                 writer: String(repeating: "d", count: 64))
        let freshEngine = try CloudEngine(store: fresh, drive: fake.store(), account: "account")
        _ = try await freshEngine.sync()
        XCTAssertEqual(try fresh.shelf().items[mixedID]?.effectiveCategories, [onID])

        // When Drive already has a row from another writer carrying the old backup-off membership,
        // the "Drive already has it" check ignores the withheld membership and does not relay or republish.
        let drive2Root = root.appendingPathComponent("drive2")
        try FileManager.default.createDirectory(at: drive2Root, withIntermediateDirectories: true)
        let fake2 = try FakeDrive(root: drive2Root)
        let remoteWriter = CloudWire.id()
        let remoteDevice = String(repeating: "b", count: 64)
        let stamp = LibraryClock.at(1_713_691_951_104, 0, remoteDevice)
        let colOn = CloudWire.id()
        let colOff = CloudWire.id()
        let itemUID = CloudWire.id()

        let colKey = CloudStateKey(writer: remoteWriter, bucket: CloudStateKey.collections)
        let colFile = root.appendingPathComponent("r7-cols.gz")
        let sortedCols = [
            LibraryCollection(uid: colOn, name: Field(v: "On", t: stamp)),
            LibraryCollection(uid: colOff, name: Field(v: "Off", t: stamp), cloud: Field(v: false, t: stamp))
        ].sorted { $0.uid < $1.uid }
        try CloudWire.write(colFile, key: colKey, device: remoteDevice) { append in
            for col in sortedCols { try append(.collection(col)) }
        }
        try fake2.seed(colKey.path, Data(contentsOf: colFile))

        let itemKey = CloudStateKey(writer: remoteWriter, bucket: CloudWire.bucket(itemUID))
        let itemFile = root.appendingPathComponent("r7-item.gz")
        let remoteMixed = Slipstream.LibraryItem(
            uid: itemUID,
            content: Field(v: LibraryContent(kind: "text", text: "From older writer"), t: stamp),
            membership: [colOn: Field(v: true, t: stamp), colOff: Field(v: true, t: stamp)]
        )
        try CloudWire.write(itemFile, key: itemKey, device: remoteDevice) { append in
            try append(.item(remoteMixed))
        }
        try fake2.seed(itemKey.path, Data(contentsOf: itemFile))

        let storeB = LibraryStore(disk: try Disk(root: root.appendingPathComponent("b")),
                                  writer: String(repeating: "f", count: 64))
        let engineB = try CloudEngine(store: storeB, drive: fake2.store(), account: "account")
        let start = Date(timeIntervalSince1970: 2_000)
        let firstSync = try await engineB.sync(now: start)
        XCTAssertTrue(fake2.published.isEmpty)
        XCTAssertNil(firstSync.wake)
        let laterSync = try await engineB.sync(now: start.addingTimeInterval(400))
        XCTAssertTrue(fake2.published.isEmpty)
        XCTAssertNil(laterSync.wake)
    }

    func testSendRulesPrivateCollectionEditedThenSharedAgain() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let writer = String(repeating: "e", count: 64)
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")), writer: writer)
        try store.migrate()
        try keepAllOnThisDevice(store)

        let t0 = Date()
        let t1 = t0.addingTimeInterval(10)
        let t2 = t0.addingTimeInterval(20)
        let tReshare = t0.addingTimeInterval(30)

        let s1 = try store.edit(Mutation(path: "shelf/categories",
                                         body: Data(##"{"name":"Work","color":"#111111"}"##.utf8)), now: t0)
        let colID = try XCTUnwrap(s1.ordered.first?.id)
        let s2 = try store.add([.text("Keep me"), .text("Remove me"), .text("Delete me")], category: colID, now: t0)
        let keepID = try XCTUnwrap(s2.items.values.first { $0.text == "Keep me" }?.id)
        let removeID = try XCTUnwrap(s2.items.values.first { $0.text == "Remove me" }?.id)
        let deleteID = try XCTUnwrap(s2.items.values.first { $0.text == "Delete me" }?.id)

        let engine = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await engine.sync()

        // Establish a LAN pull cursor to verify re-sharing resets it.
        _ = try store.apply(LibraryPage(cursor: "pc.1", full: true, more: false, collections: [], items: []),
                            from: "pc", since: nil)
        XCTAssertEqual(try store.progress("pc").pull, "pc.1")

        // Turn collection private, then edit it locally while private (rename, recolor, remove, delete, add).
        _ = try store.edit(Mutation(path: "shelf/categories/\(colID)/update", body: Data(#"{"shared":false}"#.utf8)), now: t0)
        _ = try store.edit(Mutation(path: "shelf/categories/\(colID)/update",
                                    body: Data(##"{"name":"Work Local","color":"#222222"}"##.utf8)), now: t1)
        _ = try store.edit(Mutation(path: "shelf/items/\(removeID)/update",
                                    body: try JSONSerialization.data(withJSONObject: ["remove_category": colID])), now: t1)
        _ = try store.edit(Mutation(path: "shelf/items/\(deleteID)/delete", body: nil), now: t1)
        let sAdded = try store.add([.text("Added while private")], category: colID, now: t1)
        let addedLocalID = try XCTUnwrap(sAdded.items.values.first { $0.text == "Added while private" }?.id)

        // Meanwhile, another writer publishes a newer rename (t2 > t1) and a new item in Work to Drive.
        let remoteWriter = CloudWire.id()
        let remoteDevice = String(repeating: "b", count: 64)
        let t2Stamp = LibraryClock.at(LibraryClock.adjustedTime(t2), 0, remoteDevice)
        let addedRemoteID = CloudWire.id()

        let remoteColKey = CloudStateKey(writer: remoteWriter, bucket: CloudStateKey.collections)
        let remoteColFile = root.appendingPathComponent("e-remote-col.gz")
        try CloudWire.write(remoteColFile, key: remoteColKey, device: remoteDevice) { append in
            try append(.collection(LibraryCollection(uid: colID, name: Field(v: "Work Remote", t: t2Stamp))))
        }
        try fake.seed(remoteColKey.path, Data(contentsOf: remoteColFile), changed: true)

        let remoteItemKey = CloudStateKey(writer: remoteWriter, bucket: CloudWire.bucket(addedRemoteID))
        let remoteItemFile = root.appendingPathComponent("e-remote-item.gz")
        try CloudWire.write(remoteItemFile, key: remoteItemKey, device: remoteDevice) { append in
            try append(.item(Slipstream.LibraryItem(
                uid: addedRemoteID,
                content: Field(v: LibraryContent(kind: "text", text: "Added on PC while private"), t: t2Stamp),
                membership: [colID: Field(v: true, t: t2Stamp)]
            )))
        }
        try fake.seed(remoteItemKey.path, Data(contentsOf: remoteItemFile), changed: true)

        // Sync while still private: Drive caches the remote rows, but local store ignores them.
        _ = try await engine.sync()
        XCTAssertEqual(try store.shelf().categories[colID]?.name, "Work Local")
        XCTAssertNil(try store.shelf().items[addedRemoteID])

        // Turn "Sync with your devices" back on at tReshare (> t2): restamps name/color/order & present memberships,
        // never restamps cloud, keeps recorded removal & delete, and resets LAN pull cursors.
        let beforeReshare = try store.revision()
        _ = try store.edit(Mutation(path: "shelf/categories/\(colID)/update", body: Data(#"{"shared":true}"#.utf8)),
                           now: tReshare)
        XCTAssertNil(try store.progress("pc").pull)

        let reshareMillis = LibraryClock.adjustedTime(tReshare)

        // LAN sends restamped collection (without stamping cloud), restamped current memberships, and recorded removal/delete.
        let (lanCols, lanItems) = try lanOutgoing(store, after: beforeReshare)
        let lanCol = try XCTUnwrap(lanCols.first { $0.uid == colID })
        XCTAssertEqual(lanCol.name?.v, "Work Local")
        XCTAssertEqual((lanCol.color?.v ?? nil), "#222222")
        XCTAssertGreaterThanOrEqual(stampMillis(lanCol.name?.t), reshareMillis)
        XCTAssertGreaterThanOrEqual(stampMillis(lanCol.color?.t), reshareMillis)
        XCTAssertGreaterThanOrEqual(stampMillis(lanCol.order?.t), reshareMillis)
        XCTAssertNil(lanCol.cloud)

        let lanKeep = try XCTUnwrap(lanItems.first { $0.uid == keepID })
        let lanAdded = try XCTUnwrap(lanItems.first { $0.uid == addedLocalID })
        let lanRemoved = try XCTUnwrap(lanItems.first { $0.uid == removeID })
        let lanDeleted = try XCTUnwrap(lanItems.first { $0.uid == deleteID })
        XCTAssertEqual(lanKeep.membership?[colID]?.v, true)
        XCTAssertGreaterThanOrEqual(stampMillis(lanKeep.membership?[colID]?.t), reshareMillis)
        XCTAssertEqual(lanAdded.membership?[colID]?.v, true)
        XCTAssertGreaterThanOrEqual(stampMillis(lanAdded.membership?[colID]?.t), reshareMillis)
        XCTAssertEqual(lanRemoved.membership?[colID]?.v, false)
        XCTAssertNil(lanRemoved.content)
        XCTAssertEqual(lanDeleted.deleted?.v, true)
        XCTAssertNil(lanDeleted.content)

        // Hub sends the restamped collection and changes as well.
        let (hubCols, hubItems) = try await hubRecords(engine, after: beforeReshare)
        XCTAssertEqual(hubCols.first { $0.uid == colID }?.name?.v, "Work Local")
        XCTAssertNil(hubCols.first { $0.uid == colID }?.cloud)
        XCTAssertEqual(hubItems.first { $0.uid == keepID }?.membership?[colID]?.v, true)
        XCTAssertEqual(hubItems.first { $0.uid == addedLocalID }?.membership?[colID]?.v, true)
        XCTAssertEqual(hubItems.first { $0.uid == removeID }?.membership?[colID]?.v, false)
        XCTAssertEqual(hubItems.first { $0.uid == deleteID }?.deleted?.v, true)

        // Drive sync re-merges previously skipped cached Drive rows even with no new Drive writes,
        // keeps restamped local name over older remote rename, and publishes all local changes.
        _ = try await engine.sync()
        let shelfAfter = try store.shelf()
        XCTAssertEqual(shelfAfter.categories[colID]?.name, "Work Local")
        XCTAssertEqual(shelfAfter.items[addedRemoteID]?.text, "Added on PC while private")
        XCTAssertEqual(shelfAfter.items[addedRemoteID]?.effectiveCategories, [colID])
        XCTAssertEqual(shelfAfter.items[keepID]?.effectiveCategories, [colID])
        XCTAssertEqual(shelfAfter.items[addedLocalID]?.effectiveCategories, [colID])
        XCTAssertEqual(shelfAfter.items[removeID]?.effectiveCategories ?? [], [])
        XCTAssertNil(shelfAfter.items[deleteID])

        let driveCol = try XCTUnwrap(try driveCollections(fake).first { $0.uid == colID })
        XCTAssertEqual(driveCol.name?.v, "Work Local")
        XCTAssertNil(driveCol.cloud)
        let itemsInDrive = try driveItems(fake)
        XCTAssertEqual(itemsInDrive.first { $0.uid == keepID }?.membership?[colID]?.v, true)
        XCTAssertEqual(itemsInDrive.first { $0.uid == addedLocalID }?.membership?[colID]?.v, true)
        XCTAssertEqual(itemsInDrive.first { $0.uid == removeID }?.membership?[colID]?.v, false)
        XCTAssertNil(itemsInDrive.first { $0.uid == removeID }?.content)
        XCTAssertEqual(itemsInDrive.first { $0.uid == deleteID }?.deleted?.v, true)
        XCTAssertNil(itemsInDrive.first { $0.uid == deleteID }?.content)

        // Re-sharing also never restamps an existing cloud=false stamp.
        let tOff = tReshare.addingTimeInterval(10)
        let tReshare2 = tReshare.addingTimeInterval(20)
        _ = try store.edit(Mutation(path: "shelf/categories/\(colID)/update", body: Data(#"{"cloud":false}"#.utf8)), now: tOff)
        let cloudBefore = try XCTUnwrap(try lanOutgoing(store, after: 0).0.first { $0.uid == colID }?.cloud)
        _ = try store.edit(Mutation(path: "shelf/categories/\(colID)/update", body: Data(#"{"shared":false}"#.utf8)), now: tOff)
        let beforeReshare2 = try store.revision()
        _ = try store.edit(Mutation(path: "shelf/categories/\(colID)/update", body: Data(#"{"shared":true}"#.utf8)), now: tReshare2)
        let resharedCol = try XCTUnwrap(try lanOutgoing(store, after: beforeReshare2).0.first { $0.uid == colID })
        XCTAssertEqual(resharedCol.cloud, cloudBefore)
        XCTAssertGreaterThanOrEqual(stampMillis(resharedCol.name?.t), LibraryClock.adjustedTime(tReshare2))
    }

    func testResumableUploadBoundsPersistentTransientErrorsAndRecoversStaleReservation() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)

        // 1. Persistent 503 on resumable chunk PUTs must back off and fail instead of looping forever.
        let large = root.appendingPathComponent("large-transient")
        try Data(repeating: 11, count: Int(DriveStore.smallUpload) + 1024).write(to: large)
        let largeDigest = try fileDigest(large)
        fake.resumableChunkStatus = 503
        do {
            _ = try await fake.store(retryScale: 0.001).put(
                CloudWire.blob + largeDigest.sha, file: large, size: largeDigest.size,
                sha: largeDigest.sha, directory: root
            )
            XCTFail("Expected persistent 503 during resumable upload to fail")
        } catch {
            XCTAssertEqual(error as? CloudError, .unavailable)
        }
        XCTAssertEqual(fake.probes, 3)

        // 2. A stale upload reservation with a different SHA (e.g. re-encoded thumbnail) is replaced cleanly.
        fake.resumableChunkStatus = nil
        let thumbKey = CloudWire.thumb + largeDigest.sha
        let thumbFile = root.appendingPathComponent("thumb.jpg")
        try Data([1, 2, 3, 4]).write(to: thumbFile)
        let firstDigest = try fileDigest(thumbFile)
        fake.wrongUploadChecksum = true
        do {
            _ = try await fake.store(retryScale: 0.001).put(
                thumbKey, file: thumbFile, size: firstDigest.size, sha: firstDigest.sha, directory: root
            )
            XCTFail("Expected mismatched upload checksum to fail")
        } catch CloudError.invalid {}

        fake.wrongUploadChecksum = false
        try Data([5, 6, 7, 8, 9]).write(to: thumbFile)
        let secondDigest = try fileDigest(thumbFile)
        let uploaded = try await fake.store(retryScale: 0.001).put(
            thumbKey, file: thumbFile, size: secondDigest.size, sha: secondDigest.sha, directory: root
        )
        XCTAssertEqual(uploaded.sha256Checksum, secondDigest.sha)
    }

    func testDownloadRefreshesTokenAfterTransientError() async throws {
        let root = try directory()
        let fake = try FakeDrive(root: root)
        let bytes = Data([42, 43, 44, 45])
        let key = CloudWire.blob + hex(SHA256.hash(data: bytes))
        try fake.seed(key, bytes)
        let drive = fake.store(retryScale: 0.001)
        let listed = try await drive.list(key: key)
        let object = try XCTUnwrap(listed.first)
        fake.mediaStatuses = [503, 401]
        let target = root.appendingPathComponent("downloaded")
        try await drive.download(object, to: target, maximum: 1024)
        XCTAssertEqual(try Data(contentsOf: target), bytes)
    }

    // MARK: - Wi-Fi / Google starting orders & migration (Cases 1–15 + randomized)

    private func lanTransfer(from source: LibraryStore, to target: LibraryStore, peerID: String) throws {
        let (cols, items) = try lanOutgoing(source, after: 0)
        guard !cols.isEmpty || !items.isEmpty else { return }
        let page = LibraryPage(cursor: UUID().uuidString, full: false, more: false, collections: cols, items: items)
        _ = try target.apply(page, from: peerID, since: try target.progress(peerID).pull)
    }

    private func lanMesh(_ stores: [(String, LibraryStore)]) throws {
        for _ in 0..<2 {
            for (fromID, fromStore) in stores {
                for (toID, toStore) in stores where fromID != toID {
                    try lanTransfer(from: fromStore, to: toStore, peerID: fromID)
                }
            }
        }
    }

    private func cacheFile(_ data: Data, hash: String, in store: LibraryStore) throws {
        let target = store.blob(hash)
        try FileManager.default.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
        try data.write(to: target)
    }

    private func makeDrive(in root: URL) throws -> FakeDrive {
        let dir = root.appendingPathComponent("drive")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return try FakeDrive(root: dir)
    }

    private func backedUpSummary(_ store: LibraryStore) throws -> ([String], [String]) {
        let shelf = try store.shelf()
        let cols = shelf.ordered.filter { $0.isShared && $0.isCloudBackedUp }.map(\.name).sorted()
        let backedIDs = Set(shelf.ordered.filter { $0.isShared && $0.isCloudBackedUp }.map(\.id))
        let texts = shelf.items.values.filter { clip in
            clip.effectiveCategories.contains { backedIDs.contains($0) }
                || (shelf.isAllCloudBackedUp && shelf.isAllShared && clip.inAll == true)
        }.compactMap(\.text).sorted()
        return (cols, texts)
    }

    func testFirstSignInJoinsMatchingLocalOnlyItemsWithoutMergingDistinctCloudItems() async throws {
        // Bug I3 + Case 4: Joining an existing Google account that already has Work + matching item + file,
        // plus same-name collection with differing cloud switch (§2), while keeping two already-distinct
        // cloud items apart on a fresh device.
        let root = try directory()
        let fake = try makeDrive(in: root)
        let outside = LibraryStore(disk: try Disk(root: root.appendingPathComponent("outside")),
                                   writer: String(repeating: "1", count: 64))
        try outside.migrate()
        let sOutWork = try outside.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Work"}"#.utf8)))
        let outWork = try XCTUnwrap(sOutWork.ordered.first?.id)
        let sOutRefs = try outside.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Refs"}"#.utf8)))
        let outRefs = try XCTUnwrap(sOutRefs.ordered.first { $0.name == "Refs" }?.id)
        let sOutOnly = try outside.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"OutsideOnly"}"#.utf8)))
        let outOnly = try XCTUnwrap(sOutOnly.ordered.first { $0.name == "OutsideOnly" }?.id)
        _ = try outside.add([.text("shared note"), .text("outside only note")], category: outWork)
        _ = try outside.add([.text("from outside")], category: outOnly)
        _ = try outside.add([.text("outside ref")], category: outRefs)
        let pdfURL = root.appendingPathComponent("guide.pdf")
        let pdfBytes = Data((0..<2048).map { UInt8($0 & 0xff) })
        try pdfBytes.write(to: pdfURL)
        let pdfHash = try fileDigest(pdfURL).sha
        _ = try outside.add([.file(pdfURL, name: "guide.pdf", mime: "application/pdf")], category: outWork)

        let outsideEngine = try CloudEngine(store: outside, drive: fake.store(), account: "account")
        _ = try await outsideEngine.sync()
        _ = try await outsideEngine.backupFiles(wifi: true)

        // Local iPhone used without Google has Work + same item + same file + Refs with cloud=false.
        let local = LibraryStore(disk: try Disk(root: root.appendingPathComponent("local")),
                                 writer: String(repeating: "2", count: 64))
        try local.migrate()
        let sLocWork = try local.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"work"}"#.utf8)))
        let locWork = try XCTUnwrap(sLocWork.ordered.first?.id)
        let sLocRefs = try local.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Refs","cloud":false}"#.utf8)))
        let locRefs = try XCTUnwrap(sLocRefs.ordered.first { $0.name == "Refs" }?.id)
        _ = try local.add([.text("shared note"), .text("local only note")], category: locWork)
        _ = try local.add([.text("local ref")], category: locRefs)
        let localPDF = root.appendingPathComponent("local-guide.pdf")
        try pdfBytes.write(to: localPDF)
        _ = try local.add([.file(localPDF, name: "guide.pdf", mime: "application/pdf")], category: locWork)

        let localEngine = try CloudEngine(store: local, drive: fake.store(), account: "account")
        _ = try await localEngine.sync()
        _ = try await localEngine.backupFiles(wifi: true)
        _ = try await outsideEngine.sync()
        _ = try await localEngine.sync()

        let localShelf = try local.shelf()
        XCTAssertEqual(localShelf.ordered.filter { $0.name.lowercased() == "work" }.count, 1)
        XCTAssertEqual(localShelf.ordered.filter { $0.name == "Refs" }.count, 1)
        XCTAssertEqual(localShelf.ordered.first { $0.name == "Refs" }?.isCloudBackedUp, false)
        XCTAssertEqual(try outside.shelf().ordered.first { $0.name == "Refs" }?.isCloudBackedUp, false)
        XCTAssertEqual(localShelf.items.values.filter { $0.text == "shared note" }.count, 1)
        XCTAssertEqual(localShelf.items.values.filter { $0.blobHash == pdfHash }.count, 1)
        XCTAssertTrue(localShelf.items.values.contains { $0.text == "from outside" })
        XCTAssertTrue(localShelf.items.values.contains { $0.text == "local only note" })
        XCTAssertEqual(fake.blobKeys().filter { $0 == CloudWire.blob + pdfHash }.count, 1)

        // Two items already distinct in Drive stay apart when read by a fresh phone.
        let tLater = Date().addingTimeInterval(20)
        let extra = try outside.add([.text("temporary")], category: outWork, now: tLater)
        let extraID = try XCTUnwrap(extra.items.values.first { $0.text == "temporary" }?.id)
        _ = try await outsideEngine.sync()
        let stamp = LibraryClock.at(LibraryClock.adjustedTime(tLater) + 5_000, 0, outside.writer)
        _ = try outside.apply(LibraryPage(cursor: "edit", full: false, more: false, collections: [], items: [
            Slipstream.LibraryItem(uid: extraID, content: Field(v: LibraryContent(kind: "text", text: "shared note"), t: stamp))
        ]), from: "self-edit", since: nil)
        _ = try await outsideEngine.sync()

        let fresh = LibraryStore(disk: try Disk(root: root.appendingPathComponent("fresh")),
                                 writer: String(repeating: "3", count: 64))
        try fresh.migrate()
        let freshEngine = try CloudEngine(store: fresh, drive: fake.store(), account: "account")
        _ = try await freshEngine.sync()
        XCTAssertEqual(try fresh.shelf().items.values.filter { $0.text == "shared note" }.count, 2)
    }

    func testWifiPairedLibraryMigrationToGoogleConvergesInAllOrders() async throws {
        // Case 1: 3 paired devices with rich library (collections, multi-place, stars, edits, files,
        // private, protected, Grain, All backup on/off, pre-sign-in backup-off switch) migrating to
        // Google in multiple orders (simultaneous, hours apart, reversed while one edits offline).
        for allCloudOn in [false, true] {
            for orderIndex in 0..<3 {
                let root = try directory()
                let fake = try makeDrive(in: root)
                let storeA = LibraryStore(disk: try Disk(root: root.appendingPathComponent("a")),
                                          writer: String(repeating: "a", count: 64))
                let storeB = LibraryStore(disk: try Disk(root: root.appendingPathComponent("b")),
                                          writer: String(repeating: "b", count: 64))
                let storeC = LibraryStore(disk: try Disk(root: root.appendingPathComponent("c")),
                                          writer: String(repeating: "c", count: 64))
                try storeA.migrate(); try storeB.migrate(); try storeC.migrate()

                let baseTime = Date().addingTimeInterval(-10 * 3600)
                if allCloudOn {
                    _ = try storeA.edit(Mutation(path: "shelf/categories/all/update",
                                                 body: Data(#"{"cloud":true}"#.utf8)), now: baseTime)
                }
                let sWork = try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Work"}"#.utf8)), now: baseTime)
                let work = try XCTUnwrap(sWork.ordered.first { $0.name == "Work" }?.id)
                let sIdeas = try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Ideas"}"#.utf8)), now: baseTime)
                let ideas = try XCTUnwrap(sIdeas.ordered.first { $0.name == "Ideas" }?.id)
                let sGrain = try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Grain"}"#.utf8)), now: baseTime)
                let grain = try XCTUnwrap(sGrain.ordered.first { $0.name == "Grain" }?.id)
                let sOff = try storeA.edit(Mutation(path: "shelf/categories",
                                                    body: Data(#"{"name":"LocalOnly","cloud":false}"#.utf8)), now: baseTime)
                let offCol = try XCTUnwrap(sOff.ordered.first { $0.name == "LocalOnly" }?.id)
                let sPriv = try storeA.edit(Mutation(path: "shelf/categories",
                                                     body: Data(#"{"name":"PrivateA","shared":false}"#.utf8)), now: baseTime)
                let privA = try XCTUnwrap(sPriv.ordered.first { $0.name == "PrivateA" }?.id)

                let addedMulti = try storeA.add([.text("multi-place note")], category: work, now: baseTime)
                let multiID = try XCTUnwrap(addedMulti.items.values.first { $0.text == "multi-place note" }?.id)
                _ = try storeA.edit(Mutation(path: "shelf/items/\(multiID)/update",
                                             body: try JSONSerialization.data(withJSONObject: ["add_category": ideas, "favorite": true, "title": "Pinned"])),
                                    now: baseTime.addingTimeInterval(1))
                let addedGrain = try storeA.add([.text("grain note")], category: grain, now: baseTime)
                let grainID = try XCTUnwrap(addedGrain.items.values.first { $0.text == "grain note" }?.id)
                XCTAssertEqual(addedGrain.items[grainID]?.inAll, false)

                let addedOff = try storeA.add([.text("backup off only")], category: offCol, now: baseTime)
                let offItemID = try XCTUnwrap(addedOff.items.values.first { $0.text == "backup off only" }?.id)
                _ = try storeA.edit(Mutation(path: "shelf/items/\(offItemID)/delete",
                                             body: Data(#"{"place":"all"}"#.utf8)), now: baseTime.addingTimeInterval(2))
                _ = try storeA.add([.text("top secret private")], category: privA, now: baseTime)

                let addedProt = try storeA.add([.text("password-1234")], category: work, now: baseTime)
                let protID = try XCTUnwrap(addedProt.items.values.first { $0.text == "password-1234" }?.id)
                let addedDel = try storeA.add([.text("deleted before signin")], category: work, now: baseTime)
                let delID = try XCTUnwrap(addedDel.items.values.first { $0.text == "deleted before signin" }?.id)

                let pdfBytes = Data((0..<4096).map { UInt8(($0 * 13) & 0xff) })
                let pdfFile = root.appendingPathComponent("spec.pdf")
                try pdfBytes.write(to: pdfFile)
                let pdfHash = try fileDigest(pdfFile).sha
                _ = try storeA.add([.file(pdfFile, name: "spec.pdf", mime: "application/pdf")], category: work, now: baseTime)

                // Sync over Wi-Fi only before anyone signs in.
                try lanMesh([("a", storeA), ("b", storeB), ("c", storeC)])
                try cacheFile(pdfBytes, hash: pdfHash, in: storeB)
                try cacheFile(pdfBytes, hash: pdfHash, in: storeC)

                // Edits, delete, and protected withdrawal over Wi-Fi before sign-in.
                let tEdit = baseTime.addingTimeInterval(10)
                _ = try storeB.edit(Mutation(path: "shelf/items/\(delID)/delete", body: nil), now: tEdit)
                let withdrawStamp = LibraryClock.at(LibraryClock.adjustedTime(tEdit) + 1_000, 0, storeB.writer)
                _ = try storeB.apply(LibraryPage(cursor: "prot", full: false, more: false, collections: [], items: [
                    Slipstream.LibraryItem(uid: protID, withdrawn: Field(v: true, t: withdrawStamp))
                ]), from: "pc", since: nil)
                let sPrivB = try storeB.edit(Mutation(path: "shelf/categories",
                                                      body: Data(#"{"name":"PrivateB","shared":false}"#.utf8)), now: tEdit)
                let privB = try XCTUnwrap(sPrivB.ordered.first { $0.name == "PrivateB" }?.id)
                _ = try storeB.add([.text("secret on b")], category: privB, now: tEdit)
                try lanMesh([("a", storeA), ("b", storeB), ("c", storeC)])

                let engineA = try CloudEngine(store: storeA, drive: fake.store(), account: "account")
                let engineB = try CloudEngine(store: storeB, drive: fake.store(), account: "account")
                let engineC = try CloudEngine(store: storeC, drive: fake.store(), account: "account")
                let tSignIn = baseTime.addingTimeInterval(60)

                switch orderIndex {
                case 0:
                    _ = try await engineA.sync(now: tSignIn); _ = try await engineA.backupFiles(wifi: true)
                    _ = try await engineB.sync(now: tSignIn); _ = try await engineB.backupFiles(wifi: true)
                    _ = try await engineC.sync(now: tSignIn); _ = try await engineC.backupFiles(wifi: true)
                case 1:
                    _ = try await engineA.sync(now: tSignIn); _ = try await engineA.backupFiles(wifi: true)
                    _ = try await engineB.sync(now: tSignIn.addingTimeInterval(3 * 3600))
                    _ = try await engineB.backupFiles(wifi: true)
                    _ = try await engineC.sync(now: tSignIn.addingTimeInterval(6 * 3600))
                    _ = try await engineC.backupFiles(wifi: true)
                default:
                    _ = try await engineB.sync(now: tSignIn); _ = try await engineB.backupFiles(wifi: true)
                    _ = try storeC.add([.text("made offline on c")], category: ideas, now: tSignIn.addingTimeInterval(15))
                    _ = try storeC.edit(Mutation(path: "shelf/items/\(multiID)/update",
                                                 body: Data(#"{"favorite":false}"#.utf8)), now: tSignIn.addingTimeInterval(20))
                    _ = try await engineA.sync(now: tSignIn.addingTimeInterval(30)); _ = try await engineA.backupFiles(wifi: true)
                    _ = try await engineC.sync(now: tSignIn.addingTimeInterval(60)); _ = try await engineC.backupFiles(wifi: true)
                }

                var settleTime = tSignIn.addingTimeInterval(7 * 3600)
                for _ in 0..<3 {
                    settleTime = settleTime.addingTimeInterval(400)
                    for engine in [engineA, engineB, engineC] {
                        _ = try await engine.sync(now: settleTime)
                        _ = try await engine.backupFiles(wifi: true)
                    }
                }
                try lanMesh([("a", storeA), ("b", storeB), ("c", storeC)])

                let sumA = try backedUpSummary(storeA)
                let sumB = try backedUpSummary(storeB)
                let sumC = try backedUpSummary(storeC)
                XCTAssertEqual(sumA.0, sumB.0)
                XCTAssertEqual(sumA.0, sumC.0)
                XCTAssertEqual(sumA.1, sumB.1)
                XCTAssertEqual(sumA.1, sumC.1)

                let allDrive = try fake.allStateRecords()
                let encodedDrive = try allDrive.map { String(decoding: try JSONEncoder().encode($0), as: UTF8.self) }.joined(separator: "\n")
                XCTAssertFalse(encodedDrive.contains("PrivateA"))
                XCTAssertFalse(encodedDrive.contains("PrivateB"))
                XCTAssertFalse(encodedDrive.contains("top secret private"))
                XCTAssertFalse(encodedDrive.contains("secret on b"))
                XCTAssertFalse(encodedDrive.contains("password-1234"))
                XCTAssertFalse(encodedDrive.contains("backup off only"))
                XCTAssertEqual(fake.blobKeys().filter { $0 == CloudWire.blob + pdfHash }.count, 1)
                XCTAssertNil(try storeA.shelf().items[delID])
                XCTAssertNil(try storeC.shelf().items[delID])
                XCTAssertNotNil(try storeC.shelf().items[offItemID])
            }
        }
    }

    func testSingleSignedInDeviceRelaysUnsignedPairedGroupBothWays() async throws {
        // Case 2: Only A signs in; unsigned paired B's changes & file reach Drive through A,
        // and remote signed-in D's changes reach B through A.
        let root = try directory()
        let fake = try makeDrive(in: root)
        let storeA = LibraryStore(disk: try Disk(root: root.appendingPathComponent("a")),
                                  writer: String(repeating: "a", count: 64))
        let storeB = LibraryStore(disk: try Disk(root: root.appendingPathComponent("b")),
                                  writer: String(repeating: "b", count: 64))
        let storeD = LibraryStore(disk: try Disk(root: root.appendingPathComponent("d")),
                                  writer: String(repeating: "d", count: 64))
        try storeA.migrate(); try storeB.migrate(); try storeD.migrate()

        let t0 = Date().addingTimeInterval(-3600)
        let sCol = try storeB.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"FromUnsignedB"}"#.utf8)), now: t0)
        let colID = try XCTUnwrap(sCol.ordered.first?.id)
        _ = try storeB.add([.text("note from unsigned B")], category: colID, now: t0)
        let photoBytes = Data((0..<3500).map { UInt8(($0 * 5) & 0xff) })
        let photoURL = root.appendingPathComponent("photo.bin")
        try photoBytes.write(to: photoURL)
        let photoHash = try fileDigest(photoURL).sha
        _ = try storeB.add([.file(photoURL, name: "photo.bin", mime: "application/octet-stream")], category: colID, now: t0)

        try lanMesh([("a", storeA), ("b", storeB)])
        try cacheFile(photoBytes, hash: photoHash, in: storeA)

        let engineA = try CloudEngine(store: storeA, drive: fake.store(), account: "account")
        let engineD = try CloudEngine(store: storeD, drive: fake.store(), account: "account")
        _ = try await engineA.sync(now: t0)
        _ = try await engineA.sync(now: t0.addingTimeInterval(310))
        let backupA = try await engineA.backupFiles(wifi: true)
        XCTAssertTrue(backupA.blobs.contains(photoHash))

        // Remote D reads B's note and file, then adds its own reply.
        _ = try await engineD.sync(now: t0.addingTimeInterval(320))
        XCTAssertTrue(try storeD.shelf().items.values.contains { $0.text == "note from unsigned B" })
        let dCol = try XCTUnwrap(try storeD.shelf().ordered.first { $0.name == "FromUnsignedB" }?.id)
        _ = try storeD.add([.text("reply from remote D")], category: dCol, now: t0.addingTimeInterval(330))
        _ = try await engineD.sync(now: t0.addingTimeInterval(340))

        // A pulls from Drive and syncs over LAN back to unsigned B.
        _ = try await engineA.sync(now: t0.addingTimeInterval(350))
        try lanMesh([("a", storeA), ("b", storeB)])
        let bTexts = try storeB.shelf().items.values.compactMap(\.text).sorted()
        XCTAssertEqual(bTexts, ["note from unsigned B", "reply from remote D"])
    }

    func testPreSignInDeletesPlaceRemovalsAndCollectionDeletesStayDeleted() async throws {
        // Case 3: Deletes, single-place removals, and collection deletes before first sign-in,
        // including by a device that stayed offline until after the others signed in.
        let root = try directory()
        let fake = try makeDrive(in: root)
        let storeA = LibraryStore(disk: try Disk(root: root.appendingPathComponent("a")),
                                  writer: String(repeating: "a", count: 64))
        let storeB = LibraryStore(disk: try Disk(root: root.appendingPathComponent("b")),
                                  writer: String(repeating: "b", count: 64))
        let away = LibraryStore(disk: try Disk(root: root.appendingPathComponent("away")),
                                writer: String(repeating: "c", count: 64))
        try storeA.migrate(); try storeB.migrate(); try away.migrate()

        let t0 = Date().addingTimeInterval(-3600)
        let work = try XCTUnwrap(try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Work"}"#.utf8)), now: t0).ordered.first?.id)
        let archive = try XCTUnwrap(try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Archive"}"#.utf8)), now: t0).ordered.first { $0.name == "Archive" }?.id)
        let temp = try XCTUnwrap(try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Temporary"}"#.utf8)), now: t0).ordered.first { $0.name == "Temporary" }?.id)

        let goneID = try XCTUnwrap(try storeA.add([.text("delete everywhere")], category: work, now: t0).items.values.first { $0.text == "delete everywhere" }?.id)
        let multiID = try XCTUnwrap(try storeA.add([.text("kept in archive")], category: work, now: t0).items.values.first { $0.text == "kept in archive" }?.id)
        _ = try storeA.edit(Mutation(path: "shelf/items/\(multiID)/update",
                                     body: try JSONSerialization.data(withJSONObject: ["add_category": archive])), now: t0.addingTimeInterval(1))
        let awayDelID = try XCTUnwrap(try storeA.add([.text("deleted by away")], category: work, now: t0).items.values.first { $0.text == "deleted by away" }?.id)
        try lanMesh([("a", storeA), ("b", storeB), ("away", away)])

        _ = try storeA.edit(Mutation(path: "shelf/items/\(goneID)/delete", body: nil), now: t0.addingTimeInterval(5))
        _ = try storeA.edit(Mutation(path: "shelf/items/\(multiID)/delete",
                                     body: try JSONSerialization.data(withJSONObject: ["place": work])), now: t0.addingTimeInterval(6))
        try lanMesh([("a", storeA), ("b", storeB)])

        // Away deletes an item and deletes Temporary while offline.
        _ = try away.edit(Mutation(path: "shelf/items/\(awayDelID)/delete", body: nil), now: t0.addingTimeInterval(10))
        _ = try away.edit(Mutation(path: "shelf/categories/\(temp)/delete", body: nil), now: t0.addingTimeInterval(11))

        let engineA = try CloudEngine(store: storeA, drive: fake.store(), account: "account")
        let engineB = try CloudEngine(store: storeB, drive: fake.store(), account: "account")
        let engineAway = try CloudEngine(store: away, drive: fake.store(), account: "account")
        _ = try await engineA.sync(now: t0.addingTimeInterval(20))
        _ = try await engineB.sync(now: t0.addingTimeInterval(21))
        _ = try await engineAway.sync(now: t0.addingTimeInterval(30))
        _ = try await engineA.sync(now: t0.addingTimeInterval(31))
        _ = try await engineB.sync(now: t0.addingTimeInterval(32))

        XCTAssertNil(try storeA.shelf().items[goneID])
        XCTAssertNil(try storeA.shelf().items[awayDelID])
        XCTAssertNil(try storeB.shelf().items[awayDelID])
        XCTAssertNil(try storeA.shelf().categories[temp])
        XCTAssertEqual(try storeA.shelf().items[multiID]?.effectiveCategories, [archive])
        XCTAssertEqual(try backedUpSummary(storeA).1, try backedUpSummary(away).1)
    }

    func testOldFutureStampsAndWrongClockBeforeSignInStillMergeAndAllowEdits() async throws {
        // Case 5: Wi-Fi items with stamps months older or 48h in the future (wrong clock before sign-in),
        // clock corrected before sign-in -> edits after sign-in still win.
        let root = try directory()
        let fake = try makeDrive(in: root)
        let storeA = LibraryStore(disk: try Disk(root: root.appendingPathComponent("a")),
                                  writer: String(repeating: "a", count: 64))
        let storeB = LibraryStore(disk: try Disk(root: root.appendingPathComponent("b")),
                                  writer: String(repeating: "b", count: 64))
        try storeA.migrate(); try storeB.migrate()

        let realNow = Date()
        let ancient = realNow.addingTimeInterval(-90 * 86_400)
        let futureClock = realNow.addingTimeInterval(48 * 3600)

        let colA = try XCTUnwrap(try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"History"}"#.utf8)), now: ancient).ordered.first?.id)
        _ = try storeA.add([.text("ancient wifi note")], category: colA, now: ancient)

        let colB = try XCTUnwrap(try storeB.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"FastClock"}"#.utf8)), now: futureClock).ordered.first?.id)
        let fastID = try XCTUnwrap(try storeB.add([.text("fast clock note")], category: colB, now: futureClock).items.values.first?.id)
        try lanMesh([("a", storeA), ("b", storeB)])

        // Correct B's clock back to realNow, then sign in both devices.
        try storeB.applyClockOffset(0, now: realNow)
        let engineA = try CloudEngine(store: storeA, drive: fake.store(), account: "account")
        let engineB = try CloudEngine(store: storeB, drive: fake.store(), account: "account")
        _ = try await engineA.sync(now: realNow)
        _ = try await engineB.sync(now: realNow)
        _ = try await engineA.sync(now: realNow)

        // Edit the future-stamped item after sign-in -> must win because edit advances past item's newest stamp.
        _ = try storeA.edit(Mutation(path: "shelf/items/\(fastID)/update",
                                     body: Data(#"{"title":"Edited after clock fix"}"#.utf8)), now: realNow.addingTimeInterval(5))
        _ = try await engineA.sync(now: realNow.addingTimeInterval(10))
        _ = try await engineB.sync(now: realNow.addingTimeInterval(11))
        XCTAssertEqual(try storeB.shelf().items[fastID]?.custom_title, "Edited after clock fix")
        XCTAssertTrue(try storeB.shelf().items.values.contains { $0.text == "ancient wifi note" })
    }

    func testLargeLibraryQuotaInterruptionsAndSmallFirstUploadOrder() async throws {
        // Case 6: Large library across shards + multiple file sizes + tight Drive quota + mid-upload
        // network loss + reopen resuming cleanly.
        let root = try directory()
        let fake = try makeDrive(in: root)
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")),
                                 writer: String(repeating: "a", count: 64))
        try store.migrate()

        let col = try XCTUnwrap(try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Bulk"}"#.utf8))).ordered.first?.id)
        let notes = (0..<600).map { Incoming.text("bulk item #\($0)") }
        _ = try store.add(notes, category: col)

        let tinyURL = root.appendingPathComponent("tiny.bin")
        try Data(repeating: 1, count: 2_000).write(to: tinyURL)
        let tinyHash = try fileDigest(tinyURL).sha
        let bigURL = root.appendingPathComponent("big.bin")
        try Data(repeating: 2, count: Int(DriveStore.smallUpload) + 16_384).write(to: bigURL)
        let bigHash = try fileDigest(bigURL).sha
        _ = try store.add([
            .file(bigURL, name: "big.bin", mime: "application/octet-stream"),
            .file(tinyURL, name: "tiny.bin", mime: "application/octet-stream")
        ], category: col)

        // Tight quota: room for tiny but not big.
        fake.quota = CloudEngine.diskReserve + 100_000
        let engine = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        let tight = try await engine.backupFiles(wifi: true)
        XCTAssertTrue(tight.blobs.contains(tinyHash))
        XCTAssertFalse(tight.blobs.contains(bigHash))
        XCTAssertEqual(tight.overLimit, 1)
        XCTAssertTrue(tight.driveFull)

        // Free space, lose network mid-resumable upload of big, reopen engine, and finish cleanly.
        fake.quota = 15_000_000_000
        fake.cutUpload = true
        let cutResult = try await engine.backupFiles(wifi: true)
        XCTAssertFalse(cutResult.blobs.contains(bigHash), "Network drop mid-upload must leave big blob incomplete")
        XCTAssertGreaterThanOrEqual(cutResult.waiting, 1)
        let reopened = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await reopened.sync()
        let finished = try await reopened.backupFiles(wifi: true)
        XCTAssertTrue(finished.blobs.contains(bigHash))
        XCTAssertEqual(finished.overLimit, 0)
        XCTAssertEqual(fake.probes, 1, "Reopened engine must probe and resume the saved upload session")

        let fresh = LibraryStore(disk: try Disk(root: root.appendingPathComponent("fresh")),
                                 writer: String(repeating: "b", count: 64))
        try fresh.migrate()
        let freshEngine = try CloudEngine(store: fresh, drive: fake.store(), account: "account")
        _ = try await freshEngine.sync()
        XCTAssertEqual(try fresh.shelf().items.count, 602)
    }

    func testSignOutKeepBackupAndRemoteWipeWifiEditsThenSignInAgain() async throws {
        // Cases 8 & 13: Sign out keeping backup (and another device wiping Drive), continue over Wi-Fi
        // only with edits/deletes/new items, then sign in again: no duplicates, no old state winning.
        for remoteWipe in [false, true] {
            let root = try directory()
            let fake = try makeDrive(in: root)
            let storeA = LibraryStore(disk: try Disk(root: root.appendingPathComponent("a")),
                                      writer: String(repeating: "a", count: 64))
            let storeB = LibraryStore(disk: try Disk(root: root.appendingPathComponent("b")),
                                      writer: String(repeating: "b", count: 64))
            try storeA.migrate(); try storeB.migrate()

            let t0 = Date().addingTimeInterval(-3600)
            let col = try XCTUnwrap(try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Notes"}"#.utf8)), now: t0).ordered.first?.id)
            let keptID = try XCTUnwrap(try storeA.add([.text("v1")], category: col, now: t0).items.values.first { $0.text == "v1" }?.id)
            let doomedID = try XCTUnwrap(try storeA.add([.text("will delete")], category: col, now: t0).items.values.first { $0.text == "will delete" }?.id)

            var engineA = try CloudEngine(store: storeA, drive: fake.store(), account: "account")
            var engineB = try CloudEngine(store: storeB, drive: fake.store(), account: "account")
            _ = try await engineA.sync(now: t0)
            _ = try await engineB.sync(now: t0)

            // Sign out; optionally another device deletes the entire Drive backup.
            if remoteWipe { fake.clearAllEntries() }

            // Continue over Wi-Fi only while signed out.
            let tWifi = t0.addingTimeInterval(60)
            _ = try storeA.edit(Mutation(path: "shelf/items/\(keptID)/update", body: Data(#"{"title":"v2 wifi"}"#.utf8)), now: tWifi)
            _ = try storeA.edit(Mutation(path: "shelf/items/\(doomedID)/delete", body: nil), now: tWifi.addingTimeInterval(1))
            _ = try storeA.add([.text("added on wifi")], category: col, now: tWifi.addingTimeInterval(2))
            try lanMesh([("a", storeA), ("b", storeB)])

            // Sign in again on both devices.
            engineA = try CloudEngine(store: storeA, drive: fake.store(), account: "account")
            engineB = try CloudEngine(store: storeB, drive: fake.store(), account: "account")
            let tBack = tWifi.addingTimeInterval(60)
            _ = try await engineA.sync(now: tBack)
            _ = try await engineB.sync(now: tBack)
            _ = try await engineA.sync(now: tBack.addingTimeInterval(400))
            _ = try await engineB.sync(now: tBack.addingTimeInterval(400))

            XCTAssertEqual(try storeA.shelf().items[keptID]?.custom_title, "v2 wifi")
            XCTAssertEqual(try storeB.shelf().items[keptID]?.custom_title, "v2 wifi")
            XCTAssertNil(try storeA.shelf().items[doomedID])
            XCTAssertNil(try storeB.shelf().items[doomedID])
            XCTAssertEqual(try backedUpSummary(storeA).1, ["added on wifi", "v1"])
            XCTAssertEqual(try backedUpSummary(storeB).1, ["added on wifi", "v1"])
        }
    }

    func testLongAbsentPairedDeviceMeetsGroupMovedToGoogle() async throws {
        // Case 10: Paired device C stays offline for 60 days while A and B move to Google.
        let root = try directory()
        let fake = try makeDrive(in: root)
        let storeA = LibraryStore(disk: try Disk(root: root.appendingPathComponent("a")),
                                  writer: String(repeating: "a", count: 64))
        let storeB = LibraryStore(disk: try Disk(root: root.appendingPathComponent("b")),
                                  writer: String(repeating: "b", count: 64))
        let storeC = LibraryStore(disk: try Disk(root: root.appendingPathComponent("c")),
                                  writer: String(repeating: "c", count: 64))
        try storeA.migrate(); try storeB.migrate(); try storeC.migrate()

        let t0 = Date().addingTimeInterval(-60 * 86_400)
        let col = try XCTUnwrap(try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Shared"}"#.utf8)), now: t0).ordered.first?.id)
        let keptID = try XCTUnwrap(try storeA.add([.text("initial")], category: col, now: t0).items.values.first { $0.text == "initial" }?.id)
        let delID = try XCTUnwrap(try storeA.add([.text("deleted while away")], category: col, now: t0).items.values.first { $0.text == "deleted while away" }?.id)
        try lanMesh([("a", storeA), ("b", storeB), ("c", storeC)])

        // C makes a local addition at day 30; A and B move to Google at day 60.
        _ = try storeC.add([.text("c offline gem")], category: col, now: t0.addingTimeInterval(30 * 86_400))
        let t60 = t0.addingTimeInterval(60 * 86_400)
        _ = try storeA.edit(Mutation(path: "shelf/items/\(keptID)/update", body: Data(#"{"title":"updated on google"}"#.utf8)), now: t60)
        _ = try storeA.edit(Mutation(path: "shelf/items/\(delID)/delete", body: nil), now: t60.addingTimeInterval(1))
        let newCol = try XCTUnwrap(try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"NewOnGoogle"}"#.utf8)), now: t60).ordered.first { $0.name == "NewOnGoogle" }?.id)
        _ = try storeA.add([.text("from cloud era")], category: newCol, now: t60)

        let engineA = try CloudEngine(store: storeA, drive: fake.store(), account: "account")
        let engineB = try CloudEngine(store: storeB, drive: fake.store(), account: "account")
        _ = try await engineA.sync(now: t60)
        _ = try await engineB.sync(now: t60)

        // C returns over LAN, then A relays to Drive, then C also signs in.
        try lanMesh([("a", storeA), ("c", storeC)])
        _ = try await engineA.sync(now: t60.addingTimeInterval(10))
        _ = try await engineA.sync(now: t60.addingTimeInterval(350))
        _ = try await engineB.sync(now: t60.addingTimeInterval(360))
        let engineC = try CloudEngine(store: storeC, drive: fake.store(), account: "account")
        _ = try await engineC.sync(now: t60.addingTimeInterval(370))

        let expected = ["c offline gem", "from cloud era", "initial"]
        XCTAssertEqual(try backedUpSummary(storeA).1, expected)
        XCTAssertEqual(try backedUpSummary(storeB).1, expected)
        XCTAssertEqual(try backedUpSummary(storeC).1, expected)
        XCTAssertEqual(try storeC.shelf().items[keptID]?.custom_title, "updated on google")
        XCTAssertNil(try storeC.shelf().items[delID])
    }

    func testMidTransferNetworkChangeResumesDownloadAndDeduplicatesEdit() async throws {
        // Case 14: A file transfer interrupted mid-download resumes from exact offset via Drive Range
        // without re-downloading from 0, and an edit arriving over both Drive and LAN stays a single item.
        let root = try directory()
        let fake = try makeDrive(in: root)
        let storeA = LibraryStore(disk: try Disk(root: root.appendingPathComponent("a")),
                                  writer: String(repeating: "a", count: 64))
        let storeB = LibraryStore(disk: try Disk(root: root.appendingPathComponent("b")),
                                  writer: String(repeating: "b", count: 64))
        try storeA.migrate(); try storeB.migrate()

        let col = try XCTUnwrap(try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Transfers"}"#.utf8))).ordered.first?.id)
        let bytes = Data((0..<(Int(DriveStore.downloadRange) + 65_536)).map { UInt8(($0 * 31) & 0xff) })
        let fileURL = root.appendingPathComponent("big-transfer.bin")
        try bytes.write(to: fileURL)
        let digest = try fileDigest(fileURL)
        let noteID = try XCTUnwrap(try storeA.add([.text("edit during switch")], category: col).items.values.first { $0.text == "edit during switch" }?.id)
        _ = try storeA.add([.file(fileURL, name: "big-transfer.bin", mime: "application/octet-stream")], category: col)

        let engineA = try CloudEngine(store: storeA, drive: fake.store(), account: "account")
        let engineB = try CloudEngine(store: storeB, drive: fake.store(), account: "account")
        _ = try await engineA.sync()
        _ = try await engineA.backupFiles(wifi: true)
        _ = try await engineB.sync()

        // Interrupt Drive download after first range chunk (simulating network change), then resume.
        fake.cutDownloadAt = DriveStore.downloadRange
        let target = storeB.blob(digest.sha)
        do {
            _ = try await engineB.fetch(.blob, hash: digest.sha, size: digest.size, target: target)
            XCTFail("Expected download interruption at range boundary")
        } catch {
            XCTAssertEqual((error as? URLError)?.code, .networkConnectionLost)
        }
        // Reopen engine so retry backoff does not delay the test and resume from saved partial file.
        let resumedB = try CloudEngine(store: storeB, drive: fake.store(), account: "account")
        _ = try await resumedB.sync()
        let finished = try await resumedB.fetch(.blob, hash: digest.sha, size: digest.size, target: target)
        XCTAssertEqual(try Data(contentsOf: finished), bytes)
        XCTAssertTrue(fake.ranges.contains { $0.hasPrefix("bytes=\(DriveStore.downloadRange)-") })

        // Same edit arriving over LAN after already arriving via Drive stays one item.
        try lanTransfer(from: storeA, to: storeB, peerID: "a")
        XCTAssertEqual(try storeB.shelf().items.values.filter { $0.id == noteID }.count, 1)
        XCTAssertEqual(try storeB.shelf().items.values.filter { $0.text == "edit during switch" }.count, 1)
    }

    func testDeleteAllFromDriveRemovesLocallyKnownObjectsEvenWhenListingLags() async throws {
        let root = try directory()
        let fake = try makeDrive(in: root)
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")),
                                 writer: String(repeating: "a", count: 64))
        try store.migrate()
        let col = try XCTUnwrap(try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Work"}"#.utf8))).ordered.first?.id)
        _ = try store.add([.text("freshly uploaded")], category: col)

        let engine = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        let uploaded = try await fake.store().list()
        XCTAssertFalse(uploaded.isEmpty)

        // Simulate Drive's files.list index lagging behind recently uploaded state files.
        fake.lagListing = true
        try await engine.deleteAllFromDrive()
        fake.lagListing = false
        let left = try await fake.store().list()
        XCTAssertFalse(left.contains(where: \.backup), "Expected lagged state files to be deleted")
    }

    func testDeleteAllFromDriveRemovesRemoteBackupAndKeepsLocalLibrary() async throws {
        let root = try directory()
        let fake = try makeDrive(in: root)
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")),
                                 writer: String(repeating: "a", count: 64))
        try store.migrate()
        let col = try XCTUnwrap(try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Work"}"#.utf8))).ordered.first?.id)
        let fileURL = root.appendingPathComponent("note.bin")
        try Data("payload".utf8).write(to: fileURL)
        _ = try store.add([.text("keep local"), .file(fileURL, name: "note.bin", mime: "application/octet-stream")], category: col)

        let engine = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await engine.sync()
        _ = try await engine.backupFiles(wifi: true)
        let backedUp = try await fake.store().list()
        XCTAssertFalse(backedUp.isEmpty)

        try await engine.deleteAllFromDrive()
        let left = try await fake.store().list()
        XCTAssertFalse(left.contains(where: \.backup))
        XCTAssertEqual(try store.shelf().items.count, 2)
        XCTAssertEqual(try store.shelf().categories.count, 1)

        // Signing in again later re-uploads cleanly from the kept local library.
        let again = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await again.sync()
        _ = try await again.backupFiles(wifi: true)
        let restored = LibraryStore(disk: try Disk(root: root.appendingPathComponent("other")),
                                    writer: String(repeating: "b", count: 64))
        try restored.migrate()
        let otherEngine = try CloudEngine(store: restored, drive: fake.store(), account: "account")
        _ = try await otherEngine.sync()
        XCTAssertEqual(try restored.shelf().items.count, 2)
    }

    func testPartialDeleteCanRetryAfterRestartWithoutTouchingTheFolderOrLocalLibrary() async throws {
        let root = try directory()
        let fake = try makeDrive(in: root)
        let store = LibraryStore(disk: try Disk(root: root.appendingPathComponent("phone")),
                                 writer: String(repeating: "a", count: 64))
        try store.migrate()
        let col = try XCTUnwrap(try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Work"}"#.utf8))).ordered.first?.id)
        _ = try store.add([.text("stay here")], category: col)
        let first = try CloudEngine(store: store, drive: fake.store(), account: "account")
        _ = try await first.sync()
        let refused = try await fake.store().list().first { $0.key?.hasPrefix(CloudStateKey.prefix) == true }
        fake.refusedDelete = try XCTUnwrap(refused?.id)
        do {
            try await first.deleteAllFromDrive()
            XCTFail("Expected deletion to fail")
        } catch {
            XCTAssertEqual(CloudDeletion.failure(error), "Backup deletion is unfinished. Retry deletion.")
        }
        fake.refusedDelete = nil
        let restarted = try CloudEngine(store: store, drive: fake.store(), account: "account")
        try await restarted.deleteAllFromDrive()
        let left = try await fake.store().list()
        XCTAssertEqual(left.compactMap(\.key), ["@folder"])
        XCTAssertEqual(try store.shelf().items.values.compactMap(\.text), ["stay here"])
        XCTAssertEqual(CloudDeletion.failure(URLError(.notConnectedToInternet)), "Offline. Reconnect and retry backup deletion.")
        XCTAssertEqual(CloudDeletion.failure(CloudError.signInAgain), "Sign in again to finish deleting the backup.")
    }

    func testDeletionRecoveryPersistsTheAccountAndOriginalFinalAction() throws {
        let key = "test-deletion-" + UUID().uuidString
        defer { try? CloudDeletion.clear(key: key) }
        let original = CloudDeletion(account: AccountMemory.digest("original-account"), signOut: true)
        do { try original.save(key: key) }
        catch CloudError.unavailable { throw XCTSkip("This simulator has no keychain") }
        var reopened = try XCTUnwrap(CloudDeletion.load(key: key))
        XCTAssertTrue(reopened.matches("original-account"))
        XCTAssertFalse(reopened.matches("different-account"))
        XCTAssertTrue(reopened.signOut)
        XCTAssertFalse(reopened.completed)
        reopened.completed = true
        try reopened.save(key: key)
        XCTAssertEqual(try CloudDeletion.load(key: key), reopened)
    }

    func testReplacingTheLibraryDiscardsAccountsLocalResumableUploads() throws {
        let root = try directory()
        let oldDrive = root.appendingPathComponent("drive-old")
        try FileManager.default.createDirectory(at: oldDrive, withIntermediateDirectories: true)
        try Data(#"{"id":"old-file","sha":"checksum","started":true}"#.utf8).write(to: oldDrive.appendingPathComponent("upload-partial"))
        let libraryFile = root.appendingPathComponent("library.sqlite")
        try Data().write(to: libraryFile)
        var removed: [String] = []
        let sessions = DriveStore.SessionStorage(read: { _ in nil }, save: { _, _ in }, remove: { removed.append($0) })
        try DriveStore.discardLocalBackup(in: root, sessions: sessions)
        XCTAssertEqual(removed, ["old-file"])
        XCTAssertFalse(FileManager.default.fileExists(atPath: oldDrive.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: libraryFile.path))
    }

    func testAnAndroidCopyGetsAPlatformSpecificRestoreError() throws {
        let root = try directory()
        let file = root.appendingPathComponent("phone-copy.zip")
        let zip = try ZipWriter(file)
        try zip.add("manifest.json", data: Data(#"{"format":"slipstream-copy","v":1,"app":"android"}"#.utf8))
        try zip.finish()
        XCTAssertThrowsError(try CopyArchive.manifest(file)) { error in
            XCTAssertEqual(error as? CopyArchive.Failure, .differentDevice)
        }
    }

    func testMixedTopologyTwoOnLanOneRemoteAllSignedInAndOneUnsigned() async throws {
        // Case 15: A & B on same LAN, C remote (Drive only); tested with all 3 signed in and B unsigned.
        for bSignedIn in [true, false] {
            let root = try directory()
            let fake = try makeDrive(in: root)
            let storeA = LibraryStore(disk: try Disk(root: root.appendingPathComponent("a")),
                                      writer: String(repeating: "a", count: 64))
            let storeB = LibraryStore(disk: try Disk(root: root.appendingPathComponent("b")),
                                      writer: String(repeating: "b", count: 64))
            let storeC = LibraryStore(disk: try Disk(root: root.appendingPathComponent("c")),
                                      writer: String(repeating: "c", count: 64))
            try storeA.migrate(); try storeB.migrate(); try storeC.migrate()

            let t0 = Date().addingTimeInterval(-3600)
            let col = try XCTUnwrap(try storeA.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Mixed"}"#.utf8)), now: t0).ordered.first?.id)
            _ = try storeA.add([.text("from A")], category: col, now: t0)
            try lanMesh([("a", storeA), ("b", storeB)])

            let engineA = try CloudEngine(store: storeA, drive: fake.store(), account: "account")
            let engineB = bSignedIn ? try CloudEngine(store: storeB, drive: fake.store(), account: "account") : nil
            let engineC = try CloudEngine(store: storeC, drive: fake.store(), account: "account")
            _ = try await engineA.sync(now: t0)
            if let engineB { _ = try await engineB.sync(now: t0) }
            _ = try await engineC.sync(now: t0)

            _ = try storeB.add([.text("from B")], category: col, now: t0.addingTimeInterval(5))
            let bFileBytes = Data(repeating: 11, count: 2048)
            let bFileURL = root.appendingPathComponent("b.bin")
            try bFileBytes.write(to: bFileURL)
            let bHash = try fileDigest(bFileURL).sha
            _ = try storeB.add([.file(bFileURL, name: "b.bin", mime: "application/octet-stream")], category: col, now: t0.addingTimeInterval(6))
            _ = try storeC.add([.text("from C")], category: col, now: t0.addingTimeInterval(7))

            try lanMesh([("a", storeA), ("b", storeB)])
            try cacheFile(bFileBytes, hash: bHash, in: storeA)
            if let engineB {
                _ = try await engineB.sync(now: t0.addingTimeInterval(10))
                _ = try await engineB.backupFiles(wifi: true)
            }
            _ = try await engineC.sync(now: t0.addingTimeInterval(10))
            _ = try await engineA.sync(now: t0.addingTimeInterval(15))
            if !bSignedIn {
                _ = try await engineA.sync(now: t0.addingTimeInterval(350))
            }
            _ = try await engineA.backupFiles(wifi: true)
            _ = try await engineC.sync(now: t0.addingTimeInterval(360))
            _ = try await engineA.sync(now: t0.addingTimeInterval(365))
            if let engineB { _ = try await engineB.sync(now: t0.addingTimeInterval(370)) }
            try lanMesh([("a", storeA), ("b", storeB)])

            let expected = ["from A", "from B", "from C"]
            XCTAssertEqual(try backedUpSummary(storeA).1, expected)
            XCTAssertEqual(try backedUpSummary(storeB).1, expected)
            XCTAssertEqual(try backedUpSummary(storeC).1, expected)
            XCTAssertEqual(fake.blobKeys().filter { $0 == CloudWire.blob + bHash }.count, 1)
        }
    }

    func testRandomizedMultiOrderLifecycleConverges() async throws {
        // Randomized multi-order run mixing Wi-Fi-first, Google-first, mixed starting orders,
        // sign in, sign out, network switches, offline edits/deletes/moves/stars/files.
        struct PRNG {
            var state: UInt64
            mutating func next() -> UInt64 {
                state = state &+ 0x9e3779b97f4a7c15
                var z = state
                z = (z ^ (z >> 30)) &* 0xbf58476d1ce4e5b9
                z = (z ^ (z >> 27)) &* 0x94d049bb133111eb
                return z ^ (z >> 31)
            }
            mutating func int(_ upper: Int) -> Int { Int(next() % UInt64(upper)) }
        }

        for seed in 1...6 {
            var rng = PRNG(state: UInt64(seed) &* 91_771)
            let root = try directory()
            let fake = try makeDrive(in: root)
            let writers = ["1", "2", "3"].map { String(repeating: $0, count: 64) }
            let stores = try (0..<3).map { i -> LibraryStore in
                let s = LibraryStore(disk: try Disk(root: root.appendingPathComponent("p\(i)")), writer: writers[i])
                try s.migrate()
                return s
            }
            var signedIn: [Bool] = switch seed % 3 {
            case 0: [false, false, false]
            case 1: [true, true, true]
            default: [true, false, false]
            }
            var net = (0..<3).map { _ in seed % 3 == 0 ? 0 : rng.int(3) }
            var engines: [CloudEngine?] = try (0..<3).map { i in
                signedIn[i] ? try CloudEngine(store: stores[i], drive: fake.store(), account: "account") : nil
            }

            var clock = Date().addingTimeInterval(-6 * 3600)
            let privName = "PrivSeed\(seed)"
            let privSecret = "private-secret-\(seed)"
            let sPriv = try stores[0].edit(Mutation(path: "shelf/categories",
                                                    body: try JSONSerialization.data(withJSONObject: ["name": privName, "shared": false])), now: clock)
            let privID = try XCTUnwrap(sPriv.ordered.first { $0.name == privName }?.id)
            _ = try stores[0].add([.text(privSecret)], category: privID, now: clock)

            for step in 0..<50 {
                clock = clock.addingTimeInterval(Double(1 + rng.int(20)))
                let i = rng.int(3)
                let store = stores[i]
                let shelf = try store.shelf()
                let sharedCols = shelf.ordered.filter(\.isShared)
                let sharedColIDs = Set(sharedCols.map(\.id))
                let sharedItems = shelf.items.values.filter { clip in
                    clip.effectiveCategories.contains { sharedColIDs.contains($0) }
                }.sorted { $0.id < $1.id }

                switch rng.int(12) {
                case 0:
                    _ = try store.edit(Mutation(path: "shelf/categories",
                                                body: try JSONSerialization.data(withJSONObject: ["name": "Col \(rng.int(4))"])), now: clock)
                case 1, 2:
                    if let col = sharedCols.isEmpty ? nil : sharedCols[rng.int(sharedCols.count)] {
                        _ = try store.add([.text("val \(rng.int(8))")], category: col.id, now: clock)
                    }
                case 3:
                    if let item = sharedItems.isEmpty ? nil : sharedItems[rng.int(sharedItems.count)] {
                        _ = try store.edit(Mutation(path: "shelf/items/\(item.id)/update",
                                                    body: try JSONSerialization.data(withJSONObject: ["title": "t-\(step)"])), now: clock)
                    }
                case 4:
                    if let item = sharedItems.isEmpty ? nil : sharedItems[rng.int(sharedItems.count)] {
                        _ = try store.edit(Mutation(path: "shelf/items/\(item.id)/update",
                                                    body: try JSONSerialization.data(withJSONObject: ["favorite": !item.favorite])), now: clock)
                    }
                case 5:
                    if let item = sharedItems.isEmpty ? nil : sharedItems[rng.int(sharedItems.count)],
                       let col = sharedCols.isEmpty ? nil : sharedCols[rng.int(sharedCols.count)] {
                        _ = try store.edit(Mutation(path: "shelf/items/\(item.id)/update",
                                                    body: try JSONSerialization.data(withJSONObject: ["category": col.id])), now: clock)
                    }
                case 6:
                    if let item = sharedItems.isEmpty ? nil : sharedItems[rng.int(sharedItems.count)] {
                        _ = try store.edit(Mutation(path: "shelf/items/\(item.id)/delete", body: nil), now: clock)
                    }
                case 7:
                    if sharedCols.count > 1 {
                        let col = sharedCols[rng.int(sharedCols.count)]
                        _ = try store.edit(Mutation(path: "shelf/categories/\(col.id)/delete", body: nil), now: clock)
                    }
                case 8:
                    signedIn[i].toggle()
                    engines[i] = signedIn[i] ? try CloudEngine(store: store, drive: fake.store(), account: "account") : nil
                case 9:
                    net[i] = rng.int(3)
                case 10:
                    let peers = (0..<3).filter { $0 != i && net[$0] == net[i] && net[i] != 2 }
                    if !peers.isEmpty {
                        let j = peers[rng.int(peers.count)]
                        try lanTransfer(from: stores[i], to: stores[j], peerID: "p\(i)")
                        try lanTransfer(from: stores[j], to: stores[i], peerID: "p\(j)")
                    }
                default:
                    if let col = sharedCols.isEmpty ? nil : sharedCols[rng.int(sharedCols.count)] {
                        let fileURL = root.appendingPathComponent("f-\(step).bin")
                        try Data(repeating: UInt8(step & 0xff), count: 1024 + rng.int(512)).write(to: fileURL)
                        _ = try store.add([.file(fileURL, name: "f-\(step).bin", mime: "application/octet-stream")],
                                          category: col.id, now: clock)
                    }
                }
                if let engine = engines[i], net[i] != 2, rng.int(2) == 0 {
                    _ = try await engine.sync(now: clock)
                    _ = try await engine.backupFiles(wifi: true)
                }
            }

            // Settle: bring all 3 devices online on the same network and signed in.
            for i in 0..<3 {
                engines[i] = try CloudEngine(store: stores[i], drive: fake.store(), account: "account")
            }
            try lanMesh([("p0", stores[0]), ("p1", stores[1]), ("p2", stores[2])])
            for _ in 0..<3 {
                clock = clock.addingTimeInterval(400)
                for i in 0..<3 {
                    if let engine = engines[i] {
                        _ = try await engine.sync(now: clock)
                        _ = try await engine.backupFiles(wifi: true)
                    }
                }
                try lanMesh([("p0", stores[0]), ("p1", stores[1]), ("p2", stores[2])])
            }

            let s0 = try backedUpSummary(stores[0])
            let s1 = try backedUpSummary(stores[1])
            let s2 = try backedUpSummary(stores[2])
            XCTAssertEqual(s0.0, s1.0)
            XCTAssertEqual(s0.0, s2.0)
            XCTAssertEqual(s0.1, s1.1)
            XCTAssertEqual(s0.1, s2.1)

            let dump = try fake.allStateRecords().map {
                String(decoding: try JSONEncoder().encode($0), as: UTF8.self)
            }.joined(separator: "\n")
            XCTAssertFalse(dump.contains(privName))
            XCTAssertFalse(dump.contains(privSecret))
            let blobs = fake.blobKeys()
            XCTAssertEqual(blobs.count, Set(blobs).count)
        }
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
    var resumableChunkStatus: Int?
    var cutDownloadAt: Int64?
    var mediaError: String?
    var mediaStatuses: [Int] = []
    var mediaFailures = 0
    var filesError: (status: Int, reason: String?)?
    var refusedDelete: String?
    var aboutError: (status: Int, reason: String?, remaining: Int)?
    var aboutRequests = 0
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
    private var storedAccounts: [DriveStore.Account] = []
    var savedAccounts: [DriveStore.Account] { sessionLock.withLock { storedAccounts } }

    init(root: URL) throws {
        self.root = root
        try seed("@folder", Data(), mime: "application/vnd.google-apps.folder")
        try seed("@readme", Data())
    }

    func store(signedIn: Bool = true, retryScale: Double = 1) -> DriveStore {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [FakeDriveProtocol.self]
        FakeDriveProtocol.register(self)
        let storage = DriveStore.SessionStorage(
            read: { [self] id in sessionLock.withLock { sessions[id] } },
            save: { [self] id, url in sessionLock.withLock { sessions[id] = url } },
            remove: { [self] id in sessionLock.withLock { sessions[id] = nil } }
        )
        return DriveStore(client: "test-client", account: signedIn ? .init(id: "account", email: "test@example.invalid", refresh: "test-refresh") : nil,
                          configuration: config, uploadSessions: storage,
                          saveCredentials: { [self] account in sessionLock.withLock { storedAccounts.append(account) } },
                          retryScale: retryScale)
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
        let metadata: [String: Any] = ["id": id, "appProperties": ["s": "slipstream-v1", "k": key], "mimeType": mime, "ownedByMe": true,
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

    func allStateRecords() throws -> [CloudRecord] {
        var result: [CloudRecord] = []
        for entry in entries.values {
            guard let key = (entry.metadata["appProperties"] as? [String: String])?["k"],
                  let parsed = CloudStateKey(key) else { continue }
            try CloudWire.read(entry.path, key: parsed) { result.append($0) }
        }
        return result
    }

    func blobKeys() -> [String] {
        entries.values.compactMap { entry in
            let key = (entry.metadata["appProperties"] as? [String: String])?["k"] ?? ""
            return key.hasPrefix(CloudWire.blob) ? key : nil
        }
    }

    func clearAllEntries() {
        let ids = Array(entries.keys)
        for id in ids {
            let key = (entries[id]?.metadata["appProperties"] as? [String: String])?["k"] ?? ""
            if key == "@folder" || key == "@readme" { continue }
            entries[id] = nil
            events.append(["fileId": id, "removed": true])
        }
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
        entry.metadata["ownedByMe"] = true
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
            aboutRequests += 1
            if var failure = aboutError, failure.remaining > 0 {
                failure.remaining -= 1
                aboutError = failure
                if let reason = failure.reason {
                    return try json(["error": ["errors": [["reason": reason]]]], status: failure.status)
                }
                return try json([:], status: failure.status)
            }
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
            if let failure = filesError {
                if let reason = failure.reason {
                    return try json(["error": ["errors": [["reason": reason]]]], status: failure.status)
                }
                return try json([:], status: failure.status)
            }
            let filter = query["q"] ?? ""
            if filter.contains(CloudWire.blob) { blobSearches += 1 }
            let objects = entries.values.filter { entry in
                let key = (entry.metadata["appProperties"] as? [String: String])?["k"] ?? ""
                if lagListing && key.hasPrefix(CloudStateKey.prefix) { return false }
                return !filter.contains("key='k'") || filter.contains("value='\(key)'")
            }
            return try json(["files": objects.map(\.metadata)])
        }
        if path == "/drive/v3/files", method == "POST" {
            var metadata = try XCTUnwrap(JSONSerialization.jsonObject(with: body(request)) as? [String: Any])
            let id = try XCTUnwrap(metadata["id"] as? String)
            if entries[id] != nil { return try json([:], status: 409) }
            metadata["modifiedTime"] = "2026-12-21T00:00:00Z"
            metadata["ownedByMe"] = true
            entries[id] = Entry(metadata: metadata, path: root.appendingPathComponent(id))
            events.append(["fileId": id, "file": metadata])
            return try json(metadata)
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
                if let status = resumableChunkStatus { return try json([:], status: status) }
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
            if id == refusedDelete { return try json([:], status: 400) }
            entries[id] = nil
            events.append(["fileId": id, "removed": true])
            return (204, [:], Data())
        }
        if query["alt"] != "media" { return try json(entry.metadata) }
        if !mediaStatuses.isEmpty {
            let status = mediaStatuses.removeFirst()
            return try json([:], status: status)
        }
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
