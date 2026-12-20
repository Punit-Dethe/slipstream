import Darwin
import Foundation
import SQLite3

private final class LibraryDatabase {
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
        try exec("""
            CREATE TABLE IF NOT EXISTS records (
                kind INTEGER NOT NULL, id TEXT NOT NULL, revision INTEGER NOT NULL, body BLOB NOT NULL,
                PRIMARY KEY(kind, id)
            );
            CREATE INDEX IF NOT EXISTS records_revision ON records(kind, revision);
            """)
    }

    deinit { sqlite3_close(handle) }

    func exec(_ sql: String) throws {
        guard sqlite3_exec(handle, sql, nil, nil, nil) == SQLITE_OK else {
            throw LANError(status: 0, code: "storage")
        }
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

    private struct Metadata: Codable, Equatable {
        var clock = LibraryClock()
        var revision: Int64 = 0
        var migrated = false
        var legacyCollections: [String: String] = [:]
        var legacyItems: [String: String] = [:]
        var imported: Set<String> = []
        var hiddenHistory: Set<String>? = nil
    }

    let disk: Disk
    let writer: String
    var replica: String { String(disk.root.lastPathComponent.lowercased().filter { $0 != "-" }) }
    private var url: URL { disk.root.appendingPathComponent("library.sqlite") }
    private static let collection: Int32 = 1
    private static let item: Int32 = 2
    private static let metadata: Int32 = 3
    private static let progress: Int32 = 4

    private func metadata(_ db: LibraryDatabase) throws -> Metadata {
        try db.rows(Self.metadata).first.map { try JSONDecoder().decode(Metadata.self, from: $0) } ?? Metadata()
    }

    private func state(_ db: LibraryDatabase, metadata: Metadata) throws -> LibraryState {
        let decoder = JSONDecoder()
        let collections = try db.rows(Self.collection).map { try decoder.decode(LibraryCollection.self, from: $0) }
        let items = try db.rows(Self.item).map { try decoder.decode(LibraryItem.self, from: $0) }
        var result = LibraryState(replica: replica, clock: metadata.clock,
            collections: Dictionary(uniqueKeysWithValues: collections.map { ($0.uid, $0) }),
            items: Dictionary(uniqueKeysWithValues: items.map { ($0.uid, $0) }))
        result.index()
        return result
    }

    private func update<T>(_ change: (inout LibraryState, inout Metadata, LibraryDatabase) throws -> T) throws -> T {
        let db = try LibraryDatabase(url)
        return try db.transaction {
            let previousMeta = try metadata(db)
            var meta = previousMeta
            let previous = try state(db, metadata: meta)
            var next = previous
            let result = try change(&next, &meta, db)
            let collections = next.collections.values.filter { $0 != previous.collections[$0.uid] }
            let items = next.items.values.filter { $0 != previous.items[$0.uid] }
            if !collections.isEmpty || !items.isEmpty { meta.revision += 1 }
            for id in previous.collections.keys where next.collections[id] == nil { try db.remove(kind: Self.collection, id: id) }
            for id in previous.items.keys where next.items[id] == nil { try db.remove(kind: Self.item, id: id) }
            for row in collections { try db.put(row, kind: Self.collection, id: row.uid, revision: meta.revision) }
            for row in items { try db.put(row, kind: Self.item, id: row.uid, revision: meta.revision) }
            meta.clock = next.clock
            if meta != previousMeta { try db.put(meta, kind: Self.metadata, id: "local", revision: 0) }
            return result
        }
    }

    func shelf() throws -> Shelf {
        let db = try LibraryDatabase(url)
        return try db.transaction(writing: false) {
            let meta = try metadata(db)
            return project(try state(db, metadata: meta), meta: meta)
        }
    }

    private func project(_ state: LibraryState, meta: Metadata) -> Shelf {
        func localIDs(_ legacy: [String: String], index: LibraryIndex) -> [String: String] {
            legacy.sorted(by: { $0.key < $1.key }).reduce(into: [:]) { result, entry in
                let uid = index.resolve(entry.value)
                if result[uid] == nil { result[uid] = entry.key }
            }
        }
        var shelf = state.shelf(collectionIDs: localIDs(meta.legacyCollections, index: state.collectionIndex),
                                itemIDs: localIDs(meta.legacyItems, index: state.itemIndex))
        let hidden = Set((meta.hiddenHistory ?? []).map(state.itemIndex.resolve))
        shelf.items = shelf.items.filter { _, clip in
            !clip.effectiveCategories.isEmpty || !hidden.contains(clip.syncUID ?? clip.id)
        }
        return shelf
    }

    func revision() throws -> Int64 { try metadata(LibraryDatabase(url)).revision }

    func legacyID(for uid: String) throws -> String? {
        let db = try LibraryDatabase(url)
        return try db.transaction(writing: false) {
            let meta = try metadata(db)
            let state = try state(db, metadata: meta)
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
        return try update { state, _, db in
            var progress = try self.progress(computer, db: db)
            guard progress.pull == since else { return false }
            let before = state
            state.apply(page)
            if page.full { progress.pushed = 0 }
            progress.pull = page.cursor
            try save(progress, computer: computer, db: db)
            return before.items != state.items || before.collections != state.collections
        }
    }

    private func progress(_ computer: String, db: LibraryDatabase) throws -> Progress {
        // Progress is kept in one row per computer so updating a cursor never rewrites library records.
        let rows = try db.rows(Self.progress).map { try JSONDecoder().decode(ComputerProgress.self, from: $0) }
        return rows.first(where: { $0.id == computer })?.progress ?? Progress()
    }

    private struct ComputerProgress: Codable {
        var id: String
        var progress: Progress
    }

    private func save(_ progress: Progress, computer: String, db: LibraryDatabase) throws {
        try db.put(ComputerProgress(id: computer, progress: progress), kind: Self.progress, id: computer, revision: 0)
    }

    func progress(_ computer: String) throws -> Progress { try progress(computer, db: LibraryDatabase(url)) }

    func changeProgress(_ computer: String, _ change: (inout Progress) -> Void) throws {
        let db = try LibraryDatabase(url)
        try db.transaction {
            let previous = try self.progress(computer, db: db)
            var next = previous
            change(&next)
            if previous != next { try save(next, computer: computer, db: db) }
        }
    }

    func resetLinks() throws {
        let db = try LibraryDatabase(url)
        try db.exec("DELETE FROM records WHERE kind=4")
    }

    func outgoing(after revision: Int64) throws -> (Int64, [LibraryCollection], [LibraryItem]) {
        let db = try LibraryDatabase(url)
        return try db.transaction(writing: false) {
            let tip = try metadata(db).revision
            let decoder = JSONDecoder()
            let collections = try db.rows(Self.collection, after: revision).map { try decoder.decode(LibraryCollection.self, from: $0) }
            let items = try db.rows(Self.item, after: revision).map { try decoder.decode(LibraryItem.self, from: $0).wire }
            return (tip, collections.sorted { $0.uid < $1.uid }, items.sorted { $0.uid < $1.uid })
        }
    }

    func blob(_ hash: String) -> URL { disk.root.appendingPathComponent("blobs").appendingPathComponent(hash) }
    func awaiting(_ hash: String) -> URL { disk.root.appendingPathComponent("unsent").appendingPathComponent(hash) }

    private func keep(_ hash: String, file: URL, pending: Bool) throws {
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
        let db = try LibraryDatabase(url)
        let jobs = try disk.queued().filter { $0.category != nil || $0.mutation != nil }
        let current = try metadata(db)
        if current.migrated, jobs.allSatisfy({ current.imported.contains($0.id) }) {
            for job in jobs { try? FileManager.default.removeItem(at: disk.jobDirectory(job.id)) }
            return
        }
        try update { state, meta, _ in
            if !meta.migrated {
                let mirror = disk.load(Shelf.self, "shelf.json", fallback: Shelf())
                let categories = mirror.categories.values.sorted { $0.id < $1.id }.map { category in
                    let id = newID()
                    meta.legacyCollections[category.id] = id
                    let stamp = LibraryClock.at(category.updated, 0, writer)
                    return LibraryCollection(uid: id, name: Field(v: category.name, t: stamp),
                        color: Field(v: category.color, t: stamp), order: Field(v: category.order * 1_000, t: stamp),
                        deleted: Field(v: false, t: stamp), sources: [replica: id])
                }
                let items = try mirror.items.values.sorted { $0.id < $1.id }.map { item in
                    let id = matches(item.id, #"^it-[0-9]+-[0-9a-f]{12}$"#) ? item.id : newID()
                    meta.legacyItems[item.id] = id
                    let stamp = LibraryClock.at(item.updated, 0, writer)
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
                    let formats = item.rich_html.map { JSONValue.object(["html": .string(Data($0.utf8).base64EncodedString())]) }
                    let content = LibraryContent(kind: item.kind, text: hash == nil ? item.text : nil, formats: formats,
                        name: item.name, mime: item.mime, size: item.size, sha256: hash)
                    let memberships = item.effectiveCategories.compactMap { meta.legacyCollections[$0] }
                    return LibraryItem(uid: id, content: Field(v: content, t: stamp),
                        title: Field(v: item.custom_title ?? item.title, t: stamp), favorite: Field(v: item.favorite, t: stamp),
                        deleted: Field(v: false, t: stamp), membership: Dictionary(uniqueKeysWithValues:
                            memberships.map { ($0, Field(v: true, t: stamp)) }),
                        origin: item.source, meta_t: stamp, created: item.created)
                }
                state.apply(LibraryPage(cursor: "", full: false, more: false, collections: categories, items: items))
                meta.migrated = true
            }
            var previousMillis: Int64?
            var counter = 0
            for job in try disk.queued() where job.category != nil || job.mutation != nil {
                guard !meta.imported.contains(job.id) else { continue }
                let time = milliseconds(job.created)
                counter = previousMillis == time ? counter + 1 : 1
                previousMillis = time
                try importJob(job, state: &state, meta: &meta, historicalCounter: counter)
                meta.imported.insert(job.id)
            }
        }
        for job in try disk.queued() where job.category != nil || job.mutation != nil {
            let db = try LibraryDatabase(url)
            if try metadata(db).imported.contains(job.id) { try? FileManager.default.removeItem(at: disk.jobDirectory(job.id)) }
        }
    }

    func edit(_ mutation: Mutation, now: Date = Date()) throws -> Shelf {
        try update { state, meta, _ in
            let stamp = state.clock.stamp(writer: writer, now: milliseconds(now))
            _ = try apply(mutation, state: &state, meta: &meta, stamp: stamp, historical: false)
            return project(state, meta: meta)
        }
    }

    func add(_ input: [Incoming], category: String?, newName: String? = nil, now: Date = Date()) throws -> Shelf {
        let mutation: Mutation? = try newName.map {
            Mutation(path: "shelf/categories", body: try JSONSerialization.data(withJSONObject: ["name": $0]))
        }
        let job = try disk.enqueue(input, category: category ?? "", mutation: mutation, created: now)
        let shelf = try update { state, meta, _ in
            if !meta.imported.contains(job.id) {
                try importJob(job, state: &state, meta: &meta)
                meta.imported.insert(job.id)
            }
            return project(state, meta: meta)
        }
        try? FileManager.default.removeItem(at: disk.jobDirectory(job.id))
        return shelf
    }

    private func importJob(_ job: Job, state: inout LibraryState, meta: inout Metadata, historicalCounter: Int? = nil) throws {
        let time = milliseconds(job.created)
        let stamp = historicalCounter.map { LibraryClock.at(time, $0, writer) }
            ?? state.clock.stamp(writer: writer, now: time)
        var category = job.category
        if let mutation = job.mutation {
            let created = try apply(mutation, state: &state, meta: &meta, stamp: stamp, historical: historicalCounter != nil)
            category = created ?? category
        }
        guard !job.items.isEmpty, let category else { return }
        let id = state.collectionIndex.resolve(meta.legacyCollections[category] ?? category)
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
                membership: [id: Field(v: true, t: stamp)], origin: SharedConfig.deviceName, meta_t: stamp, created: time)
        }
        state.apply(LibraryPage(cursor: "", full: false, more: false, collections: [], items: rows),
                    observeClock: historicalCounter != nil)
    }

    private func apply(_ mutation: Mutation, state: inout LibraryState, meta: inout Metadata,
                       stamp actionStamp: String, historical: Bool) throws -> String? {
        let body = try mutation.body.flatMap { try JSONSerialization.jsonObject(with: $0) as? [String: Any] } ?? [:]
        let parts = mutation.path.split(separator: "/").map(String.init)
        var page = LibraryPage(cursor: "", full: false, more: false, collections: [], items: [])
        if parts == ["shelf", "categories"], let name = body["name"] as? String {
            let id = newID()
            let order = state.collections.values.compactMap { $0.order?.v }.max() ?? 0
            page.collections = [LibraryCollection(uid: id, name: Field(v: name, t: actionStamp),
                color: Field(v: body["color"] as? String, t: actionStamp), order: Field(v: order + 1_000, t: actionStamp),
                deleted: Field(v: false, t: actionStamp), sources: [replica: id])]
            state.apply(page, observeClock: historical)
            return id
        }
        guard parts.count == 4, parts.first == "shelf", let raw = parts[2].removingPercentEncoding else { return nil }
        let deleting = parts[3] == "delete"
        switch parts[1] {
        case "categories":
            let id = state.collectionIndex.resolve(meta.legacyCollections[raw] ?? raw)
            let current = state.collections[id]
            let stamp = historical ? actionStamp : LibraryClock.advancing(actionStamp, beyond: current?.stamps.max(), writer: writer)
            var row = LibraryCollection(uid: id)
            if deleting { row.deleted = Field(v: true, t: stamp) }
            if let name = body["name"] as? String, historical || current?.name?.v != name {
                row.name = Field(v: name, t: stamp)
            }
            let color = body["color"] as? String
            if body["color"] != nil, historical || current?.color?.v != color { row.color = Field(v: color, t: stamp) }
            if let order = body["order"] as? Int, historical || current?.order?.v != order {
                row.order = Field(v: order, t: stamp)
            }
            if !row.stamps.isEmpty { page.collections = [row] }
        case "items":
            let id = state.itemIndex.resolve(meta.legacyItems[raw] ?? raw)
            let current = state.items[id]
            let stamp = historical ? actionStamp : LibraryClock.advancing(actionStamp, beyond: current?.stamps.max(), writer: writer)
            var row = LibraryItem(uid: id)
            if deleting {
                let inLibrary = (current?.membership ?? [:]).contains { uid, field in
                    field.v && state.collections[uid]?.visible == true
                }
                if !historical && !inLibrary {
                    if meta.hiddenHistory == nil { meta.hiddenHistory = [] }
                    meta.hiddenHistory?.insert(id)
                    return nil
                }
                row.deleted = Field(v: true, t: stamp)
            }
            if let favorite = body["favorite"] as? Bool, historical || current?.favorite?.v != favorite {
                row.favorite = Field(v: favorite, t: stamp)
            }
            let title = body["title"] ?? body["custom_title"]
            let titleText = title as? String
            if title != nil, historical || current?.title?.v != titleText {
                row.title = Field(v: titleText, t: stamp)
            }
            func destination(_ raw: String) -> String { state.collectionIndex.resolve(meta.legacyCollections[raw] ?? raw) }
            var memberships: [String: Field<Bool>] = [:]
            func setMembership(_ target: String, present: Bool) {
                if historical || (current?.membership?[target]?.v ?? false) != present {
                    memberships[target] = Field(v: present, t: stamp)
                }
            }
            if let move = body["category"] as? String {
                let target = destination(move)
                for (id, field) in current?.membership ?? [:] where field.v && id != target { setMembership(id, present: false) }
                setMembership(target, present: true)
            }
            if let add = body["add_category"] as? String { setMembership(destination(add), present: true) }
            if let remove = body["remove_category"] as? String { setMembership(destination(remove), present: false) }
            if !memberships.isEmpty { row.membership = memberships }
            if !row.stamps.isEmpty { page.items = [row] }
        default: return nil
        }
        state.apply(page, observeClock: historical)
        return nil
    }
}

private func newID() -> String { UUID().uuidString.lowercased().replacingOccurrences(of: "-", with: "") }
private func milliseconds(_ date: Date) -> Int64 { Int64(date.timeIntervalSince1970 * 1_000) }
