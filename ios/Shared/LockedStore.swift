import CryptoKit
import Foundation
import ImageIO
import UniformTypeIdentifiers

// Locked collections and protected items in the library (docs/LOCKED_COLLECTIONS.md). An item in a locked collection is
// hidden as soon as its membership or the lock arrives, before it is encrypted. `settle` brings an item to the form
// its collections ask for. It can stop and go on at any point. Whoever shows something asks for the unlock first.

/// What is in locked collections, readable. Only in memory and only until the next lock.
struct OpenedItems {
    var items: [String: Clip] = [:]
    /// Items whose key is not on this phone, or that are damaged.
    var unreadable = 0
}

/// An encrypted file that this phone needs and does not have.
struct SealedFile: Equatable {
    let uid, hash: String
    let size: Int64
}

/// What is left to do for locked collections.
struct Unsettled {
    /// Items that wait for their time, or that were changing.
    var waiting = 0
    var files: [SealedFile] = []
}

extension LibraryStore {
    // MARK: - Keys

    func hasKey() throws -> Bool { try read { state, _ in state.hasKey } }

    /// Before the first lock or protected item. Asks nobody.
    func makeKey() throws {
        guard try !hasKey() else { return }
        let key = VaultKey()
        try keys.save(key)
        let _: Void = try update { state, meta, _ in
            guard meta.vaults?.isEmpty != false else { return ((), LibraryDelta()) }
            meta.vaults = [key.id: key.publicKey]
            let stamp = state.clock.stamp(writer: writer)
            let row = LibraryCollection(uid: LibraryState.vaultUID, vault: [VaultKey.field + key.id: Field(v: "", t: stamp)])
            return ((), state.applyTracking(LibraryPage(cursor: "", full: false, more: false, collections: [row], items: []),
                                            observeClock: false, local: true))
        }
    }

    /// Keeps the keys that came with a page, and leaves the page with only their names. A key that can't be kept is
    /// forgotten again, so that the next sync brings it once more.
    func takeKeys(from page: LibraryPage, source: String, meta: inout Metadata) -> LibraryPage {
        guard page.collections.contains(where: { $0.uid == LibraryState.vaultUID }) else { return page }
        var page = page
        page.collections = page.collections.compactMap { row in
            guard row.uid == LibraryState.vaultUID else { return row }
            var fields: [String: Field<String>] = [:]
            for (name, field) in row.vault ?? [:] {
                if field.v.isEmpty {
                    if meta.vaults?[String(name.dropFirst(VaultKey.field.count))] != nil { fields[name] = field }
                    continue
                }
                guard let key = VaultKey.received(name, field.v) else { continue }
                if meta.vaults?[key.id] == nil {
                    do { try keys.save(key) }
                    catch {
                        meta.keysMissing = (meta.keysMissing ?? []).union([source])
                        continue
                    }
                    meta.vaults = (meta.vaults ?? [:]).merging([key.id: key.publicKey]) { $1 }
                }
                fields[name] = Field(v: "", t: field.t)
            }
            return fields.isEmpty ? nil : LibraryCollection(uid: row.uid, vault: fields)
        }
        return page
    }

    /// Puts the keys into a record that leaves for the other devices. Fails when they can't be read just now, so that
    /// nobody is told that there are none.
    func withKeys(_ row: LibraryCollection) throws -> LibraryCollection {
        guard row.uid == LibraryState.vaultUID, let fields = row.vault else { return row }
        var filled: [String: Field<String>] = [:]
        for (name, field) in fields {
            guard let key = try keys.read(String(name.dropFirst(VaultKey.field.count))) else { continue }
            filled[name] = Field(v: key.raw.base64EncodedString(), t: field.t)
        }
        var row = row
        row.vault = filled
        return row
    }

    /// A phone set up from a backup has the library and not its keys. They are asked for again.
    func checkKeys() throws {
        guard keys.holdsPrivateKeys else { return }
        let gone = try read { _, meta in meta.vaults ?? [:] }.keys.filter { id in
            do { return try keys.read(id) == nil } catch { return false }
        }
        guard !gone.isEmpty else { return }
        let _: Void = try update { state, meta, db in
            var delta = LibraryDelta()
            for id in gone { meta.vaults?[id] = nil }
            if var row = state.collections[LibraryState.vaultUID] {
                for id in gone { row.vault?[VaultKey.field + id] = nil }
                if row.vault?.isEmpty != false {
                    state.collections[row.uid] = nil
                    delta.collectionsRemoved.insert(row.uid)
                } else {
                    state.collections[row.uid] = row
                    delta.collectionsChanged.insert(row.uid)
                }
            }
            meta.keysMissing = (meta.keysMissing ?? []).union([Self.driveSource])
            try resetPullCursors(db)
            return ((), delta)
        }
    }

    func askAgainForKeys(_ computer: String) throws {
        guard keys.holdsPrivateKeys, try read({ _, meta in meta.keysMissing?.contains(computer) == true }) else { return }
        let _: Void = try update { _, meta, db in
            try resetPullCursors(db, only: [computer])
            meta.keysMissing?.remove(computer)
            return ((), LibraryDelta())
        }
    }

    func driveKeysMissing() throws -> Bool { try read { _, meta in meta.keysMissing?.contains(Self.driveSource) == true } }

    func driveKeysAsked() throws {
        let _: Void = try update { _, meta, _ in
            meta.keysMissing?.remove(Self.driveSource)
            return ((), LibraryDelta())
        }
    }

    /// Earlier versions of the app read past locks and keys without keeping them.
    func readLocksFromTheStart() throws {
        guard try !read({ _, meta in meta.knowsLocks == true }) else { return }
        let _: Void = try update { _, meta, db in
            try resetPullCursors(db)
            meta.knowsLocks = true
            return ((), LibraryDelta())
        }
    }

    func sealedKeys(_ vaults: [String: Data]) throws -> Data? {
        var raw: [String: Data] = [:]
        for id in vaults.keys { raw[id] = try keys.read(id)?.raw }
        guard !raw.isEmpty else { return nil }
        return try AES.GCM.seal(JSONEncoder().encode(raw), using: keys.copySecret()).combined
    }

    /// The keys in a saved copy, if this is the phone that made it.
    func openKeys(_ sealed: Data?) -> [VaultKey] {
        guard let sealed, let secret = try? keys.copySecret(), let box = try? AES.GCM.SealedBox(combined: sealed),
              let data = try? AES.GCM.open(box, using: secret),
              let raw = try? JSONDecoder().decode([String: Data].self, from: data) else { return [] }
        return raw.values.compactMap { VaultKey(raw: $0) }
    }

    // MARK: - Lock

    /// Locks a collection, or removes its lock. What is in it is hidden at once. Call `settle(category:)` afterwards.
    @discardableResult
    func setLocked(_ category: String, _ locked: Bool) throws -> Shelf {
        if locked { try makeKey() }
        return try edit(Mutation(path: "shelf/categories/\(wireEncode(category))/update",
                                 body: JSONSerialization.data(withJSONObject: ["locked": locked])))
    }

    /// Brings a collection to its new state after its lock was set or removed here. Returns the items that have to
    /// wait: their file is on another device, or they are changing right now.
    @discardableResult
    func settle(category: String) throws -> [String] {
        let uids = try read { state, meta -> [String] in
            let id = state.collectionIndex.resolve(meta.legacyCollections[category] ?? category)
            return state.items.values.filter { $0.membership?[id]?.v == true && !$0.suppressed }
                .sorted { ($0.content?.v.size ?? 0, $0.uid) < ($1.content?.v.size ?? 0, $1.uid) }.map(\.uid)
        }
        var left: [String] = []
        for uid in uids {
            try Task.checkCancellation()
            do { if try !settle(uid) { left.append(uid) } }
            catch is LockedError { left.append(uid) }
        }
        purge()
        return left
    }

    /// Does for other devices what they have not done for `wait` after this phone saw it: seals what is still readable
    /// in a locked collection, and opens what is sealed in none. `seen` keeps the waiting items between calls.
    @discardableResult
    func settleStragglers(_ seen: inout [String: Date], now: Date = Date(), wait: TimeInterval = 60) throws -> Unsettled {
        guard keys.holdsPrivateKeys else { return Unsettled() }
        try finishReadable()
        let due = try read { state, _ -> [String: SealedFile?] in
            guard state.hasKey else { return [:] }
            var result: [String: SealedFile?] = [:]
            for item in state.items.values where needsSettling(item, state: state) {
                guard let content = item.content?.v else { continue }
                var missing: SealedFile?
                if content.isFile || content.text == nil, let hash = content.hash, localFile(hash) == nil {
                    // Another device encrypts what this phone does not have.
                    if !content.isLocked { continue }
                    if content.isHidden { missing = SealedFile(uid: item.uid, hash: hash, size: content.size ?? 0) }
                }
                result.updateValue(missing, forKey: item.uid)
            }
            return result
        }
        var next: [String: Date] = [:]
        var result = Unsettled(files: try neededFiles())
        for (uid, missing) in due.sorted(by: { $0.key < $1.key }) {
            try Task.checkCancellation()
            let since = min(seen[uid] ?? now, now)
            next[uid] = since
            guard now.timeIntervalSince(since) >= wait else {
                result.waiting += 1
                continue
            }
            if (try? settle(uid)) == true { next[uid] = nil }
            else if let missing { result.files.append(missing) }
            else {
                next[uid] = now
                result.waiting += 1
            }
        }
        seen = next
        purge()
        return result
    }

    private func needsSettling(_ item: LibraryItem, state: LibraryState) -> Bool {
        if state.awaitsSealing(item) { return true }
        return !item.suppressed && item.content?.v.isHidden == true && !state.inLocked(item) && !state.places(of: item).isEmpty
    }

    /// Encrypted files that let this phone give up a readable copy.
    private func neededFiles() throws -> [SealedFile] {
        try read { state, meta -> [SealedFile] in
            var result: [SealedFile] = []
            for uid in Set((meta.readable ?? [:]).keys.map(state.itemIndex.resolve)) {
                guard let item = state.items[uid], !item.suppressed, let content = item.content?.v, content.isLocked,
                      content.isFile, let hash = content.hash, localFile(hash) == nil else { continue }
                result.append(SealedFile(uid: uid, hash: hash, size: content.size ?? 0))
            }
            return result.sorted { ($0.size, $0.uid) < ($1.size, $1.uid) }
        }
    }

    /// The readable file of an item that another device sealed goes once the encrypted one is here.
    private func finishReadable() throws {
        guard try read({ _, meta in meta.readable?.isEmpty == false }) else { return }
        let _: Void = try update { state, meta, _ in
            for (uid, hash) in meta.readable ?? [:] {
                if let item = state.items[state.itemIndex.resolve(uid)], !item.suppressed,
                   let content = item.content?.v, content.isLocked, content.isFile, let sealed = content.hash, localFile(sealed) == nil { continue }
                meta.readable?[uid] = nil
                forgetFile(hash, of: uid, state: state, meta: meta)
            }
            if meta.readable?.isEmpty == true { meta.readable = nil }
            return ((), LibraryDelta())
        }
    }

    /// Readable files of items that a page brings in encrypted form.
    static func readableFiles(_ page: LibraryPage, state: LibraryState) -> [String: String] {
        var result: [String: String] = [:]
        for row in page.items where row.content?.v.isLocked == true {
            for uid in [row.uid] + (row.aliases ?? []) {
                if let content = state.items[state.itemIndex.resolve(uid)]?.content?.v, !content.isLocked, let hash = content.hash {
                    result[row.uid] = hash
                }
            }
        }
        return result
    }

    func keepReadable(_ before: [String: String], state: LibraryState, meta: inout Metadata) {
        for (uid, hash) in before {
            let id = state.itemIndex.resolve(uid)
            guard let content = state.items[id]?.content?.v, content.isLocked else { continue }
            engine.purgeDue = true
            guard localFile(hash) != nil else { continue }
            if content.isFile, let sealed = content.hash, localFile(sealed) == nil {
                meta.readable = (meta.readable ?? [:]).merging([id: hash]) { $1 }
            } else { forgetFile(hash, of: id, state: state, meta: meta) }
        }
    }

    private func forgetFile(_ hash: String, of uid: String, state: LibraryState, meta: Metadata) {
        let files = FileManager.default
        for id in [uid] + meta.legacyItems.filter({ state.itemIndex.resolve($0.value) == uid }).map(\.key) {
            try? files.removeItem(at: disk.root.appendingPathComponent("cache").appendingPathComponent(wireEncode(id)))
        }
        // The list of an earlier version of the app also holds texts.
        try? files.removeItem(at: disk.root.appendingPathComponent("shelf.json"))
        guard !state.items.values.contains(where: { $0.content?.v.hash == hash }) else { return }
        for file in [awaiting(hash), blob(hash), disk.root.appendingPathComponent("partials").appendingPathComponent("blob-" + hash)] {
            try? files.removeItem(at: file)
        }
    }

    private func purge() {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        guard engine.purgeDue, let db = engine.db else { return }
        engine.purgeDue = !db.purge()
    }

    // MARK: - Seal and open

    private struct Snapshot {
        let item: LibraryItem
        let content: LibraryContent
        let locked: Bool
        let places: [String]
        let publicKey: Data?
    }

    private func snapshot(_ uid: String) throws -> Snapshot? {
        try read { state, meta in
            let id = state.itemIndex.resolve(meta.legacyItems[uid] ?? uid)
            guard let item = state.items[id], !item.suppressed, let content = item.content?.v else { return nil }
            let places = state.places(of: item, hidden: Self.hidden(state, meta: meta).contains(id))
            return Snapshot(item: item, content: content, locked: state.inLocked(item),
                            places: places.filter { !state.isLocked($0) }, publicKey: meta.sealingKey)
        }
    }

    /// Brings one item to the form its collections ask for. `false` if that has to wait.
    @discardableResult
    func settle(_ uid: String) throws -> Bool {
        guard let now = try snapshot(uid) else { return true }
        switch (now.content.isLocked, now.content.secret != nil, now.locked) {
        case (false, _, false), (true, true, false), (true, false, true): return true
        case (false, _, true): return try now.publicKey == nil ? false : seal(now, protect: false)
        case (true, true, true): return try hideSecret(now)
        case (true, false, false): return try now.places.isEmpty ? true : unseal(now, to: nil)
        }
    }

    /// Encrypts what an envelope and its file hold. The file waits to be offered to your devices, like any new one.
    private func box(_ envelope: Envelope, file: URL?, secret: String?, for publicKey: Data) throws -> LibraryContent {
        var envelope = envelope
        var text: Data?
        if try envelope.encoded().count > Envelope.limit { envelope.formats = nil }
        if let long = envelope.text, try envelope.encoded().count > Envelope.limit {
            envelope.text = nil
            text = Data(long.utf8)
        }
        var content = LibraryContent(kind: LibraryContent.lockedKind, text: "", secret: secret)
        if file != nil || text != nil {
            let folder = disk.root.appendingPathComponent("unsent")
            let files = FileManager.default
            try files.createDirectory(at: folder, withIntermediateDirectories: true)
            let staging = folder.appendingPathComponent(".sealing-" + UUID().uuidString)
            defer { try? files.removeItem(at: staging) }
            let key = FileKey()
            let written = try file.map { try key.encrypt($0, to: staging) } ?? key.encrypt(text ?? Data(), to: staging)
            try files.moveItem(at: staging, to: awaiting(written.sha))
            envelope.key = key.base64
            if file != nil { envelope.size = written.plain }
            content.text = nil
            content.sha256 = written.sha
            content.size = written.size
        }
        content.formats = .object(["sealed": .string(try envelope.sealed(for: publicKey).base64EncodedString())])
        return content
    }

    private func discard(_ content: LibraryContent, unless kept: LibraryContent? = nil) {
        guard let hash = content.hash, hash != kept?.hash,
              (try? read { state, _ in state.items.values.contains { $0.content?.v.hash == hash } }) == false else { return }
        try? FileManager.default.removeItem(at: awaiting(hash))
    }

    /// Writes the new form of an item, unless it changed since `before` was read.
    private func write(_ before: Snapshot, _ content: LibraryContent,
                       _ change: (inout LibraryItem, LibraryItem, LibraryState, String) -> Void) throws -> Bool {
        let done: Bool = try update { state, meta, _ in
            guard let item = state.items[state.itemIndex.resolve(before.item.uid)], !item.suppressed,
                  item.content == before.item.content, item.title == before.item.title,
                  state.inLocked(item) == before.locked else { return (false, LibraryDelta()) }
            let stamp = LibraryClock.advancing(state.clock.stamp(writer: writer), beyond: item.stamps.max(), writer: writer)
            var row = LibraryItem(uid: item.uid, content: Field(v: content, t: stamp))
            change(&row, item, state, stamp)
            let delta = state.applyTracking(LibraryPage(cursor: "", full: false, more: false, collections: [], items: [row]),
                                            observeClock: false, local: true)
            if let old = before.content.hash, old != content.hash {
                forgetFile(old, of: item.uid, state: state, meta: meta)
            }
            if content.isLocked { engine.purgeDue = true }
            return (true, delta)
        }
        if !done { discard(content, unless: before.content) }
        return done
    }

    /// What would tell something about an item in a locked collection leaves the row: its title and where else it is.
    private static func leaveOpenPlaces(_ row: inout LibraryItem, _ item: LibraryItem, _ state: LibraryState, _ stamp: String) {
        if item.title?.v != nil { row.title = Field(v: nil, t: stamp) }
        for (uid, member) in item.membership ?? [:] where member.v && !state.isLocked(uid) {
            guard uid == LibraryState.allUID || state.collections[state.collectionIndex.resolve(uid)]?.visible == true else { continue }
            if row.membership == nil { row.membership = [:] }
            row.membership?[uid] = Field(v: false, t: stamp)
        }
    }

    /// Puts an item back where it was before it was locked, and into `target`. It is always somewhere, or nobody would
    /// find it again.
    private static func returnToPlaces(_ row: inout LibraryItem, _ item: LibraryItem, _ places: [String], target: String?,
                                       _ state: LibraryState, _ stamp: String) {
        var fields: [String: Field<Bool>] = [:]
        var member = Set(state.categories(of: item))
        if target != nil {
            for uid in member where state.isLocked(uid) {
                fields[uid] = Field(v: false, t: stamp)
                member.remove(uid)
            }
        }
        for place in places + [target].compactMap({ $0 }) where place != LibraryState.allUID {
            let uid = state.collectionIndex.resolve(place)
            guard let row = state.collections[uid], row.visible, !row.isLocked, !member.contains(uid) else { continue }
            fields[uid] = Field(v: true, t: stamp)
            member.insert(uid)
        }
        let all = LibraryState.allUID
        let inAll = target == all || places.contains(all) || item.membership?[all]?.v == true || member.isEmpty
        fields[all] = Field(v: inAll, t: stamp)
        row.membership = fields
    }

    private func seal(_ now: Snapshot, protect: Bool) throws -> Bool {
        guard let publicKey = now.publicKey else { throw LockedError.noKey }
        let content = now.content
        var envelope = Envelope(kind: content.kind == "code" ? "text" : content.kind)
        var file: URL?
        if content.isFile {
            guard let hash = content.hash, let local = localFile(hash) else { return false }
            file = local
            envelope.name = content.name ?? "Item"
            envelope.mime = content.mime ?? "application/octet-stream"
            if content.kind == "image" { envelope.thumb = Self.thumbnail(local)?.base64EncodedString() }
        } else if let text = content.text {
            envelope.text = text
        } else {
            guard let hash = content.hash, let local = localFile(hash),
                  let text = String(data: try Data(contentsOf: local), encoding: .utf8) else { return false }
            envelope.text = text
        }
        for name in ["html", "rtf"] {
            if let data = content.format(name) { envelope.formats = (envelope.formats ?? [:]).merging([name: data]) { $1 } }
        }
        if protect {
            envelope.secret = content.isFile ? SecretKind.file : content.kind == "link" ? SecretKind.link : SecretKind.note
        }
        if now.locked { pack(now, into: &envelope) }
        let sealed = try box(envelope, file: file, secret: now.locked ? nil : envelope.secret, for: publicKey)
        return try write(now, sealed) { row, item, state, stamp in
            if now.locked { Self.leaveOpenPlaces(&row, item, state, stamp) }
        }
    }

    private func pack(_ now: Snapshot, into envelope: inout Envelope) {
        envelope.title = now.item.title.flatMap(\.v)
        envelope.app = now.item.app
        envelope.places = now.places.isEmpty ? nil : now.places
    }

    private func unbox(_ content: LibraryContent) throws -> Envelope {
        guard let sealed = content.sealed else { throw LockedError.damaged }
        guard let id = Envelope.vault(of: sealed), let key = try keys.read(id) else { throw LockedError.noKey }
        return try Envelope.open(sealed, with: key)
    }

    /// The same encrypted file, or none, with another envelope.
    private func rebox(_ envelope: Envelope, _ content: LibraryContent, secret: String?, for publicKey: Data) throws -> LibraryContent {
        var next = content
        next.secret = secret
        next.formats = .object(["sealed": .string(try envelope.sealed(for: publicKey).base64EncodedString())])
        return next
    }

    /// A protected item came into a locked collection: its title goes into the box too.
    private func hideSecret(_ now: Snapshot) throws -> Bool {
        guard let publicKey = now.publicKey else { throw LockedError.noKey }
        var envelope = try unbox(now.content)
        pack(now, into: &envelope)
        if envelope.secret == nil { envelope.secret = now.content.secret }
        return try write(now, rebox(envelope, now.content, secret: nil, for: publicKey)) { row, item, state, stamp in
            Self.leaveOpenPlaces(&row, item, state, stamp)
        }
    }

    /// Makes a sealed item readable again. With `target` it leaves its locked collections in the same step, for that
    /// collection or for All. One that was protected before it was locked is protected again.
    private func unseal(_ now: Snapshot, to target: String?) throws -> Bool {
        var envelope = try unbox(now.content)
        let places = envelope.places ?? []
        if now.content.isHidden, let secret = envelope.secret {
            guard let publicKey = now.publicKey else { throw LockedError.noKey }
            let title = envelope.title, app = envelope.app
            envelope.title = nil
            envelope.app = nil
            envelope.places = nil
            return try write(now, rebox(envelope, now.content, secret: secret, for: publicKey)) { row, item, state, stamp in
                row.title = Field(v: title, t: stamp)
                row.app = app
                Self.returnToPlaces(&row, item, places, target: target, state, stamp)
            }
        }
        var content = LibraryContent(kind: ["text", "link", "color", "image", "file"].contains(envelope.kind) ? envelope.kind : "file")
        if envelope.isFile || envelope.hasTextInFile {
            guard let hash = now.content.hash, let local = localFile(hash) else { return false }
            let files = FileManager.default
            let staging = disk.root.appendingPathComponent("unsent").appendingPathComponent(".opening-" + UUID().uuidString)
            try files.createDirectory(at: staging.deletingLastPathComponent(), withIntermediateDirectories: true)
            defer { try? files.removeItem(at: staging) }
            let written = try envelope.fileKey().decrypt(local, to: staging)
            if localFile(written.sha) == nil { try files.moveItem(at: staging, to: awaiting(written.sha)) }
            content.sha256 = written.sha
            content.size = written.plain
            if envelope.isFile {
                if !content.isFile { content.kind = "file" }
                content.name = envelope.name
                content.mime = envelope.mime
            }
        } else {
            if content.isFile { content.kind = "text" }
            content.text = envelope.text ?? ""
        }
        let formats = (envelope.formats ?? [:]).filter { ["html", "rtf"].contains($0.key) }
        if !formats.isEmpty { content.formats = .object(formats.mapValues(JSONValue.string)) }
        let hidden = now.content.isHidden
        return try write(now, content) { row, item, state, stamp in
            guard hidden else { return }
            row.title = Field(v: envelope.title, t: stamp)
            row.app = envelope.app
            Self.returnToPlaces(&row, item, places, target: target, state, stamp)
        }
    }

    // MARK: - What a person does

    func protect(_ id: String) throws {
        guard let now = try snapshot(id) else { throw LockedError.gone }
        if now.locked || now.content.isHidden { throw LockedError.inLocked }
        if now.content.isLocked { throw LockedError.alreadyProtected }
        if now.content.isFile || now.content.text == nil, now.content.hash.flatMap(localFile) == nil { throw LockedError.elsewhere }
        try makeKey()
        guard let fresh = try snapshot(id), try seal(fresh, protect: true) else { throw LockedError.changed }
        purge()
    }

    func unprotect(_ id: String) throws {
        guard let now = try snapshot(id), now.content.secret != nil else { throw LockedError.gone }
        if now.locked { throw LockedError.inLocked }
        guard try unseal(now, to: nil) else { throw LockedError.elsewhere }
    }

    /// Takes an item out of its locked collections, into another collection or into All.
    func takeOut(_ id: String, to place: String) throws {
        guard let now = try snapshot(id) else { throw LockedError.gone }
        let target = try read { state, meta in state.collectionIndex.resolve(meta.legacyCollections[place] ?? place) }
        if now.content.isHidden {
            guard try unseal(now, to: target) else { throw LockedError.elsewhere }
            return
        }
        // It was not encrypted yet.
        guard try write(now, now.content, { row, item, state, stamp in
            Self.returnToPlaces(&row, item, now.places, target: target, state, stamp)
        }) else { throw LockedError.changed }
    }

    /// Changes the text or the title inside the box.
    func changeOpened(_ id: String, text: String? = nil, title: String?? = nil) throws {
        guard let now = try snapshot(id) else { throw LockedError.gone }
        guard now.content.isLocked, let publicKey = now.publicKey else { throw LockedError.changed }
        var envelope = try unbox(now.content)
        if let title {
            let clean = title?.trimmingCharacters(in: .whitespacesAndNewlines)
            envelope.title = clean?.isEmpty == false ? clean : nil
        }
        if let text {
            guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { throw LockedError.empty }
            if envelope.isFile { throw LockedError.fileNotEditable }
            if envelope.text == nil { throw LockedError.notEditable }
            envelope.text = envelope.kind == "link" ? text.trimmingCharacters(in: .whitespacesAndNewlines) : text
            envelope.formats = nil
        }
        guard try envelope.encoded().count <= Envelope.limit else { throw LockedError.tooLong }
        guard try write(now, rebox(envelope, now.content, secret: now.content.secret, for: publicKey), { _, _, _, _ in })
        else { throw LockedError.changed }
    }

    /// Seals new items straight into a locked collection. Nothing readable is written on the way, and nobody is asked.
    func addLocked(_ input: [Incoming], category: String, now: Date = Date()) throws -> Shelf {
        let (id, publicKey, inAll) = try read { state, meta -> (String, Data?, Bool) in
            let id = state.collectionIndex.resolve(meta.legacyCollections[category] ?? category)
            return (id, meta.sealingKey, !LibraryState.excludesFromAll(state.collections[id]?.name?.v))
        }
        guard let publicKey else { throw LockedError.noKey }
        var contents: [LibraryContent] = []
        do {
            for item in input {
                try Task.checkCancellation()
                guard item.size <= Disk.categoryLimit else { throw LANError(status: 413, code: "too_large") }
                var envelope: Envelope
                var file: URL?
                switch item {
                case .text(let raw):
                    let normalized = normalizedShare(raw)
                    guard !normalized.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { continue }
                    guard normalized.text.utf8.count <= 1024 * 1024 else { throw LANError(status: 413, code: "too_large") }
                    envelope = Envelope(kind: normalized.kind == "code" ? "text" : normalized.kind)
                    envelope.text = normalized.text
                case .file(let source, let name, let mime):
                    let image = mime.hasPrefix("image/")
                    envelope = Envelope(kind: image ? "image" : "file")
                    envelope.name = safeName(name)
                    envelope.mime = mime
                    if image { envelope.thumb = Self.thumbnail(source)?.base64EncodedString() }
                    file = source
                }
                if inAll { envelope.places = [LibraryState.allUID] }
                contents.append(try box(envelope, file: file, secret: nil, for: publicKey))
            }
            guard !contents.isEmpty else { throw LANError(status: 400, code: "empty_share") }
            let time = max(0, LibraryClock.adjustedTime(now))
            let _: Void = try update { state, _, _ in
                guard state.isLocked(id) else { throw LockedError.changed }
                let stamp = state.clock.stamp(writer: writer, now: time)
                let rows = contents.map { content in
                    LibraryItem(uid: newID(), content: Field(v: content, t: stamp), title: Field(v: nil, t: stamp),
                                favorite: Field(v: false, t: stamp), deleted: Field(v: false, t: stamp),
                                membership: [id: Field(v: true, t: stamp), LibraryState.allUID: Field(v: false, t: stamp)],
                                origin: SharedConfig.deviceName, meta_t: stamp, created: time)
                }
                return ((), state.applyTracking(LibraryPage(cursor: "", full: false, more: false, collections: [], items: rows),
                                                observeClock: false, local: true))
            }
        } catch {
            contents.forEach { discard($0) }
            throw error
        }
        return try shelf()
    }

    // MARK: - Showing, after the unlock

    /// Everything in locked collections. What is hidden there and not encrypted yet is in it too.
    func openLocked() throws -> OpenedItems {
        guard try hasKey() else { throw LockedError.noKey }
        return try read { state, meta in
            var result = OpenedItems()
            let categories = engine.shelf?.categories ?? [:]
            let collectionIDs = Self.localIDs(meta.legacyCollections, index: state.collectionIndex)
            let itemIDs = Self.localIDs(meta.legacyItems, index: state.itemIndex)
            for item in state.items.values where !item.suppressed && state.isHidden(item) {
                guard let content = item.content?.v else { continue }
                do {
                    let envelope = try content.isLocked ? unbox(content) : nil
                    if let clip = opened(item, content, envelope, state: state, categories: categories,
                                         collectionIDs: collectionIDs, itemIDs: itemIDs) { result.items[clip.id] = clip }
                } catch { result.unreadable += 1 }
            }
            return result
        }
    }

    /// One protected or locked item with what is in it.
    func open(_ id: String) throws -> Clip {
        guard let now = try snapshot(id), now.content.isLocked else { throw LockedError.gone }
        let envelope = try unbox(now.content)
        let clip = try read { state, meta in
            opened(now.item, now.content, envelope, state: state, categories: engine.shelf?.categories ?? [:],
                   collectionIDs: Self.localIDs(meta.legacyCollections, index: state.collectionIndex),
                   itemIDs: Self.localIDs(meta.legacyItems, index: state.itemIndex))
        }
        guard let clip else { throw LockedError.gone }
        return clip
    }

    private func opened(_ item: LibraryItem, _ content: LibraryContent, _ envelope: Envelope?, state: LibraryState,
                        categories: [String: Category], collectionIDs: [String: String], itemIDs: [String: String]) -> Clip? {
        let id = itemIDs[item.uid] ?? item.uid
        let members = state.categories(of: item).compactMap { uid -> String? in
            let id = collectionIDs[uid] ?? state.collections[uid]?.sources?[replica] ?? uid
            return categories[id] == nil ? nil : id
        }.sorted()
        var clip = Clip(id: id, kind: envelope?.kind ?? content.kind, category: members.first, source: item.origin ?? item.app,
                        size: 0, created: item.created ?? 0, updated: stampMillis(item.content?.t),
                        favorite: item.favorite?.v ?? false, has_file: false, has_thumb: false, categories: members,
                        blobHash: content.hash, syncUID: item.uid, inAll: state.inLocked(item) ? false : state.inAll(item),
                        secret: envelope?.secret ?? content.secret, opened: true)
        guard let envelope else {
            clip.custom_title = item.title.flatMap(\.v)
            clip.text = content.text
            clip.name = content.name
            clip.mime = content.mime
            clip.size = content.size ?? Int64(content.text?.utf8.count ?? 0)
            clip.has_file = content.hash != nil
            clip.rich_html = content.html
            clip.has_rich = clip.rich_html != nil
            clip.url = content.kind == "link" ? content.text : nil
            clip.color = content.kind == "color" ? content.text : nil
            return clip
        }
        clip.custom_title = content.isHidden ? envelope.title : item.title.flatMap(\.v)
        clip.title = envelope.link?.title
        clip.name = envelope.name
        clip.mime = envelope.mime
        clip.text = envelope.text
        if envelope.hasTextInFile, (content.size ?? 0) <= 8 * 1024 * 1024, let local = content.hash.flatMap(localFile),
           let key = try? envelope.fileKey() {
            var data = Data()
            if (try? key.decrypt(local, write: { data.append($0) })) != nil { clip.text = String(data: data, encoding: .utf8) }
        }
        clip.has_file = envelope.isFile || clip.text == nil
        clip.size = envelope.size ?? Int64(clip.text?.utf8.count ?? 0)
        clip.url = clip.kind == "link" ? clip.text : nil
        clip.color = clip.kind == "color" ? clip.text : nil
        clip.rich_html = envelope.formats?["html"].flatMap { Data(base64Encoded: $0) }.flatMap { String(data: $0, encoding: .utf8) }
        clip.has_rich = clip.rich_html != nil
        clip.picture = envelope.thumb.flatMap { Data(base64Encoded: $0) }
        return clip
    }

    /// The encrypted file of an item, wherever it is. `nil` for an item that is not encrypted or has no file.
    func sealedFile(_ id: String) throws -> SealedFile? {
        guard let now = try snapshot(id), now.content.isLocked, now.content.isFile, let hash = now.content.hash else { return nil }
        return SealedFile(uid: now.item.uid, hash: hash, size: now.content.size ?? 0)
    }

    /// A readable copy in a folder that is wiped on locking and on start.
    func readableCopy(_ id: String, in folder: URL) throws -> URL {
        guard let now = try snapshot(id), now.content.isLocked else { throw LockedError.gone }
        let envelope = try unbox(now.content)
        guard let hash = now.content.hash, let local = localFile(hash) else { throw LockedError.elsewhere }
        let directory = folder.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                attributes: [.protectionKey: FileProtectionType.complete])
        let target = directory.appendingPathComponent(safeName(envelope.name ?? "Note.txt"))
        do { try envelope.fileKey().decrypt(local, to: target, protection: .complete) }
        catch {
            try? FileManager.default.removeItem(at: directory)
            throw error
        }
        return target
    }

    /// A small picture for the card, at most 32 KiB.
    static func thumbnail(_ file: URL) -> Data? {
        autoreleasepool {
            guard let source = CGImageSourceCreateWithURL(file as CFURL, [kCGImageSourceShouldCache: false] as CFDictionary) else { return nil }
            for (pixels, quality) in [(480, 0.6), (320, 0.55), (200, 0.5), (120, 0.4)] {
                let options: [CFString: Any] = [kCGImageSourceCreateThumbnailFromImageAlways: true,
                                                kCGImageSourceThumbnailMaxPixelSize: pixels,
                                                kCGImageSourceCreateThumbnailWithTransform: true]
                guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) else { return nil }
                let data = NSMutableData()
                guard let jpeg = CGImageDestinationCreateWithData(data, UTType.jpeg.identifier as CFString, 1, nil) else { return nil }
                CGImageDestinationAddImage(jpeg, image, [kCGImageDestinationLossyCompressionQuality: quality] as CFDictionary)
                if CGImageDestinationFinalize(jpeg), data.length <= 32 * 1024 { return data as Data }
            }
            return nil
        }
    }
}
