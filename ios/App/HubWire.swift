import CryptoKit
import Foundation

struct HubKey: Equatable, CustomReflectable {
    static let prefix = "slipstream/v1/hub/"
    let path: String
    let bytes: Data

    private struct Body: Codable { let v: Int; let key: String }

    static func generation(_ path: String) -> UInt32? {
        guard path.hasPrefix(prefix), path.hasSuffix(".json") else { return nil }
        let parts = path.dropFirst(prefix.count).dropLast(5).split(separator: "-", omittingEmptySubsequences: false)
        guard parts.count == 2, CloudWire.isHex(parts[0], 8), CloudWire.isHex(parts[1], 32) else { return nil }
        return UInt32(parts[0], radix: 16)
    }

    static func counts(_ path: String, latest: Int64) -> Bool {
        generation(path) != nil && GroupHubKey.counts(String(path.dropFirst(prefix.count).dropLast(5)), latest: latest)
    }

    init?(path: String, body: Data) {
        guard Self.generation(path) != nil, body.count <= 4096,
              let value = try? JSONDecoder().decode(Body.self, from: body), value.v == 1,
              let bytes = Data(base64Encoded: value.key), bytes.count == 32 else { return nil }
        self.path = path
        self.bytes = bytes
    }

    init?(_ group: GroupHubKey) {
        guard let bytes = group.bytes else { return nil }
        self.path = Self.prefix + group.name + ".json"
        self.bytes = bytes
    }

    var groupKey: GroupHubKey {
        GroupHubKey(name: String(path.dropFirst(Self.prefix.count).dropLast(5)), key: bytes.base64EncodedString())
    }

    func body() throws -> Data {
        try JSONEncoder().encode(Body(v: 1, key: bytes.base64EncodedString()))
    }

    var customMirror: Mirror { Mirror(self, unlabeledChildren: [String]()) }

    static func new(after generation: UInt32) throws -> (String, Data) {
        guard generation < UInt32.max else { throw CloudError.invalid }
        let path = prefix + String(format: "%08x", generation + 1) + "-" + CloudWire.id() + ".json"
        let data = SymmetricKey(size: .bits256).withUnsafeBytes { Data($0) }
        return (path, try JSONEncoder().encode(Body(v: 1, key: data.base64EncodedString())))
    }

    private func derive(_ label: String) -> Data {
        Data(HMAC<SHA256>.authenticationCode(for: Data("slipstream-hub/1 \(label)".utf8),
                                             using: SymmetricKey(data: bytes)))
    }

    var secret: String {
        derive("room").base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }
    var sealingKey: Data { derive("seal") }
    func address(_ id: String) -> String { hex(derive("device\n" + id).prefix(16)) }

    private func additionalData(from: String, to: String?) -> Data {
        Data("slipstream-hub/1\n\(from)\n\(to ?? "*")".utf8)
    }

    func seal(_ plain: Data, from: String, to: String?, nonce: AES.GCM.Nonce? = nil) throws -> String {
        let box = try AES.GCM.seal(plain, using: SymmetricKey(data: sealingKey), nonce: nonce,
                                   authenticating: additionalData(from: from, to: to))
        guard let combined = box.combined else { throw CloudError.invalid }
        return combined.base64EncodedString()
    }

    func open(_ sealed: String, from: String, to: String?) -> Data? {
        guard let bytes = Data(base64Encoded: sealed),
              let box = try? AES.GCM.SealedBox(combined: bytes) else { return nil }
        return try? AES.GCM.open(box, using: SymmetricKey(data: sealingKey),
                                 authenticating: additionalData(from: from, to: to))
    }
}

struct HubFrame: Codable {
    let t: String
    var v: Int?
    var now: Int64?
    var online: [String]?
    var id: String?
    var from: String?
    var to: String?
    var b: String?

    static let limit = 256 * 1024
}

struct HubMessage: Codable {
    let k: String
    var collections: [LibraryCollection]?
    var items: [LibraryItem]?
    var keys: [String]?
    var members: [DeviceMember]?
    var accounts: [String: DeviceAccount]?
    var backup: Bool?

    static let recordLimit = 180_000

    static func validLookKey(_ key: String) -> Bool {
        if CloudStateKey(key) != nil || CloudIntroduction.deviceID(key) != nil || HubKey.generation(key) != nil { return true }
        return [CloudWire.blob, CloudWire.thumb].contains {
            key.hasPrefix($0) && CloudWire.isHex(key.dropFirst($0.count), 64)
        }
    }

    static func encodeRecords(_ records: [CloudRecord]) throws -> [Data] {
        let encoder = JSONEncoder()
        let header = Data("{\"k\":\"records\",\"collections\":[".utf8)
        let itemsHeader = Data("],\"items\":[".utf8)
        let end = Data("]}".utf8)
        let overhead = header.count + itemsHeader.count + end.count
        var result: [Data] = []
        var collections = Data(), items = Data()
        func flush() {
            guard !collections.isEmpty || !items.isEmpty else { return }
            var body = header
            body.append(collections)
            body.append(itemsHeader)
            body.append(items)
            body.append(end)
            result.append(body)
            collections = Data()
            items = Data()
        }
        for record in records {
            let row: Data
            let isCollection: Bool
            switch record {
            case .collection(let collection): row = try encoder.encode(collection); isCollection = true
            case .item(let item): row = try encoder.encode(item); isCollection = false
            }
            guard row.count + overhead <= recordLimit else { continue }
            if collections.count + items.count + row.count + overhead + 1 > recordLimit { flush() }
            if result.count == 4 { return result }
            if isCollection {
                if !collections.isEmpty { collections.append(44) }
                collections.append(row)
            } else {
                if !items.isEmpty { items.append(44) }
                items.append(row)
            }
        }
        flush()
        return result
    }
}

actor HubKeys {
    private struct Saved: Codable { let path: String; let bytes: Data }

    private let drive: DriveStore
    private let directory: URL
    private let credential: String
    private let rotationURL: URL
    private var current: (object: DriveObject, key: HubKey)?

    init(drive: DriveStore, directory: URL, account: String) {
        self.drive = drive
        self.directory = directory
        credential = "hub-" + CloudWire.hash(account)
        rotationURL = directory.appendingPathComponent("hub-rotation")
    }

    func rotate() throws {
        let generation = (current?.key ?? savedKey()).flatMap { HubKey.generation($0.path) }
        try Data((generation.map(String.init) ?? "pending").utf8).write(to: rotationURL, options: .atomic)
    }

    func clear() throws { try CloudKeychain.remove(credential) }

    func knownObjectID() -> String? { current?.object.id }

    func savedKey() -> HubKey? {
        guard let data = try? CloudKeychain.read(credential),
              let saved = try? JSONDecoder().decode(Saved.self, from: data),
              let body = try? JSONSerialization.data(withJSONObject: ["v": 1, "key": saved.bytes.base64EncodedString()])
        else { return nil }
        return HubKey(path: saved.path, body: body)
    }

    func sync(_ inventory: [String: DriveObject], local: HubKey? = nil,
              latest: Int64 = LibraryClock().latest(now: LibraryClock.wallTime())) async throws -> (HubKey, DriveObject?) {
        var candidates = inventory
        // A just-created object can be ahead of the change feed or a complete listing.
        if let current, candidates[current.object.id] == nil {
            do {
                let object = try await drive.metadata(current.object.id)
                if object.live { candidates[object.id] = object }
            } catch CloudError.missing {}
        }
        let ordered = candidates.values.filter { $0.key.flatMap(HubKey.generation) != nil }.sorted {
            ($0.key ?? "", $0.id) > ($1.key ?? "", $1.id)
        }
        var chosen: (object: DriveObject, key: HubKey)?
        for object in ordered {
            guard let path = object.key, HubKey.counts(path, latest: latest) else { continue }
            if let current, current.object == object { chosen = current; break }
            do {
                let body = try await drive.readSmall(object, maximum: 4096, directory: directory)
                if let key = HubKey(path: path, body: body) { chosen = (object, key); break }
            } catch CloudError.missing {}
            catch CloudError.invalid {}
        }
        var publication: DriveObject?
        let generation = chosen.flatMap { HubKey.generation($0.key.path) } ?? 0
        let rotation = try? String(contentsOf: rotationURL, encoding: .utf8)
        let rotateAfter = rotation.map { UInt32($0) ?? generation }
        if rotation == "pending" {
            try Data(String(generation).utf8).write(to: rotationURL, options: .atomic)
        }
        if let local, local.path > (chosen?.key.path ?? ""), HubKey.counts(local.path, latest: latest), rotation == nil {
            let object = try await drive.publishSmall(local.path, body: local.body(), directory: directory)
            chosen = (object, local)
            publication = object
        } else if chosen == nil || rotateAfter.map({ generation <= $0 }) == true {
            let (path, body) = try HubKey.new(after: max(generation, rotateAfter ?? 0))
            guard let key = HubKey(path: path, body: body), HubKey.counts(path, latest: latest) else { throw CloudError.invalid }
            let object = try await drive.publishSmall(path, body: body, directory: directory)
            chosen = (object, key)
            publication = object
        }
        guard let chosen else { throw CloudError.invalid }
        if current?.key != chosen.key {
            let saved = Saved(path: chosen.key.path, bytes: chosen.key.bytes)
            try CloudKeychain.save(try JSONEncoder().encode(saved), as: credential)
        }
        current = chosen
        if rotation != nil { try FileManager.default.removeItem(at: rotationURL) }
        if let publication { await drive.finish(chosen.key.path, id: publication.id, directory: directory) }
        for object in ordered where object.id != chosen.object.id
            && ((object.key ?? "") <= chosen.key.path || !HubKey.counts(object.key ?? "", latest: latest)) {
            try Task.checkCancellation()
            try? await drive.delete(object.id)
        }
        return (chosen.key, publication)
    }
}
