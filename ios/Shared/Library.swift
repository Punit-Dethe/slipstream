import CryptoKit
import Foundation

struct Field<Value: Codable & Equatable>: Codable, Equatable {
    var v: Value
    var t: String

    private enum CodingKeys: String, CodingKey { case v, t }

    init(v: Value, t: String) {
        self.v = v
        self.t = t
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        v = try values.decode(Value.self, forKey: .v)
        t = try values.decode(String.self, forKey: .t)
    }

    func encode(to encoder: Encoder) throws {
        var values = encoder.container(keyedBy: CodingKeys.self)
        try values.encode(v, forKey: .v)
        try values.encode(t, forKey: .t)
    }

    mutating func take(_ other: Self) {
        if t < other.t { self = other }
    }
}

func newest<Value>(_ current: Field<Value>?, _ incoming: Field<Value>?) -> Field<Value>? {
    guard let incoming, current == nil || current!.t < incoming.t else { return current }
    return incoming
}

/// Moving an item stamps the collection it left and the one it joined alike. When those two turn out to be one
/// collection, the item is in it, as on computers and Android.
func newest(_ current: Field<Bool>?, _ incoming: Field<Bool>?) -> Field<Bool>? {
    guard let current, let incoming else { return current ?? incoming }
    return (current.t, current.v ? 1 : 0) < (incoming.t, incoming.v ? 1 : 0) ? incoming : current
}

/// No title beats a title of the same moment: what a locked item was called stays forgotten.
private func newestTitle(_ current: Field<String?>?, _ incoming: Field<String?>?) -> Field<String?>? {
    if let current, let incoming, current.t == incoming.t, incoming.v == nil { return incoming }
    return newest(current, incoming)
}

struct LibraryClock: Codable, Equatable {
    var millis: Int64 = 0
    var counter: Int = 0

    static let maximumAhead: Int64 = 86_400_000

    static func wallTime() -> Int64 { adjustedTime(Date()) }

    static func adjustedTime(_ date: Date) -> Int64 {
        Int64(date.timeIntervalSince1970 * 1_000) + SharedConfig.clockOffset
    }

    /// The latest time that counts, in the list of devices too (docs/DEVICE_GROUP.md). The own clock is part of
    /// it, so that a phone whose time falls back does not lose the devices it knows.
    func latest(now: Int64) -> Int64 { max(now + Self.maximumAhead, millis) }

    static func counts(_ stamp: String, latest: Int64) -> Bool {
        Int64(stamp.prefix(12), radix: 16).map { $0 <= latest } ?? true
    }

    mutating func observe(_ stamp: String, now: Int64) {
        let parts = stamp.split(separator: "-")
        guard parts.count == 3, parts[0].count == 12, parts[1].count == 4, parts[2].count == 16,
              let time = Int64(parts[0], radix: 16), let tick = Int(parts[1], radix: 16),
              time <= now + Self.maximumAhead else { return }
        if (millis, counter) < (time, tick) { (millis, counter) = (time, tick) }
    }

    mutating func stamp(writer: String, now: Int64 = wallTime()) -> String {
        if now > millis { (millis, counter) = (now, 0) }
        else if counter == 0xffff { (millis, counter) = (millis + 1, 0) }
        else { counter += 1 }
        return Self.at(millis, counter, writer)
    }

    static func at(_ millis: Int64, _ counter: Int, _ writer: String) -> String {
        String(format: "%012llx-%04x-", max(0, millis), counter) + writer.prefix(16)
    }

    static func advancing(_ proposed: String, beyond previous: String?, writer: String) -> String {
        guard let previous, proposed.prefix(17) <= previous.prefix(17), let millis = Int64(previous.prefix(12), radix: 16),
              let counter = Int(previous.dropFirst(13).prefix(4), radix: 16) else { return proposed }
        if counter == 0xffff { return at(millis + 1, 0, writer) }
        return at(millis, counter + 1, writer)
    }
}

enum JSONValue: Codable, Equatable {
    case null, bool(Bool), integer(Int64), number(Double), string(String), array([Self]), object([String: Self])

    init(from decoder: Decoder) throws {
        let value = try decoder.singleValueContainer()
        if value.decodeNil() { self = .null }
        else if let bool = try? value.decode(Bool.self) { self = .bool(bool) }
        else if let integer = try? value.decode(Int64.self) { self = .integer(integer) }
        else if let number = try? value.decode(Double.self) { self = .number(number) }
        else if let string = try? value.decode(String.self) { self = .string(string) }
        else if let array = try? value.decode([Self].self) { self = .array(array) }
        else { self = .object(try value.decode([String: Self].self)) }
    }

    func encode(to encoder: Encoder) throws {
        var value = encoder.singleValueContainer()
        switch self {
        case .null: try value.encodeNil()
        case .bool(let bool): try value.encode(bool)
        case .integer(let integer): try value.encode(integer)
        case .number(let number): try value.encode(number)
        case .string(let string): try value.encode(string)
        case .array(let array): try value.encode(array)
        case .object(let object): try value.encode(object)
        }
    }
}

struct LibraryCollection: Codable, Equatable {
    var uid: String
    var name: Field<String>?
    var color: Field<String?>?
    var order: Field<Int>?
    var deleted: Field<Bool>?
    var cloud: Field<Bool>?
    /// "Remove it from Drive" (ACCOUNT_AND_ALL.md section 4). Counts while `cloud` is off and not newer.
    var drive_removed: Field<Bool>?
    var locked: Field<Bool>?
    /// Only in the pseudo collection "vault": the keys of locked collections. Kept here without the key itself.
    var vault: [String: Field<String>]?
    var aliases: [String]?
    var keys: [String]?
    var sources: [String: String]?

    var visible: Bool {
        guard name != nil else { return false }
        guard let deleted, deleted.v else { return true }
        return max(name?.t ?? "", color?.t ?? "") > deleted.t
    }

    var stamps: [String] {
        [name?.t, color?.t, order?.t, deleted?.t, cloud?.t, drive_removed?.t, locked?.t].compactMap { $0 }
            + (vault ?? [:]).values.map(\.t)
    }

    var isLocked: Bool { visible && locked?.v == true }

    /// Says which keys exist. What is written on this phone and compared never holds a key.
    var withoutKeys: Self {
        var row = self
        row.vault = vault?.mapValues { Field(v: "", t: $0.t) }
        return row
    }

    /// Backup was turned off with "Remove it from Drive" on any device, and not switched again since.
    var removedFromDrive: Bool {
        guard let cloud, let drive_removed else { return false }
        return !cloud.v && drive_removed.v && drive_removed.t >= cloud.t
    }

    /// What Drive keeps of a removed collection: only what tells the other devices to drop their rows too.
    var forCloud: Self {
        guard removedFromDrive else { return self }
        var row = self
        row.name = nil
        row.color = nil
        row.order = nil
        row.keys = nil
        return row
    }

    mutating func merge(_ other: Self) {
        name = newest(name, other.name)
        color = newest(color, other.color)
        order = newest(order, other.order)
        deleted = newest(deleted, other.deleted)
        if let incoming = other.cloud { cloud = newest(cloud, incoming) }
        if let incoming = other.drive_removed { drive_removed = newest(drive_removed, incoming) }
        locked = newest(locked, other.locked)
        for (name, field) in other.vault ?? [:] {
            if vault == nil { vault = [:] }
            let known = vault?[name]
            vault?[name] = newest(known, field)
        }
        aliases = joined(aliases, other.aliases, excluding: uid)
        if let otherSources = other.sources {
            // The greater uid wins, so the order of exchange does not matter.
            sources = (sources ?? [:]).merging(otherSources) { max($0, $1) }
        }
    }
}

struct LibraryContent: Codable, Equatable {
    var kind: String
    var text: String?
    var formats: JSONValue?
    var name, mime: String?
    var size: Int64?
    var sha256: String?
    /// The kind of a protected item. What is in it is only in the box.
    var secret: String?

    static let lockedKind = "locked"
    /// Only a device with the key can read it.
    var isLocked: Bool { kind == Self.lockedKind }
    /// Encrypted, and nothing outside the box may tell what it is.
    var isHidden: Bool { isLocked && secret == nil }
    /// Its bytes are in a file: a picture, a file, or something encrypted that was put into one.
    var isFile: Bool { ["image", "file"].contains(kind) || isLocked && text == nil }

    var sealed: Data? { isLocked ? format("sealed").flatMap { Data(base64Encoded: $0) } : nil }

    func format(_ name: String) -> String? {
        guard case .object(let values)? = formats, case .string(let encoded)? = values[name] else { return nil }
        return encoded
    }

    var hash: String? {
        guard let sha256, matches(sha256, #"^[0-9a-f]{64}$"#) else { return nil }
        return sha256
    }

    var html: String? {
        guard let formats, case .object(let values) = formats,
              let html = values["html"], case .string(let encoded) = html,
              let data = Data(base64Encoded: encoded), data.count <= 1024 * 1024 else { return nil }
        return String(data: data, encoding: .utf8)
    }

    var identity: String? {
        if isLocked { return nil }
        if ["image", "file"].contains(kind) {
            return hash.map { "\(kind)/sha256:\($0)" }
        }
        if let text { return "\(kind)/text:\(hex(SHA256.hash(data: Data(text.utf8))))" }
        if let hash { return "\(kind)/text:\(hash)" }
        return nil
    }
}

struct LibraryItem: Codable, Equatable {
    var uid: String
    var content: Field<LibraryContent>?
    var title: Field<String?>?
    var favorite, deleted, withdrawn: Field<Bool>?
    var membership: [String: Field<Bool>]?
    var aliases, keys: [String]?
    var origin, app, meta_t: String?
    var created: Int64?

    private enum CodingKeys: String, CodingKey {
        case uid, content, title, favorite, deleted, withdrawn, aliases, keys, origin, app, meta_t, created
        case membership = "in"
    }

    var suppressed: Bool {
        if withdrawn?.v == true { return true }
        guard let deleted, deleted.v else { return false }
        let edits = [content?.t, title?.t, favorite?.t].compactMap { $0 } + (membership ?? [:]).values.map(\.t)
        return (edits.max() ?? "") <= deleted.t
    }

    var stamps: [String] {
        [content?.t, title?.t, favorite?.t, deleted?.t, withdrawn?.t, meta_t].compactMap { $0 }
            + (membership ?? [:]).values.map(\.t)
    }

    var wire: Self {
        let shared = membership?.values.contains(where: \.v) == true
        return suppressed || !shared ? withoutPayload : self
    }

    var withoutPayload: Self {
        var record = self
        record.content = nil
        record.title = nil
        record.favorite = nil
        record.origin = nil
        record.app = nil
        record.created = nil
        record.meta_t = nil
        record.keys = nil
        return record
    }

    func filteringMemberships(_ includes: (String) -> Bool) -> Self {
        var record = self
        if let filtered = membership?.filter({ includes($0.key) }) {
            record.membership = filtered.isEmpty ? nil : filtered
        }
        if let filtered = keys?.filter({ key in
            guard let slash = key.firstIndex(of: "/") else { return false }
            return includes(String(key[..<slash]))
        }) {
            record.keys = filtered.isEmpty ? nil : filtered
        }
        return record
    }

    mutating func merge(_ other: Self) {
        if let current = content, let incoming = other.content, current.t == incoming.t,
           current.v.text == nil, let inline = incoming.v.text, current.v.kind == incoming.v.kind,
           current.v.size == Int64(inline.utf8.count), current.v.hash == hex(SHA256.hash(data: Data(inline.utf8))) {
            // A LAN record can carry the digest of text that arrives inline through Drive.
            content = incoming
        } else if let current = content, let incoming = other.content, current.t == incoming.t,
                  current.v.isHidden, incoming.v.isLocked, incoming.v.secret != nil {
            // An earlier version of the app kept it without the kind.
            content = incoming
        } else {
            content = newest(content, other.content)
        }
        title = newestTitle(title, other.title)
        favorite = newest(favorite, other.favorite)
        deleted = newest(deleted, other.deleted)
        withdrawn = newest(withdrawn, other.withdrawn)
        for (category, field) in other.membership ?? [:] {
            if membership == nil { membership = [:] }
            let previous = membership?[category]
            membership?[category] = newest(previous, field)
        }
        keys = joined(keys, other.keys)
        aliases = joined(aliases, other.aliases, excluding: uid)
        let otherTime = other.meta_t ?? other.content?.t
        let hasMeta = other.origin != nil || other.app != nil || other.created != nil || other.meta_t != nil
        if let otherTime, hasMeta, meta_t == nil || meta_t! < otherTime {
            if let otherOrigin = other.origin { origin = otherOrigin }
            if let otherApp = other.app { app = otherApp }
            if let otherCreated = other.created { created = otherCreated }
            meta_t = otherTime
        } else if hasMeta {
            // An older record can still carry a detail that the newer one left out.
            origin = origin ?? other.origin
            app = app ?? other.app
            created = created ?? other.created
        }
        forgetPlain()
    }

    /// Whatever would still tell what is in a sealed item goes, however it arrived.
    private mutating func forgetPlain() {
        guard let content = content?.v, content.isLocked else { return }
        keys = nil
        guard content.secret == nil else { return }
        if let known = title, known.v != nil { title = Field(v: nil, t: known.t) }
        app = nil
    }

    /// An item protected on another device keeps only its withdrawal and memberships here, never its content.
    mutating func dropWithdrawnContent() {
        guard withdrawn?.v == true else { return }
        content = nil
        title = nil
        favorite = nil
        origin = nil
        app = nil
        created = nil
        meta_t = nil
        keys = nil
    }
}

private func joined(_ a: [String]?, _ b: [String]?, excluding: String? = nil) -> [String]? {
    let values = Set((a ?? []) + (b ?? [])).filter { $0 != excluding }.sorted()
    return values.isEmpty ? nil : values
}

struct LibraryPage: Codable {
    var v = 1
    var cursor: String
    var full, more: Bool
    var collections: [LibraryCollection]
    var items: [LibraryItem]
}

struct LibraryDelta {
    var collectionsChanged: Set<String> = []
    var collectionsRemoved: Set<String> = []
    var itemsChanged: Set<String> = []
    var itemsRemoved: Set<String> = []

    var isEmpty: Bool {
        collectionsChanged.isEmpty && collectionsRemoved.isEmpty
            && itemsChanged.isEmpty && itemsRemoved.isEmpty
    }
}

struct LibraryIndex {
    private(set) var aliases: [String: String] = [:]
    private var keys: [String: Set<String>] = [:]

    func resolve(_ uid: String) -> String { aliases[uid] ?? uid }

    mutating func insert(_ uid: String, aliases values: [String]?, keys identities: [String]?) {
        for alias in values ?? [] { aliases[alias] = uid }
        for key in identities ?? [] { keys[key, default: []].insert(uid) }
    }

    mutating func remove(_ uid: String, aliases values: [String]?, keys identities: [String]?) {
        for alias in values ?? [] where aliases[alias] == uid { aliases[alias] = nil }
        for key in identities ?? [] { keys[key]?.remove(uid) }
    }

    func holders(_ key: String) -> Set<String> { keys[key] ?? [] }

    func candidates(_ uid: String, aliases: [String]?, keys identities: [String]?) -> Set<String> {
        var result = Set(([uid] + (aliases ?? [])).map(resolve))
        for key in identities ?? [] { result.formUnion(keys[key] ?? []) }
        return result
    }
}

/// The ways a record leaves this device.
enum SyncRoute {
    case lan, drive, hub

    /// ACCOUNT_AND_ALL.md section 6: the hub follows "Back up to Google Drive", for All and for collections. This is
    /// the only place that decides it. Return `self == .drive` here to make the hub follow "Sync with your devices"
    /// instead (records only; files still need Drive or the local network).
    var followsBackup: Bool { self == .drive || self == .hub }
}

struct LibraryState {
    /// All is a built-in collection with the same uid on every device. It has no name and is never a category.
    static let allUID = "all"
    /// Carries the keys of locked collections. Never shown.
    static let vaultUID = "vault"
    static func isBuiltIn(_ uid: String) -> Bool { uid == allUID || uid == vaultUID }

    var replica: String
    /// Stamps made on this device end with it. The replica stands in for it, as in the merge fixtures.
    var writer: String? = nil
    var clock = LibraryClock()
    var collections: [String: LibraryCollection] = [:]
    var items: [String: LibraryItem] = [:]
    var privateCollections: Set<String> = []
    /// This phone can seal: it knows the public half of a key.
    var hasKey = false
    private(set) var collectionIndex = LibraryIndex()
    private(set) var itemIndex = LibraryIndex()

    static func nameKey(_ name: String) -> String {
        name.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    }

    func isPrivate(_ uid: String) -> Bool { privateCollections.contains(collectionIndex.resolve(uid)) }

    /// A collection is backed up once known unless someone turned it off. All is backed up only once someone turned it on.
    func backedUp(_ uid: String) -> Bool {
        let id = collectionIndex.resolve(uid)
        if id == Self.allUID { return collections[id]?.cloud?.v == true }
        return collections[id]?.name != nil && collections[id]?.cloud?.v != false
    }

    static func excludesFromAll(_ name: String?) -> Bool {
        name?.trimmingCharacters(in: .whitespacesAndNewlines).caseInsensitiveCompare("Grain") == .orderedSame
    }

    /// The visible collections an item is in, by canonical uid. All is not one of them.
    func categories(of item: LibraryItem) -> [String] {
        guard !item.suppressed else { return [] }
        return Set((item.membership ?? [:]).compactMap { uid, field -> String? in
            guard field.v else { return nil }
            let id = collectionIndex.resolve(uid)
            guard id != Self.allUID, collections[id]?.visible == true else { return nil }
            return id
        }).sorted()
    }

    /// Being in All is a stamped membership. An item received without `all` stays out of All until told `all` is on
    /// or its last collection is gone (left or deleted). Deleting a collection never deletes its items: one it was the
    /// last place of is in All again unless taken out of All later.
    func inAll(_ item: LibraryItem, hidden: Bool = false) -> Bool {
        if item.suppressed { return false }
        let allField = item.membership?[Self.allUID]
        if allField?.v == true { return true }
        if !categories(of: item).isEmpty { return false }
        if allField == nil && hidden { return false }
        let allPrivate = isPrivate(Self.allUID)
        let members = item.membership ?? [:]
        if members.isEmpty { return allField == nil && !hidden }
        return members.contains { uid, membership in
            let id = collectionIndex.resolve(uid)
            guard id != Self.allUID else { return false }
            if !membership.v {
                return allField == nil && !allPrivate
            }
            guard let gone = collections[id], !gone.visible,
                  let deleted = gone.deleted, deleted.v else { return false }
            return (allField == nil || deleted.t > allField!.t) && (!allPrivate || isPrivate(id))
        }
    }

    /// For an item whose All membership is absent and that is not in All here: this device knows that no other has it
    /// there, because it made the item or its collections keep their items out of All (Grain).
    func neverInAll(_ item: LibraryItem, writer: String) -> Bool {
        let places = categories(of: item)
        return item.meta_t.map { $0.hasSuffix(writer.prefix(16)) && stampMillis($0) > 0 } == true
            || !places.isEmpty && places.allSatisfy { Self.excludesFromAll(collections[$0]?.name?.v) }
    }

    func isLocked(_ uid: String) -> Bool { collections[collectionIndex.resolve(uid)]?.isLocked == true }

    func inLocked(_ item: LibraryItem) -> Bool { categories(of: item).contains(where: isLocked) }

    /// Shown nowhere but in opened locked collections. The lock wins over every other place.
    func isHidden(_ item: LibraryItem) -> Bool { item.content?.v.isHidden == true || inLocked(item) }

    /// This phone is about to encrypt its content or its title, so it does not leave before.
    func awaitsSealing(_ item: LibraryItem) -> Bool {
        guard hasKey, !item.suppressed, let content = item.content?.v, !content.isHidden else { return false }
        return inLocked(item)
    }

    /// Whether Drive may still have a member of a collection from before its backup was turned off. If that was
    /// readable, the encrypted form has to replace it.
    func keptInDrive(_ uid: String, _ member: Field<Bool>) -> Bool {
        guard let row = collections[collectionIndex.resolve(uid)], !row.removedFromDrive, let cloud = row.cloud else { return false }
        return member.t < cloud.t
    }

    /// The places (All and visible collections) an item is in.
    func places(of item: LibraryItem, hidden: Bool = false) -> [String] {
        (inAll(item, hidden: hidden) ? [Self.allUID] : []) + categories(of: item)
    }

    func outgoing(_ item: LibraryItem, route: SyncRoute) -> LibraryItem? {
        if awaitsSealing(item) { return nil }
        let cloud = route.followsBackup
        let encrypted = route == .drive && item.content?.v.isLocked == true
        let row = item.filteringMemberships { uid in
            guard !isPrivate(uid) else { return false }
            if !cloud || backedUp(uid) { return true }
            guard encrypted, let member = item.membership?[uid] else { return false }
            return keptInDrive(uid, member)
        }
        let memberships = row.membership ?? [:]
        let hasLiveMembership = memberships.contains { uid, field in
            guard field.v, cloud else { return field.v }
            let id = collectionIndex.resolve(uid)
            return id == Self.allUID || collections[id]?.visible != false
        }
        if memberships.isEmpty, let original = item.membership, !original.isEmpty {
            let onlyAll = original.keys.allSatisfy { collectionIndex.resolve($0) == Self.allUID }
            if onlyAll && collections[Self.allUID]?.cloud == nil { return nil }
            return cloud && item.suppressed ? row.withoutPayload : nil
        }
        if cloud && item.suppressed && !hasLiveMembership {
            let hasWithheld = (item.membership ?? [:]).contains { uid, field in
                field.v && (isPrivate(uid) || !backedUp(uid))
            }
            if hasWithheld {
                var bare = row.withoutPayload
                bare.membership = nil
                return bare
            }
        }
        if cloud, memberships.isEmpty, !item.suppressed { return nil }
        return hasLiveMembership ? row.wire : row.withoutPayload
    }

    func isWithheldForCloud(_ item: LibraryItem) -> Bool {
        !item.suppressed && item.membership?.isEmpty == false && outgoing(item, route: .drive) == nil
    }

    mutating func refreshCollectionKeys(comparedTo prior: [String: LibraryCollection]) -> Set<String> {
        var changed: Set<String> = []
        let names = Dictionary(grouping: collections.values.filter { $0.visible && !privateCollections.contains($0.uid) }) {
            Self.nameKey($0.name?.v ?? "")
        }
        for id in Array(collections.keys) {
            guard var row = collections[id] else { continue }
            let key = row.name.map { Self.nameKey($0.v) }
            row.keys = row.visible && !privateCollections.contains(id) && key.flatMap({ names[$0]?.count }) == 1
                ? key.map { [$0] } : nil
            collections[id] = row
            if prior[id] != row { changed.insert(id) }
        }
        return changed
    }

    mutating func index() {
        collectionIndex = LibraryIndex()
        itemIndex = LibraryIndex()
        for row in collections.values {
            collectionIndex.insert(row.uid, aliases: row.aliases, keys: row.visible ? row.keys : nil)
        }
        for row in items.values {
            itemIndex.insert(row.uid, aliases: row.aliases, keys: row.suppressed ? nil : row.keys)
        }
    }

    mutating func apply(_ page: LibraryPage, now: Int64 = LibraryClock.wallTime(), observeClock: Bool = true) {
        _ = applyTracking(page, now: now, observeClock: observeClock)
    }

    @discardableResult
    mutating func applyTracking(_ page: LibraryPage, now: Int64 = LibraryClock.wallTime(),
                                observeClock: Bool = true, cloudCollections: Set<String>? = nil,
                                cloudItems: Set<String>? = nil,
                                local: Bool = false, hidden: Set<String> = []) -> LibraryDelta {
        var delta = LibraryDelta()
        var remappedCollections: Set<String> = []
        let priorCollections = page.collections.isEmpty ? [:] : collections
        for rawRow in page.collections {
            var row = rawRow
            switch rawRow.uid {
            case Self.allUID:
                row = LibraryCollection(uid: Self.allUID, cloud: rawRow.cloud, drive_removed: rawRow.drive_removed)
            case Self.vaultUID:
                row = LibraryCollection(uid: Self.vaultUID, vault: rawRow.vault).withoutKeys
            default:
                row.vault = nil
            }
            let matchesPrivate = isPrivate(row.uid) || (row.aliases ?? []).contains(where: isPrivate)
            if !local && matchesPrivate {
                // It stays as it is on this device. Only the backup switch counts, so that "Remove it from Drive"
                // also reaches what this device wrote there earlier.
                let id = ([row.uid] + (row.aliases ?? [])).map(collectionIndex.resolve).first(where: isPrivate)
                if let id, row.cloud != nil || row.drive_removed != nil,
                   var known = collections[id] ?? (id == Self.allUID ? LibraryCollection(uid: id) : nil) {
                    if observeClock {
                        for stamp in [row.cloud?.t, row.drive_removed?.t].compactMap({ $0 }) {
                            clock.observe(stamp, now: now)
                        }
                    }
                    let before = collections[id]
                    known.cloud = newest(known.cloud, row.cloud)
                    known.drive_removed = newest(known.drive_removed, row.drive_removed)
                    if before != known {
                        collections[id] = known
                        delta.collectionsChanged.insert(id)
                    }
                }
                continue
            }
            if observeClock { for stamp in row.stamps { clock.observe(stamp, now: now) } }
            let previous = collectionIndex.resolve(row.uid)
            let known = collections[previous]
            let key = Self.isBuiltIn(row.uid) ? nil : row.name.map { Self.nameKey($0.v) }
            var joinedOff: Field<Bool>?
            var matches = collectionIndex.candidates(row.uid, aliases: row.aliases, keys: nil)
            // Another device has joined the aliases. Refusing that here would leave the devices apart for good,
            // so only a match by name looks at what was kept side by side. Without a key the sender saw several
            // collections with this name and cannot say which one it is.
            if !matchesPrivate, known?.visible != true, let key,
               cloudCollections != nil || row.sources?.isEmpty != false || row.keys?.isEmpty == false {
                let candidates = collections.values.filter {
                    guard $0.visible && !privateCollections.contains($0.uid),
                          $0.name.map({ Self.nameKey($0.v) }) == key else { return false }
                    guard let cloudCollections else { return true }
                    return !cloudCollections.contains($0.uid) && ($0.aliases ?? []).allSatisfy { !cloudCollections.contains($0) }
                }
                let evidence = ([row] + matches.compactMap { collections[$0] }).compactMap(\.sources)
                if candidates.count == 1, let other = candidates.first, !evidence.contains(where: { sources in
                    sources.contains { replica, uid in other.sources?[replica].map { $0 != uid } ?? false }
                }) {
                    matches.insert(other.uid)
                    // ACCOUNT_AND_ALL.md section 2: joined by name with a different backup switch, the collection
                    // stays out of Drive. A stamp of this moment makes that win everywhere.
                    if (other.cloud?.v ?? true) != (row.cloud?.v ?? true) {
                        let newest = (other.stamps + row.stamps).max()
                        let author = writer ?? replica
                        joinedOff = Field(v: false, t: LibraryClock.advancing(clock.stamp(writer: author, now: now),
                                                                              beyond: newest, writer: author))
                    }
                }
            }
            var incoming = row
            incoming.aliases = nil
            let uid = min(matches.min() ?? row.uid, row.uid)
            var result = LibraryCollection(uid: uid)
            for id in matches {
                if let old = collections.removeValue(forKey: id) {
                    collectionIndex.remove(id, aliases: old.aliases, keys: old.keys)
                    result.merge(old)
                    if id != uid {
                        delta.collectionsRemoved.insert(id)
                        remappedCollections.insert(id)
                    }
                }
            }
            result.merge(incoming)
            if let joinedOff { result.cloud = joinedOff }
            result.aliases = joined(result.aliases, Array(matches) + [row.uid], excluding: uid)
            if !Self.isBuiltIn(uid), result.sources?[replica] == nil {
                if result.sources == nil { result.sources = [:] }
                result.sources?[replica] = uid
            }
            collections[uid] = result
            collectionIndex.insert(uid, aliases: result.aliases, keys: result.visible ? result.keys : nil)
            for id in matches where id != uid { remappedCollections.insert(id) }
        }
        if !page.collections.isEmpty {
            let changed = refreshCollectionKeys(comparedTo: priorCollections)
            delta.collectionsChanged.formUnion(changed)
            delta.collectionsRemoved.subtract(changed)
            // What was kept back to be encrypted may leave again, and the other way round.
            let before = Set(priorCollections.values.filter(\.isLocked).map { collectionIndex.resolve($0.uid) })
            let toggled = before.symmetricDifference(collections.values.filter(\.isLocked).map(\.uid))
            if !toggled.isEmpty {
                for item in items.values where item.content?.v.isHidden != true && !toggled.isDisjoint(with: categories(of: item)) {
                    delta.itemsChanged.insert(item.uid)
                }
            }
        }
        if !remappedCollections.isEmpty {
            let affected = items.values.filter { row in
                let hasMembership = (row.membership ?? [:]).keys.contains { remappedCollections.contains($0) }
                let hasKey = (row.keys ?? []).contains { key in
                    guard let slash = key.firstIndex(of: "/") else { return false }
                    return remappedCollections.contains(String(key[..<slash]))
                }
                return hasMembership || hasKey
            }.sorted { $0.uid < $1.uid }
            for row in affected {
                items.removeValue(forKey: row.uid)
                itemIndex.remove(row.uid, aliases: row.aliases, keys: row.keys)
                delta.itemsRemoved.insert(row.uid)
            }
            for row in affected {
                mergeItem(row, remapping: true, matchContent: cloudCollections == nil, now: now, hidden: hidden, delta: &delta)
            }
        }
        var effectiveCloudItems: Set<String>?
        if cloudCollections != nil {
            var set = cloudItems ?? []
            for row in page.items {
                set.insert(row.uid)
                if let aliases = row.aliases { set.formUnion(aliases) }
            }
            effectiveCloudItems = set
        }
        for row in page.items {
            let incoming = local || privateCollections.isEmpty ? row : row.filteringMemberships { !isPrivate($0) }
            if !local, !privateCollections.isEmpty, incoming.membership?.values.contains(where: \.v) != true {
                let known = itemIndex.candidates(row.uid, aliases: row.aliases, keys: nil).compactMap { items[$0] }
                let hasShared = known.contains { ($0.membership ?? [:]).contains { $0.value.v && !isPrivate($0.key) } }
                let hasPrivate = known.contains { ($0.membership ?? [:]).contains { $0.value.v && isPrivate($0.key) } }
                let filteredAll = row.membership?.isEmpty == false && incoming.membership?.isEmpty != false
                if !hasShared && (hasPrivate || filteredAll) { continue }
            }
            if observeClock { for stamp in incoming.stamps { clock.observe(stamp, now: now) } }
            mergeItem(incoming, matchContent: cloudCollections == nil, cloudItems: effectiveCloudItems,
                      local: local, now: now, hidden: hidden, delta: &delta)
        }
        return delta
    }

    private mutating func mergeItem(_ row: LibraryItem, remapping: Bool = false, matchContent: Bool = true,
                                    cloudItems: Set<String>? = nil,
                                    local: Bool = false, now: Int64 = LibraryClock.wallTime(),
                                    hidden: Set<String> = [], delta: inout LibraryDelta) {
        let known = items[itemIndex.resolve(row.uid)]
        var incoming = row
        if let fields = row.membership {
            var canonical: [String: Field<Bool>] = [:]
            for (id, value) in fields {
                let category = collectionIndex.resolve(id)
                canonical[category] = newest(canonical[category], value)
            }
            incoming.membership = canonical
        }
        if incoming.content?.v.isLocked == true { incoming.keys = nil }
        if let keys = incoming.keys {
            incoming.keys = unique(keys.map { key in
                guard let slash = key.firstIndex(of: "/") else { return key }
                return collectionIndex.resolve(String(key[..<slash])) + key[slash...]
            }).sorted()
        } else if let identity = incoming.content?.v.identity {
            // The same text copied separately on two devices stays two items in All.
            let keys = (incoming.membership ?? [:]).filter { $0.value.v && $0.key != Self.allUID }.keys
                .map { "\($0)/\(identity)" }.sorted()
            if !keys.isEmpty { incoming.keys = keys }
        }
        // Keys also remember earlier content. Only what both items hold now counts, or saving a text again
        // would replace the item that was made from it and edited.
        var matches = itemIndex.candidates(row.uid, aliases: row.aliases, keys: nil)
        let canMatchContent = matchContent || (cloudItems != nil && !matches.contains { items[$0] != nil })
        if canMatchContent, !incoming.suppressed, newest(known?.withdrawn, incoming.withdrawn)?.v != true,
           let identity = newest(known?.content, incoming.content)?.v.identity {
            for key in incoming.keys ?? [] where key.hasSuffix("/\(identity)") {
                matches.formUnion(itemIndex.holders(key).filter { candidateID in
                    guard let candidate = items[candidateID], !candidate.suppressed,
                          candidate.content?.v.identity == identity else { return false }
                    if let cloudItems {
                        return !cloudItems.contains(candidateID)
                            && (candidate.aliases ?? []).allSatisfy { !cloudItems.contains($0) }
                    }
                    return true
                })
            }
        }
        let uid = matches.min() ?? row.uid
        let priorAtUID = items[uid]
        var result = LibraryItem(uid: uid)
        var removedAny = false
        var privatePlaces: [String] = []
        let checkPrivate = !local && !remapping && !privateCollections.isEmpty
        for id in matches.sorted() {
            if let old = items.removeValue(forKey: id) {
                if checkPrivate, !old.suppressed, old.content != nil {
                    for place in categories(of: old) where isPrivate(place) && !privatePlaces.contains(place) {
                        privatePlaces.append(place)
                    }
                    if isPrivate(Self.allUID), inAll(old, hidden: hidden.contains(id)),
                       !privatePlaces.contains(Self.allUID) {
                        privatePlaces.append(Self.allUID)
                    }
                }
                itemIndex.remove(id, aliases: old.aliases, keys: old.keys)
                result.merge(old)
                if id != uid {
                    delta.itemsRemoved.insert(id)
                    delta.itemsChanged.remove(id)
                    removedAny = true
                }
            }
        }
        result.merge(incoming)
        if !privatePlaces.isEmpty, result.suppressed, result.withdrawn?.v != true, result.deleted?.v == true,
           let content = result.content?.v {
            // The delete does not reach what stays on this device: split the private copy onto its own uid.
            let copyUID = UUID().uuidString.lowercased().replacingOccurrences(of: "-", with: "")
            let author = writer ?? replica
            let stamp = clock.stamp(writer: author, now: now)
            let copy = LibraryItem(
                uid: copyUID,
                content: Field(v: content, t: stamp),
                title: Field(v: result.title.flatMap(\.v), t: stamp),
                favorite: Field(v: result.favorite?.v ?? false, t: stamp),
                deleted: Field(v: false, t: stamp),
                membership: Dictionary(uniqueKeysWithValues: privatePlaces.map { ($0, Field(v: true, t: stamp)) }),
                origin: result.origin,
                app: result.app,
                meta_t: stamp,
                created: result.created
            )
            items[copyUID] = copy
            itemIndex.insert(copyUID, aliases: nil, keys: nil)
            delta.itemsChanged.insert(copyUID)
            let split = Set(privatePlaces)
            result.membership = result.membership?.filter { !split.contains(collectionIndex.resolve($0.key)) }
            if result.membership?.isEmpty == true { result.membership = nil }
        }
        result.dropWithdrawnContent()
        result.aliases = joined(result.aliases, Array(matches) + [row.uid], excluding: uid)
        items[uid] = result
        itemIndex.insert(uid, aliases: result.aliases, keys: result.suppressed ? nil : result.keys)
        if remapping || removedAny || priorAtUID != result {
            delta.itemsChanged.insert(uid)
            delta.itemsRemoved.remove(uid)
        }
    }

    func projectClip(_ row: LibraryItem, categories: [String: Category],
                     collectionIDs: [String: String] = [:], itemIDs: [String: String] = [:],
                     hidden: Bool = false) -> (String, Clip)? {
        guard !row.suppressed, let content = row.content?.v, !isHidden(row) else { return nil }
        let memberships = self.categories(of: row).compactMap { uid -> String? in
            let id = collectionIDs[uid] ?? collections[uid]?.sources?[replica] ?? uid
            return categories[id] == nil ? nil : id
        }.sorted()
        let isInAll = inAll(row, hidden: hidden)
        // A file that is in no place is not shown.
        guard isInAll || !memberships.isEmpty else { return nil }
        let id = itemIDs[row.uid] ?? row.uid
        if let secret = content.secret {
            // Its title and its kind, and nothing of what is in it.
            return (id, Clip(id: id, kind: LibraryContent.lockedKind, category: memberships.first,
                title: SecretKind.label(secret, isFile: content.isFile), custom_title: row.title?.v,
                source: row.origin ?? row.app, size: 0, created: row.created ?? 0, updated: stampMillis(row.content?.t),
                favorite: row.favorite?.v ?? false, has_file: false, has_thumb: false, categories: memberships,
                syncUID: row.uid, inAll: isInAll, secret: secret))
        }
        let size = max(0, content.size ?? Int64(content.text?.utf8.count ?? 0))
        let html = content.html
        let clip = Clip(id: id, kind: content.kind, category: memberships.first,
            text: content.text, custom_title: row.title?.v, url: content.kind == "link" ? content.text : nil,
            color: content.kind == "color" ? content.text : nil, name: content.name, mime: content.mime,
            source: row.origin ?? row.app, rich_html: html, size: size, created: row.created ?? 0,
            updated: stampMillis(row.content?.t), favorite: row.favorite?.v ?? false,
            has_file: content.hash != nil || ["file", "image"].contains(content.kind),
            has_thumb: false, has_rich: html != nil, categories: memberships, blobHash: content.hash, syncUID: row.uid,
            inAll: isInAll)
        return (id, clip)
    }

    func shelf(collectionIDs: [String: String] = [:], itemIDs: [String: String] = [:],
               hidden: Set<String> = []) -> Shelf {
        var view = Shelf()
        view.allShared = !isPrivate(Self.allUID)
        view.allCloud = backedUp(Self.allUID)
        for row in collections.values where row.visible {
            guard let name = row.name else { continue }
            let id = collectionIDs[row.uid] ?? row.sources?[replica] ?? row.uid
            view.categories[id] = Category(id: id, name: name.v, color: row.color?.v,
                order: row.order?.v ?? 0, updated: stampMillis(row.stamps.max()), syncUID: row.uid,
                shared: isPrivate(row.uid) ? false : nil, cloud: row.cloud?.v,
                locked: row.isLocked ? true : nil)
        }
        view.items.reserveCapacity(items.count)
        for row in items.values {
            if let (id, clip) = projectClip(row, categories: view.categories, collectionIDs: collectionIDs,
                                            itemIDs: itemIDs, hidden: hidden.contains(row.uid)) {
                view.items[id] = clip
            }
        }
        return view
    }
}

func stampMillis(_ stamp: String?) -> Int64 { stamp.flatMap { Int64($0.prefix(12), radix: 16) } ?? 0 }
