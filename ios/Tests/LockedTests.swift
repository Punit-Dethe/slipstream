import CryptoKit
import UIKit
import XCTest
@testable import Slipstream

/// LOCKED_COLLECTIONS.md: the shared cases of all apps, and what a phone does with locks and keys.
final class LockedTests: XCTestCase {
    private let all = LibraryState.allUID
    private let marker = "marker-qzx-token"

    /// Keys in memory, so that every device in a test has its own.
    private final class Keys: VaultKeys {
        var holdsPrivateKeys = true
        var fails = false
        var values: [String: VaultKey] = [:]
        private let secret = SymmetricKey(size: .bits256)

        func read(_ id: String) throws -> VaultKey? { values[id] }
        func save(_ key: VaultKey) throws {
            guard holdsPrivateKeys, !fails else { throw LockedError.storage }
            values[key.id] = key
        }
        func forgetAll() throws { values = [:] }
        func copySecret() throws -> SymmetricKey { secret }
    }

    private final class Phone {
        let store: LibraryStore
        let keys: Keys
        let root: URL
        let name: String
        private var sent: [String: Int64] = [:]

        init(_ name: String, in root: URL) throws {
            self.name = name
            self.root = root.appendingPathComponent(name)
            keys = Keys()
            store = LibraryStore(disk: try Disk(root: self.root), writer: String(repeating: name, count: 64), keys: keys)
            try store.migrate()
        }

        func sentRevision(_ other: String) -> Int64 { sent[other] ?? 0 }
        func didSend(_ other: String, _ revision: Int64) { sent[other] = revision }
    }

    // MARK: - Shared cases

    private struct Fixture: Decodable {
        struct Box: Decodable { let plain, purpose, sealed: String; let recipient_seed: UInt8 }
        struct File: Decodable {
            struct Case: Decodable { let size: Int; let sealed_size: Int64; let sha256: String; let sealed: String? }
            let key: String
            let piece: Int
            let cases: [Case]
        }
        struct Item: Decodable { let envelope: Envelope; let sealed: String }
        struct Secret: Decodable { let envelope: Envelope; let content: LibraryContent }
        struct Vault: Decodable { let seed: UInt8; let id: String; let `public`: String; let record: LibraryCollection }
        let box: Box
        let file: File
        let item: Item
        let secret: Secret
        let vault: Vault
    }

    private func fixture() throws -> Fixture {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "locked_collections", withExtension: "json"))
        return try JSONDecoder().decode(Fixture.self, from: Data(contentsOf: url))
    }

    private func key(_ seed: UInt8) throws -> VaultKey { try XCTUnwrap(VaultKey(raw: Data(repeating: seed, count: 32))) }
    private func bytes(_ text: String) throws -> Data { try XCTUnwrap(Data(base64Encoded: text)) }

    func testBoxesMatchTheOtherApps() throws {
        let cases = try fixture()
        let recipient = try key(cases.box.recipient_seed)
        let plain = try bytes(cases.box.plain), sealed = try bytes(cases.box.sealed)
        XCTAssertEqual(try VaultBox.open(sealed, with: recipient, purpose: cases.box.purpose), plain)
        XCTAssertEqual(try VaultBox.seal(plain, for: recipient.publicKey, purpose: cases.box.purpose, once: key(10).privateKey), sealed)
        XCTAssertThrowsError(try VaultBox.open(sealed, with: recipient, purpose: "other"))
        XCTAssertThrowsError(try VaultBox.open(sealed, with: key(8), purpose: cases.box.purpose))
        for at in [0, 5, 70, sealed.count - 1] {
            var damaged = sealed
            damaged[at] ^= 1
            XCTAssertThrowsError(try VaultBox.open(damaged, with: recipient, purpose: cases.box.purpose))
        }
        XCTAssertThrowsError(try VaultBox.open(sealed.prefix(40), with: recipient, purpose: cases.box.purpose))
    }

    func testKeysMatchTheOtherApps() throws {
        let cases = try fixture().vault
        let vault = try key(cases.seed)
        XCTAssertEqual(vault.id, cases.id)
        XCTAssertEqual(vault.publicKey, try bytes(cases.public))
        let (name, field) = try XCTUnwrap(cases.record.vault?.first)
        XCTAssertEqual(name, "key:" + cases.id)
        XCTAssertEqual(VaultKey.received(name, field.v)?.raw, vault.raw)
        XCTAssertNil(VaultKey.received("key:" + String(repeating: "0", count: 16), field.v))
        XCTAssertNil(VaultKey.received(name, "AAAA"))
        // It reads and writes the same record.
        let written = try JSONDecoder().decode(LibraryCollection.self, from: JSONEncoder().encode(cases.record))
        XCTAssertEqual(written, cases.record)
        // No key in anything that is printed.
        for text in [String(describing: vault), String(reflecting: vault)] {
            XCTAssertFalse(text.contains(vault.raw.base64EncodedString()))
        }
    }

    func testItemsMatchTheOtherApps() throws {
        let cases = try fixture()
        let vault = try key(cases.vault.seed)
        let sealed = try bytes(cases.item.sealed)
        XCTAssertEqual(try Envelope.open(sealed, with: vault), cases.item.envelope)
        XCTAssertEqual(Envelope.vault(of: sealed), vault.id)
        let again = try cases.item.envelope.sealed(for: vault.publicKey)
        XCTAssertEqual(try Envelope.open(again, with: vault), cases.item.envelope)

        let content = cases.secret.content
        XCTAssertTrue(content.isLocked)
        XCTAssertFalse(content.isHidden)
        XCTAssertEqual(content.secret, "protected_file")
        let envelope = try Envelope.open(XCTUnwrap(content.sealed), with: vault)
        XCTAssertEqual(envelope, cases.secret.envelope)
        // Its file is the one byte case.
        let folder = try directory()
        let file = folder.appendingPathComponent("file"), target = folder.appendingPathComponent("plain")
        try bytes(XCTUnwrap(cases.file.cases[1].sealed)).write(to: file)
        try envelope.fileKey().decrypt(file, to: target)
        XCTAssertEqual(try Data(contentsOf: target), Data([0]))
        XCTAssertEqual(try JSONDecoder().decode(LibraryContent.self, from: JSONEncoder().encode(content)), content)
    }

    func testFilesMatchTheOtherApps() throws {
        let cases = try fixture().file
        XCTAssertEqual(cases.piece, FileKey.piece)
        let key = try XCTUnwrap(FileKey(bytes(cases.key)))
        let folder = try directory()
        for test in cases.cases {
            let plain = Data((0..<test.size).map { UInt8(truncatingIfNeeded: $0 * 7 + $0 / 256) })
            let source = folder.appendingPathComponent("plain-\(test.size)")
            let sealed = folder.appendingPathComponent("sealed-\(test.size)")
            let opened = folder.appendingPathComponent("opened-\(test.size)")
            try plain.write(to: source)
            let written = try key.encrypt(source, to: sealed)
            XCTAssertEqual(written, FileKey.Written(plain: Int64(test.size), size: test.sealed_size, sha: test.sha256))
            if let expected = test.sealed { XCTAssertEqual(try Data(contentsOf: sealed), try bytes(expected)) }
            try key.decrypt(sealed, to: opened)
            XCTAssertEqual(try Data(contentsOf: opened), plain)
            let file = try FileKey.EncryptedFile(sealed, key: key)
            XCTAssertEqual(file.size, Int64(test.size))
            XCTAssertEqual(try file.piece(file.pieces - 1), plain.suffix(test.size - Int(file.pieces - 1) * cases.piece))
        }
        // A missing end, a changed byte and swapped pieces are noticed.
        let whole = try Data(contentsOf: folder.appendingPathComponent("sealed-786432"))
        let piece = cases.piece + 16
        var changed = whole
        changed[piece + 3] ^= 1
        let swapped = whole[piece..<2 * piece] + whole[0..<piece] + whole[(2 * piece)...]
        for (index, damaged) in [whole.prefix(2 * piece), whole.dropLast(), changed, Data(swapped), Data()].enumerated() {
            let file = folder.appendingPathComponent("damaged-\(index)")
            try Data(damaged).write(to: file)
            XCTAssertThrowsError(try key.decrypt(file) { _ in }, "\(index)")
        }
    }

    func testSealedRecordsPassTheCloudCheckAndOldFieldsStayTheSame() throws {
        let cases = try fixture()
        XCTAssertNoThrow(try CloudRecord.collection(cases.vault.record).validate())
        let stamp = LibraryClock.at(5, 0, String(repeating: "c", count: 16))
        func item(_ content: LibraryContent) -> CloudRecord {
            .item(Slipstream.LibraryItem(uid: newID(), content: Field(v: content, t: stamp), membership: [all: Field(v: true, t: stamp)]))
        }
        XCTAssertNoThrow(try item(cases.secret.content).validate())
        var bad = cases.secret.content
        bad.formats = nil
        XCTAssertThrowsError(try item(bad).validate())
        bad = cases.secret.content
        bad.text = "readable"
        XCTAssertThrowsError(try item(bad).validate())
        XCTAssertThrowsError(try item(LibraryContent(kind: "text", text: "x", secret: "password")).validate())
        // The key is not part of what is compared or kept about the record.
        var blank = cases.vault.record
        blank.vault = blank.vault?.mapValues { Field(v: "", t: $0.t) }
        XCTAssertEqual(try CloudRecord.collection(blank).fingerprint(), try CloudRecord.collection(cases.vault.record).fingerprint())
    }

    // MARK: - Two devices

    private func directory() throws -> URL {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: root) }
        return root
    }

    private func pair() throws -> (Phone, Phone) {
        let root = try directory()
        return (try Phone("a", in: root), try Phone("b", in: root))
    }

    @discardableResult
    private func edit(_ phone: Phone, _ path: String, _ body: [String: Any]? = nil) throws -> Shelf {
        try phone.store.edit(Mutation(path: path, body: body.map { try JSONSerialization.data(withJSONObject: $0) }))
    }

    private func collection(_ phone: Phone, _ name: String) throws -> String {
        if let known = try phone.store.shelf().ordered.first(where: { $0.name == name }) { return known.id }
        return try XCTUnwrap(edit(phone, "shelf/categories", ["name": name]).ordered.first { $0.name == name }?.id)
    }

    private func add(_ phone: Phone, _ text: String, to place: String) throws -> String {
        try XCTUnwrap(phone.store.add([.text(text)], category: place).items.values.first { $0.text == text }?.id)
    }

    /// Sends what is new since the last time, like the sync over the local network.
    private func send(_ from: Phone, to target: Phone) throws {
        let revision = try from.store.revision()
        var rest = try from.store.outgoing(after: from.sentRevision(target.name))
        while !rest.isEmpty {
            let (collections, items) = try from.store.nextPage(&rest)
            let page = LibraryPage(cursor: UUID().uuidString, full: false, more: false, collections: collections, items: items)
            let wire = try JSONDecoder().decode(LibraryPage.self, from: JSONEncoder().encode(page))
            _ = try target.store.apply(wire, from: from.name, since: try target.store.progress(from.name).pull)
        }
        from.didSend(target.name, revision)
    }

    private func files(_ from: Phone, to target: Phone) throws {
        let wanted = try wire(target).items.compactMap { $0.content?.v.hash }
        for hash in Set(wanted) where target.store.localFile(hash) == nil {
            guard let file = from.store.localFile(hash) else { continue }
            let place = target.store.blob(hash)
            try FileManager.default.createDirectory(at: place.deletingLastPathComponent(), withIntermediateDirectories: true)
            try FileManager.default.copyItem(at: file, to: place)
        }
    }

    private func both(_ a: Phone, _ b: Phone) throws {
        for _ in 0..<2 {
            try send(a, to: b)
            try send(b, to: a)
        }
        try files(a, to: b)
        try files(b, to: a)
    }

    private func wire(_ phone: Phone) throws -> (collections: [LibraryCollection], items: [Slipstream.LibraryItem]) {
        var rest = try phone.store.outgoing(after: 0)
        let page = try phone.store.nextPage(&rest, limit: .max, maxBytes: .max / 2)
        return (page.0, page.1)
    }

    private func wireText(_ phone: Phone) throws -> String {
        let rows = try wire(phone)
        return String(decoding: try JSONEncoder().encode(rows.items) + JSONEncoder().encode(rows.collections), as: UTF8.self)
    }

    private func shown(_ phone: Phone) throws -> [String] { try phone.store.shelf().items.values.map { $0.text ?? $0.label }.sorted() }
    private func inside(_ phone: Phone) throws -> [String] { try phone.store.openLocked().items.values.map { $0.text ?? $0.label }.sorted() }

    /// Files on this phone that hold readable text.
    private func onDisk(_ phone: Phone, _ needle: String) throws -> [String] {
        let walk = try XCTUnwrap(FileManager.default.enumerator(at: phone.root, includingPropertiesForKeys: [.isRegularFileKey]))
        return try walk.compactMap { $0 as? URL }.filter { url in
            guard try url.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile == true else { return false }
            return try Data(contentsOf: url).range(of: Data(needle.utf8)) != nil
        }.map(\.lastPathComponent)
    }

    private func lock(_ phone: Phone, _ collection: String, file: StaticString = #filePath, line: UInt = #line) throws {
        try phone.store.setLocked(collection, true)
        XCTAssertEqual(try phone.store.settle(category: collection), [], file: file, line: line)
    }

    private func finish(_ phone: Phone) throws {
        var seen: [String: Date] = [:]
        try phone.store.settleStragglers(&seen, wait: 0)
    }

    func testLockingHidesAndEncryptsOnEveryDeviceAndComesBack() throws {
        let (a, b) = try pair()
        let keys = try collection(a, "Keys"), work = try collection(a, "Work")
        let secret = try add(a, marker, to: keys)
        try edit(a, "shelf/items/\(secret)/update", ["add_category": work])
        try edit(a, "shelf/items/\(secret)/update", ["favorite": true, "title": "titleqzx"])
        _ = try add(a, "open note", to: work)
        try both(a, b)
        XCTAssertEqual(try shown(b), [marker, "open note"])

        try lock(a, keys)
        try both(a, b)
        try finish(b)
        for phone in [a, b] {
            let shelf = try phone.store.shelf()
            XCTAssertEqual(try shown(phone), ["open note"])
            XCTAssertEqual(shelf.categories[keys]?.isLocked, true)
            XCTAssertEqual(shelf.counts().favorites, 0)
            XCTAssertNil(shelf.counts().byCategory[keys])
            XCTAssertEqual(try inside(phone), [marker])
            let opened = try XCTUnwrap(phone.store.openLocked().items[secret])
            XCTAssertEqual(opened.custom_title, "titleqzx")
            XCTAssertTrue(opened.favorite)
            XCTAssertEqual(opened.effectiveCategories, [keys])
            for text in [marker, "titleqzx"] {
                XCTAssertFalse(try wireText(phone).contains(text))
                XCTAssertEqual(try onDisk(phone, text), [])
            }
        }

        // The other device removes the lock: everything is back where it was, everywhere.
        try b.store.setLocked(keys, false)
        XCTAssertEqual(try b.store.settle(category: keys), [])
        try both(a, b)
        XCTAssertEqual(try shown(a), [marker, "open note"])
        let back = try XCTUnwrap(a.store.shelf().items[secret])
        XCTAssertEqual(back.custom_title, "titleqzx")
        XCTAssertTrue(back.favorite)
        XCTAssertEqual(back.inAll, true)
        XCTAssertEqual(Set(back.effectiveCategories), [keys, work])
    }

    func testFilesAndLongTextsTravelEncrypted() throws {
        let (a, b) = try pair()
        let keys = try collection(a, "Keys")
        let folder = try directory()
        let source = folder.appendingPathComponent("scan.bin")
        let data = Data((0..<700_000).map { UInt8(truncatingIfNeeded: $0 * 31) }) + Data(marker.utf8)
        try data.write(to: source)
        _ = try a.store.add([.file(source, name: "scan.bin", mime: "application/octet-stream")], category: keys)
        let long = String(repeating: marker + " ", count: 60_000)
        _ = try a.store.add([.text(long)], category: keys)
        try lock(a, keys)
        // Added while locked: straight into the box.
        let before = Set(try a.store.openLocked().items.keys)
        XCTAssertEqual(before.count, 2)
        _ = try a.store.add([.file(source, name: "again.bin", mime: "application/octet-stream")], category: keys)
        try both(a, b)
        for phone in [a, b] {
            XCTAssertEqual(try phone.store.shelf().items.count, 0)
            XCTAssertEqual(try onDisk(phone, marker), [])
            let opened = try phone.store.openLocked()
            XCTAssertEqual(opened.items.count, 3)
            XCTAssertTrue(opened.items.values.contains { $0.text == long })
            let target = phone.root.appendingPathComponent("opened")
            for name in ["scan.bin", "again.bin"] {
                let clip = try XCTUnwrap(opened.items.values.first { $0.name == name })
                XCTAssertEqual(clip.size, Int64(data.count))
                XCTAssertNotNil(try phone.store.sealedFile(clip.id))
                let copy = try phone.store.readableCopy(clip.id, in: target)
                XCTAssertEqual(copy.lastPathComponent, name)
                XCTAssertEqual(try Data(contentsOf: copy), data)
            }
            try FileManager.default.removeItem(at: target)
        }
    }

    func testAKeyThatArrivesLateOpensWhatIsAlreadyHere() throws {
        let (a, b) = try pair()
        let keys = try collection(a, "Keys")
        _ = try add(a, marker, to: keys)
        try lock(a, keys)
        let rows = try wire(a)
        func deliver(_ collections: [LibraryCollection], _ items: [Slipstream.LibraryItem]) throws {
            _ = try b.store.apply(LibraryPage(cursor: UUID().uuidString, full: false, more: false, collections: collections, items: items),
                                  from: "a", since: try b.store.progress("a").pull)
        }
        try deliver(rows.collections.filter { $0.uid != LibraryState.vaultUID }, rows.items)
        XCTAssertFalse(try b.store.hasKey())
        XCTAssertThrowsError(try b.store.openLocked())
        XCTAssertEqual(try shown(b), [])
        XCTAssertThrowsError(try b.store.add([.text("too early")], category: keys)) { XCTAssertEqual($0 as? LockedError, .noKey) }

        // A field whose key is not the one it says is dropped.
        let stamp = LibraryClock.at(9, 0, String(repeating: "c", count: 16))
        let wrong = Field(v: VaultKey().raw.base64EncodedString(), t: stamp)
        try deliver([LibraryCollection(uid: LibraryState.vaultUID, vault: ["key:" + String(repeating: "1", count: 16): wrong])], [])
        XCTAssertFalse(try b.store.hasKey())

        // One that can't be kept is forgotten and asked for again.
        let vault = rows.collections.filter { $0.uid == LibraryState.vaultUID }
        XCTAssertEqual(vault.count, 1)
        b.keys.fails = true
        try deliver(vault, [])
        XCTAssertFalse(try b.store.hasKey())
        XCTAssertNotNil(try b.store.progress("a").pull)
        b.keys.fails = false
        try b.store.askAgainForKeys("a")
        XCTAssertNil(try b.store.progress("a").pull)

        try deliver(vault, [])
        XCTAssertEqual(try inside(b), [marker])
        // The same key again changes nothing.
        let revision = try b.store.revision()
        try deliver(vault, [])
        XCTAssertEqual(try b.store.revision(), revision)
        // The key itself is in no file of the library.
        let raw = try XCTUnwrap(b.keys.values.values.first).raw.base64EncodedString()
        XCTAssertEqual(try onDisk(b, raw), [])
        XCTAssertEqual(try onDisk(a, raw), [])
    }

    func testAddedElsewhereMeanwhileIsHiddenAtOnceAndEncryptedAfterAMinute() throws {
        let (a, b) = try pair()
        let keys = try collection(a, "Keys")
        try both(a, b)
        // The other device does not know about the lock yet.
        try lock(a, keys)
        _ = try add(b, marker, to: keys)
        try send(b, to: a)
        try both(a, b)
        XCTAssertEqual(try shown(a), [])
        XCTAssertEqual(try shown(b), [])
        XCTAssertEqual(try inside(a), [marker])

        var seen: [String: Date] = [:]
        let start = Date()
        XCTAssertEqual(try a.store.settleStragglers(&seen, now: start).waiting, 1)
        XCTAssertEqual(try a.store.settleStragglers(&seen, now: start.addingTimeInterval(59)).waiting, 1)
        XCTAssertFalse(try wireText(a).contains(marker))
        XCTAssertEqual(try a.store.settleStragglers(&seen, now: start.addingTimeInterval(61)).waiting, 0)
        try both(a, b)
        try finish(b)
        for phone in [a, b] {
            XCTAssertEqual(try inside(phone), [marker])
            XCTAssertEqual(try onDisk(phone, marker), [])
        }
    }

    func testDeletingAndMovingOut() throws {
        let (a, b) = try pair()
        let keys = try collection(a, "Keys"), work = try collection(a, "Work")
        let first = try add(a, marker, to: keys), second = try add(a, "second", to: keys)
        let third = try add(a, "third", to: keys)
        try lock(a, keys)
        try both(a, b)
        try b.store.takeOut(second, to: work)
        try edit(b, "shelf/items/\(third)/delete", ["place": keys])
        try both(a, b)
        XCTAssertEqual(try shown(a), ["second"])
        XCTAssertEqual(try a.store.shelf().items[second]?.effectiveCategories, [work])
        XCTAssertEqual(try inside(a), [marker])
        try a.store.renameLocked(first, to: "new title")
        try both(a, b)
        XCTAssertEqual(try b.store.openLocked().items[first]?.custom_title, "new title")
        XCTAssertFalse(try wireText(a).contains("new title"))

        // Moving in hides at once, and the collection takes everything in it along.
        try edit(a, "shelf/items/\(second)/update", ["add_category": keys])
        XCTAssertEqual(try shown(a), [])
        XCTAssertEqual(try inside(a).sorted(), [marker, "second"].sorted())
        try edit(a, "shelf/categories/\(keys)/delete")
        try both(a, b)
        for phone in [a, b] {
            XCTAssertNil(try phone.store.shelf().categories[keys])
            XCTAssertEqual(try shown(phone), [])
            XCTAssertEqual(try inside(phone), [])
        }
    }

    func testSwitchesOfALockedCollection() throws {
        let (a, _) = try pair()
        let keys = try collection(a, "Keys")
        try edit(a, "shelf/categories/\(keys)/update", ["shared": false])
        XCTAssertThrowsError(try a.store.setLocked(keys, true)) { XCTAssertEqual($0 as? LockedError, .onlyHere) }
        try edit(a, "shelf/categories/\(keys)/update", ["shared": true])
        try lock(a, keys)
        XCTAssertThrowsError(try edit(a, "shelf/categories/\(keys)/update", ["shared": false])) {
            XCTAssertEqual($0 as? LockedError, .alwaysSyncs)
        }
        XCTAssertEqual(try edit(a, "shelf/categories/\(keys)/update", ["cloud": false]).categories[keys]?.isCloudBackedUp, false)
    }

    func testTwoKeysMadeApartBothOpen() throws {
        let (a, b) = try pair()
        let mine = try collection(a, "Mine"), yours = try collection(b, "Yours")
        _ = try add(a, "from a", to: mine)
        _ = try add(b, "from b", to: yours)
        try lock(a, mine)
        try lock(b, yours)
        try both(a, b)
        for phone in [a, b] {
            XCTAssertEqual(phone.keys.values.count, 2)
            XCTAssertEqual(try inside(phone), ["from a", "from b"])
            _ = try phone.store.add([.text("new \(phone.name)")], category: mine)
        }
        let smallest = try XCTUnwrap(a.keys.values.keys.min())
        let sealed = try wire(a).items.compactMap { $0.content?.v.sealed.flatMap { Envelope.vault(of: $0) } }
        XCTAssertEqual(sealed.filter { $0 == smallest }.count, 2)
    }

    func testProtectedItemsStayInPlaceAndOpenOnTheOtherDevice() throws {
        let (a, b) = try pair()
        let work = try collection(a, "Work")
        let id = try add(a, marker, to: work)
        try edit(a, "shelf/items/\(id)/update", ["title": "Test key"])
        let folder = try directory()
        let source = folder.appendingPathComponent("passport.pdf")
        try Data(("file " + marker).utf8).write(to: source)
        let scan = try XCTUnwrap(a.store.add([.file(source, name: "passport.pdf", mime: "application/pdf")], category: work)
            .items.values.first { $0.name == "passport.pdf" }?.id)
        try both(a, b)
        try a.store.protect(id)
        try a.store.protect(scan)
        XCTAssertThrowsError(try a.store.protect(id)) { XCTAssertEqual($0 as? LockedError, .alreadyProtected) }
        try both(a, b)
        try finish(b)
        for phone in [a, b] {
            let shelf = try phone.store.shelf()
            let clip = try XCTUnwrap(shelf.items[id])
            XCTAssertEqual(clip.custom_title, "Test key")
            XCTAssertEqual(clip.title, "Protected note")
            XCTAssertNil(clip.text)
            XCTAssertEqual(clip.inAll, true)
            XCTAssertEqual(clip.effectiveCategories, [work])
            XCTAssertEqual(shelf.items[scan]?.secret, "protected_file")
            XCTAssertNil(shelf.items[scan]?.name)
            XCTAssertEqual(try onDisk(phone, marker), [])
            XCTAssertEqual(try phone.store.open(id).text, marker)
            XCTAssertEqual(try phone.store.open(scan).name, "passport.pdf")
        }

        // In a locked collection its title is hidden too. Leaving protects it again.
        let keys = try collection(b, "Keys")
        try lock(b, keys)
        try edit(b, "shelf/items/\(id)/update", ["add_category": keys])
        XCTAssertFalse(try wireText(b).contains("Test key"))
        try both(a, b)
        XCTAssertNil(try a.store.shelf().items[id])
        XCTAssertEqual(try a.store.openLocked().items[id]?.custom_title, "Test key")
        XCTAssertEqual(try a.store.openLocked().items[id]?.text, marker)
        try a.store.takeOut(id, to: all)
        try both(a, b)
        let back = try XCTUnwrap(b.store.shelf().items[id])
        XCTAssertEqual(back.secret, "protected_note")
        XCTAssertEqual(back.custom_title, "Test key")
        XCTAssertNil(back.text)

        try b.store.unprotect(id)
        try b.store.unprotect(scan)
        try both(a, b)
        XCTAssertEqual(try a.store.shelf().items[id]?.text, marker)
        XCTAssertEqual(try a.store.shelf().items[scan]?.name, "passport.pdf")
        let hash = try XCTUnwrap(a.store.shelf().items[scan]?.blobHash)
        XCTAssertEqual(try a.store.localFile(hash).map { try Data(contentsOf: $0) }, Data(("file " + marker).utf8))
    }

    func testProtectingWhileApartReachesTheOtherDevice() throws {
        let (a, b) = try pair()
        let work = try collection(a, "Work")
        let id = try add(a, marker, to: work)
        try both(a, b)
        try a.store.protect(id)
        try edit(b, "shelf/items/\(id)/update", ["favorite": true])
        try both(a, b)
        try finish(b)
        for phone in [a, b] {
            let clip = try XCTUnwrap(phone.store.shelf().items[id])
            XCTAssertTrue(clip.isProtected && clip.favorite)
            XCTAssertNil(clip.text)
            XCTAssertEqual(try onDisk(phone, marker), [])
        }
    }

    func testAnEncryptedFileThatIsLateNeverCostsTheReadableOne() throws {
        let (a, b) = try pair()
        let work = try collection(a, "Work")
        let source = try directory().appendingPathComponent("notes.bin")
        try Data(marker.utf8).write(to: source)
        let id = try XCTUnwrap(a.store.add([.file(source, name: "notes.bin", mime: "application/octet-stream")], category: work)
            .items.values.first?.id)
        let hash = try XCTUnwrap(a.store.shelf().items[id]?.blobHash)
        try both(a, b)
        XCTAssertNotNil(b.store.localFile(hash))
        try a.store.protect(id)
        XCTAssertNil(a.store.localFile(hash))
        try send(a, to: b)
        var seen: [String: Date] = [:]
        let left = try b.store.settleStragglers(&seen, wait: 0)
        XCTAssertEqual(left.files.count, 1)
        XCTAssertNotNil(b.store.localFile(hash))
        try files(a, to: b)
        XCTAssertEqual(try b.store.settleStragglers(&seen, wait: 0).files, [])
        XCTAssertNil(b.store.localFile(hash))
        XCTAssertEqual(try onDisk(b, marker), [])
    }

    func testTheShareExtensionEncryptsWithoutAnyKey() throws {
        let (a, _) = try pair()
        let keys = try collection(a, "Keys")
        try lock(a, keys)
        let extensionKeys = Keys()
        extensionKeys.holdsPrivateKeys = false
        let extensionStore = LibraryStore(disk: a.store.disk, writer: a.store.writer, keys: extensionKeys)
        XCTAssertEqual(try extensionStore.shelf().categories[keys]?.isLocked, true)
        _ = try extensionStore.add([.text(marker)], category: keys)
        XCTAssertThrowsError(try extensionStore.open(XCTUnwrap(wire(a).items.first?.uid)))
        XCTAssertEqual(try inside(a), [marker])
        XCTAssertEqual(try onDisk(a, marker), [])
    }

    func testACopyBringsTheKeysBackOnTheSamePhoneOnly() throws {
        let root = try directory()
        let (a, b) = try pair()
        let keys = try collection(a, "Keys")
        _ = try add(a, marker, to: keys)
        try lock(a, keys)
        let raw = try XCTUnwrap(a.keys.values.values.first).raw
        let copy = try CopyArchive.write(a.store, device: "Test iPhone", in: root)
        let archive = try ZipReader(copy)
        let manifest = try XCTUnwrap(archive.data(CopyArchive.manifestName, limit: 1 << 20))
        for text in [marker, raw.base64EncodedString()] { XCTAssertNil(manifest.range(of: Data(text.utf8))) }

        // Everything is forgotten, as with another Google account, and comes back on this phone.
        try a.keys.forgetAll()
        let fresh = LibraryStore(disk: try Disk(root: root.appendingPathComponent("new")), writer: String(repeating: "d", count: 64), keys: a.keys)
        try fresh.migrate()
        try CopyArchive.restore(copy, into: fresh)
        XCTAssertEqual(try fresh.openLocked().items.values.map(\.text), [marker])

        // Another device restores the items and waits for the key.
        try CopyArchive.restore(copy, into: b.store)
        XCTAssertFalse(try b.store.hasKey())
        XCTAssertEqual(try b.store.shelf().categories.values.map(\.isLocked), [true])
        XCTAssertEqual(try shown(b), [])
    }

    func testAPhoneSetUpFromABackupAsksForItsKeysAgain() throws {
        let (a, b) = try pair()
        let keys = try collection(a, "Keys")
        _ = try add(a, marker, to: keys)
        try lock(a, keys)
        try both(a, b)
        XCTAssertTrue(try b.store.hasKey())
        try b.keys.forgetAll()
        try b.store.checkKeys()
        XCTAssertFalse(try b.store.hasKey())
        XCTAssertNil(try b.store.progress("a").pull)
        XCTAssertTrue(try b.store.driveKeysMissing())
        a.didSend("b", 0)
        try send(a, to: b)
        XCTAssertEqual(try inside(b), [marker])
    }

    // MARK: - Google Drive

    func testLocksKeysAndProtectedItemsTravelThroughDrive() async throws {
        let root = try directory()
        let place = root.appendingPathComponent("drive")
        try FileManager.default.createDirectory(at: place, withIntermediateDirectories: true)
        let fake = try FakeDrive(root: place)
        let (a, b) = try pair()
        let first = try CloudEngine(store: a.store, drive: fake.store(), account: "account")
        let second = try CloudEngine(store: b.store, drive: fake.store(), account: "account")
        let keys = try collection(a, "Keys"), work = try collection(a, "Work")
        _ = try add(a, marker, to: keys)
        let secret = try add(a, "secret " + marker, to: work)
        try lock(a, keys)
        try a.store.protect(secret)

        // The first download can't keep the key, so the next sync asks for it again.
        b.keys.fails = true
        _ = try await first.sync()
        _ = try await second.sync()
        XCTAssertFalse(try b.store.hasKey())
        XCTAssertEqual(try b.store.shelf().categories[keys]?.isLocked, true)
        XCTAssertEqual(try b.store.shelf().items[secret]?.secret, "protected_note")
        b.keys.fails = false
        _ = try await second.sync()
        XCTAssertEqual(try inside(b), [marker])
        XCTAssertEqual(try b.store.open(secret).text, "secret " + marker)

        let raw = try XCTUnwrap(a.keys.values.values.first).raw.base64EncodedString()
        let records = try fake.allStateRecords()
        XCTAssertTrue(records.contains {
            if case .collection(let row) = $0 { return row.vault?.values.contains { $0.v == raw } == true }
            return false
        })
        for record in records {
            guard case .item(let row) = record else { continue }
            XCTAssertFalse(String(decoding: try JSONEncoder().encode(row), as: UTF8.self).contains(marker))
        }

        // What the other device adds, moves and unlocks comes back the same way.
        _ = try b.store.add([.text("added by b")], category: keys)
        try b.store.unprotect(secret)
        _ = try await second.sync()
        _ = try await first.sync()
        XCTAssertEqual(try inside(a), ["added by b", marker].sorted())
        XCTAssertEqual(try a.store.shelf().items[secret]?.text, "secret " + marker)
        let live = try await first.liveRecords(after: 0)
        XCTAssertTrue(try live.contains { try JSONDecoder().decode(HubMessage.self, from: $0).collections?.contains { $0.uid == LibraryState.vaultUID } == true })
    }

    func testEncryptedFilesGoThroughDrive() async throws {
        let root = try directory()
        let place = root.appendingPathComponent("drive")
        try FileManager.default.createDirectory(at: place, withIntermediateDirectories: true)
        let fake = try FakeDrive(root: place)
        let (a, b) = try pair()
        let first = try CloudEngine(store: a.store, drive: fake.store(), account: "account")
        let second = try CloudEngine(store: b.store, drive: fake.store(), account: "account")
        let keys = try collection(a, "Keys")
        try lock(a, keys)
        let source = root.appendingPathComponent("scan.bin")
        let data = Data((0..<300_000).map { UInt8(truncatingIfNeeded: $0 * 13) })
        try data.write(to: source)
        _ = try a.store.add([.file(source, name: "scan.bin", mime: "application/octet-stream")], category: keys)
        _ = try await first.sync()
        _ = try await first.backupFiles(wifi: true)
        _ = try await second.sync()
        let clip = try XCTUnwrap(b.store.openLocked().items.values.first)
        let sealed = try XCTUnwrap(b.store.sealedFile(clip.id))
        XCTAssertEqual(fake.blobKeys(), [CloudWire.blob + sealed.hash])
        _ = try await second.fetch(.blob, hash: sealed.hash, size: sealed.size, target: b.store.blob(sealed.hash))
        XCTAssertEqual(try Data(contentsOf: b.store.readableCopy(clip.id, in: root.appendingPathComponent("opened"))), data)
    }

    // MARK: - Words

    @MainActor
    func testCopiedSecretsStayHereAndExpire() {
        XCTAssertEqual(SecretKind.label("api_key", isFile: false), "API key")
        XCTAssertEqual(SecretKind.label("something_new", isFile: false), "Protected note")
        XCTAssertEqual(SecretKind.label("something_new", isFile: true), "Protected file")
        XCTAssertFalse(PhoneUnlock().method.isEmpty)
        copyText("secret", secret: true)
        XCTAssertEqual(UIPasteboard.general.string, "secret")
        UIPasteboard.general.items = []
    }
}
