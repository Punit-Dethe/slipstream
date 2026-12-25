import CryptoKit
import Darwin
import Foundation
import SQLite3

final class LibraryDatabase {
    let handle: OpaquePointer
    private let transient = unsafeBitCast(-1, to: sqlite3_destructor_type.self)

    init(_ url: URL) throws {
        var db: OpaquePointer?
        let status = sqlite3_open_v2(url.path, &db, SQLITE_OPEN_CREATE | SQLITE_OPEN_READWRITE | SQLITE_OPEN_FULLMUTEX, nil)
        guard status == SQLITE_OK, let db else {
            if let db { sqlite3_close(db) }
            throw LANError(status: 0, code: "storage")
        }
        handle = db
        sqlite3_busy_timeout(handle, 5_000)
        try exec("PRAGMA journal_mode=WAL")
        // What is replaced or removed, such as an item that was just locked, does not stay in unused parts of the file.
        try exec("PRAGMA secure_delete=ON")
        try exec("""
            CREATE TABLE IF NOT EXISTS records (
                kind INTEGER NOT NULL, id TEXT NOT NULL, revision INTEGER NOT NULL, body BLOB NOT NULL,
                PRIMARY KEY(kind, id)
            );
            CREATE INDEX IF NOT EXISTS records_revision ON records(kind, revision);
            """)
        // The log may still hold the readable form of what was encrypted just before the app was closed.
        sqlite3_busy_timeout(handle, 0)
        try? exec("PRAGMA wal_checkpoint(TRUNCATE)")
        sqlite3_busy_timeout(handle, 5_000)
    }

    deinit { sqlite3_close(handle) }

    func exec(_ sql: String) throws {
        guard sqlite3_exec(handle, sql, nil, nil, nil) == SQLITE_OK else {
            throw LANError(status: 0, code: "storage")
        }
    }

    func dataVersion() throws -> Int64 {
        var statement: OpaquePointer?
        guard sqlite3_prepare_v2(handle, "PRAGMA data_version", -1, &statement, nil) == SQLITE_OK,
              let statement else { throw LANError(status: 0, code: "storage") }
        defer { sqlite3_finalize(statement) }
        guard sqlite3_step(statement) == SQLITE_ROW else { throw LANError(status: 0, code: "storage") }
        return sqlite3_column_int64(statement, 0)
    }

    /// Leaves nothing readable of earlier rows in unused pages and in the log. Another process may hold the file, so
    /// this is worth another try later.
    @discardableResult
    func purge() -> Bool {
        let done = (try? exec("VACUUM")) != nil
        try? exec("PRAGMA wal_checkpoint(TRUNCATE)")
        return done
    }

    func transaction<T>(writing: Bool = true, _ block: () throws -> T) throws -> T {
        try exec(writing ? "BEGIN IMMEDIATE" : "BEGIN")
        do {
            let result = try block()
            try exec("COMMIT")
            return result
        } catch {
            try? exec("ROLLBACK")
            throw error
        }
    }

    func row(_ kind: Int32, id: String) throws -> Data? {
        var statement: OpaquePointer?
        guard sqlite3_prepare_v2(handle, "SELECT body FROM records WHERE kind=? AND id=?", -1, &statement, nil) == SQLITE_OK,
              let statement else { throw LANError(status: 0, code: "storage") }
        defer { sqlite3_finalize(statement) }
        sqlite3_bind_int(statement, 1, kind)
        sqlite3_bind_text(statement, 2, id, -1, transient)
        let status = sqlite3_step(statement)
        if status == SQLITE_DONE { return nil }
        guard status == SQLITE_ROW, let bytes = sqlite3_column_blob(statement, 0) else {
            throw LANError(status: 0, code: "storage")
        }
        return Data(bytes: bytes, count: Int(sqlite3_column_bytes(statement, 0)))
    }

    func rows(_ kind: Int32, after revision: Int64 = -1) throws -> [Data] {
        var statement: OpaquePointer?
        guard sqlite3_prepare_v2(handle, "SELECT body FROM records WHERE kind=? AND revision>?", -1, &statement, nil) == SQLITE_OK,
              let statement else { throw LANError(status: 0, code: "storage") }
        defer { sqlite3_finalize(statement) }
        sqlite3_bind_int(statement, 1, kind)
        sqlite3_bind_int64(statement, 2, revision)
        var result: [Data] = []
        var status = sqlite3_step(statement)
        while status == SQLITE_ROW {
            if let bytes = sqlite3_column_blob(statement, 0) {
                result.append(Data(bytes: bytes, count: Int(sqlite3_column_bytes(statement, 0))))
            }
            status = sqlite3_step(statement)
        }
        guard status == SQLITE_DONE else { throw LANError(status: 0, code: "storage") }
        return result
    }

    func ids(_ kind: Int32, after revision: Int64) throws -> [String] {
        try recordIDs(kind, tail: "revision > ?", revision: revision)
    }

    func ids(_ kind: Int32, inRevisions revisions: Set<Int>) throws -> [String] {
        guard !revisions.isEmpty else { return [] }
        let list = revisions.sorted().map(String.init).joined(separator: ",")
        return try recordIDs(kind, tail: "revision IN (\(list))")
    }

    private func recordIDs(_ kind: Int32, tail: String, revision: Int64? = nil) throws -> [String] {
        var statement: OpaquePointer?
        guard sqlite3_prepare_v2(handle, "SELECT id FROM records WHERE kind=? AND \(tail) ORDER BY id", -1, &statement, nil) == SQLITE_OK,
              let statement else { throw LANError(status: 0, code: "storage") }
        defer { sqlite3_finalize(statement) }
        sqlite3_bind_int(statement, 1, kind)
        if let revision { sqlite3_bind_int64(statement, 2, revision) }
        var result: [String] = []
        var status = sqlite3_step(statement)
        while status == SQLITE_ROW {
            if let text = sqlite3_column_text(statement, 0) { result.append(String(cString: text)) }
            status = sqlite3_step(statement)
        }
        guard status == SQLITE_DONE else { throw LANError(status: 0, code: "storage") }
        return result
    }

    func put<T: Encodable>(_ value: T, kind: Int32, id: String, revision: Int64) throws {
        let data = try JSONEncoder().encode(value)
        try write("INSERT OR REPLACE INTO records(kind,id,revision,body) VALUES(?,?,?,?)",
                  kind: kind, id: id, revision: revision, data: data)
    }

    func remove(kind: Int32, id: String) throws {
        try write("DELETE FROM records WHERE kind=? AND id=?", kind: kind, id: id)
    }

    private func write(_ sql: String, kind: Int32, id: String, revision: Int64 = 0, data: Data? = nil) throws {
        var statement: OpaquePointer?
        guard sqlite3_prepare_v2(handle, sql, -1, &statement, nil) == SQLITE_OK, let statement else {
            throw LANError(status: 0, code: "storage")
        }
        defer { sqlite3_finalize(statement) }
        sqlite3_bind_int(statement, 1, kind)
        sqlite3_bind_text(statement, 2, id, -1, transient)
        if let data {
            sqlite3_bind_int64(statement, 3, revision)
            _ = data.withUnsafeBytes { sqlite3_bind_blob(statement, 4, $0.baseAddress, Int32($0.count), transient) }
        }
        guard sqlite3_step(statement) == SQLITE_DONE else { throw LANError(status: 0, code: "storage") }
    }
}

struct LibraryStore {
    struct Progress: Codable, Equatable {
        var pull: String?
        var pushed: Int64 = 0
        var wants: Set<String> = []
    }

    struct Metadata: Codable, Equatable {
        var clock = LibraryClock()
        var revision: Int64 = 0
        var migrated = false
        var legacyCollections: [String: String] = [:]
        var legacyItems: [String: String] = [:]
        var imported: Set<String> = []
        var hiddenHistory: Set<String>? = nil
        var privateCollections: Set<String>? = nil
        var cloudRemerge: Int64? = nil
        /// Keys of locked collections that this phone holds: the vault id and the public half.
        var vaults: [String: Data]? = nil
        /// Who is asked again for a key that could not be kept: computers by id, and Google Drive.
        var keysMissing: Set<String>? = nil
        /// Readable files that stay until their encrypted form is here, by item.
        var readable: [String: String]? = nil
        /// Set once this version of the app has read everything from the start: earlier ones passed over locks.
        var knowsLocks: Bool? = nil

        /// New content is sealed for the key with the smallest id.
        var sealingKey: Data? { vaults?.min { $0.key < $1.key }?.value }
    }

    static let driveSource = "drive"

    final class Engine {
        let lock = NSLock()
        let url: URL
        let replica: String
        let writer: String
        var db: LibraryDatabase?
        var dataVersion: Int64 = -1
        var state: LibraryState?
        var meta: Metadata?
        var shelf: Shelf?
        /// Something readable was replaced by its encrypted form.
        var purgeDue = false

        init(url: URL, replica: String, writer: String) {
            self.url = url
            self.replica = replica
            self.writer = writer
        }

        func database() throws -> LibraryDatabase {
            if let db { return db }
            let opened = try LibraryDatabase(url)
            db = opened
            return opened
        }

        func invalidate() {
            dataVersion = -1
            state = nil
            meta = nil
            shelf = nil
        }

        func ensureLoaded(db: LibraryDatabase) throws {
            let version = try db.dataVersion()
            if state != nil, meta != nil, shelf != nil, dataVersion == version { return }
            let decoder = JSONDecoder()
            let loadedMeta = try db.row(LibraryStore.metadata, id: "local")
                .map { try decoder.decode(Metadata.self, from: $0) } ?? Metadata()
            let collections = try db.rows(LibraryStore.collection).map { try decoder.decode(LibraryCollection.self, from: $0) }
            let items = try db.rows(LibraryStore.item).map { try decoder.decode(LibraryItem.self, from: $0) }
            var loadedState = LibraryState(replica: replica, writer: writer, clock: loadedMeta.clock,
                collections: Dictionary(uniqueKeysWithValues: collections.map { ($0.uid, $0) }),
                items: Dictionary(uniqueKeysWithValues: items.map { ($0.uid, $0) }))
            loadedState.index()
            loadedState.hasKey = loadedMeta.vaults?.isEmpty == false
            loadedState.privateCollections = Set((loadedMeta.privateCollections ?? []).map(loadedState.collectionIndex.resolve))
            meta = loadedMeta
            state = loadedState
            shelf = LibraryStore.project(loadedState, meta: loadedMeta)
            dataVersion = version
        }
    }

    let disk: Disk
    let writer: String
    let replica: String
    let keys: VaultKeys
    let engine: Engine
    private static let collection: Int32 = 1
    private static let item: Int32 = 2
    private static let metadata: Int32 = 3
    private static let progress: Int32 = 4

    init(disk: Disk, writer: String, keys: VaultKeys = KeychainVaultKeys.shared) {
        self.disk = disk
        self.keys = keys
        self.writer = writer
        let raw = String(disk.root.lastPathComponent.lowercased().filter { $0 != "-" })
        let replicaID = matches(raw, #"^[0-9a-f]{32}$"#)
            ? raw
            : String(hex(SHA256.hash(data: Data(disk.root.path.utf8))).prefix(32))
        self.replica = replicaID
        self.engine = Engine(url: disk.root.appendingPathComponent("library.sqlite"), replica: replicaID, writer: writer)
    }

    private func metadata(_ db: LibraryDatabase) throws -> Metadata {
        try db.row(Self.metadata, id: "local").map { try JSONDecoder().decode(Metadata.self, from: $0) } ?? Metadata()
    }

    func update<T>(_ change: (inout LibraryState, inout Metadata, LibraryDatabase) throws -> (T, LibraryDelta)) throws -> T {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        do {
            return try db.transaction {
                try engine.ensureLoaded(db: db)
                var nextState = engine.state!
                var nextMeta = engine.meta!
                var nextShelf = engine.shelf!
                let previousMeta = nextMeta
                // Relinquish cached references so Dictionary mutations happen in place without CoW copies.
                engine.state = nil
                engine.shelf = nil

                let (result, delta) = try change(&nextState, &nextMeta, db)
                nextState.hasKey = nextMeta.vaults?.isEmpty == false
                if !delta.isEmpty { nextMeta.revision += 1 }
                for id in delta.collectionsRemoved { try db.remove(kind: Self.collection, id: id) }
                for id in delta.itemsRemoved { try db.remove(kind: Self.item, id: id) }
                for id in delta.collectionsChanged {
                    if let row = nextState.collections[id] {
                        try db.put(row, kind: Self.collection, id: id, revision: nextMeta.revision)
                    }
                }
                for id in delta.itemsChanged {
                    if let row = nextState.items[id] {
                        try db.put(row, kind: Self.item, id: id, revision: nextMeta.revision)
                    }
                }
                nextMeta.clock = nextState.clock
                if nextMeta != previousMeta {
                    try db.put(nextMeta, kind: Self.metadata, id: "local", revision: 0)
                }

                if !delta.collectionsChanged.isEmpty || !delta.collectionsRemoved.isEmpty
                    || nextMeta.hiddenHistory != previousMeta.hiddenHistory
                    || nextMeta.privateCollections != previousMeta.privateCollections
                    || nextMeta.legacyCollections != previousMeta.legacyCollections
                    || nextMeta.legacyItems != previousMeta.legacyItems {
                    nextShelf = Self.project(nextState, meta: nextMeta)
                } else if !delta.itemsChanged.isEmpty || !delta.itemsRemoved.isEmpty {
                    Self.applyItemDelta(delta, state: nextState, meta: nextMeta, shelf: &nextShelf)
                }
                engine.state = nextState
                engine.meta = nextMeta
                engine.shelf = nextShelf
                engine.dataVersion = try db.dataVersion()
                return result
            }
        } catch {
            engine.invalidate()
            throw error
        }
    }

    func read<T>(_ body: (LibraryState, Metadata) throws -> T) throws -> T {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        return try db.transaction(writing: false) {
            try engine.ensureLoaded(db: db)
            return try body(engine.state!, engine.meta!)
        }
    }

    func shelf() throws -> Shelf {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        return try db.transaction(writing: false) {
            try engine.ensureLoaded(db: db)
            return engine.shelf!
        }
    }

    static func localIDs(_ legacy: [String: String], index: LibraryIndex) -> [String: String] {
        guard !legacy.isEmpty else { return [:] }
        return legacy.sorted(by: { $0.key < $1.key }).reduce(into: [:]) { result, entry in
            let uid = index.resolve(entry.value)
            if result[uid] == nil { result[uid] = entry.key }
        }
    }

    /// Items hidden from All here before being in All was a stamped membership.
    static func hidden(_ state: LibraryState, meta: Metadata) -> Set<String> {
        Set((meta.hiddenHistory ?? []).map(state.itemIndex.resolve))
    }

    private static func project(_ state: LibraryState, meta: Metadata) -> Shelf {
        state.shelf(collectionIDs: localIDs(meta.legacyCollections, index: state.collectionIndex),
                    itemIDs: localIDs(meta.legacyItems, index: state.itemIndex), hidden: Self.hidden(state, meta: meta))
    }

    private static func applyItemDelta(_ delta: LibraryDelta, state: LibraryState, meta: Metadata, shelf: inout Shelf) {
        let colIDs = localIDs(meta.legacyCollections, index: state.collectionIndex)
        let itemIDs = localIDs(meta.legacyItems, index: state.itemIndex)
        let hiddenItems = Self.hidden(state, meta: meta)
        for removed in delta.itemsRemoved {
            shelf.items[itemIDs[removed] ?? removed] = nil
        }
        for uid in delta.itemsChanged {
            let localID = itemIDs[uid] ?? uid
            if let row = state.items[uid] {
                for alias in row.aliases ?? [] {
                    let aliasLocal = itemIDs[alias] ?? alias
                    if aliasLocal != localID { shelf.items[aliasLocal] = nil }
                }
                if let (id, clip) = state.projectClip(row, categories: shelf.categories, collectionIDs: colIDs,
                                                      itemIDs: itemIDs, hidden: hiddenItems.contains(uid)) {
                    shelf.items[id] = clip
                } else {
                    shelf.items[localID] = nil
                }
            } else {
                shelf.items[localID] = nil
            }
        }
    }

    func revision() throws -> Int64 {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        let version = try db.dataVersion()
        if let meta = engine.meta, engine.dataVersion == version { return meta.revision }
        return try metadata(db).revision
    }

    /// Pulls a fast stored library clock back to the hub-corrected time (matching Rust `set_library_clock_offset`).
    func applyClockOffset(_ offset: Int64, now: Date = Date()) throws {
        if SharedConfig.clockOffset != offset { SharedConfig.clockOffset = offset }
        let corrected = Int64(now.timeIntervalSince1970 * 1_000) + offset
        let _: Void = try update { state, _, _ in
            if state.clock.millis > corrected + 2_000 {
                state.clock = LibraryClock(millis: max(0, corrected), counter: 0)
            }
            return ((), LibraryDelta())
        }
    }

    func cloudRemergeGeneration() throws -> Int64 {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        let version = try db.dataVersion()
        if let meta = engine.meta, engine.dataVersion == version { return meta.cloudRemerge ?? 0 }
        return try metadata(db).cloudRemerge ?? 0
    }

    /// Which memberships of a record in Drive count, by canonical uid. An encrypted item also counts in a collection
    /// whose backup was turned off after it was put there (docs/LOCKED_COLLECTIONS.md).
    func cloudMembershipFilter() throws -> (_ uid: String, _ member: Field<Bool>, _ encrypted: Bool) -> String? {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        return try db.transaction(writing: false) {
            try engine.ensureLoaded(db: db)
            guard let state = engine.state else { return { uid, _, _ in uid } }
            let aliases = state.collectionIndex.aliases
            let privateSet = state.privateCollections
            var allowed = Set(state.collections.values
                .filter { $0.name != nil && $0.cloud?.v != false && !privateSet.contains($0.uid) }
                .map(\.uid))
            if state.backedUp(LibraryState.allUID) && !privateSet.contains(LibraryState.allUID) {
                allowed.insert(LibraryState.allUID)
            }
            let kept = state.collections.values.reduce(into: [String: String]()) { result, row in
                if let cloud = row.cloud, !row.removedFromDrive, !privateSet.contains(row.uid) { result[row.uid] = cloud.t }
            }
            return { uid, member, encrypted in
                let canonical = aliases[uid] ?? uid
                if allowed.contains(canonical) { return canonical }
                return encrypted && kept[canonical].map { member.t < $0 } == true ? canonical : nil
            }
        }
    }

    func legacyID(for uid: String) throws -> String? {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        return try db.transaction(writing: false) {
            try engine.ensureLoaded(db: db)
            guard let meta = engine.meta, let state = engine.state, !meta.legacyItems.isEmpty else { return nil }
            return meta.legacyItems.first(where: { state.itemIndex.resolve($0.value) == uid })?.key
        }
    }

    func apply(_ page: LibraryPage, from computer: String, since: String?) throws -> Bool {
        guard page.v == 1 else { throw LANError(status: 0, code: "incompatible") }
        if page.collections.isEmpty, page.items.isEmpty {
            try changeProgress(computer) {
                guard $0.pull == since else { return }
                if page.full { $0.pushed = 0 }
                $0.pull = page.cursor
            }
            return false
        }
        return try update { state, meta, db in
            var progress = try self.progress(computer, db: db)
            guard progress.pull == since else { return (false, LibraryDelta()) }
            let keys = meta.vaults
            let page = takeKeys(from: page, source: computer, meta: &meta)
            let before = Self.readableFiles(page, state: state)
            let delta = state.applyTracking(page, hidden: Self.hidden(state, meta: meta))
            keepReadable(before, state: state, meta: &meta)
            if page.full { progress.pushed = 0 }
            progress.pull = page.cursor
            try save(progress, computer: computer, db: db)
            return (!delta.isEmpty || keys != meta.vaults, delta)
        }
    }

    func applyCloud(collections: [LibraryCollection], items: [LibraryItem], identities: Set<String>,
                    cloudItems: Set<String> = []) throws {
        let page = LibraryPage(cursor: "", full: false, more: false, collections: collections, items: items)
        let _: Void = try update { state, meta, _ in
            let page = takeKeys(from: page, source: Self.driveSource, meta: &meta)
            let before = Self.readableFiles(page, state: state)
            let delta = state.applyTracking(page, cloudCollections: identities, cloudItems: cloudItems,
                                            hidden: Self.hidden(state, meta: meta))
            keepReadable(before, state: state, meta: &meta)
            return ((), delta)
        }
    }

    func isPrivateCategory(_ id: String) throws -> Bool {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        return try db.transaction(writing: false) {
            try engine.ensureLoaded(db: db)
            guard let state = engine.state, let meta = engine.meta else { return false }
            return state.isPrivate(meta.legacyCollections[id] ?? id)
        }
    }

    func withheldCloudUIDs(collections: Bool, candidates: [String]) throws -> Set<String> {
        guard !candidates.isEmpty else { return [] }
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        return try db.transaction(writing: false) {
            try engine.ensureLoaded(db: db)
            guard let state = engine.state else { return [] }
            var result: Set<String> = []
            if collections {
                for uid in candidates {
                    let resolved = state.collectionIndex.resolve(uid)
                    if state.collections[resolved] != nil, state.isPrivate(resolved) {
                        result.insert(uid)
                    }
                }
            } else {
                for uid in candidates {
                    let resolved = state.itemIndex.resolve(uid)
                    if let local = state.items[resolved], state.isWithheldForCloud(local) {
                        result.insert(uid)
                    }
                }
            }
            return result
        }
    }

    func visitCloudRows(collections: Bool, ids: [String]? = nil, after revision: Int64? = nil, route: SyncRoute = .drive,
                        collection: (LibraryCollection) throws -> Void,
                        item: (LibraryItem) throws -> Void) throws {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        try db.transaction(writing: false) {
            try engine.ensureLoaded(db: db)
            guard let state = engine.state else { return }
            if collections {
                let selected = try ids ?? revision.map { try db.ids(Self.collection, after: $0) } ?? state.collections.keys.sorted()
                for uid in selected {
                    if let stored = state.collections[uid], !state.isPrivate(uid) {
                        let row = try withKeys(stored)
                        if !row.stamps.isEmpty { try collection(row.forCloud) }
                    }
                }
            } else {
                let selected = try ids ?? revision.map { try db.ids(Self.item, after: $0) } ?? state.items.keys.sorted()
                for uid in selected {
                    guard let stored = state.items[uid], let row = state.outgoing(stored, route: route) else { continue }
                    if !row.stamps.isEmpty, row.membership?.isEmpty == false || row.suppressed { try item(row) }
                }
            }
        }
    }

    /// Collection uids, aliases included, whose backup was turned off with "Remove it from Drive" on any device. A later
    /// change of that switch by anyone ends it.
    func driveRemovals() throws -> Set<String> {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        return try db.transaction(writing: false) {
            try engine.ensureLoaded(db: db)
            guard let state = engine.state else { return [] }
            var result: Set<String> = []
            for row in state.collections.values where row.removedFromDrive {
                result.insert(row.uid)
                result.formUnion(row.aliases ?? [])
            }
            return result
        }
    }

    /// How many changes made here no other device is known to have: newer than everything any computer took over the
    /// local network and, when given, than the last revision written to Drive completely.
    func unsyncedChanges(driveRevision: Int64? = nil) throws -> Int {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        return try db.transaction(writing: false) {
            try engine.ensureLoaded(db: db)
            guard let state = engine.state else { return 0 }
            let decoder = JSONDecoder()
            let taken = try db.rows(Self.progress).map { try decoder.decode(ComputerProgress.self, from: $0).progress.pushed }
                .max() ?? 0
            let afterDrive = try driveRevision.map { revision in
                (Set(try db.ids(Self.collection, after: revision)), Set(try db.ids(Self.item, after: revision)))
            }
            let own = String(writer.prefix(16))
            var count = 0
            for uid in try db.ids(Self.collection, after: taken) {
                guard let row = state.collections[uid], !state.isPrivate(uid), row.stamps.max()?.hasSuffix(own) == true,
                      afterDrive?.0.contains(uid) != false else { continue }
                count += 1
            }
            for uid in try db.ids(Self.item, after: taken) {
                guard let row = state.items[uid], state.outgoing(row, route: .lan) != nil,
                      row.stamps.max()?.hasSuffix(own) == true else { continue }
                if let afterDrive, !afterDrive.1.contains(uid), state.outgoing(row, route: .drive) != nil { continue }
                count += 1
            }
            return count
        }
    }

    private func progress(_ computer: String, db: LibraryDatabase) throws -> Progress {
        // Progress is kept in one row per computer so updating a cursor never rewrites library records.
        guard let data = try db.row(Self.progress, id: computer) else { return Progress() }
        return try JSONDecoder().decode(ComputerProgress.self, from: data).progress
    }

    private struct ComputerProgress: Codable {
        var id: String
        var progress: Progress
    }

    private func save(_ progress: Progress, computer: String, db: LibraryDatabase) throws {
        try db.put(ComputerProgress(id: computer, progress: progress), kind: Self.progress, id: computer, revision: 0)
    }

    func progress(_ computer: String) throws -> Progress {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        return try progress(computer, db: try engine.database())
    }

    func changeProgress(_ computer: String, _ change: (inout Progress) -> Void) throws {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        try db.transaction {
            let previous = try self.progress(computer, db: db)
            var next = previous
            change(&next)
            if previous != next { try save(next, computer: computer, db: db) }
        }
    }

    func resetLinks() throws {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        try engine.database().exec("DELETE FROM records WHERE kind=4")
    }

    /// What a computer has not been told since `revision`. Only the ids, so a first exchange needs no second copy of the library.
    struct Outgoing {
        let revision: Int64
        fileprivate var collections, items: ArraySlice<String>
        /// The share extension has no keys to send. The app tells this computer everything again.
        fileprivate(set) var withoutKeys = false
        var isEmpty: Bool { collections.isEmpty && items.isEmpty }
    }

    func outgoing(after revision: Int64) throws -> Outgoing {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        return try db.transaction(writing: false) {
            Outgoing(revision: try metadata(db).revision, collections: try db.ids(Self.collection, after: revision)[...],
                     items: try db.ids(Self.item, after: revision)[...])
        }
    }

    /// Takes the next page out of `rest`, collections first. A record changed meanwhile goes out as it is now, and once more later.
    func nextPage(_ rest: inout Outgoing, limit: Int = 500, maxBytes: Int = 4 * 1024 * 1024) throws -> ([LibraryCollection], [LibraryItem]) {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        return try db.transaction(writing: false) {
            try engine.ensureLoaded(db: db)
            guard let state = engine.state else { return ([], []) }
            var collections: [LibraryCollection] = []
            var items: [LibraryItem] = []
            while collections.count < limit, let id = rest.collections.first {
                rest.collections.removeFirst()
                if !state.isPrivate(id), let row = state.collections[id] {
                    if id == LibraryState.vaultUID, !keys.holdsPrivateKeys {
                        rest.withoutKeys = true
                        continue
                    }
                    collections.append(try withKeys(row))
                }
            }
            var bytes = 0
            while collections.count + items.count < limit, let id = rest.items.first {
                if let body = try db.row(Self.item, id: id) {
                    if !items.isEmpty, bytes + body.count > maxBytes { break }
                    if let stored = state.items[id], var row = state.outgoing(stored, route: .lan) {
                        bytes += body.count
                        // Cloud stores long text inline. LAN peers expect it through the blob endpoint.
                        if var content = row.content, let text = content.v.text, text.utf8.count > 64 * 1024 {
                            let bytes = Data(text.utf8)
                            let hash = hex(SHA256.hash(data: bytes))
                            let file = blob(hash)
                            if !FileManager.default.fileExists(atPath: file.path) {
                                try FileManager.default.createDirectory(at: file.deletingLastPathComponent(),
                                                                       withIntermediateDirectories: true)
                                try bytes.write(to: file, options: .atomic)
                            }
                            content.v.text = nil
                            content.v.sha256 = hash
                            content.v.size = Int64(bytes.count)
                            row.content = content
                        }
                        items.append(row)
                    }
                }
                rest.items.removeFirst()
            }
            return (collections, items)
        }
    }

    func blob(_ hash: String) -> URL { disk.root.appendingPathComponent("blobs").appendingPathComponent(hash) }
    func awaiting(_ hash: String) -> URL { disk.root.appendingPathComponent("unsent").appendingPathComponent(hash) }

    /// This device's copy of a file, if it has one.
    func localFile(_ hash: String) -> URL? {
        [awaiting(hash), blob(hash)].first { FileManager.default.fileExists(atPath: $0.path) }
    }

    /// Everything a saved copy holds: every record, private collections included, and which collections are private.
    struct CopyContents: Codable, Equatable {
        var collections: [LibraryCollection]
        var items: [LibraryItem]
        var privateCollections: [String]
        /// The keys of locked collections, sealed so that only this phone can read them.
        var keys: Data? = nil
    }

    func copyContents() throws -> CopyContents {
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        return try db.transaction(writing: false) {
            try engine.ensureLoaded(db: db)
            guard let state = engine.state else { return CopyContents(collections: [], items: [], privateCollections: []) }
            return CopyContents(collections: state.collections.values.sorted { $0.uid < $1.uid },
                                items: state.items.values.sorted { $0.uid < $1.uid },
                                privateCollections: state.privateCollections.sorted(),
                                keys: try sealedKeys(engine.meta?.vaults ?? [:]))
        }
    }

    /// Replaces this device's library with a saved copy. `file` writes the copy's file for a hash to the given place,
    /// and says whether it held a good one. Restored files wait to be offered to your devices.
    func restore(_ contents: CopyContents, file: (_ hash: String, _ target: URL) throws -> Bool) throws {
        let files = FileManager.default
        let stagingRoot = disk.root.appendingPathComponent(".restore-\(UUID().uuidString)", isDirectory: true)
        try files.createDirectory(at: stagingRoot, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: stagingRoot) }
        var hasFiles = false
        for hash in Set(contents.items.compactMap { $0.content?.v.hash }).sorted() {
            let target = stagingRoot.appendingPathComponent(hash)
            let staging = stagingRoot.appendingPathComponent(".tmp-\(UUID().uuidString)")
            defer { try? files.removeItem(at: staging) }
            if try file(hash, staging) {
                try files.moveItem(at: staging, to: target)
                hasFiles = true
            }
        }
        try update { state, meta, db in
            let now = LibraryClock.wallTime()
            var next = LibraryState(replica: replica, writer: writer, clock: state.clock)
            meta.vaults = nil
            meta.keysMissing = nil
            meta.readable = nil
            for key in openKeys(contents.keys) where (try? keys.save(key)) != nil {
                meta.vaults = (meta.vaults ?? [:]).merging([key.id: key.publicKey]) { $1 }
            }
            for var row in contents.collections {
                if row.uid == LibraryState.vaultUID {
                    // A key that this phone could not bring back comes with the next sync.
                    row.vault = row.withoutKeys.vault?.filter { meta.vaults?[String($0.key.dropFirst(VaultKey.field.count))] != nil }
                    if row.vault?.isEmpty != false { continue }
                }
                for stamp in row.stamps { next.clock.observe(stamp, now: now) }
                next.collections[row.uid] = row
            }
            for row in contents.items {
                for stamp in row.stamps { next.clock.observe(stamp, now: now) }
                next.items[row.uid] = row
            }
            next.index()
            next.privateCollections = Set(contents.privateCollections.map(next.collectionIndex.resolve))
            var delta = LibraryDelta()
            delta.collectionsChanged = Set(next.collections.keys)
            delta.collectionsRemoved = Set(state.collections.keys).subtracting(delta.collectionsChanged)
            delta.itemsChanged = Set(next.items.keys)
            delta.itemsRemoved = Set(state.items.keys).subtracting(delta.itemsChanged)
            state = next
            meta.migrated = true
            meta.privateCollections = next.privateCollections.isEmpty ? nil : next.privateCollections
            meta.hiddenHistory = nil
            meta.legacyCollections = [:]
            meta.legacyItems = [:]
            try db.exec("DELETE FROM records WHERE kind=4")
            return ((), delta)
        }
        for name in ["blobs", "unsent", "cache"] {
            try? files.removeItem(at: disk.root.appendingPathComponent(name))
        }
        try files.createDirectory(at: disk.root.appendingPathComponent("cache"), withIntermediateDirectories: true)
        if hasFiles {
            try files.moveItem(at: stagingRoot, to: disk.root.appendingPathComponent("unsent"))
        }
    }

    /// Items whose file no computer is known to have yet.
    func unsent() throws -> [LibraryItem] {
        let directory = disk.root.appendingPathComponent("unsent").path
        let hashes = Set((try? FileManager.default.contentsOfDirectory(atPath: directory)) ?? [])
        guard !hashes.isEmpty else { return [] }
        engine.lock.lock()
        defer { engine.lock.unlock() }
        let db = try engine.database()
        return try db.transaction(writing: false) {
            try engine.ensureLoaded(db: db)
            guard let state = engine.state else { return [] }
            return state.items.values
                .compactMap { state.outgoing($0, route: .lan) }
                .filter { $0.content?.v.hash.map(hashes.contains) == true }
                .sorted { $0.uid < $1.uid }
        }
    }

    func keep(_ hash: String, file: URL, pending: Bool) throws {
        let target = pending ? awaiting(hash) : blob(hash)
        let files = FileManager.default
        try files.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
        if !files.fileExists(atPath: target.path) {
            let staging = target.deletingLastPathComponent().appendingPathComponent(UUID().uuidString)
            defer { try? files.removeItem(at: staging) }
            try files.copyItem(at: file, to: staging)
            do { try files.moveItem(at: staging, to: target) }
            catch { if !files.fileExists(atPath: target.path) { throw error } }
        }
    }

    func confirm(_ hash: String) throws {
        let pending = awaiting(hash)
        let target = blob(hash)
        let files = FileManager.default
        guard files.fileExists(atPath: pending.path) else { return }
        try files.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
        do { try files.linkItem(at: pending, to: target) }
        catch { if !files.fileExists(atPath: target.path) { throw error } }
        try? files.removeItem(at: pending)
    }

    func namedBlob(_ file: URL, for clip: Clip, hash: String) throws -> URL {
        let name = safeName(clip.name ?? (["text", "link", "color"].contains(clip.kind) ? "Note.txt" : "Item"))
        let target = disk.root.appendingPathComponent("cache").appendingPathComponent(wireEncode(clip.id))
            .appendingPathComponent(hash).appendingPathComponent(name)
        let files = FileManager.default
        try files.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
        if !files.fileExists(atPath: target.path) {
            do { try files.linkItem(at: file, to: target) }
            catch { if !files.fileExists(atPath: target.path) { throw error } }
        }
        return target
    }

    func migrate() throws {
        try readLocksFromTheStart()
        let jobs = try disk.queued().filter { $0.category != nil || $0.mutation != nil }
        let alreadyDone: Bool = try {
            engine.lock.lock()
            defer { engine.lock.unlock() }
            let db = try engine.database()
            let current = try metadata(db)
            return current.migrated && jobs.allSatisfy { current.imported.contains($0.id) }
        }()
        if alreadyDone {
            for job in jobs { try? FileManager.default.removeItem(at: disk.jobDirectory(job.id)) }
            return
        }
        var importedIDs: Set<String> = []
        try update { state, meta, db in
            var delta = LibraryDelta()
            if !meta.migrated {
                let mirror = disk.load(Shelf.self, "shelf.json", fallback: Shelf())
                // Mirrored PC records get timestamp 0 so the PC's real stamps and hashes win on first group sync,
                // while pending offline jobs below carry their actual edit timestamps.
                let baseline = LibraryClock.at(0, 0, writer)
                let categories = mirror.categories.values.sorted { $0.id < $1.id }.map { category in
                    let id = newID()
                    meta.legacyCollections[category.id] = id
                    return LibraryCollection(uid: id, name: Field(v: category.name, t: baseline),
                        color: Field(v: category.color, t: baseline),
                        order: Field(v: max(0, category.order * 1_000), t: baseline),
                        deleted: Field(v: false, t: baseline), sources: [replica: id])
                }
                let items = try mirror.items.values.sorted { $0.id < $1.id }.map { item in
                    let id = matches(item.id, #"^it-[0-9]+-[0-9a-f]{12}$"#) ? item.id : newID()
                    meta.legacyItems[item.id] = id
                    var hash: String?
                    if item.has_file {
                        let dir = disk.root.appendingPathComponent("cache").appendingPathComponent(wireEncode(item.id))
                            .appendingPathComponent(String(item.updated))
                        let name = safeName(item.name ?? (item.text != nil ? "Note.txt" : "Item"))
                        let file = dir.appendingPathComponent(name)
                        if let digest = try? fileDigest(file), digest.size == item.size {
                            hash = digest.sha
                            try keep(digest.sha, file: file, pending: false)
                        }
                    }
                    let kind = item.kind == "code" ? "text" : item.kind
                    let formats = item.rich_html.map { JSONValue.object(["html": .string(Data($0.utf8).base64EncodedString())]) }
                    let content = LibraryContent(kind: kind, text: hash == nil ? item.text : nil, formats: formats,
                        name: item.name, mime: item.mime, size: item.size, sha256: hash)
                    let memberships = item.effectiveCategories.compactMap { meta.legacyCollections[$0] }
                    return LibraryItem(uid: id, content: Field(v: content, t: baseline),
                        title: Field(v: item.custom_title ?? item.title, t: baseline),
                        favorite: Field(v: item.favorite, t: baseline),
                        deleted: Field(v: false, t: baseline), membership: Dictionary(uniqueKeysWithValues:
                            memberships.map { ($0, Field(v: true, t: baseline)) }),
                        origin: item.source, meta_t: baseline, created: max(0, item.created))
                }
                let d = state.applyTracking(LibraryPage(cursor: "", full: false, more: false,
                                                        collections: categories, items: items), local: true)
                delta.merge(d)
                meta.migrated = true
            }
            var previousMillis: Int64?
            var counter = 0
            for job in try disk.queued() where job.category != nil || job.mutation != nil {
                guard !meta.imported.contains(job.id) else { continue }
                let time = milliseconds(job.created)
                counter = previousMillis == time ? counter + 1 : 1
                previousMillis = time
                let d = try importJob(job, state: &state, meta: &meta, db: db, historicalCounter: counter)
                delta.merge(d)
                meta.imported.insert(job.id)
            }
            importedIDs = meta.imported
            return ((), delta)
        }
        for job in try disk.queued() where job.category != nil || job.mutation != nil {
            if importedIDs.contains(job.id) { try? FileManager.default.removeItem(at: disk.jobDirectory(job.id)) }
        }
    }

    func edit(_ mutation: Mutation, now: Date = Date()) throws -> Shelf {
        let waiting: [String] = try update { state, meta, db in
            let stamp = state.clock.stamp(writer: writer, now: LibraryClock.adjustedTime(now))
            let (_, delta) = try apply(mutation, state: &state, meta: &meta, db: db, stamp: stamp, historical: false)
            // What was just put into a locked collection is encrypted now. A big file is hidden already and follows.
            let waiting = delta.itemsChanged.count > 32 ? [] : delta.itemsChanged.filter { uid in
                guard let item = state.items[uid], state.awaitsSealing(item) else { return false }
                return (item.content?.v.size ?? 0) <= 16 * 1024 * 1024
            }
            return (waiting.sorted(), delta)
        }
        for uid in waiting { _ = try? settle(uid) }
        return try shelf()
    }

    func add(_ input: [Incoming], category: String?, newName: String? = nil, now: Date = Date()) throws -> Shelf {
        let mutation: Mutation? = try newName.map {
            Mutation(path: "shelf/categories", body: try JSONSerialization.data(withJSONObject: ["name": $0]))
        }
        if mutation == nil, let category, try read({ state, meta in state.isLocked(meta.legacyCollections[category] ?? category) }) {
            return try addLocked(input, category: category, now: now)
        }
        let job = try disk.enqueue(input, category: category ?? "", mutation: mutation, created: now)
        try update { state, meta, db in
            var delta = LibraryDelta()
            if !meta.imported.contains(job.id) {
                delta = try importJob(job, state: &state, meta: &meta, db: db)
                meta.imported.insert(job.id)
            }
            return ((), delta)
        }
        try? FileManager.default.removeItem(at: disk.jobDirectory(job.id))
        return try shelf()
    }

    private func importJob(_ job: Job, state: inout LibraryState, meta: inout Metadata, db: LibraryDatabase,
                           historicalCounter: Int? = nil) throws -> LibraryDelta {
        let time = max(0, historicalCounter == nil ? LibraryClock.adjustedTime(job.created) : milliseconds(job.created))
        let stamp = historicalCounter.map { LibraryClock.at(time, $0, writer) }
            ?? state.clock.stamp(writer: writer, now: time)
        var category = job.category
        var delta = LibraryDelta()
        if let mutation = job.mutation {
            let (created, d) = try apply(mutation, state: &state, meta: &meta, db: db, stamp: stamp,
                                         historical: historicalCounter != nil)
            delta.merge(d)
            category = created ?? category
        }
        guard !job.items.isEmpty, let category else { return delta }
        let id = state.collectionIndex.resolve(meta.legacyCollections[category] ?? category)
        // Every item is also in All, unless its collection is private or keeps its items out of All (Grain).
        var places = [id: Field(v: true, t: stamp)]
        if !state.isPrivate(id) && !LibraryState.excludesFromAll(state.collections[id]?.name?.v) {
            places[LibraryState.allUID] = Field(v: true, t: stamp)
        }
        let rows = try job.items.map { item -> LibraryItem in
            let normalized = item.text.map(normalizedShare)
            let kind = normalized.map { $0.kind == "code" ? "text" : $0.kind }
                ?? (item.mime.hasPrefix("image/") ? "image" : "file")
            let usesBlob = item.text == nil || item.size > 64 * 1024
            if usesBlob { try keep(item.sha256, file: disk.jobDirectory(job.id).appendingPathComponent(item.id), pending: true) }
            let content = LibraryContent(kind: kind, text: usesBlob ? nil : item.text,
                name: item.text == nil ? item.name : nil, mime: item.mime, size: item.size, sha256: usesBlob ? item.sha256 : nil)
            return LibraryItem(uid: item.id.replacingOccurrences(of: "-", with: ""),
                content: Field(v: content, t: stamp), title: Field(v: nil, t: stamp),
                favorite: Field(v: false, t: stamp), deleted: Field(v: false, t: stamp),
                membership: places, origin: SharedConfig.deviceName, meta_t: stamp, created: time)
        }
        let d = state.applyTracking(LibraryPage(cursor: "", full: false, more: false, collections: [], items: rows),
                                    observeClock: historicalCounter != nil, local: true)
        delta.merge(d)
        return delta
    }

    func resetPullCursors(_ db: LibraryDatabase, only: Set<String>? = nil) throws {
        let decoder = JSONDecoder()
        for data in try db.rows(Self.progress) {
            var entry = try decoder.decode(ComputerProgress.self, from: data)
            if let only, !only.contains(entry.id) { continue }
            if entry.progress.pull != nil {
                entry.progress.pull = nil
                try db.put(entry, kind: Self.progress, id: entry.id, revision: 0)
            }
        }
    }

    private func apply(_ mutation: Mutation, state: inout LibraryState, meta: inout Metadata, db: LibraryDatabase,
                       stamp actionStamp: String, historical: Bool) throws -> (String?, LibraryDelta) {
        let body = try mutation.body.flatMap { try JSONSerialization.jsonObject(with: $0) as? [String: Any] } ?? [:]
        let parts = mutation.path.split(separator: "/").map(String.init)
        var page = LibraryPage(cursor: "", full: false, more: false, collections: [], items: [])
        if parts == ["shelf", "categories"], let name = body["name"] as? String {
            let id = newID()
            let order = state.collections.values.compactMap { $0.order?.v }.max() ?? 0
            let cloudField: Field<Bool>? = (body["cloud"] as? Bool) == false ? Field(v: false, t: actionStamp) : nil
            if (body["shared"] as? Bool) == false {
                state.privateCollections.insert(id)
                var set = meta.privateCollections ?? []
                set.insert(id)
                meta.privateCollections = set
            }
            page.collections = [LibraryCollection(uid: id, name: Field(v: name, t: actionStamp),
                color: Field(v: body["color"] as? String, t: actionStamp), order: Field(v: order + 1_000, t: actionStamp),
                deleted: Field(v: false, t: actionStamp), cloud: cloudField, sources: [replica: id])]
            let delta = state.applyTracking(page, observeClock: historical, local: true)
            return (id, delta)
        }
        guard parts.count == 4, parts.first == "shelf", let raw = parts[2].removingPercentEncoding else {
            return (nil, LibraryDelta())
        }
        let deleting = parts[3] == "delete"
        var extraDelta = LibraryDelta()
        switch parts[1] {
        case "categories":
            let id = state.collectionIndex.resolve(meta.legacyCollections[raw] ?? raw)
            let current = state.collections[id]
            let isAll = id == LibraryState.allUID
            // All has only its two switches: it is never renamed, recoloured, reordered or deleted.
            if isAll && (deleting || body["name"] != nil || body["color"] != nil || body["order"] != nil) {
                return (nil, LibraryDelta())
            }
            var reshared = false
            if (body["shared"] as? Bool) == false, state.isLocked(id) { throw LockedError.alwaysSyncs }
            let lock = isAll ? nil : body["locked"] as? Bool
            if let lock {
                guard state.hasKey else { throw LockedError.noKey }
                if lock, state.isPrivate(id) { throw LockedError.onlyHere }
            }
            if let shared = body["shared"] as? Bool {
                let wasPrivate = state.isPrivate(id)
                if !shared && !wasPrivate {
                    state.privateCollections.insert(id)
                    var set = meta.privateCollections ?? []
                    set.insert(id)
                    meta.privateCollections = set
                } else if shared && wasPrivate {
                    state.privateCollections.remove(id)
                    var set = meta.privateCollections ?? []
                    set.remove(id)
                    for alias in current?.aliases ?? [] {
                        state.privateCollections.remove(alias)
                        set.remove(alias)
                    }
                    meta.privateCollections = set.isEmpty ? nil : set
                    let prior = state.collections
                    extraDelta.collectionsChanged.formUnion(state.refreshCollectionKeys(comparedTo: prior))
                    if current != nil || isAll {
                        reshared = true
                        extraDelta.collectionsChanged.insert(id)
                        for item in state.items.values where item.membership?[id] != nil {
                            extraDelta.itemsChanged.insert(item.uid)
                        }
                        try resetPullCursors(db)
                        meta.cloudRemerge = (meta.cloudRemerge ?? 0) + 1
                    }
                }
            }
            let stamp = historical ? actionStamp : LibraryClock.advancing(actionStamp, beyond: current?.stamps.max(), writer: writer)
            var row = LibraryCollection(uid: id)
            if deleting {
                row.deleted = Field(v: true, t: stamp)
                if state.isLocked(id) {
                    // Everything in a locked collection goes with it, on every device. It never comes back into All.
                    row.locked = Field(v: false, t: stamp)
                    for item in state.items.values.sorted(by: { $0.uid < $1.uid }) {
                        guard item.membership?[id]?.v == true, !item.suppressed else { continue }
                        page.items.append(LibraryItem(uid: item.uid, deleted: Field(v: true,
                            t: LibraryClock.advancing(actionStamp, beyond: item.stamps.max(), writer: writer))))
                    }
                }
            }
            if let lock, (current?.locked?.v ?? false) != lock { row.locked = Field(v: lock, t: stamp) }
            if let name = body["name"] as? String, historical || current?.name?.v != name {
                row.name = Field(v: name, t: stamp)
            } else if reshared, let current, current.visible, let name = current.name {
                row.name = Field(v: name.v, t: stamp)
            }
            let color = body["color"] as? String
            if body["color"] != nil, historical || current?.color?.v != color { row.color = Field(v: color, t: stamp) }
            else if reshared, let current, current.visible {
                row.color = Field(v: current.color.flatMap(\.v), t: stamp)
            }
            if let order = body["order"] as? Int, historical || current?.order?.v != order {
                row.order = Field(v: order, t: stamp)
            } else if reshared, let current, current.visible {
                row.order = Field(v: max(0, current.order?.v ?? 0), t: stamp)
            }
            if let cloud = body["cloud"] as? Bool, historical || state.backedUp(id) != cloud {
                row.cloud = Field(v: cloud, t: stamp)
            }
            // ACCOUNT_AND_ALL.md section 4: what is in Drive stays unless the user chose to remove it. Both fields get
            // one stamp, which is how the other devices recognise the choice.
            if (body["cloud"] as? Bool) == false, (body["drive"] as? String) == "remove" {
                row.cloud = Field(v: false, t: stamp)
                row.drive_removed = Field(v: true, t: stamp)
            }
            if !row.stamps.isEmpty { page.collections = [row] }
            if reshared, isAll || current?.visible == true {
                for item in state.items.values.sorted(by: { $0.uid < $1.uid }) {
                    guard let member = item.membership?[id], member.v, !item.suppressed else { continue }
                    let itemStamp = historical ? actionStamp
                        : LibraryClock.advancing(actionStamp, beyond: item.stamps.max(), writer: writer)
                    let fields = [id: Field(v: true, t: itemStamp)]
                    page.items.append(LibraryItem(uid: item.uid, membership: fields))
                }
            }
        case "items":
            let id = state.itemIndex.resolve(meta.legacyItems[raw] ?? raw)
            let current = state.items[id]
            let stamp = historical ? actionStamp : LibraryClock.advancing(actionStamp, beyond: current?.stamps.max(), writer: writer)
            var row = LibraryItem(uid: id)
            let all = LibraryState.allUID
            let hidden = meta.hiddenHistory?.contains { state.itemIndex.resolve($0) == id } ?? false
            let wasInAll = current.map { state.inAll($0, hidden: hidden) } ?? false
            func destination(_ raw: String) -> String { state.collectionIndex.resolve(meta.legacyCollections[raw] ?? raw) }
            for key in ["category", "add_category"] {
                // Never put anything into a locked collection that this phone cannot encrypt for.
                if !historical, let raw = body[key] as? String, state.isLocked(destination(raw)), !state.hasKey {
                    throw LockedError.noKey
                }
            }
            var memberships: [String: Field<Bool>] = [:]
            func setMembership(_ target: String, present: Bool) {
                let now = target == all ? wasInAll : current?.membership?[target]?.v ?? false
                if historical || now != present {
                    memberships[target] = Field(v: present, t: stamp)
                }
            }
            if deleting {
                if !historical, current != nil, let place = body["place"] as? String {
                    // ACCOUNT_AND_ALL.md section 0: a delete changes only the place it is made in.
                    setMembership(destination(place), present: false)
                } else {
                    // Delete everywhere: the file is deleted, with a stamp that syncs.
                    row.deleted = Field(v: true, t: stamp)
                }
            }
            if let favorite = body["favorite"] as? Bool, historical || current?.favorite?.v != favorite {
                row.favorite = Field(v: favorite, t: stamp)
            }
            let title = body["title"] ?? body["custom_title"]
            let titleText = title as? String
            if title != nil, historical || current?.title?.v != titleText {
                row.title = Field(v: titleText, t: stamp)
            }
            if let move = body["category"] as? String {
                let target = destination(move)
                for (id, field) in current?.membership ?? [:] where field.v && id != target && id != all {
                    setMembership(id, present: false)
                }
                setMembership(target, present: true)
            }
            if let add = body["add_category"] as? String { setMembership(destination(add), present: true) }
            if let remove = body["remove_category"] as? String { setMembership(destination(remove), present: false) }
            if !historical, row.deleted == nil, let current, !memberships.isEmpty, state.isHidden(current) {
                // Leaving the last collection in there is a delete. Only taking it out puts it anywhere else.
                var after = current
                after.membership = (current.membership ?? [:]).merging(memberships) { $1 }
                if state.categories(of: after).isEmpty { row.deleted = Field(v: true, t: stamp) }
            }
            if !historical, let current, !memberships.isEmpty, !state.isHidden(current) {
                var after = current
                after.membership = (current.membership ?? [:]).merging(memberships) { $1 }
                // Being in All stays as it was unless that is what changed, also for items from before it was stamped.
                if memberships[all] == nil, (current.membership?[all] == nil || (wasInAll && !current.suppressed)),
                   state.inAll(after, hidden: hidden) != wasInAll {
                    if !wasInAll, !state.neverInAll(current, writer: writer) {
                        // Another device made it and has not said whether it is in All: nothing to tell the others.
                    } else if !wasInAll, state.categories(of: after).isEmpty,
                              state.neverInAll(current, writer: writer) {
                        if row.deleted == nil {
                            row.deleted = Field(v: true, t: stamp)
                            after.deleted = row.deleted
                        }
                    } else {
                        memberships[all] = Field(v: wasInAll, t: stamp)
                        after.membership?[all] = memberships[all]
                    }
                }
                // A file that is in no place any more is deleted, unless another device may still hold it in All.
                let knownOutOfAll = memberships[all]?.v == false || current.membership?[all] != nil
                    || state.neverInAll(current, writer: writer)
                if row.deleted == nil, knownOutOfAll, !state.places(of: current, hidden: hidden).isEmpty,
                   state.places(of: after, hidden: hidden).isEmpty {
                    row.deleted = Field(v: true, t: stamp)
                }
            }
            if !memberships.isEmpty { row.membership = memberships }
            if !row.stamps.isEmpty { page.items = [row] }
        default: return (nil, LibraryDelta())
        }
        var delta = state.applyTracking(page, observeClock: historical, local: true)
        delta.merge(extraDelta)
        return (nil, delta)
    }
}

extension LibraryDelta {
    mutating func merge(_ other: LibraryDelta) {
        collectionsChanged.formUnion(other.collectionsChanged)
        collectionsRemoved.formUnion(other.collectionsRemoved)
        collectionsRemoved.subtract(collectionsChanged)
        itemsChanged.formUnion(other.itemsChanged)
        itemsRemoved.formUnion(other.itemsRemoved)
        itemsRemoved.subtract(itemsChanged)
    }
}

func newID() -> String { UUID().uuidString.lowercased().replacingOccurrences(of: "-", with: "") }
private func milliseconds(_ date: Date) -> Int64 { Int64(date.timeIntervalSince1970 * 1_000) }
