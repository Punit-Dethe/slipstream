import CryptoKit
import Foundation

struct CloudIntroduction {
    static let prefix = "slipstream/v1/device/"
    static let limit = 256 * 1024
    static let future: Int64 = 86_400_000

    private struct Header: Decodable {
        let v: Int
        let id: String
        let since, at: Int64
        let sig: String
    }

    let key: String
    let since, at: Int64
    let records: [String: DeviceMember]
    let writer: DeviceMember

    static func deviceID(_ key: String) -> String? {
        guard key.hasPrefix(prefix) else { return nil }
        let parts = key.dropFirst(prefix.count).split(separator: "/", omittingEmptySubsequences: false)
        guard parts.count == 2, CloudWire.isHex(parts[0], 64), parts[1].hasSuffix(".json"),
              CloudWire.isHex(parts[1].dropLast(5), 32) else { return nil }
        return String(parts[0])
    }

    private static func input(id: String, since: Int64, at: Int64, members: Data) -> Data {
        let hash = hex(SHA256.hash(data: members))
        return Data("slipstream-device/1\n\(id)\n\(since)\n\(at)\n\(hash)".utf8)
    }

    static func encode(_ members: [DeviceMember], identity: PhoneIdentity, since: Int64, at: Int64) throws -> Data? {
        guard members.count <= DeviceList.limit else { return nil }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        let array = try encoder.encode(members)
        let sig = try identity.sign(input(id: identity.id, since: since, at: at, members: array))
        var body = Data("{\"v\":1,\"id\":\"\(identity.id)\",\"since\":\(since),\"at\":\(at),\"members\":".utf8)
        body.append(array)
        body.append(Data(",\"sig\":\"\(sig)\"}".utf8))
        return body.count <= limit ? body : nil
    }

    init?(key: String, body: Data, now: Int64) {
        let decoder = JSONDecoder()
        guard body.count <= Self.limit, let id = Self.deviceID(key),
              let header = try? decoder.decode(Header.self, from: body),
              header.v == 1, header.id == id, header.since > 0, header.since <= header.at,
              header.at <= now + Self.future, header.since <= 0xffffffffffff,
              let raw = Self.membersBytes(body),
              let list = try? decoder.decode([DeviceMember].self, from: raw),
              list.count <= DeviceList.limit else { return nil }
        var records: [String: DeviceMember] = [:]
        for member in list {
            guard records.updateValue(member, forKey: member.id) == nil else { return nil }
        }
        guard let writer = records[id], writer.valid,
              writer.verify(Self.input(id: id, since: header.since, at: header.at, members: raw), sig: header.sig)
        else { return nil }
        let selfRemoval = writer.removed.map {
            $0.by == id && Self.validRemoval($0, member: writer, signer: writer)
        } ?? false
        let placeholder = writer.kind == "phone" && writer.added.by == id
            && validMemberStamp(writer.added.t, by: id)
            && writer.verify(DeviceMember.additionInput(id: id, kind: writer.kind, stamp: writer.added.t), sig: writer.added.sig)
        guard (!writer.live && selfRemoval) || (writer.validProfile(in: records) &&
            (placeholder || writer.admissions.contains { grant in
                records[grant.by].map { writer.validGrant(grant, using: $0) } ?? false
            })) else { return nil }
        self.key = key
        since = header.since
        at = header.at
        self.records = records
        self.writer = writer
    }

    static func validRemoval(_ removal: DeviceMember.Attestation, member: DeviceMember, signer: DeviceMember) -> Bool {
        validMemberStamp(removal.t, by: signer.id)
            && signer.verify(DeviceMember.removalInput(id: member.id, stamp: removal.t), sig: removal.sig)
    }

    // The signature covers the original JSON, including whitespace and escapes inside the array.
    private static func membersBytes(_ body: Data) -> Data? {
        let bytes = Array(body)
        var depth = 0
        var index = 0
        var start: Int?
        var result: Data?
        var keys = Set<String>()
        while index < bytes.count {
            let byte = bytes[index]
            switch byte {
            case 34:
                let quote = index
                index += 1
                while index < bytes.count, bytes[index] != 34 {
                    index += bytes[index] == 92 ? 2 : 1
                }
                guard index < bytes.count else { return nil }
                if depth == 1 {
                    var next = index + 1
                    while next < bytes.count, [9, 10, 13, 32].contains(bytes[next]) { next += 1 }
                    if next < bytes.count, bytes[next] == 58 {
                        guard let key = try? JSONDecoder().decode(String.self, from: Data(bytes[quote...index])),
                              keys.insert(key).inserted else { return nil }
                        if key == "members" {
                            next += 1
                            while next < bytes.count, [9, 10, 13, 32].contains(bytes[next]) { next += 1 }
                            guard next < bytes.count, bytes[next] == 91 else { return nil }
                            start = next
                        }
                    }
                }
            case 91, 123: depth += 1
            case 93, 125:
                depth -= 1
                if byte == 93, depth == 1, let first = start {
                    result = Data(bytes[first...index])
                    start = nil
                }
            default: break
            }
            index += 1
        }
        return result
    }
}

extension DeviceList {
    enum CloudCase: String { case merge, join, ignore }

    func cloudCase(_ writer: DeviceMember, since: Int64) -> CloudCase {
        let known = records[writer.id]
        if known?.live == true || canRejoin(writer) { return .merge }
        if writer.live, since > stampMillis(known?.removed?.t), since > stampMillis(writer.removed?.t) { return .join }
        return .ignore
    }

    mutating func cloudSignIn(identity: PhoneIdentity, name: String, now: Int64, explicit: Bool) throws -> Int64 {
        let previous = records[identity.id]
        let since = explicit ? max(now, stampMillis(previous?.removed?.t) + 1) : 1
        if !explicit, previous != nil { return since }
        let stamp = LibraryClock.at(since, 0, identity.id)
        let grant = try identity.sign(DeviceMember.additionInput(id: identity.id, kind: "phone", stamp: stamp))
        let admission = DeviceMember.Attestation(by: identity.id, t: stamp, sig: grant)
        var own = previous ?? DeviceMember(id: identity.id, kind: "phone", os: "ios",
            key: identity.publicKey.base64EncodedString(), name: Field(v: "iPhone", t: stamp),
            addrs: [], port: 0, added: admission)
        own.keepGrant(admission)
        if previous?.live != true || own.profile == nil {
            clock.observe(own.newest, now: now)
            let profile = clock.stamp(writer: identity.id, now: now)
            own.name = Field(v: cleanDeviceName(name) ?? "iPhone", t: profile)
            own.profile = DeviceMember.Attestation(by: identity.id, t: profile,
                sig: try identity.sign(own.profileInput(stamp: profile)))
        }
        if previous?.live == false { awaitingCloudAdmission = Set(computers.map(\.id)) }
        records[identity.id] = own
        return since
    }

    mutating func resolveCloud(_ introductions: [CloudIntroduction], own: String, now: Int64) {
        var newest: [String: CloudIntroduction] = [:]
        for intro in introductions {
            if let prior = newest[intro.writer.id], (prior.at, prior.key) >= (intro.at, intro.key) { continue }
            newest[intro.writer.id] = intro
        }
        let ordered = newest.values.sorted { $0.writer.id < $1.writer.id }
        for _ in 0...Self.limit {
            let before = records
            for intro in ordered where intro.writer.id != own {
                let latest = clock.latest(now: now)
                let offered = intro.records.mapValues { record -> DeviceMember in
                    var member = record
                    member.forgetAhead(latest)
                    return member
                }
                guard let writer = offered[intro.writer.id] else { continue }
                let id = writer.id
                let priorComputers = Set(computers.map(\.id))
                switch cloudCase(writer, since: intro.since) {
                case .ignore: continue
                case .merge: break
                case .join:
                    // Only a computer can vouch for a device. The phone accepts the computer's signed list.
                    guard writer.kind == "computer" else { continue }
                    seedComputers(from: offered, startingAt: id, now: now)
                    if let known = records[id], !known.live,
                       let grant = writer.admissions.first(where: {
                           $0.by == id && $0.t == LibraryClock.at(intro.since, 0, id)
                               && writer.validGrant($0, using: writer)
                       }) {
                        records[id]?.keepGrant(grant)
                    }
                }
                merge(offered.values.sorted { $0.id < $1.id }, sender: id, now: now, allowRejoin: true)
                let added = Set(computers.map(\.id)).subtracting(priorComputers)
                if !added.isEmpty { awaitingCloudAdmission = (awaitingCloudAdmission ?? []).union(added) }
                if writer.kind == "computer", records[id]?.live == true,
                   let phone = offered[own], phone.live,
                   phone.admissions.contains(where: { grant in
                       grant.t > (records[own]?.removed?.t ?? "")
                           && offered[grant.by].map { $0.live && phone.validGrant(grant, using: $0) } == true
                   }) {
                    awaitingCloudAdmission?.remove(id)
                }
            }
            if before == records { break }
        }
    }
}

extension DriveStore {
    func readSmall(_ object: DriveObject, maximum: Int, directory: URL) async throws -> Data {
        guard let size = object.bytes, (1...Int64(maximum)).contains(size) else { throw CloudError.invalid }
        let file = directory.appendingPathComponent("read-" + CloudWire.id())
        defer { try? FileManager.default.removeItem(at: file) }
        try await download(object, to: file, maximum: Int64(maximum))
        return try Data(contentsOf: file)
    }

    func publishSmall(_ key: String, body: Data, directory: URL) async throws -> DriveObject {
        let file = directory.appendingPathComponent("write-" + CloudWire.id())
        try body.write(to: file)
        defer { try? FileManager.default.removeItem(at: file) }
        let sha = hex(SHA256.hash(data: body))
        let object = try await put(key, file: file, size: Int64(body.count), sha: sha, directory: directory)
        if object.sha256Checksum == nil {
            let verified = try await readSmall(object, maximum: body.count, directory: directory)
            guard body == verified else { throw CloudError.invalid }
        } else if object.sha256Checksum != sha { throw CloudError.invalid }
        return object
    }
}

actor CloudDevices {
    struct Result {
        let list: DeviceList
        let published: String?
        let removed: Bool
        let leaving: Bool
    }

    private struct Write: Codable {
        let key, digest: String
        let at: Int64
        var body: Data?
        var object: DriveObject?
    }

    private struct Cached: Codable {
        let object: DriveObject
        let body: Data
    }

    private struct Journal: Codable {
        var since: Int64 = 1
        var at: Int64 = 0
        var current, pending: Write?
        var obsolete: [DriveObject] = []
        var inbox: [String: Cached] = [:]
        var leaving: Bool? = nil
    }

    private let drive: DriveStore
    private let directory: URL
    private let journalURL: URL
    private let group: GroupStore
    private let identity: PhoneIdentity
    private var journal: Journal

    init(drive: DriveStore, directory: URL, disk: Disk, identity: PhoneIdentity) throws {
        self.drive = drive
        self.directory = directory
        group = GroupStore(disk: disk)
        self.identity = identity
        journalURL = directory.appendingPathComponent("introductions.json")
        journal = FileManager.default.fileExists(atPath: journalURL.path)
            ? try JSONDecoder().decode(Journal.self, from: Data(contentsOf: journalURL)) : Journal()
    }

    private func save() throws {
        try JSONEncoder().encode(journal).write(to: journalURL, options: .atomic)
    }

    func knownObjectIDs() -> [String] {
        var ids: [String] = []
        if let id = journal.current?.object?.id { ids.append(id) }
        if let id = journal.pending?.object?.id { ids.append(id) }
        ids.append(contentsOf: journal.obsolete.map(\.id))
        ids.append(contentsOf: journal.inbox.values.map(\.object.id))
        return ids
    }

    func signIn(name: String, now: Int64) throws -> DeviceList {
        var since = now
        let list = try group.change { since = try $0.cloudSignIn(identity: identity, name: name, now: now, explicit: true) }
        journal.since = since
        journal.leaving = nil
        try save()
        return list
    }

    func sync(_ objects: [String: DriveObject], now: Int64) async throws -> Result {
        var introductions: [CloudIntroduction] = []
        var inbox: [String: Cached] = [:]
        for object in objects.values {
            guard let key = object.key, CloudIntroduction.deviceID(key) != nil else { continue }
            let body: Data
            if let cached = journal.inbox[object.id], cached.object == object { body = cached.body }
            else {
                do { body = try await drive.readSmall(object, maximum: CloudIntroduction.limit, directory: directory) }
                catch CloudError.missing { continue }
                catch CloudError.invalid { continue }
            }
            guard let intro = CloudIntroduction(key: key, body: body, now: now) else { continue }
            if introductions.count == 2 * DeviceList.limit {
                guard let index = introductions.indices.min(by: {
                    (introductions[$0].at, introductions[$0].key) < (introductions[$1].at, introductions[$1].key)
                }), (introductions[index].at, introductions[index].key) < (intro.at, intro.key) else { continue }
                inbox = inbox.filter { $0.value.object.key != introductions[index].key }
                introductions.remove(at: index)
            }
            inbox[object.id] = Cached(object: object, body: body)
            introductions.append(intro)
        }
        try Task.checkCancellation()
        if journal.inbox.mapValues(\.object) != inbox.mapValues(\.object) {
            journal.inbox = inbox
            try save()
        }
        let list = try group.change {
            _ = try $0.cloudSignIn(identity: identity, name: SharedConfig.deviceName, now: now, explicit: false)
            $0.resolveCloud(introductions, own: identity.id, now: now)
            if journal.leaving == true { try $0.remove(identity.id, identity: identity, now: now) }
        }
        let removed = list.records[identity.id]?.live != true
        let published: String?
        if journal.leaving == true || !removed {
            published = try await publish(list, now: now, observed: objects)
        } else {
            published = nil
        }
        return Result(list: list, published: published, removed: removed, leaving: journal.leaving == true)
    }

    func leave(now: Int64) async throws -> String? {
        var list = try group.load()
        _ = try list.cloudSignIn(identity: identity, name: SharedConfig.deviceName, now: now, explicit: false)
        try list.remove(identity.id, identity: identity, now: now)
        let targetDigest = try digest(list)
        let published: String?
        do {
            published = try await publish(list, now: now)
            guard let current = journal.current, current.digest == targetDigest else { throw CloudError.invalid }
        } catch {
            if journal.pending?.digest == targetDigest {
                journal.pending = nil
                try? save()
            }
            throw error
        }
        journal.leaving = true
        try save()
        if let removed = list.records[identity.id] {
            try group.change {
                $0.records[identity.id] = removed
                $0.clock = list.clock
            }
        }
        return published
    }

    private func digest(_ list: DeviceList) throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return hex(SHA256.hash(data: try encoder.encode(list.wire)))
    }

    private func publish(_ list: DeviceList, now: Int64, observed: [String: DriveObject]? = nil) async throws -> String? {
        guard list.records[identity.id] != nil else { return nil }
        let digest = try digest(list)
        var published = try await finishPending()
        let currentGone = observed.map { objects in
            journal.current?.object.map { objects[$0.id] == nil } ?? false
        } ?? false
        if journal.current?.digest != digest || (currentGone && (journal.current?.at ?? 0) < now - 60_000) {
            let at = max(now, journal.since, journal.at + 1)
            guard let body = try CloudIntroduction.encode(list.wire, identity: identity, since: journal.since, at: at) else {
                return published
            }
            let key = CloudIntroduction.prefix + identity.id + "/" + CloudWire.id() + ".json"
            journal.at = at
            journal.pending = Write(key: key, digest: digest, at: at, body: body)
            try save()
            published = try await finishPending()
        }
        for object in journal.obsolete {
            try await drive.delete(object.id)
            journal.obsolete.removeAll { $0.id == object.id }
            try save()
        }
        return published
    }

    private func finishPending() async throws -> String? {
        guard var write = journal.pending, let body = write.body else { return nil }
        let object = try await drive.publishSmall(write.key, body: body, directory: directory)
        if let previous = journal.current?.object { journal.obsolete.append(previous) }
        write.object = object
        write.body = nil
        journal.current = write
        journal.pending = nil
        try save()
        await drive.finish(write.key, id: object.id, directory: directory)
        return write.key
    }

    func withdraw() async throws {
        let keys = Set([journal.current?.key, journal.pending?.key].compactMap { $0 })
        var ids = Set(journal.obsolete.map(\.id))
        if let id = journal.current?.object?.id { ids.insert(id) }
        for key in keys {
            for object in try await drive.list(key: key) { ids.insert(object.id) }
        }
        for id in ids { try await drive.delete(id) }
        journal.current = nil
        journal.pending = nil
        journal.obsolete = []
        try save()
    }

    /// True when every live computer in this device group has signed in to Google Drive.
    func allComputersSignedIn() -> Bool {
        guard let list = try? group.load() else { return false }
        let signedIn = Set(journal.inbox.values.compactMap { $0.object.key.flatMap(CloudIntroduction.deviceID) })
        return list.computers.allSatisfy { signedIn.contains($0.id) }
    }
}
