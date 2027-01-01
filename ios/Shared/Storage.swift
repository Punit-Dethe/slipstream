import Darwin
import Foundation
import Security
import UniformTypeIdentifiers

struct Category: Codable, Identifiable, Hashable {
    var id, name: String
    var color: String?
    var order: Int
    var updated: Int64
    var exclude_from_all: Bool?
    var syncUID: String? = nil
    var shared: Bool? = nil
    var cloud: Bool? = nil
    var locked: Bool? = nil

    var isLocked: Bool { locked == true }
    var isShared: Bool { shared != false }
    var isCloudBackedUp: Bool { cloud != false }

    var isExcludedFromAll: Bool {
        exclude_from_all == true
            || name.trimmingCharacters(in: .whitespacesAndNewlines).caseInsensitiveCompare("Grain") == .orderedSame
    }
}

struct Clip: Codable, Identifiable {
    var id, kind: String
    var category, text, title, custom_title, url, color, name, mime, source, rich_html: String?
    var size, created, updated: Int64
    var favorite, has_file, has_thumb: Bool
    var has_rich: Bool?
    var categories: [String]? = nil
    var blobHash: String? = nil
    var syncUID: String? = nil
    /// Whether the item is in All. Unknown for items mirrored from an older computer.
    var inAll: Bool? = nil
    /// The kind of a protected item. Its content needs the unlock.
    var secret: String? = nil
    /// What it shows was read out of its box after the unlock. Never written to disk.
    var opened: Bool? = nil
    var picture: Data? = nil
    var image_kind: String? = nil

    var isProtected: Bool { secret != nil }
    var isOpened: Bool { opened == true }

    var effectiveCategories: [String] {
        let multi = unique((categories ?? [])
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty })
        if !multi.isEmpty { return multi }
        if let primary = category?.trimmingCharacters(in: .whitespacesAndNewlines), !primary.isEmpty {
            return [primary]
        }
        return []
    }

    func isInCategory(_ id: String) -> Bool {
        effectiveCategories.contains(id)
    }

    var label: String { custom_title ?? title ?? name ?? text ?? url ?? "Item" }
    var link: URL? { webURL(url ?? text) }
    var subtitle: String? {
        if has_file && ["file", "image"].contains(kind) {
            return ByteCountFormatter.string(fromByteCount: size, countStyle: .file)
        }
        return source
    }
}

struct Changes: Decodable {
    struct Deleted: Decodable {
        var categories, items: [String]
    }
    var cursor: String
    var full, more: Bool
    var categories: [Lossy<Category>]
    var items: [Lossy<Clip>]
    var deleted: Deleted
}

struct Shelf: Codable {
    var cursor: String?
    var categories: [String: Category] = [:]
    var items: [String: Clip] = [:]
    /// All's "Sync with your devices" (on by default) and "Back up to Google Drive" (off by default).
    var allShared: Bool? = nil
    var allCloud: Bool? = nil

    var isAllShared: Bool { allShared != false }
    var isAllCloudBackedUp: Bool { allCloud == true }
    var ordered: [Category] {
        categories.values.sorted { left, right in
            if left.order != right.order { return left.order < right.order }
            if let leftUID = left.syncUID, let rightUID = right.syncUID { return leftUID < rightUID }
            return (left.name, left.id) < (right.name, right.id)
        }
    }

    /// Applies one `/shelf/changes` page and returns the IDs of items truly removed from the mirror
    /// (empty on `full: true` snapshots so multi-page rebuilds never evict cached files mid-sync).
    @discardableResult
    mutating func apply(_ page: Changes) -> Set<String> {
        let priorIDs = page.full ? Set<String>() : Set(items.keys)
        if page.full { self = Shelf() }
        let removed = Set(page.deleted.categories)
        for id in removed { categories[id] = nil }
        for id in page.deleted.items { items[id] = nil }
        if !removed.isEmpty {
            var next: [String: Clip] = [:]
            next.reserveCapacity(items.count)
            for (id, var item) in items {
                let current = item.effectiveCategories
                if current.contains(where: { removed.contains($0) }) {
                    let remaining = current.filter { !removed.contains($0) }
                    if remaining.isEmpty { continue }
                    item.category = remaining.first
                    if item.categories != nil { item.categories = remaining }
                }
                next[id] = item
            }
            items = next
        }
        for category in page.categories.compactMap(\.value) { categories[category.id] = category }
        for var item in page.items.compactMap(\.value) {
            let cats = item.effectiveCategories
            if let first = cats.first, (item.category ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                item.category = first
            }
            if item.categories != nil {
                item.categories = cats.isEmpty ? nil : cats
            }
            items[item.id] = item
        }
        cursor = page.cursor
        return page.full ? [] : priorIDs.subtracting(items.keys)
    }

    struct Counts {
        var all = 0
        var favorites = 0
        var byCategory: [String: Int] = [:]
    }

    func counts() -> Counts {
        let excluded = Set(categories.values.filter(\.isExcludedFromAll).map(\.id))
        var result = Counts()
        for clip in items.values {
            let cats = clip.effectiveCategories
            if isInAll(clip, excluded: excluded) { result.all += 1 }
            if clip.favorite { result.favorites += 1 }
            for cat in cats { result.byCategory[cat, default: 0] += 1 }
        }
        return result
    }

    func categoryCount(_ id: String) -> Int {
        items.values.filter { $0.isInCategory(id) }.count
    }

    func isExcludedFromAll(_ clip: Clip, excluded: Set<String>) -> Bool {
        guard !excluded.isEmpty else { return false }
        let cats = clip.effectiveCategories
        return !cats.isEmpty && cats.allSatisfy { excluded.contains($0) }
    }

    func isInAll(_ clip: Clip, excluded: Set<String>) -> Bool {
        clip.inAll ?? !isExcludedFromAll(clip, excluded: excluded)
    }

    /// The places a clip is in: "all" first, then its categories in shelf order.
    func places(of clip: Clip) -> [String] {
        let excluded = Set(categories.values.filter(\.isExcludedFromAll).map(\.id))
        let inAll = isInAll(clip, excluded: excluded) ? [LibraryState.allUID] : []
        return inAll + ordered.filter { clip.isInCategory($0.id) }.map(\.id)
    }

    /// Projects a pending delete during the 4.2 s Undo window without mutating the library or disk.
    func applying(_ pending: PendingDeletion?) -> Shelf {
        guard let pending else { return self }
        var copy = self
        switch pending.target {
        case .items(let ids, let place):
            let targets = Set(ids)
            if let place {
                let excluded = Set(copy.categories.values.filter(\.isExcludedFromAll).map(\.id))
                for id in targets {
                    guard var clip = copy.items[id] else { continue }
                    if place == LibraryState.allUID {
                        clip.inAll = false
                    } else {
                        let remaining = clip.effectiveCategories.filter { $0 != place }
                        clip.categories = remaining
                        clip.category = remaining.first
                    }
                    if !copy.isInAll(clip, excluded: excluded) && clip.effectiveCategories.isEmpty {
                        copy.items.removeValue(forKey: id)
                    } else {
                        copy.items[id] = clip
                    }
                }
            } else {
                for id in targets { copy.items.removeValue(forKey: id) }
            }
        case .category(let id, _):
            copy.categories.removeValue(forKey: id)
            let excluded = Set(copy.categories.values.filter(\.isExcludedFromAll).map(\.id))
            for (itemID, var clip) in copy.items {
                guard clip.isInCategory(id) else { continue }
                let remaining = clip.effectiveCategories.filter { $0 != id }
                clip.categories = remaining
                clip.category = remaining.first
                if remaining.isEmpty && !copy.isInAll(clip, excluded: excluded) {
                    clip.inAll = true
                }
                copy.items[itemID] = clip
            }
        }
        return copy
    }
}

/// A delete waiting for the 4.2 s Undo window before committing to the library, sync, Drive, or disk cleanup.
struct PendingDeletion: Equatable {
    enum Target: Equatable {
        case items(ids: [String], place: String?)
        case category(id: String, name: String)
    }

    let id: UUID
    let target: Target
    let message: String

    init(id: UUID = UUID(), target: Target, message: String) {
        self.id = id
        self.target = target
        self.message = message
    }

    /// What Clear deletes from a collection, and how many items it keeps: starred and protected ones stay.
    static func cleared(_ category: String, in shelf: Shelf) -> (ids: [String], kept: Int) {
        let inside = shelf.items.values.filter { $0.isInCategory(category) }
        let ids = inside.filter { !$0.favorite && !$0.isProtected }.map(\.id).sorted()
        return (ids, inside.count - ids.count)
    }

    static func toastMessage(clips: [Clip], place: String?, in shelf: Shelf) -> String {
        let removed = place != nil && clips.contains { shelf.places(of: $0).count > 1 }
        if clips.count <= 1 { return removed ? "Removed" : "Deleted" }
        return "\(clips.count) \(removed ? "removed" : "deleted")"
    }
}

struct Received: Codable, Identifiable {
    var item: OutboxItem
    var filename: String?
    var id: String { item.id }
    var label: String {
        if let filename { return filename }
        let one = (item.text ?? "").split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return one.count <= 80 ? one : String(one.prefix(79)) + "…"
    }
}

struct Inbox: Codable {
    var received: [Received] = []
    var delivered: [String: Date] = [:]
    var pending: [OutboxItem] = []
    var approved: Set<String> = []

    mutating func record(_ entry: Received, now: Date = Date()) {
        delivered[entry.id] = now
        delivered = Dictionary(uniqueKeysWithValues: delivered
            .filter { now.timeIntervalSince($0.value) <= 30 * 86400 }
            .sorted { $0.value > $1.value }.prefix(2000).map { ($0.key, $0.value) })
        received = Array(([entry] + received.filter { $0.id != entry.id }).prefix(50))
        pending.removeAll { $0.id == entry.id }
        approved.remove(entry.id)
    }

    mutating func reconcile(_ listing: [OutboxItem], computer: String? = nil, originalComputer: String? = nil) {
        let listed = Set(listing.map(\.id))
        if listing.count < 100 {
            let removed = pending.filter { ($0.computer ?? originalComputer) == (computer ?? originalComputer) && !listed.contains($0.id) }
            let ids = computer == nil ? approved.subtracting(listed).union(removed.map(\.id)) : Set(removed.map(\.id))
            pending.removeAll { ids.contains($0.id) }
            approved.subtract(ids)
        }
        for item in listing where item.isLarge && delivered[item.id] == nil {
            pending.removeAll { $0.id == item.id }
            pending.append(item)
        }
        pending.sort { $0.created > $1.created }
    }
}

enum SharedConfig {
    static var clockOffset: Int64 {
        get { Int64(defaults.integer(forKey: "hub-clock-offset")) }
        set { defaults.set(Int(newValue), forKey: "hub-clock-offset") }
    }

    static var appGroup: String {
        Bundle.main.object(forInfoDictionaryKey: "SlipstreamAppGroup") as? String ?? "group.app.slipstream"
    }

    static var sharedContainer: URL? {
        guard Bundle.main.object(forInfoDictionaryKey: "SlipstreamStandalone") as? Bool != true else { return nil }
        return FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: appGroup)
    }

    private static var defaults: UserDefaults {
        if sharedContainer != nil, let shared = UserDefaults(suiteName: appGroup) { return shared }
        return .standard
    }

    static var keychainGroup: String? {
        sharedContainer == nil ? nil : appGroup
    }

    static var deviceName: String {
        get { defaults.string(forKey: "phoneName") ?? "iPhone" }
        set {
            let value = newValue.components(separatedBy: .controlCharacters).joined()
                .trimmingCharacters(in: .whitespacesAndNewlines)
            defaults.set(value.isEmpty ? "iPhone" : String(value.prefix(64)), forKey: "phoneName")
        }
    }

    static var appearance: Appearance {
        get { defaults.string(forKey: "appearance").flatMap(Appearance.init) ?? .light }
        set { defaults.set(newValue.rawValue, forKey: "appearance") }
    }

    static var retainedLibrary: UUID? {
        get { defaults.string(forKey: "localLibrary").flatMap(UUID.init(uuidString:)) }
        set { defaults.set(newValue?.uuidString, forKey: "localLibrary") }
    }

    static var lastComputer: String? {
        get { defaults.string(forKey: "lastComputer") }
        set { defaults.set(newValue, forKey: "lastComputer") }
    }

    /// A digest of the Google account this device last signed in to. It stays after signing out, so signing in to
    /// another account is known to be a switch (ACCOUNT_AND_ALL.md section 3).
    static var lastCloudAccount: String? {
        get { defaults.string(forKey: "lastCloudAccount") }
        set { defaults.set(newValue, forKey: "lastCloudAccount") }
    }
}

enum PairingStore {
    static func query(account: String = "paired-pc", includeAccessGroup: Bool = true) -> [String: Any] {
        var result: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "app.slipstream.ios.pairing",
            kSecAttrAccount as String: account
        ]
        if includeAccessGroup, let group = SharedConfig.keychainGroup, !group.isEmpty {
            result[kSecAttrAccessGroup as String] = group
        }
        return result
    }

    static func load() -> Pairing? {
        let first = loadStatus(includeAccessGroup: true)
        if let pairing = first.pairing { return pairing }
        if first.status == errSecMissingEntitlement {
            return loadStatus(includeAccessGroup: false).pairing
        }
        return nil
    }

    private static func loadStatus(includeAccessGroup: Bool) -> (pairing: Pairing?, status: OSStatus) {
        var q = query(includeAccessGroup: includeAccessGroup)
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(q as CFDictionary, &result)
        guard status == errSecSuccess, let data = result as? Data else { return (nil, status) }
        return (try? JSONDecoder().decode(Pairing.self, from: data), status)
    }

    static func save(_ pairing: Pairing) throws {
        do {
            try save(pairing, includeAccessGroup: true)
        } catch let error as NSError where error.domain == NSOSStatusErrorDomain
            && error.code == Int(errSecMissingEntitlement) {
            try save(pairing, includeAccessGroup: false)
        }
    }

    private static func save(_ pairing: Pairing, includeAccessGroup: Bool) throws {
        let query = query(includeAccessGroup: includeAccessGroup)
        let data = try JSONEncoder().encode(pairing)
        let update: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        ]
        var status = SecItemUpdate(query as CFDictionary, update as CFDictionary)
        if status == errSecItemNotFound {
            let entry = query.merging(update) { _, new in new }
            status = SecItemAdd(entry as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw NSError(domain: NSOSStatusErrorDomain, code: Int(status)) }
    }

    static func clear() throws {
        do {
            try clear(includeAccessGroup: true)
        } catch let error as NSError where error.domain == NSOSStatusErrorDomain
            && error.code == Int(errSecMissingEntitlement) {
            try clear(includeAccessGroup: false)
        }
    }

    private static func clear(includeAccessGroup: Bool) throws {
        let status = SecItemDelete(query(includeAccessGroup: includeAccessGroup) as CFDictionary)
        guard [errSecSuccess, errSecItemNotFound].contains(status) else {
            throw NSError(domain: NSOSStatusErrorDomain, code: Int(status))
        }
    }
}

enum Incoming {
    case text(String)
    case file(URL, name: String, mime: String)

    var size: Int64 {
        switch self {
        case .text(let value): Int64(value.utf8.count)
        case .file(let url, _, _): fileSize(url)
        }
    }

    static func file(_ url: URL, type: UTType? = nil) -> Incoming {
        let mime = type?.preferredMIMEType ?? UTType(filenameExtension: url.pathExtension)?.preferredMIMEType
        return .file(url, name: url.lastPathComponent, mime: mime ?? "application/octet-stream")
    }
}

struct JobItem: Codable {
    var id, name, mime, sha256: String
    var size: Int64
    var text: String?
}

struct Mutation: Codable {
    var path: String
    var body: Data?
}

struct Job: Codable {
    var id = UUID().uuidString.lowercased()
    var created = Date()
    var category: String?
    var items: [JobItem] = []
    var mutation: Mutation?
    var computer: String?
    var batch: Batch? {
        guard category == nil, items.count > 1 else { return nil }
        return Batch(id: id, total_items: items.count, total_bytes: items.reduce(0) { $0 + $1.size })
    }
}

struct Disk {
    static let categoryLimit: Int64 = 50 * 1024 * 1024
    let root: URL

    init(pairing: Pairing) throws {
        if let container = SharedConfig.sharedContainer {
            try self.init(root: container.appendingPathComponent(pairing.storageID.uuidString, isDirectory: true))
        } else {
            let container = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                                       appropriateFor: nil, create: true)
            try self.init(root: container.appendingPathComponent(pairing.storageID.uuidString, isDirectory: true))
        }
    }

    init(root: URL) throws {
        self.root = root
        for name in ["jobs", "received", "partials", "cache"] {
            try FileManager.default.createDirectory(at: root.appendingPathComponent(name), withIntermediateDirectories: true)
        }
    }

    func load<T: Decodable>(_ type: T.Type, _ filename: String, fallback: T) -> T {
        let file = root.appendingPathComponent(filename)
        guard let data = try? Data(contentsOf: file), let value = try? JSONDecoder().decode(type, from: data) else { return fallback }
        return value
    }

    func save<T: Encodable>(_ value: T, _ filename: String) throws {
        try JSONEncoder().encode(value).write(to: root.appendingPathComponent(filename), options: .atomic)
    }

    func receivedFile(_ entry: Received) -> URL? {
        entry.filename.map { root.appendingPathComponent("received").appendingPathComponent(entry.id).appendingPathComponent($0) }
    }

    func jobDirectory(_ id: String) -> URL { root.appendingPathComponent("jobs").appendingPathComponent(id) }

    @discardableResult
    func enqueue(_ input: [Incoming], category: String? = nil, mutation: Mutation? = nil,
                 computer: String? = nil, created: Date = Date()) throws -> Job {
        if category != nil, input.contains(where: { $0.size > Self.categoryLimit }) {
            throw LANError(status: 413, code: "too_large")
        }
        var job = Job(created: created, category: category, mutation: mutation, computer: computer)
        let staging = root.appendingPathComponent(".staging-\(job.id)")
        try FileManager.default.createDirectory(at: staging, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: staging) }
        for input in input {
            try Task.checkCancellation()
            let id = UUID().uuidString.lowercased()
            let file = staging.appendingPathComponent(id)
            let name: String
            let mime: String
            var text: String?
            switch input {
            case .file(let source, let original, let type):
                name = safeName(original)
                mime = type
                try FileManager.default.copyItem(at: source, to: file)
            case .text(let raw):
                let normalized = normalizedShare(raw)
                guard !normalized.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { continue }
                text = normalized.text
                name = normalized.kind == "link" ? "Shared link.txt" : "Shared note.txt"
                mime = "text/plain"
                if category != nil, normalized.text.utf8.count > 1024 * 1024 {
                    throw LANError(status: 413, code: "too_large")
                }
                try Data(normalized.text.utf8).write(to: file)
            }
            let digest = try fileDigest(file)
            if category != nil, digest.size > Self.categoryLimit { throw LANError(status: 413, code: "too_large") }
            job.items.append(JobItem(id: id, name: name, mime: mime, sha256: digest.sha, size: digest.size, text: text))
        }
        guard !job.items.isEmpty || mutation != nil else { throw LANError(status: 400, code: "empty_share") }
        guard !Task.isCancelled else { throw CancellationError() }
        try JSONEncoder().encode(job).write(to: staging.appendingPathComponent("job.json"), options: .atomic)
        try FileManager.default.moveItem(at: staging, to: jobDirectory(job.id))
        return job
    }

    func queued() throws -> [Job] {
        try FileManager.default.contentsOfDirectory(at: root.appendingPathComponent("jobs"), includingPropertiesForKeys: nil)
            .compactMap { entry -> Job? in
                do { return try JSONDecoder().decode(Job.self, from: Data(contentsOf: entry.appendingPathComponent("job.json"))) }
                catch let error as CocoaError where error.code == .fileReadNoSuchFile { return nil }
            }
            .sorted { ($0.created, $0.id) < ($1.created, $1.id) }
    }

    func drainLock() -> Int32? {
        let fd = open(root.appendingPathComponent("sending.lock").path, O_CREAT | O_RDWR, 0o600)
        guard fd >= 0 else { return nil }
        guard flock(fd, LOCK_EX | LOCK_NB) == 0 else { close(fd); return nil }
        return fd
    }
}
