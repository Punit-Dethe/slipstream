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
        var remerged: Int64?
        /// Earlier versions of the app passed over what they did not know in the records.
        var format: Int? = 1
    }

    private struct Selection {
        let uid, digest: String
        var retained: CloudRecord? = nil
    }

    private struct Publication {
        let bucket: Int
        let write: Write
        let payload: URL
        let abandoned: Write?
    }
    private typealias PublicationOutcome = (Publication, Swift.Result<DriveObject, Error>)

    private struct FileRow {
        let uid, hash: String
        let size: Int64
        let mime: String?
    }

    private struct FileJob {
        let row: FileRow
        let uploadBlob, uploadThumb, search: Bool
        let known: [DriveObject]
    }

    private struct FileOutcome {
        let hash: String
        var uploaded: [(key: String, object: DriveObject, charged: Int64)] = []
        var failed: [(key: String, error: Error)] = []
        var removed: [String] = []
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
    private var fileCheckpointFresh = false
    private var retry: [String: (date: Date, delay: Double)] = [:]
    private var networkVersion = 0

    func networkChanged() {
        networkVersion &+= 1
        retry.removeAll()
    }
    private var filesToUpload: [FileRow] = []
    private var mediaIndex: [String: [DriveObject]]?
    private let devices: CloudDevices?
    private(set) var deviceResult: CloudDevices.Result?
    private let hubKeys: HubKeys?
    private let groupStore: GroupStore?
    private let own: String?
    private(set) var hubKey: HubKey?
    private var publishedKeys = Set<String>()
    private var hubCollections = Set<String>()

    init(store: LibraryStore, drive: DriveStore, account: String, identity: PhoneIdentity? = nil,
         hubEnabled: Bool = false) throws {
        self.store = store
        self.drive = drive
        directory = store.disk.root.appendingPathComponent("drive-" + CloudWire.hash(account), isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication])
        journalURL = directory.appendingPathComponent("journal.json")
        if FileManager.default.fileExists(atPath: journalURL.path) {
            journal = try JSONDecoder().decode(Journal.self, from: Data(contentsOf: journalURL))
            if journal.format != 1 {
                journal.format = 1
                journal.token = nil
                journal.rebuild = true
                journal.dirty = nil
            }
        } else {
            journal = Journal()
            try JSONEncoder().encode(journal).write(to: journalURL, options: .atomic)
        }
        let folder = directory
        devices = try identity.map { try CloudDevices(drive: drive, directory: folder, disk: store.disk, identity: $0) }
        hubKeys = hubEnabled ? HubKeys(drive: drive, directory: directory, account: account) : nil
        groupStore = identity.map { _ in GroupStore(disk: store.disk) }
        own = identity?.id
    }

    private func save() throws { try JSONEncoder().encode(journal).write(to: journalURL, options: .atomic) }

    func signIn(name: String) async throws -> DeviceList? {
        try await devices?.signIn(name: name, now: LibraryClock.wallTime())
    }

    func withdrawIntroduction() async throws { try await devices?.withdraw() }

    func leaveDevices() async throws -> String? {
        try await devices?.leave(now: LibraryClock.wallTime())
    }

    func rotateHubKey() async throws { try await hubKeys?.rotate() }

    func clearHubKey() async throws { try await hubKeys?.clear() }

    /// Deletes all Slipstream backup files from Google Drive (sign-out "delete backup" choice, ACCOUNT_AND_ALL.md section 4).
    func deleteAllFromDrive() async throws {
        var fileIDs = Set<String>()
        var folderIDs = Set<String>()
        func collect(_ object: DriveObject) {
            if object.key == "@folder" || object.mimeType == "application/vnd.google-apps.folder" {
                folderIDs.insert(object.id)
            } else {
                fileIDs.insert(object.id)
            }
        }
        for object in try await drive.list() { collect(object) }
        // Also include locally known Drive IDs in case Drive's files.list index lags behind recent uploads.
        for object in journal.objects.values { collect(object) }
        for write in journal.active.values { if let id = write.id { fileIDs.insert(id) } }
        for write in journal.pending.values { if let id = write.id { fileIDs.insert(id) } }
        for prev in journal.obsolete.values { if let id = prev.id { fileIDs.insert(id) } }
        if let deviceIDs = await devices?.knownObjectIDs() { fileIDs.formUnion(deviceIDs) }
        if let hubID = await hubKeys?.knownObjectID() { fileIDs.insert(hubID) }
        if let entries = try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil) {
            struct ReservedUpload: Decodable { let id: String }
            for entry in entries where entry.lastPathComponent.hasPrefix("upload-") {
                if let data = try? Data(contentsOf: entry),
                   let reserved = try? JSONDecoder().decode(ReservedUpload.self, from: data),
                   !reserved.id.isEmpty {
                    fileIDs.insert(reserved.id)
                }
            }
        }
        fileIDs.subtract(folderIDs)
        try await withThrowingTaskGroup(of: Void.self) { group in
            var running = 0
            for id in fileIDs {
                if running >= 4 {
                    try await group.next()
                    running -= 1
                }
                let drive = self.drive
                group.addTask { try await drive.delete(id) }
                running += 1
            }
            try await group.waitForAll()
        }
        for id in folderIDs {
            try await drive.delete(id)
        }
        try? await hubKeys?.clear()
        journal = Journal()
        retry.removeAll()
        filesToUpload.removeAll()
        mediaIndex = nil
        deviceResult = nil
        hubKey = nil
        publishedKeys.removeAll()
        hubCollections.removeAll()
        fileCheckpointFresh = false
        if let entries = try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil) {
            for entry in entries { try? FileManager.default.removeItem(at: entry) }
        }
        try save()
    }

    func restoreHubKey() async -> HubKey? {
        if hubKey == nil { hubKey = await hubKeys?.savedKey() }
        return hubKey
    }

    func takePublications() -> Set<String> {
        defer { publishedKeys.removeAll() }
        return publishedKeys
    }

    func missingHubKeys(_ keys: Set<String>) -> Set<String> {
        keys.subtracting(journal.objects.values.compactMap(\.key))
    }

    func mergeHubRecords(_ message: HubMessage) throws -> Bool {
        let collections = message.collections ?? []
        var items = message.items ?? []
        for row in collections { try CloudRecord.collection(row).validate() }
        for index in items.indices {
            try CloudRecord.item(items[index]).validate()
            items[index].dropWithdrawnContent()
        }
        let revision = try store.revision()
        let coverage = try LibraryDatabase(directory.appendingPathComponent("coverage.sqlite"))
        hubCollections.formUnion(collections.flatMap { [$0.uid] + ($0.aliases ?? []) })
        let identities = hubCollections.union(try coverage.ids(Self.collectionKind, after: -1))
        let cloudItems = try knownCloudItems(in: coverage)
        try store.applyCloud(collections: collections, items: items, identities: identities, cloudItems: cloudItems)
        guard try store.revision() != revision else { return false }
        let due = Date().addingTimeInterval(300)
        for record in collections.map(CloudRecord.collection) + items.map(CloudRecord.item) {
            let key = "\(record.bucket):\(record.uid):\(try record.fingerprint())"
            if journal.relay[key] == nil { journal.relay[key] = due }
        }
        try save()
        return true
    }

    func liveRecords(after revision: Int64) throws -> [Data] {
        var records: [CloudRecord] = []
        let encoder = JSONEncoder()
        var bytes = 0
        func append(_ record: CloudRecord) throws {
            guard bytes < 4 * HubMessage.recordLimit,
                  record.stamps.max()?.suffix(16) == store.writer.prefix(16) else { return }
            let size = try encoder.encode(record).count
            guard size < HubMessage.recordLimit else { return }
            bytes += size
            records.append(record)
        }
        try store.visitCloudRows(collections: true, after: revision, route: .hub,
                                 collection: { try append(.collection($0)) }, item: { _ in })
        try store.visitCloudRows(collections: false, after: revision, route: .hub, collection: { _ in }, item: {
            if let row = try itemForCloud($0) { try append(.item(row)) }
        })
        return try HubMessage.encodeRecords(records)
    }

    private func checkGroupAccount() throws {
        guard let groupStore, let own else { return }
        if try groupStore.load().setAside(own, own: own) {
            throw LANError(status: 403, code: "account_conflict")
        }
    }

    func sync(now: Date = Date(), deferFetch: Bool = false) async throws -> Result {
        try checkGroupAccount()
        guard !syncing, !backupRunning else { throw CancellationError() }
        syncing = true
        fileCheckpointFresh = false
        defer { syncing = false }
        try store.migrate()
        // When every computer has caught up on the LAN, defer a read-only check. Relay and
        // publication always check the feed first, including after an interrupted write.
        let before = try store.revision()
        let remergeGen = try store.cloudRemergeGeneration()
        let needsRemerge = remergeGen != (journal.remerged ?? 0)
        let asksForKeys = try store.driveKeysMissing()
        if deferFetch, !needsRemerge, !asksForKeys, journal.token != nil, journal.pending.isEmpty, journal.relay.isEmpty,
           !journal.rebuild, lastRevision == before {
            return result()
        }

        var inventory = try await drive.inventory(since: journal.token, known: journal.objects)
        try Task.checkCancellation()
        deviceResult = try await devices?.sync(inventory.objects, now: LibraryClock.wallTime())
        if let path = deviceResult?.published, hubKeys != nil { publishedKeys.insert(path) }
        if deviceResult?.removed == true { return result() }
        try checkGroupAccount()
        if let hubKeys {
            do {
                let list = try groupStore?.load() ?? DeviceList()
                let (key, publication) = try await hubKeys.sync(inventory.objects, local: list.hub.flatMap { HubKey($0) },
                                                                latest: list.clock.latest(now: LibraryClock.wallTime()))
                try Task.checkCancellation()
                try checkGroupAccount()
                hubKey = key
                if let publication {
                    var objects = inventory.objects
                    objects[publication.id] = publication
                    inventory = DriveStore.Inventory(token: inventory.token, objects: objects)
                    publishedKeys.insert(key.path)
                }
            } catch is CancellationError { throw CancellationError() }
            catch { /* Drive collection sync also works when the hub key is unavailable. */ }
        }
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

        if asksForKeys {
            // The copies here are without the keys, so they are read from Drive again.
            for object in stateObjects(journal.objects) where object.key.flatMap(CloudStateKey.init)?.bucket == CloudStateKey.collections {
                try? FileManager.default.removeItem(at: directory.appendingPathComponent(snapshotName(object)))
            }
            journal.dirty = (journal.dirty ?? (journal.rebuild ? Set(0...CloudStateKey.collections) : [])).union([CloudStateKey.collections])
            journal.rebuild = true
            try save()
            try store.driveKeysAsked()
        }
        let oldStates = stateObjects(journal.objects)
        var newStates = stateObjects(inventory.objects)
        let refreshCoverage = journal.rebuild || oldStates != newStates || !journal.unreadable.isEmpty
        var importedAll = false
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
            if needsRemerge { dirty = Set(0...CloudStateKey.collections) }
            if (hadCrossShardAliases || journal.crossShard?.values.contains(true) == true),
               dirty.contains(where: { $0 != CloudStateKey.collections }) {
                dirty.formUnion(0..<CloudStateKey.collections)
            }
            let importRemote = needsRemerge || journal.token == nil || oldStates != newStates || previouslyUnreadable != journal.unreadable
            if !dirty.isEmpty {
                try rebuild(newStates, buckets: dirty, importRemote: importRemote)
                importedAll = importRemote && dirty.count == CloudStateKey.collections + 1
            }
            journal.rebuild = false
            journal.dirty = []
            removeUnusedSnapshots(keeping: Set(newStates.map(snapshotName)))
        }
        if needsRemerge, !importedAll {
            try remergeCoverage()
        }
        let inventoryChanged = journal.objects != inventory.objects
        if inventoryChanged {
            journal.objects = inventory.objects
            mediaIndex = nil
        }
        if inventoryChanged || refreshCoverage || needsRemerge || journal.token != inventory.token {
            journal.token = inventory.token
            journal.remerged = remergeGen
            try save()
        }

        let revision = try store.revision()
        if !refreshCoverage, !needsRemerge, lastRevision == revision, journal.pending.isEmpty,
           journal.relay.values.allSatisfy({ $0 > now }) {
            if !journal.obsolete.isEmpty { try await cleanReplaced() }
            fileCheckpointFresh = true
            return result()
        }
        let aggregate = try LibraryDatabase(directory.appendingPathComponent("coverage.sqlite"))
        let previousRelay = journal.relay
        let (selected, files, waiting) = try select(using: aggregate, now: now)
        waitingRecords = waiting
        if journal.relay != previousRelay { try save() }
        try await publish(selected)
        let committed = Set(selected.flatMap { bucket, rows in
            rows.map { "\(bucket):\($0.uid):\($0.digest)" }
        })
        if journal.relay.keys.contains(where: committed.contains) {
            journal.relay = journal.relay.filter { !committed.contains($0.key) }
            try save()
        }
        try await cleanReplaced()
        lastRevision = revision == (try store.revision()) ? revision : nil
        filesToUpload = files.sorted { ($0.size, $0.uid) < ($1.size, $1.uid) }
        fileCheckpointFresh = true
        return result()
    }

    private var lastRevision: Int64?
    private var waitingRecords = 0
    private var overLimit = 0

    /// The library revision whose changes are all in Drive, if the last pass left nothing waiting.
    func backedUpRevision() -> Int64? {
        journal.pending.isEmpty && waitingRecords == 0 ? lastRevision : nil
    }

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
        let indexed = journal.crossShard ?? [:]
        var unreadable: Set<String> = []
        var crossShard: [String: Bool] = [:]
        let drive = self.drive, store = self.store
        try await withThrowingTaskGroup(of: (id: String, name: String, linked: Bool?).self) { group in
            var running = 0
            func record(_ result: (id: String, name: String, linked: Bool?)) {
                if let linked = result.linked { crossShard[result.name] = linked }
                else { unreadable.insert(result.id) }
            }
            for object in states {
                try Task.checkCancellation()
                guard let key = object.key.flatMap(CloudStateKey.init) else { continue }
                let name = snapshotName(object)
                let target = directory.appendingPathComponent(name)
                let cached = FileManager.default.fileExists(atPath: target.path) && !previous.contains(object.id)
                if cached, let linked = indexed[name] {
                    crossShard[name] = linked
                    continue
                }
                if running == 4, let completed = try await group.next() {
                    record(completed)
                    running -= 1
                }
                group.addTask {
                    let linked = try await Self.cacheState(object, key: key, target: target, cached: cached, drive: drive, store: store)
                    return (object.id, name, linked)
                }
                running += 1
            }
            for try await completed in group { record(completed) }
        }
        try Task.checkCancellation()
        journal.unreadable = unreadable
        journal.crossShard = crossShard
    }

    private static func cacheState(_ object: DriveObject, key: CloudStateKey, target: URL, cached: Bool,
                                   drive: DriveStore, store: LibraryStore) async throws -> Bool? {
        let partial = target.appendingPathExtension("partial")
        do {
            if !cached {
                try await drive.download(object, to: partial, maximum: Self.gzipLimit)
                if let sha = object.sha256Checksum, try fileDigest(partial).sha != sha { throw CloudError.invalid }
            }
            var linked = false
            var vault: LibraryCollection?
            try CloudWire.read(cached ? target : partial, key: key) { record in
                if case .collection(let row) = record, row.vault?.values.contains(where: { !$0.v.isEmpty }) == true { vault = row }
                if key.bucket != CloudStateKey.collections,
                   record.aliases.contains(where: { CloudWire.bucket($0) != key.bucket }) { linked = true }
            }
            if !cached {
                try Task.checkCancellation()
                let files = FileManager.default
                if let vault {
                    // The keys go to the Keychain. The copy of the records that stays here is without them.
                    try store.applyCloud(collections: [vault], items: [], identities: [])
                    let clean = target.appendingPathExtension("clean")
                    defer { try? files.removeItem(at: clean) }
                    try Self.copyWithoutKeys(partial, key: key, to: clean)
                    try files.removeItem(at: partial)
                    try files.moveItem(at: clean, to: partial)
                }
                if files.fileExists(atPath: target.path) { try files.removeItem(at: target) }
                try files.moveItem(at: partial, to: target)
            }
            return linked
        } catch CloudError.invalid {
            try? FileManager.default.removeItem(at: partial)
            return nil
        } catch is DecodingError {
            try? FileManager.default.removeItem(at: partial)
            return nil
        }
    }

    private static func copyWithoutKeys(_ source: URL, key: CloudStateKey, to target: URL) throws {
        try CloudWire.write(target, key: key, device: "") { append in
            try CloudWire.read(source, key: key) { record in
                if case .collection(let row) = record { try append(.collection(row.withoutKeys)) } else { try append(record) }
            }
        }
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

    private func knownCloudItems(in db: LibraryDatabase) throws -> Set<String> {
        var result = Set(try db.ids(Self.itemKind, after: -1))
        for (bucket, write) in journal.active where bucket != CloudStateKey.collections {
            result.formUnion(write.uids)
        }
        for (bucket, write) in journal.pending where bucket != CloudStateKey.collections {
            result.formUnion(write.uids)
        }
        return result
    }

    private func importCoverage(_ db: LibraryDatabase, rebuildCollections: Bool, itemBuckets: Set<Int>,
                                collectionAliases: [String: [String]]) throws {
        let collectionIDs = rebuildCollections ? try db.ids(Self.collectionKind, after: -1) : []
        var identities = Set(collectionIDs)
        for aliases in collectionAliases.values { identities.formUnion(aliases) }
        let cloudItems = itemBuckets.isEmpty ? Set<String>() : try knownCloudItems(in: db)
        let decoder = JSONDecoder()
        var collections: [LibraryCollection] = []
        var items: [LibraryItem] = []
        var bytes = 0
        func flush() throws {
            guard !collections.isEmpty || !items.isEmpty else { return }
            try Task.checkCancellation()
            try store.applyCloud(collections: collections, items: items, identities: identities, cloudItems: cloudItems)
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

    private func remergeCoverage() throws {
        let aggregate = try LibraryDatabase(directory.appendingPathComponent("coverage.sqlite"))
        let decoder = JSONDecoder()
        var collectionAliases = Aliases()
        for uid in try aggregate.ids(Self.collectionKind, after: -1) {
            guard let body = try aggregate.row(Self.collectionKind, id: uid) else { continue }
            let row = try decoder.decode(LibraryCollection.self, from: body)
            collectionAliases.join(uid, row.aliases ?? [])
        }
        try importCoverage(aggregate, rebuildCollections: true,
                           itemBuckets: Set(0..<CloudStateKey.collections),
                           collectionAliases: collectionAliases.groups())
    }

    private static func normalizeCovered(_ item: LibraryItem,
                                         includeCollection: (String, Field<Bool>, Bool) -> String?) -> LibraryItem {
        var row = item
        let encrypted = item.content?.v.isLocked == true
        if let fields = item.membership {
            var kept: [String: Field<Bool>] = [:]
            for (id, value) in fields {
                guard let canonical = includeCollection(id, value, encrypted) else { continue }
                kept[canonical] = newest(kept[canonical], value)
            }
            row.membership = kept.isEmpty ? nil : kept
        }
        row.keys = nil
        return row.wire
    }

    /// A row kept from the previous shard file (rule 3), minus what "Remove it from Drive" took out of Drive.
    static func keeping(_ record: CloudRecord, without removed: Set<String>) -> CloudRecord? {
        guard !removed.isEmpty else { return record }
        switch record {
        case .collection(let row):
            return removed.contains(row.uid) ? nil : record
        case .item(var row):
            guard let fields = row.membership, fields.keys.contains(where: removed.contains) else { return record }
            let kept = fields.filter { !removed.contains($0.key) }
            row.membership = kept.isEmpty ? nil : kept
            guard row.suppressed || kept.values.contains(where: \.v) else { return nil }
            return .item(row)
        }
    }

    private func itemForCloud(_ item: LibraryItem) throws -> LibraryItem? {
        var row = item
        guard var field = row.content, field.v.text == nil, !field.v.isFile else { return row }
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
        // ACCOUNT_AND_ALL.md section 4: with "Remove it from Drive" the collection's name and its memberships leave
        // this device's Drive state, and so does an item left with nothing else there.
        let removed = try store.driveRemovals()
        try store.visitCloudRows(collections: true, collection: { row in
            let raw = try db.row(Self.collectionKind, id: row.uid)
            let covered = try raw.map { CloudRecord.collection(try decoder.decode(LibraryCollection.self, from: $0)) }
            _ = try consider(.collection(row), covered: covered)
        }, item: { _ in })
        let includeCollection = try store.cloudMembershipFilter()
        try store.visitCloudRows(collections: false, collection: { _ in }, item: { item in
            guard let row = try itemForCloud(item) else { return }
            var raw = try db.row(Self.itemKind, id: row.uid)
            if raw == nil, let aliases = row.aliases {
                for alias in aliases {
                    if let found = try db.row(Self.itemKind, id: alias) {
                        raw = found
                        break
                    }
                }
            }
            let bareSuppressed = row.suppressed && (row.membership?.isEmpty ?? true)
            let own = owned.contains(row.uid) || (row.aliases ?? []).contains(where: owned.contains)
            if bareSuppressed, raw == nil, !own { return }
            let covered = try raw.map {
                Self.normalizeCovered(try decoder.decode(LibraryItem.self, from: $0), includeCollection: includeCollection)
            }
            if try consider(.item(row), covered: covered.map(CloudRecord.item)),
               let content = row.content?.v, let hash = content.hash, let size = content.size {
                files.append(FileRow(uid: row.uid, hash: hash, size: size, mime: content.mime))
            }
        })
        for (bucket, active) in journal.active {
            guard let key = CloudStateKey(active.key),
                  let object = active.id.flatMap({ journal.objects[$0] })
                    ?? journal.objects.values.first(where: { $0.key == active.key && $0.sha256Checksum == active.sha })
            else { continue }
            let snapshot = directory.appendingPathComponent(snapshotName(object))
            guard FileManager.default.fileExists(atPath: snapshot.path) else { continue }
            var activeRecords: [CloudRecord] = []
            try? CloudWire.read(snapshot, key: key) { activeRecords.append($0) }
            guard !activeRecords.isEmpty else { continue }
            let withheld = try store.withheldCloudUIDs(collections: bucket == CloudStateKey.collections,
                                                       candidates: activeRecords.map(\.uid))
            guard !withheld.isEmpty else { continue }
            let live = Set((selected[bucket] ?? []).map(\.uid))
            var added = false
            for record in activeRecords where !live.contains(record.uid) && withheld.contains(record.uid) {
                guard let kept = Self.keeping(record, without: removed) else { continue }
                selected[bucket, default: []].append(Selection(uid: kept.uid, digest: try kept.fingerprint(), retained: kept))
                added = true
            }
            if added { selected[bucket]?.sort { $0.uid < $1.uid } }
        }
        journal.relay = relay
        return (selected, files, waiting)
    }

    private func publish(_ selection: [Int: [Selection]]) async throws {
        var batch: [Publication] = []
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
            let abandoned = pending.flatMap { $0.key == write.key ? nil : $0 }
            let large = write.size > DriveStore.smallUpload
            if large, !batch.isEmpty {
                try await publishBatch(batch)
                batch.removeAll(keepingCapacity: true)
            }
            if let abandoned { journal.obsolete[abandoned.key] = Previous(sha: abandoned.sha, id: abandoned.id) }
            journal.pending[bucket] = write
            batch.append(Publication(bucket: bucket, write: write, payload: payload, abandoned: abandoned))
            if large || batch.count == 3 {
                try await publishBatch(batch)
                batch.removeAll(keepingCapacity: true)
            }
        }
        if !batch.isEmpty { try await publishBatch(batch) }
    }

    private func publishBatch(_ batch: [Publication]) async throws {
        try save()
        for job in batch {
            if let pending = job.abandoned {
                await drive.abandon(pending.key, directory: directory)
                try? FileManager.default.removeItem(at: directory.appendingPathComponent("write-" + CloudWire.hash(pending.key)))
            }
        }
        let drive = self.drive, directory = self.directory
        let outcomes = await withTaskGroup(of: PublicationOutcome.self) { group in
            for job in batch {
                group.addTask {
                    let write = job.write
                    do {
                        let object = try await drive.put(write.key, file: job.payload, size: write.size, sha: write.sha, directory: directory)
                        return (job, .success(object))
                    } catch { return (job, .failure(error)) }
                }
            }
            var outcomes: [PublicationOutcome] = []
            for await outcome in group { outcomes.append(outcome) }
            return outcomes
        }
        try Task.checkCancellation()

        var failure: Error?
        var finished: [(Publication, DriveObject?)] = []
        for (job, outcome) in outcomes {
            let bucket = job.bucket, write = job.write
            guard journal.pending[bucket]?.key == write.key else { continue }
            switch outcome {
            case .failure(let error):
                if failure == nil { failure = error }
                if (error as? CloudError) == .invalid {
                    journal.obsolete[write.key] = Previous(sha: write.sha, id: write.id)
                    journal.pending[bucket] = nil
                    finished.append((job, nil))
                }
            case .success(let object):
                if let active = journal.active[bucket], active.key != write.key {
                    journal.obsolete[active.key] = Previous(sha: active.sha, id: active.id)
                }
                var committed = write
                committed.id = object.id
                journal.active[bucket] = committed
                journal.pending[bucket] = nil
                journal.objects[object.id] = object
                if hubKeys != nil { publishedKeys.insert(write.key) }
                journal.rebuild = true
                journal.dirty = (journal.dirty ?? []).union([bucket])
                finished.append((job, object))
            }
        }
        if !finished.isEmpty {
            try save()
            for (job, object) in finished {
                if let object {
                    let snapshot = directory.appendingPathComponent(snapshotName(object))
                    if job.bucket == CloudStateKey.collections, let key = CloudStateKey(job.write.key) {
                        try? Self.copyWithoutKeys(job.payload, key: key, to: snapshot)
                    } else {
                        try? FileManager.default.linkItem(at: job.payload, to: snapshot)
                    }
                    await drive.finish(job.write.key, id: object.id, directory: directory)
                } else {
                    await drive.abandon(job.write.key, directory: directory)
                }
                try? FileManager.default.removeItem(at: job.payload)
            }
        }
        if let failure { throw failure }
    }

    private func prepare(_ rows: [Selection], bucket: Int, digest: String) throws -> (Write, URL) {
        let key = CloudStateKey(writer: journal.writer, bucket: bucket)
        let target = directory.appendingPathComponent("write-" + CloudWire.hash(key.path))
        let ids = rows.map(\.uid)
        let liveIDs = rows.filter { $0.retained == nil }.map(\.uid)
        var liveRecords: [String: CloudRecord] = [:]
        if !liveIDs.isEmpty {
            try store.visitCloudRows(collections: bucket == CloudStateKey.collections, ids: liveIDs,
                                     collection: { liveRecords[$0.uid] = .collection($0) }, item: {
                guard let row = try itemForCloud($0) else { throw CloudError.unavailable }
                liveRecords[row.uid] = .item(row)
            })
        }
        do {
            try CloudWire.write(target, key: key, device: store.writer) { append in
                for selection in rows {
                    guard let record = selection.retained ?? liveRecords[selection.uid],
                          record.uid == selection.uid,
                          try record.fingerprint() == selection.digest
                    else { throw CloudError.unavailable }
                    try append(record)
                }
            }
            let body = try fileDigest(target)
            // It holds the keys until it is in Drive.
            var place = target
            var values = URLResourceValues()
            values.isExcludedFromBackup = true
            try? place.setResourceValues(values)
            return (Write(key: key.path, digest: digest, sha: body.sha, size: body.size, uids: ids), target)
        } catch {
            try? FileManager.default.removeItem(at: target)
            throw error
        }
    }

    private func cleanReplaced() async throws {
        var changed = false
        let cutoff = Date().addingTimeInterval(-7 * 86_400)
        let visible = Dictionary(grouping: journal.objects.values.compactMap { file -> DriveObject? in
            guard let key = file.key, let old = journal.obsolete[key], old.sha == file.sha256Checksum,
                  !journal.unreadable.contains(file.id) else { return nil }
            return file
        }, by: { $0.key ?? "" })
        for (key, previous) in journal.obsolete {
            let listed = visible[key] ?? []
            if listed.isEmpty, let gone = previous.confirmedGone {
                if gone < cutoff { journal.obsolete[key] = nil; changed = true }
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
                changed = true
                if let bucket = CloudStateKey(key)?.bucket {
                    journal.dirty = (journal.dirty ?? []).union([bucket])
                }
            }
        }
        if changed { try save() }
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

    private func canReleaseOriginals() async -> Bool {
        guard let devices else { return true }
        return await devices.allComputersSignedIn()
    }

    func backupFiles(wifi: Bool) async throws -> Result {
        try checkGroupAccount()
        guard !backupRunning, !syncing else { return result() }
        backupRunning = true
        let network = networkVersion
        let freshCheckpoint = fileCheckpointFresh
        fileCheckpointFresh = false
        defer { backupRunning = false }
        overLimit = 0
        var available: Int64?
        var used = mediaObjects().values.reduce(Int64(0)) { sum, objects in
            sum + objects.compactMap(\.bytes).filter { $0 >= 0 && $0 <= Self.fileLimit }.reduce(0, +)
        }
        var unique: Set<String> = []
        let rows = filesToUpload.filter { unique.insert($0.hash).inserted }
        var index = 0
        while index < rows.count {
            var jobs: [FileJob] = []
            var reserved: Int64 = 0
            var changed = false
            while index < rows.count, jobs.count < 3 {
                try Task.checkCancellation()
                let row = rows[index]
                let large = row.size > DriveStore.smallUpload
                if large, !jobs.isEmpty { break }
                index += 1
                guard let job = try await fileJob(row, wifi: wifi, freshCheckpoint: freshCheckpoint,
                                                  known: mediaObjects()[CloudWire.blob + row.hash] ?? [],
                                                  changed: &changed) else { continue }
                if available == nil { available = try await drive.available() }
                try Task.checkCancellation()
                let room = min(Self.totalLimit - used, (available ?? 0) - Self.diskReserve) - reserved
                if job.uploadBlob, row.size > room {
                    if !jobs.isEmpty { index -= 1; break }
                    overLimit += 1
                    continue
                }
                let blob = job.uploadBlob ? row.size : 0
                let thumbnail = job.uploadThumb && Self.thumbLimit <= room - blob
                guard job.uploadBlob || thumbnail else { continue }
                reserved += blob + (thumbnail ? Self.thumbLimit : 0)
                jobs.append(FileJob(row: row, uploadBlob: job.uploadBlob, uploadThumb: thumbnail,
                                    search: job.search, known: job.known))
                if large, job.uploadBlob { break }
            }
            let outcomes = await withTaskGroup(of: FileOutcome.self) { group in
                for job in jobs { group.addTask { await self.sendFile(job) } }
                var results: [FileOutcome] = []
                for await outcome in group { results.append(outcome) }
                return results
            }
            try Task.checkCancellation()

            var passFailure: Error?
            for outcome in outcomes {
                for upload in outcome.uploaded {
                    journal.objects[upload.object.id] = upload.object
                    if hubKeys != nil { publishedKeys.insert(upload.key) }
                    retry[upload.key] = nil
                    used += upload.charged
                    available = available.map { $0 - upload.charged }
                    changed = true
                }
                for id in outcome.removed {
                    if let bytes = journal.objects.removeValue(forKey: id)?.bytes, (0...Self.fileLimit).contains(bytes) {
                        used = max(0, used - bytes)
                    }
                    changed = true
                }
                for issue in outcome.failed {
                    switch issue.error as? CloudError {
                    case .quota: overLimit += 1
                    case .signInAgain: passFailure = issue.error
                    default:
                        if network == networkVersion { backoff(issue.key) }
                        if let error = issue.error as? URLError, [.notConnectedToInternet, .cancelled].contains(error.code) {
                            passFailure = passFailure ?? error
                        }
                    }
                }
            }
            if changed {
                mediaIndex = nil
                try save()
            }
            let releases = await canReleaseOriginals()
            for outcome in outcomes {
                for upload in outcome.uploaded {
                    try Task.checkCancellation()
                    if releases, upload.key == CloudWire.blob + outcome.hash { try store.confirm(outcome.hash) }
                    await drive.finish(upload.key, id: upload.object.id, directory: directory)
                }
            }
            if let passFailure { throw passFailure }
        }
        return result()
    }

    private func fileJob(_ row: FileRow, wifi: Bool, freshCheckpoint: Bool, known initial: [DriveObject],
                         changed: inout Bool) async throws -> FileJob? {
        let key = CloudWire.blob + row.hash
        let thumb = CloudWire.thumb + row.hash
        var known = initial
        var backed = known.contains { $0.sha256Checksum == row.hash && $0.bytes == row.size }
        // Reconfirm an existing object immediately before releasing an only-copy hold.
        if backed, FileManager.default.fileExists(atPath: store.awaiting(row.hash).path),
           await canReleaseOriginals(),
           let object = known.first(where: { $0.sha256Checksum == row.hash && $0.bytes == row.size }) {
            let current: DriveObject?
            do { current = try await drive.metadata(object.id) }
            catch CloudError.missing { current = nil }
            try Task.checkCancellation()
            backed = current?.live == true && current?.key == key && current?.sha256Checksum == row.hash && current?.bytes == row.size
            if backed { try store.confirm(row.hash) }
            else {
                known.removeAll { $0.id == object.id }
                if let current, current.live, current.key == key { known.append(current) }
                journal.objects[object.id] = current?.live == true ? current : nil
                mediaIndex = nil
                changed = true
            }
        }
        if backed { retry[key] = nil }
        if !backed, row.size > Self.fileLimit { overLimit += 1; retry[key] = nil; return nil }
        guard localFile(row.hash) != nil, try isLive(row) else {
            retry[key] = nil
            retry[thumb] = nil
            return nil
        }
        let uploadBlob = !backed && (wifi || row.size <= Self.wifiLimit) && (retry[key]?.date ?? .distantPast) <= Date()
        let hasThumbnail = mediaObjects()[thumb] != nil
        let canThumbnail = row.mime?.hasPrefix("image/") == true || row.mime?.hasPrefix("video/") == true
        if hasThumbnail || !canThumbnail { retry[thumb] = nil }
        let uploadThumb = (uploadBlob || backed) && !hasThumbnail && canThumbnail && (retry[thumb]?.date ?? .distantPast) <= Date()
        guard uploadBlob || uploadThumb else { return nil }
        return FileJob(row: row, uploadBlob: uploadBlob, uploadThumb: uploadThumb,
                       search: !freshCheckpoint, known: known)
    }

    private func sendFile(_ job: FileJob) async -> FileOutcome {
        let row = job.row
        var outcome = FileOutcome(hash: row.hash)
        let key = CloudWire.blob + row.hash
        if job.uploadBlob {
            do {
                try Task.checkCancellation()
                guard let file = localFile(row.hash), try isLive(row) else { return outcome }
                let digest = try fileDigest(file)
                guard digest.size == row.size, digest.sha == row.hash else { return outcome }
                // A completed change feed covers new keys. put still probes any reserved Drive ID.
                let existing = job.search ? try await drive.list(key: key) : job.known
                let object: DriveObject
                if let found = existing.first(where: { $0.sha256Checksum == row.hash && $0.bytes == row.size }) {
                    object = found
                    outcome.uploaded.append((key, object, 0))
                } else {
                    try Task.checkCancellation()
                    guard try isLive(row) else { return outcome }
                    object = try await drive.put(key, file: file, size: row.size, sha: row.hash, directory: directory,
                                                 wifiOnly: row.size > Self.wifiLimit)
                    outcome.uploaded.append((key, object, row.size))
                }
                for extra in existing where extra.id != object.id {
                    try Task.checkCancellation()
                    guard let checksum = extra.sha256Checksum, checksum != row.hash else { continue }
                    do {
                        let actual = try await drive.metadata(extra.id)
                        guard actual.key == key, actual.sha256Checksum == checksum else { continue }
                        try await drive.delete(extra.id)
                        outcome.removed.append(extra.id)
                    } catch CloudError.missing { outcome.removed.append(extra.id) }
                }
            } catch {
                outcome.failed.append((key, error))
                return outcome
            }
        }
        if job.uploadThumb {
            let thumb = CloudWire.thumb + row.hash
            do {
                try Task.checkCancellation()
                guard let file = localFile(row.hash), try isLive(row),
                      let thumbnail = await Self.thumbnail(file, mime: row.mime) else { return outcome }
                try Task.checkCancellation()
                guard try isLive(row) else { return outcome }
                let temp = directory.appendingPathComponent("thumbnail-" + CloudWire.id())
                defer { try? FileManager.default.removeItem(at: temp) }
                try thumbnail.write(to: temp)
                let size = Int64(thumbnail.count)
                let object = try await drive.put(thumb, file: temp, size: size,
                                                 sha: hex(SHA256.hash(data: thumbnail)), directory: directory)
                outcome.uploaded.append((thumb, object, size))
            } catch { outcome.failed.append((thumb, error)) }
        }
        return outcome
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
        try checkGroupAccount()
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
        let network = networkVersion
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
                catch {
                    try Task.checkCancellation()
                    if network == networkVersion { backoff(retryKey) }
                    throw error
                }
            }
        }
        if network == networkVersion { backoff(retryKey) }
        throw CloudError.missing
    }
}
