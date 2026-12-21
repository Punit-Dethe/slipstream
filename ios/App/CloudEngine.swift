import AVFoundation
import CryptoKit
import Foundation
import ImageIO
import UniformTypeIdentifiers

actor CloudEngine {
    struct Result {
        let waiting, overLimit: Int
        let unreadable: Bool
        let blobs, thumbnails: Set<String>
        let wake: Date?
    }

    private struct Write: Codable {
        let key, digest, sha: String
        let size: Int64
        let uids: [String]
        var id: String?
    }

    private struct Previous: Codable {
        let sha: String
        var id: String?
        var confirmedGone: Date?
    }

    private struct Journal: Codable {
        var writer = CloudWire.id()
        var token: String?
        var objects: [String: DriveObject] = [:]
        var active: [Int: Write] = [:]
        var pending: [Int: Write] = [:]
        var obsolete: [String: Previous] = [:]
        var relay: [String: Date] = [:]
        var unreadable: Set<String> = []
        var rebuild = true
        var dirty: Set<Int>?
        var crossShard: [String: Bool]?
    }

    private struct Selection {
        let uid, digest: String
    }

    private struct FileRow {
        let uid, hash: String
        let size: Int64
        let mime: String?
    }

    private struct Aliases {
        var parent: [String: String] = [:]

        mutating func resolve(_ uid: String) -> String {
            var root = uid
            while let next = parent[root] { root = next }
            var id = uid
            while let next = parent[id], next != root {
                parent[id] = root
                id = next
            }
            return root
        }

        mutating func join(_ uid: String, _ aliases: [String]) {
            for alias in aliases {
                let a = resolve(uid), b = resolve(alias)
                if a != b { parent[max(a, b)] = min(a, b) }
            }
        }

        mutating func groups() -> [String: [String]] {
            var result: [String: [String]] = [:]
            for id in Array(parent.keys) { result[resolve(id), default: []].append(id) }
            return result.mapValues { $0.sorted() }
        }
    }

    enum Media: Equatable { case blob, thumbnail }

    static let fileLimit: Int64 = 2 * 1024 * 1024 * 1024
    static let totalLimit: Int64 = 10 * 1024 * 1024 * 1024
    static let diskReserve: Int64 = 1024 * 1024 * 1024
    static let wifiLimit: Int64 = 10_000_000
    private static let gzipLimit = Int64(CloudWire.stateLimit + 1024 * 1024)
    private static let thumbLimit: Int64 = 30 * 1024
    private static let collectionKind: Int32 = 1
    private static let itemKind: Int32 = 2

    private let store: LibraryStore
    private let drive: DriveStore
    private let directory: URL
    private let journalURL: URL
    private var journal: Journal
    private var transfers = 0
    private var backupRunning = false
    private var syncing = false
    private var retry: [String: (date: Date, delay: Double)] = [:]
    private var filesToUpload: [FileRow] = []
    private var mediaIndex: [String: [DriveObject]]?

    init(store: LibraryStore, drive: DriveStore, account: String) throws {
        self.store = store
        self.drive = drive
        directory = store.disk.root.appendingPathComponent("drive-" + CloudWire.hash(account), isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication])
        journalURL = directory.appendingPathComponent("journal.json")
        if FileManager.default.fileExists(atPath: journalURL.path) {
            journal = try JSONDecoder().decode(Journal.self, from: Data(contentsOf: journalURL))
        } else {
            journal = Journal()
            try JSONEncoder().encode(journal).write(to: journalURL, options: .atomic)
        }
    }

    private func save() throws { try JSONEncoder().encode(journal).write(to: journalURL, options: .atomic) }

    func sync(now: Date = Date(), deferFetch: Bool = false) async throws -> Result {
        guard !syncing else { throw CancellationError() }
        syncing = true
        defer { syncing = false }
        try store.migrate()
        // When every computer has caught up on the LAN, defer a read-only check. Relay and
        // publication always check the feed first, including after an interrupted write.
        let before = try store.revision()
        if deferFetch, journal.token != nil, journal.pending.isEmpty, journal.relay.isEmpty,
           !journal.rebuild, lastRevision == before {
            return result()
        }

        var inventory = try await drive.inventory(since: journal.token, known: journal.objects)
        try Task.checkCancellation()
        let known = Set(journal.active.values.map(\.key) + journal.pending.values.map(\.key) + Array(journal.obsolete.keys))
        if inventory.objects.values.contains(where: {
            guard let key = $0.key, let state = CloudStateKey(key) else { return false }
            return state.writer == journal.writer && !known.contains(key)
        }) {
            journal.writer = CloudWire.id()
            journal.active = [:]
            journal.pending = [:]
            journal.obsolete = [:]
            try save()
        }

        let oldStates = stateObjects(journal.objects)
        var newStates = stateObjects(inventory.objects)
        let refreshCoverage = journal.rebuild || oldStates != newStates || !journal.unreadable.isEmpty
        if refreshCoverage {
            let previouslyUnreadable = journal.unreadable
            let hadCrossShardAliases = journal.crossShard?.values.contains(true) == true
            do { try await cacheStates(newStates) }
            catch CloudError.missing {
                // A writer may replace a shard between listing and download.
                inventory = try await drive.inventory(since: inventory.token, known: inventory.objects)
                try Task.checkCancellation()
                newStates = stateObjects(inventory.objects)
                try await cacheStates(newStates)
            }
            let changed = Set(oldStates.filter { old in inventory.objects[old.id] != old }.compactMap {
                $0.key.flatMap(CloudStateKey.init)?.bucket
            }).union(newStates.filter {
                journal.objects[$0.id] != $0 || previouslyUnreadable.contains($0.id) != journal.unreadable.contains($0.id)
            }.compactMap { $0.key.flatMap(CloudStateKey.init)?.bucket })
            var dirty = changed.union(journal.dirty ?? (journal.rebuild ? Set(0...CloudStateKey.collections) : []))
            if (hadCrossShardAliases || journal.crossShard?.values.contains(true) == true),
               dirty.contains(where: { $0 != CloudStateKey.collections }) {
                dirty.formUnion(0..<CloudStateKey.collections)
            }
            let importRemote = journal.token == nil || oldStates != newStates || previouslyUnreadable != journal.unreadable
            if !dirty.isEmpty { try rebuild(newStates, buckets: dirty, importRemote: importRemote) }
            journal.rebuild = false
            journal.dirty = []
            removeUnusedSnapshots(keeping: Set(newStates.map(snapshotName)))
        }
        if journal.objects != inventory.objects {
            journal.objects = inventory.objects
            mediaIndex = nil
        }
        journal.token = inventory.token
        try save()

        let revision = try store.revision()
        if !refreshCoverage, lastRevision == revision, journal.pending.isEmpty,
           journal.relay.values.allSatisfy({ $0 > now }) {
            if !journal.obsolete.isEmpty { try await cleanReplaced() }
            return result()
        }
        let aggregate = try LibraryDatabase(directory.appendingPathComponent("coverage.sqlite"))
        let (selected, files, waiting) = try select(using: aggregate, now: now)
        waitingRecords = waiting
        try save()
        try await publish(selected)
        let committed = Set(selected.flatMap { bucket, rows in
            rows.map { "\(bucket):\($0.uid):\($0.digest)" }
        })
        journal.relay = journal.relay.filter { !committed.contains($0.key) }
        try save()
        try await cleanReplaced()
        lastRevision = revision == (try store.revision()) ? revision : nil
        filesToUpload = files.sorted { ($0.size, $0.uid) < ($1.size, $1.uid) }
        return result()
    }

    private var lastRevision: Int64?
    private var waitingRecords = 0
    private var overLimit = 0

    func result() -> Result {
        let index = mediaObjects()
        let blobs = Set(index.keys.compactMap { key -> String? in
            guard key.hasPrefix(CloudWire.blob) else { return nil }
            let hash = String(key.dropFirst(CloudWire.blob.count))
            return index[key]?.contains(where: { $0.sha256Checksum == hash }) == true ? hash : nil
        })
        let thumbnails = Set(index.keys.filter { $0.hasPrefix(CloudWire.thumb) }.map { String($0.dropFirst(CloudWire.thumb.count)) })
        let waitingFiles = filesToUpload.filter { !blobs.contains($0.hash) }.count
        let fileRetry = retry.filter { !$0.key.hasPrefix("get:") && $0.value.date > Date() }.values.map(\.date).min()
        return Result(waiting: waitingRecords + waitingFiles, overLimit: overLimit, unreadable: !journal.unreadable.isEmpty,
                      blobs: blobs, thumbnails: thumbnails, wake: [fileRetry, journal.relay.values.min()].compactMap { $0 }.min())
    }

    private func stateObjects(_ objects: [String: DriveObject]) -> [DriveObject] {
        objects.values.filter { $0.key.flatMap(CloudStateKey.init) != nil }
            .sorted { ($0.key ?? "", $0.id) < ($1.key ?? "", $1.id) }
    }

    private func snapshotName(_ object: DriveObject) -> String {
        "state-" + CloudWire.hash("\(object.id)\n\(object.modifiedTime ?? "")\n\(object.sha256Checksum ?? "")")
    }

    private func cacheStates(_ states: [DriveObject]) async throws {
        let previous = journal.unreadable
        var unreadable: Set<String> = []
        var crossShard: [String: Bool] = [:]
        for object in states {
            try Task.checkCancellation()
            guard let path = object.key, let key = CloudStateKey(path) else { continue }
            let target = directory.appendingPathComponent(snapshotName(object))
            let cached = FileManager.default.fileExists(atPath: target.path) && !previous.contains(object.id)
            if cached, let indexed = journal.crossShard?[snapshotName(object)] {
                crossShard[snapshotName(object)] = indexed
                continue
            }
            let partial = target.appendingPathExtension("partial")
            do {
                if !cached {
                    try await drive.download(object, to: partial, maximum: Self.gzipLimit)
                    if let sha = object.sha256Checksum, try fileDigest(partial).sha != sha { throw CloudError.invalid }
                }
                var linked = false
                try CloudWire.read(cached ? target : partial, key: key) { record in
                    if key.bucket != CloudStateKey.collections,
                       record.aliases.contains(where: { CloudWire.bucket($0) != key.bucket }) { linked = true }
                }
                if !cached {
                    if FileManager.default.fileExists(atPath: target.path) { try FileManager.default.removeItem(at: target) }
                    try FileManager.default.moveItem(at: partial, to: target)
                }
                crossShard[snapshotName(object)] = linked
            } catch CloudError.invalid {
                try? FileManager.default.removeItem(at: partial)
                unreadable.insert(object.id)
            } catch is DecodingError {
                try? FileManager.default.removeItem(at: partial)
                unreadable.insert(object.id)
            }
        }
        journal.unreadable = unreadable
        journal.crossShard = crossShard
    }

    private func removeUnusedSnapshots(keeping names: Set<String>) {
        let files = FileManager.default
        guard let children = try? files.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil) else { return }
        for child in children where child.lastPathComponent.hasPrefix("state-") && !names.contains(child.lastPathComponent) {
            try? files.removeItem(at: child)
        }
    }

    private func rebuild(_ states: [DriveObject], buckets: Set<Int>, importRemote: Bool) throws {
        journal.rebuild = true
        journal.dirty = buckets
        try save()
        let aggregate = try LibraryDatabase(directory.appendingPathComponent("coverage.sqlite"))
        let readable = states.filter { !journal.unreadable.contains($0.id) }
        let decoder = JSONDecoder()
        var oldCollections = Aliases()
        for uid in try aggregate.ids(Self.collectionKind, after: -1) {
            guard let body = try aggregate.row(Self.collectionKind, id: uid) else { continue }
            let row = try decoder.decode(LibraryCollection.self, from: body)
            oldCollections.join(uid, row.aliases ?? [])
        }
        let rebuildCollections = buckets.contains(CloudStateKey.collections)
        var collectionAliases = Aliases()
        if rebuildCollections {
            for file in readable {
                guard let key = file.key.flatMap(CloudStateKey.init), key.bucket == CloudStateKey.collections else { continue }
                try CloudWire.read(directory.appendingPathComponent(snapshotName(file)), key: key) { record in
                    collectionAliases.join(record.uid, record.aliases)
                }
            }
        } else { collectionAliases = oldCollections }
        let collections = collectionAliases.groups()
        var itemBuckets = buckets.subtracting([CloudStateKey.collections])
        if rebuildCollections, collections != oldCollections.groups() { itemBuckets = Set(0..<CloudStateKey.collections) }
        var itemAliases = Aliases()
        for file in readable {
            guard let key = file.key.flatMap(CloudStateKey.init), itemBuckets.contains(key.bucket) else { continue }
            try CloudWire.read(directory.appendingPathComponent(snapshotName(file)), key: key) { row in
                itemAliases.join(row.uid, row.aliases)
            }
        }
        let items = itemAliases.groups()
        journal.dirty = rebuildCollections ? itemBuckets.union([CloudStateKey.collections]) : itemBuckets
        try save()
        try aggregate.transaction {
            if rebuildCollections { try aggregate.exec("DELETE FROM records WHERE kind=1") }
            if !itemBuckets.isEmpty {
                let list = itemBuckets.sorted().map(String.init).joined(separator: ",")
                try aggregate.exec("DELETE FROM records WHERE kind=2 AND revision IN (\(list))")
            }
            for file in readable {
                guard let key = file.key.flatMap(CloudStateKey.init),
                      key.bucket == CloudStateKey.collections ? rebuildCollections : itemBuckets.contains(key.bucket)
                else { continue }
                try CloudWire.read(directory.appendingPathComponent(snapshotName(file)), key: key) { record in
                    switch record {
                    case .collection(let incoming):
                        let id = collectionAliases.resolve(incoming.uid)
                        let old = try aggregate.row(Self.collectionKind, id: id)
                        var row = try old.map { try decoder.decode(LibraryCollection.self, from: $0) } ?? LibraryCollection(uid: id)
                        row.merge(incoming)
                        row.aliases = collections[id]
                        try aggregate.put(row, kind: Self.collectionKind, id: id, revision: 0)
                    case .item(var incoming):
                        let id = itemAliases.resolve(incoming.uid)
                        let old = try aggregate.row(Self.itemKind, id: id)
                        var row = try old.map { try decoder.decode(LibraryItem.self, from: $0) } ?? LibraryItem(uid: id)
                        var membership: [String: Field<Bool>] = [:]
                        for (collection, value) in incoming.membership ?? [:] {
                            let canonical = collectionAliases.resolve(collection)
                            membership[canonical] = newest(membership[canonical], value)
                        }
                        incoming.membership = membership.isEmpty ? nil : membership
                        row.merge(incoming)
                        row.aliases = items[id]
                        try aggregate.put(row, kind: Self.itemKind, id: id, revision: Int64(CloudWire.bucket(id)))
                    }
                }
            }
        }
        if importRemote {
            try importCoverage(aggregate, rebuildCollections: rebuildCollections, itemBuckets: itemBuckets,
                               collectionAliases: collections)
        }
    }

    private func importCoverage(_ db: LibraryDatabase, rebuildCollections: Bool, itemBuckets: Set<Int>,
                                collectionAliases: [String: [String]]) throws {
        let collectionIDs = rebuildCollections ? try db.ids(Self.collectionKind, after: -1) : []
        var identities = Set(collectionIDs)
        for aliases in collectionAliases.values { identities.formUnion(aliases) }
        let decoder = JSONDecoder()
        var collections: [LibraryCollection] = []
        var items: [LibraryItem] = []
        var bytes = 0
        func flush() throws {
            guard !collections.isEmpty || !items.isEmpty else { return }
            try Task.checkCancellation()
            try store.applyCloud(collections: collections, items: items, identities: identities)
            collections.removeAll()
            items.removeAll()
            bytes = 0
        }
        for uid in collectionIDs {
            guard let data = try db.row(Self.collectionKind, id: uid) else { continue }
            collections.append(try decoder.decode(LibraryCollection.self, from: data))
            bytes += data.count
            if collections.count >= 128 || bytes >= 256 * 1024 { try flush() }
        }
        try flush()
        for uid in try db.ids(Self.itemKind, inRevisions: itemBuckets) {
            guard let data = try db.row(Self.itemKind, id: uid) else { continue }
            var item = try decoder.decode(LibraryItem.self, from: data)
            item.dropWithdrawnContent()
            items.append(item)
            bytes += data.count
            if items.count >= 128 || bytes >= 256 * 1024 { try flush() }
        }
        try flush()
    }

    private func itemForCloud(_ item: LibraryItem) throws -> LibraryItem? {
        var row = item
        guard var field = row.content, field.v.text == nil, !["file", "image"].contains(field.v.kind) else { return row }
        guard let hash = field.v.hash, let size = field.v.size, (0...1024 * 1024).contains(size),
              let file = localFile(hash), fileSize(file) == size else { return nil }
        let data = try Data(contentsOf: file)
        guard hex(SHA256.hash(data: data)) == hash, let text = String(data: data, encoding: .utf8) else { return nil }
        field.v.text = text
        field.v.sha256 = nil
        field.v.size = nil
        row.content = field
        return row
    }

    private func select(using db: LibraryDatabase, now: Date) throws -> ([Int: [Selection]], [FileRow], Int) {
        let decoder = JSONDecoder()
        let owned = Set(journal.active.values.flatMap(\.uids) + journal.pending.values.flatMap(\.uids))
        var relay: [String: Date] = [:]
        var selected: [Int: [Selection]] = [:]
        var files: [FileRow] = []
        var waiting = 0
        func consider(_ record: CloudRecord, covered: CloudRecord?) throws -> Bool {
            try Task.checkCancellation()
            let digest = try record.fingerprint()
            let covered = try covered?.fingerprint() == digest
            let local = record.stamps.contains { $0.suffix(16) == store.writer.prefix(16) && stampMillis($0) > 0 }
            let own = owned.contains(record.uid) || record.aliases.contains(where: owned.contains)
            if own || (!covered && local) {
                selected[record.bucket, default: []].append(Selection(uid: record.uid, digest: digest))
                return true
            }
            guard !covered else { return true }
            let key = "\(record.bucket):\(record.uid):\(digest)"
            let due = journal.relay[key] ?? now.addingTimeInterval(300)
            relay[key] = due
            if due <= now {
                selected[record.bucket, default: []].append(Selection(uid: record.uid, digest: digest))
                return true
            }
            waiting += 1
            return false
        }
        try store.visitCloudRows(collections: true, collection: { row in
            let raw = try db.row(Self.collectionKind, id: row.uid)
            let covered = try raw.map { CloudRecord.collection(try decoder.decode(LibraryCollection.self, from: $0)) }
            _ = try consider(.collection(row), covered: covered)
        }, item: { _ in })
        try store.visitCloudRows(collections: false, collection: { _ in }, item: { item in
            guard let row = try itemForCloud(item) else { return }
            let raw = try db.row(Self.itemKind, id: row.uid)
            var covered = try raw.map { try decoder.decode(LibraryItem.self, from: $0) }
            covered = covered?.wire
            if try consider(.item(row), covered: covered.map(CloudRecord.item)),
               let content = row.content?.v, let hash = content.hash, let size = content.size {
                files.append(FileRow(uid: row.uid, hash: hash, size: size, mime: content.mime))
            }
        })
        journal.relay = relay
        return (selected, files, waiting)
    }

    private func publish(_ selection: [Int: [Selection]]) async throws {
        for bucket in Set(selection.keys).union(journal.active.keys).union(journal.pending.keys).sorted(by: >) {
            try Task.checkCancellation()
            let rows = selection[bucket] ?? []
            let active = journal.active[bucket]
            if rows.isEmpty, active == nil, journal.pending[bucket] == nil { continue }
            let digest = CloudWire.hash(rows.map(\.digest).joined())
            if let active, active.digest == digest, journal.objects.values.contains(where: {
                $0.key == active.key && $0.sha256Checksum == active.sha && $0.bytes == active.size
            }) {
                if let pending = journal.pending.removeValue(forKey: bucket) {
                    if pending.key != active.key { journal.obsolete[pending.key] = Previous(sha: pending.sha, id: pending.id) }
                    try save()
                    await drive.abandon(pending.key, directory: directory)
                    try? FileManager.default.removeItem(at: directory.appendingPathComponent("write-" + CloudWire.hash(pending.key)))
                }
                let payload = directory.appendingPathComponent("write-" + CloudWire.hash(active.key))
                if let id = active.id, FileManager.default.fileExists(atPath: payload.path) {
                    await drive.finish(active.key, id: id, directory: directory)
                    try? FileManager.default.removeItem(at: payload)
                }
                continue
            }
            let pending = journal.pending[bucket]
            let write: Write
            let payload: URL
            if let pending, pending.digest == digest {
                let saved = directory.appendingPathComponent("write-" + CloudWire.hash(pending.key))
                if FileManager.default.fileExists(atPath: saved.path) {
                    write = pending
                    payload = saved
                } else {
                    (write, payload) = try prepare(rows, bucket: bucket, digest: digest)
                }
            } else {
                (write, payload) = try prepare(rows, bucket: bucket, digest: digest)
            }
            if let pending, pending.key != write.key {
                journal.obsolete[pending.key] = Previous(sha: pending.sha, id: pending.id)
            }
            journal.pending[bucket] = write
            try save()
            if let pending, pending.key != write.key {
                await drive.abandon(pending.key, directory: directory)
                try? FileManager.default.removeItem(at: directory.appendingPathComponent("write-" + CloudWire.hash(pending.key)))
            }

            let object: DriveObject
            do {
                object = try await drive.put(write.key, file: payload, size: write.size, sha: write.sha, directory: directory)
            } catch CloudError.invalid {
                journal.obsolete[write.key] = Previous(sha: write.sha, id: write.id)
                journal.pending[bucket] = nil
                try save()
                await drive.abandon(write.key, directory: directory)
                try? FileManager.default.removeItem(at: payload)
                throw CloudError.invalid
            }
            try Task.checkCancellation()
            if let active, active.key != write.key {
                journal.obsolete[active.key] = Previous(sha: active.sha, id: active.id)
            }
            var committed = write
            committed.id = object.id
            journal.active[bucket] = committed
            journal.pending[bucket] = nil
            journal.objects[object.id] = object
            journal.rebuild = true
            journal.dirty = (journal.dirty ?? []).union([bucket])
            try save()
            let snapshot = directory.appendingPathComponent(snapshotName(object))
            if !FileManager.default.fileExists(atPath: snapshot.path) {
                try? FileManager.default.linkItem(at: payload, to: snapshot)
            }
            await drive.finish(write.key, id: object.id, directory: directory)
            try? FileManager.default.removeItem(at: payload)
        }
    }

    private func prepare(_ rows: [Selection], bucket: Int, digest: String) throws -> (Write, URL) {
        let key = CloudStateKey(writer: journal.writer, bucket: bucket)
        let target = directory.appendingPathComponent("write-" + CloudWire.hash(key.path))
        let ids = rows.map(\.uid)
        var offset = 0
        do {
            try CloudWire.write(target, key: key, device: store.writer) { append in
                func checked(_ record: CloudRecord) throws {
                    guard offset < rows.count, rows[offset].uid == record.uid, try rows[offset].digest == record.fingerprint()
                    else { throw CloudError.unavailable }
                    try append(record)
                    offset += 1
                }
                try store.visitCloudRows(collections: bucket == CloudStateKey.collections, ids: ids,
                                         collection: { try checked(.collection($0)) }, item: {
                    guard let row = try itemForCloud($0) else { throw CloudError.unavailable }
                    try checked(.item(row))
                })
                guard offset == rows.count else { throw CloudError.unavailable }
            }
            let body = try fileDigest(target)
            return (Write(key: key.path, digest: digest, sha: body.sha, size: body.size, uids: ids), target)
        } catch {
            try? FileManager.default.removeItem(at: target)
            throw error
        }
    }

    private func cleanReplaced() async throws {
        let cutoff = Date().addingTimeInterval(-7 * 86_400)
        let visible = Dictionary(grouping: journal.objects.values.compactMap { file -> DriveObject? in
            guard let key = file.key, let old = journal.obsolete[key], old.sha == file.sha256Checksum,
                  !journal.unreadable.contains(file.id) else { return nil }
            return file
        }, by: { $0.key ?? "" })
        for (key, previous) in journal.obsolete {
            let listed = visible[key] ?? []
            if listed.isEmpty, let gone = previous.confirmedGone {
                if gone < cutoff { journal.obsolete[key] = nil }
                continue
            }
            var ids = Set(listed.map(\.id))
            if let id = previous.id, !journal.unreadable.contains(id) { ids.insert(id) }
            for id in ids {
                try Task.checkCancellation()
                do {
                    let actual = try await drive.metadata(id)
                    guard actual.key == key, actual.sha256Checksum == previous.sha else { continue }
                    try await drive.delete(id)
                } catch CloudError.missing {}
                journal.obsolete[key]?.confirmedGone = Date()
                journal.objects[id] = nil
                journal.rebuild = true
                if let bucket = CloudStateKey(key)?.bucket {
                    journal.dirty = (journal.dirty ?? []).union([bucket])
                }
                try save()
            }
        }
        try save()
    }

    private func mediaObjects() -> [String: [DriveObject]] {
        if let mediaIndex { return mediaIndex }
        var result: [String: [DriveObject]] = [:]
        for file in journal.objects.values {
            guard let key = file.key, key.hasPrefix(CloudWire.blob) || key.hasPrefix(CloudWire.thumb) else { continue }
            result[key, default: []].append(file)
        }
        mediaIndex = result
        return result
    }

    private func localFile(_ hash: String) -> URL? {
        [store.awaiting(hash), store.blob(hash)].first { FileManager.default.fileExists(atPath: $0.path) }
    }

    func backupFiles(wifi: Bool) async throws -> Result {
        guard !backupRunning else { return result() }
        backupRunning = true
        defer { backupRunning = false }
        overLimit = 0
        var available: Int64?
        var used = mediaObjects().values.reduce(Int64(0)) { sum, objects in
            sum + objects.compactMap(\.bytes).filter { $0 >= 0 && $0 <= Self.fileLimit }.reduce(0, +)
        }
        var done: Set<String> = []
        for row in filesToUpload where done.insert(row.hash).inserted {
            try Task.checkCancellation()
            let key = CloudWire.blob + row.hash
            let thumbnailKey = CloudWire.thumb + row.hash
            let known = mediaObjects()[key] ?? []
            var verified = known.first { $0.sha256Checksum == row.hash && $0.bytes == row.size }
            // Verify by id immediately before releasing an only-copy hold.
            if let object = verified, FileManager.default.fileExists(atPath: store.awaiting(row.hash).path) {
                let current: DriveObject?
                do { current = try await drive.metadata(object.id) }
                catch CloudError.missing { current = nil }
                try Task.checkCancellation()
                if let current, current.live, current.key == key, current.sha256Checksum == row.hash,
                   current.bytes == row.size {
                    try store.confirm(row.hash)
                } else {
                    verified = nil
                    journal.objects[object.id] = current
                    mediaIndex = nil
                    try save()
                }
            }
            if verified == nil {
                guard row.size <= Self.fileLimit else {
                    retry[key] = nil
                    overLimit += 1
                    continue
                }
                guard let file = localFile(row.hash), wifi || row.size <= Self.wifiLimit else {
                    retry[key] = nil
                    retry[thumbnailKey] = nil
                    continue
                }
                guard retry[key]?.date ?? .distantPast <= Date() else { continue }
                do {
                    guard try isLive(row) else { continue }
                    if available == nil { available = try await drive.available() }
                    guard row.size <= Self.totalLimit - used,
                          row.size <= (available ?? 0) - Self.diskReserve else { overLimit += 1; continue }
                    let digest = try fileDigest(file)
                    guard digest.size == row.size, digest.sha == row.hash else { continue }
                    // Another device may have published this key since the change checkpoint.
                    let existing = try await drive.list(key: key)
                    let object: DriveObject
                    if let verified = existing.first(where: { $0.sha256Checksum == row.hash && $0.bytes == row.size }) {
                        object = verified
                    } else {
                        guard try isLive(row) else { continue }
                        object = try await drive.put(key, file: file, size: row.size, sha: row.hash, directory: directory,
                                                     wifiOnly: row.size > Self.wifiLimit)
                        used += row.size
                        available = available.map { $0 - row.size }
                    }
                    try Task.checkCancellation()
                    journal.objects[object.id] = object
                    mediaIndex = nil
                    try save()
                    await drive.finish(key, id: object.id, directory: directory)
                    try store.confirm(row.hash)
                    retry[key] = nil
                    for extra in existing where extra.id != object.id {
                        guard let checksum = extra.sha256Checksum, checksum != row.hash else { continue }
                        do {
                            let actual = try await drive.metadata(extra.id)
                            guard actual.key == key, actual.sha256Checksum == checksum else { continue }
                            try await drive.delete(extra.id)
                            journal.objects[extra.id] = nil
                            mediaIndex = nil
                            try save()
                        } catch CloudError.missing {}
                    }
                } catch CloudError.quota { overLimit += 1 }
                catch CloudError.signInAgain { throw CloudError.signInAgain }
                catch {
                    try Task.checkCancellation()
                    backoff(key)
                    if error is URLError { throw error }
                }
            } else { retry[key] = nil }

            guard mediaObjects()[thumbnailKey] == nil, let source = localFile(row.hash) else {
                retry[thumbnailKey] = nil
                continue
            }
            guard retry[thumbnailKey]?.date ?? .distantPast <= Date() else { continue }
            guard let thumbnail = await Self.thumbnail(source, mime: row.mime) else {
                retry[thumbnailKey] = nil
                continue
            }
            do {
                try Task.checkCancellation()
                if available == nil { available = try await drive.available() }
                let bytes = Int64(thumbnail.count)
                guard try isLive(row), bytes <= Self.totalLimit - used,
                      bytes <= (available ?? 0) - Self.diskReserve else { continue }
                let temp = directory.appendingPathComponent("thumbnail-" + CloudWire.id())
                defer { try? FileManager.default.removeItem(at: temp) }
                try thumbnail.write(to: temp)
                let sha = hex(SHA256.hash(data: thumbnail))
                let thumb = try await drive.put(thumbnailKey, file: temp, size: bytes, sha: sha, directory: directory)
                journal.objects[thumb.id] = thumb
                mediaIndex = nil
                try save()
                await drive.finish(thumbnailKey, id: thumb.id, directory: directory)
                used += bytes
                available = available.map { $0 - bytes }
                retry[thumbnailKey] = nil
            } catch CloudError.signInAgain { throw CloudError.signInAgain }
            catch { try Task.checkCancellation(); backoff(thumbnailKey) }
        }
        return result()
    }

    private func isLive(_ row: FileRow) throws -> Bool {
        var live = false
        try store.visitCloudRows(collections: false, ids: [row.uid], collection: { _ in }, item: {
            live = $0.content?.v.hash == row.hash && $0.content?.v.size == row.size
        })
        return live
    }

    private static func thumbnail(_ file: URL, mime: String?) async -> Data? {
        let image = CGImageSourceCreateWithURL(file as CFURL, nil)
        let preview: CGImage?
        if mime?.hasPrefix("video/") == true {
            let generator = AVAssetImageGenerator(asset: AVURLAsset(url: file))
            generator.maximumSize = CGSize(width: 256, height: 256)
            generator.appliesPreferredTrackTransform = true
            preview = try? await generator.image(at: .zero).image
        } else if mime == "application/pdf", let pdf = CGPDFDocument(file as CFURL), let page = pdf.page(at: 1) {
            let bounds = CGRect(x: 0, y: 0, width: 256, height: 256)
            guard let canvas = CGContext(data: nil, width: 256, height: 256, bitsPerComponent: 8,
                                         bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                                         bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else { return nil }
            canvas.setFillColor(red: 1, green: 1, blue: 1, alpha: 1)
            canvas.fill(bounds)
            canvas.concatenate(page.getDrawingTransform(.mediaBox, rect: bounds, rotate: 0, preserveAspectRatio: true))
            canvas.drawPDFPage(page)
            preview = canvas.makeImage()
        } else { preview = nil }
        guard image != nil || preview != nil else { return nil }
        for pixels in [256, 160, 96] {
            let options: [CFString: Any] = [kCGImageSourceCreateThumbnailFromImageAlways: true,
                                            kCGImageSourceThumbnailMaxPixelSize: pixels,
                                            kCGImageSourceCreateThumbnailWithTransform: true]
            let scaled = preview ?? image.flatMap { CGImageSourceCreateThumbnailAtIndex($0, 0, options as CFDictionary) }
            guard let scaled else { return nil }
            let data = NSMutableData()
            guard let jpeg = CGImageDestinationCreateWithData(data, UTType.jpeg.identifier as CFString, 1, nil) else { return nil }
            CGImageDestinationAddImage(jpeg, scaled,
                                       [kCGImageDestinationLossyCompressionQuality: 0.68 * Double(pixels) / 256] as CFDictionary)
            if CGImageDestinationFinalize(jpeg), Int64(data.length + 32) <= thumbLimit {
                let bytes = data as Data
                var checked = Data(SHA256.hash(data: bytes))
                checked.append(bytes)
                return checked
            }
        }
        return nil
    }

    private func backoff(_ key: String) {
        let delay = min(300, (retry[key]?.delay ?? 2.5) * 2)
        retry[key] = (Date().addingTimeInterval(delay), delay)
    }

    func fetch(_ media: Media, hash: String, size: Int64, target: URL) async throws -> URL {
        guard CloudWire.isHex(hash, 64) else { throw CloudError.invalid }
        while transfers >= 4 { try await Task.sleep(for: .milliseconds(100)) }
        transfers += 1
        defer { transfers -= 1 }
        let files = FileManager.default
        if files.fileExists(atPath: target.path) { return target }
        let isThumb = media == .thumbnail
        let key = (isThumb ? CloudWire.thumb : CloudWire.blob) + hash
        let retryKey = "get:" + key
        guard retry[retryKey]?.date ?? .distantPast <= Date() else { throw CloudError.unavailable }
        var attempted: Set<String> = []
        for listing in [false, true] {
            let candidates = listing ? try await drive.list(key: key) : mediaObjects()[key] ?? []
            for object in candidates {
                let eligible = isThumb ? object.bytes.map { $0 > 32 && $0 <= Self.thumbLimit } == true
                                       : object.bytes == size && object.sha256Checksum == hash
                let identity = "\(key)\n\(object.id)\n\(object.sha256Checksum ?? "")"
                guard eligible, attempted.insert(identity).inserted else { continue }
                let partial = directory.appendingPathComponent("media-" + CloudWire.hash(identity))
                do {
                    try await drive.download(object, to: partial, maximum: isThumb ? Self.thumbLimit : Self.fileLimit)
                    try Task.checkCancellation()
                    try files.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
                    if isThumb {
                        let raw = try Data(contentsOf: partial)
                        let image = raw.dropFirst(32)
                        guard Data(SHA256.hash(data: image)) == Data(raw.prefix(32)) else { throw CloudError.invalid }
                        try image.write(to: target, options: .atomic)
                        try? files.removeItem(at: partial)
                    } else {
                        let digest = try fileDigest(partial)
                        guard digest.size == size, digest.sha == hash else { throw CloudError.invalid }
                        do { try files.moveItem(at: partial, to: target) }
                        catch { if !files.fileExists(atPath: target.path) { throw error } }
                    }
                    retry[retryKey] = nil
                    return target
                } catch CloudError.invalid { try? files.removeItem(at: partial) }
                catch CloudError.missing { try? files.removeItem(at: partial) }
                catch { try Task.checkCancellation(); backoff(retryKey); throw error }
            }
        }
        backoff(retryKey)
        throw CloudError.missing
    }
}
