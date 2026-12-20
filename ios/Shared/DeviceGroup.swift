import CryptoKit
import Darwin
import Foundation
import Security

struct PhoneIdentity {
    let privateKey: P256.Signing.PrivateKey
    var publicKey: Data { privateKey.publicKey.derRepresentation }
    var id: String { hex(SHA256.hash(data: publicKey)) }

    static func load() throws -> Self {
        let query = PairingStore.query(account: "phone-signing-key")
        var read = query
        read[kSecReturnData as String] = true
        read[kSecMatchLimit as String] = kSecMatchLimitOne
        func existing() throws -> Self? {
            var result: CFTypeRef?
            let status = SecItemCopyMatching(read as CFDictionary, &result)
            if status == errSecItemNotFound { return nil }
            guard status == errSecSuccess, let data = result as? Data else {
                throw NSError(domain: NSOSStatusErrorDomain, code: Int(status))
            }
            return try Self(privateKey: P256.Signing.PrivateKey(rawRepresentation: data))
        }
        if let identity = try existing() { return identity }
        let identity = Self(privateKey: P256.Signing.PrivateKey())
        var entry = query
        entry[kSecValueData as String] = identity.privateKey.rawRepresentation
        entry[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let status = SecItemAdd(entry as CFDictionary, nil)
        if status == errSecDuplicateItem, let winner = try existing() { return winner }
        guard status == errSecSuccess else { throw NSError(domain: NSOSStatusErrorDomain, code: Int(status)) }
        return identity
    }

    func sign(_ message: String) throws -> String {
        try privateKey.signature(for: Data(message.utf8)).derRepresentation.base64EncodedString()
    }
}

struct DeviceMember: Codable, Equatable, Identifiable {
    struct Addition: Codable, Equatable {
        var by, t, sig: String
    }
    struct Removal: Codable, Equatable {
        var by, t: String
    }

    var id, kind, os, key: String
    var name: Field<String>
    var addrs: [String]
    var port: Int
    var push: JSONValue?
    var added: Addition
    var removed: Removal?

    var live: Bool { (removed?.t ?? "") < added.t }
    var newest: String { max(name.t, added.t, removed?.t ?? "") }
    var keyBytes: Data? { Data(base64Encoded: key) }
    var validID: Bool {
        guard ["computer", "phone"].contains(kind), let keyBytes else { return false }
        return id == hex(SHA256.hash(data: keyBytes))
    }

    var additionMessage: String { "slipstream-member/1\n\(id)\n\(kind)\n\(added.t)" }

    func verifies(using adder: Self) -> Bool {
        guard validID, adder.validID, added.by == adder.id, adder.kind == "computer",
              let bytes = adder.keyBytes, let sig = Data(base64Encoded: added.sig) else { return false }
        let message = Data(additionMessage.utf8)
        if let cert = SecCertificateCreateWithData(nil, bytes as CFData),
           let key = SecCertificateCopyKey(cert) {
            guard let attributes = SecKeyCopyAttributes(key) as? [String: Any],
                  attributes[kSecAttrKeySizeInBits as String] as? Int == 256 else { return false }
            return SecKeyVerifySignature(key, .ecdsaSignatureMessageX962SHA256, message as CFData, sig as CFData, nil)
        }
        guard let key = try? P256.Signing.PublicKey(derRepresentation: bytes),
              let signature = try? P256.Signing.ECDSASignature(derRepresentation: sig) else { return false }
        return key.isValidSignature(signature, for: message)
    }
}

struct DeviceList: Codable, Equatable {
    var records: [String: DeviceMember] = [:]
    var clock = LibraryClock()

    var wire: [DeviceMember] { records.values.sorted { $0.id < $1.id } }
    var computers: [DeviceMember] { wire.filter { $0.kind == "computer" && $0.live } }
    var digest: String {
        let lines = wire.map { "\($0.id) \($0.newest)" }.joined(separator: "\n")
        return hex(SHA256.hash(data: Data(lines.utf8)))
    }

    mutating func acceptPairing(_ incoming: [DeviceMember], selfRecord: DeviceMember, serverID: String,
                                phoneID: String) throws {
        let approved = incoming.filter(\.validID).reduce(into: [String: DeviceMember]()) { result, record in
            if (result[record.id]?.added.t ?? "") < record.added.t { result[record.id] = record }
        }
        guard selfRecord.id == phoneID, selfRecord.kind == "phone", selfRecord.live,
              let server = approved[serverID], server.live, server.kind == "computer",
              let adder = approved[selfRecord.added.by], adder.live, selfRecord.verifies(using: adder),
              let serverAdder = approved[server.added.by], serverAdder.live, server.verifies(using: serverAdder) else {
            throw LANError(status: 0, code: "invalid_device_list")
        }
        for record in approved.values {
            guard let signer = approved[record.added.by], record.verifies(using: signer) else { continue }
            mergeFields(record, directly: record.id == serverID)
        }
        mergeFields(selfRecord, directly: false)
        guard records[phoneID]?.live == true, records[serverID]?.live == true else {
            throw LANError(status: 401, code: "removed")
        }
    }

    mutating func merge(_ incoming: [DeviceMember], sender: String) {
        guard records[sender]?.live == true else { return }
        // Authenticate additions against the trust already held, growing it one verified computer at a time.
        var pending = incoming
        while !pending.isEmpty {
            var waiting: [DeviceMember] = []
            for record in pending {
                guard record.validID else { continue }
                if let signer = records[record.added.by], signer.live, record.verifies(using: signer) {
                    var addition = record
                    addition.removed = nil
                    mergeFields(addition, directly: sender == record.id)
                } else {
                    waiting.append(record)
                }
            }
            if waiting.count == pending.count { break }
            pending = waiting
        }
        let accepted = records
        for record in incoming {
            guard var current = records[record.id], current.key == record.key,
                  let removal = record.removed, accepted[removal.by] != nil,
                  (current.removed?.t ?? "") < removal.t else { continue }
            current.removed = removal
            records[record.id] = current
            clock.observe(removal.t, now: LibraryClock.wallTime())
        }
    }

    private mutating func mergeFields(_ incoming: DeviceMember, directly: Bool) {
        var record = records[incoming.id] ?? incoming
        guard record.key == incoming.key, record.kind == incoming.kind else { return }
        record.name.take(incoming.name)
        if incoming.added.t > record.added.t { record.added = incoming.added }
        if let removed = incoming.removed, (record.removed?.t ?? "") < removed.t { record.removed = removed }
        if directly {
            record.addrs = incoming.addrs
            record.port = incoming.port
            record.push = incoming.push
        }
        records[record.id] = record
        clock.observe(record.newest, now: LibraryClock.wallTime())
    }

    mutating func remove(_ id: String, writer: String) {
        guard records[writer]?.live == true, var member = records[id], member.live else { return }
        member.removed = .init(by: writer, t: clock.stamp(writer: writer))
        records[id] = member
    }

    mutating func rename(_ name: String, writer: String) {
        guard var member = records[writer], member.live, name != member.name.v else { return }
        member.name = Field(v: name, t: clock.stamp(writer: writer))
        records[writer] = member
    }
}

struct GroupStore {
    let disk: Disk
    private var url: URL { disk.root.appendingPathComponent("devices.json") }

    func load() throws -> DeviceList {
        guard FileManager.default.fileExists(atPath: url.path) else { return DeviceList() }
        return try JSONDecoder().decode(DeviceList.self, from: Data(contentsOf: url))
    }

    @discardableResult
    func change(_ update: (inout DeviceList) throws -> Void) throws -> DeviceList {
        let fd = open(disk.root.appendingPathComponent("devices.lock").path, O_CREAT | O_RDWR, 0o600)
        guard fd >= 0 else { throw LANError(status: 0, code: "storage") }
        defer { close(fd) }
        guard flock(fd, LOCK_EX) == 0 else { throw LANError(status: 0, code: "storage") }
        var list = try load()
        try update(&list)
        try JSONEncoder().encode(list).write(to: url, options: .atomic)
        return list
    }

    func clear() throws { try change { $0 = DeviceList() } }
}

struct SessionReply: Decodable {
    let token: String
    let expires_in: Int
    let members: String
}

actor ComputerSession {
    private struct Challenge: Decodable { var nonce: String }
    private var current: (reply: SessionReply, renewAt: Date)?
    private var renewal: Task<SessionReply, Error>?
    private var removed = false

    func invalidateForRemoval() {
        removed = true
        current = nil
        renewal?.cancel()
    }

    func credentials(failedToken: String? = nil, now: Date = Date(),
                     acquire: @escaping () async throws -> SessionReply) async throws -> SessionReply {
        if removed { throw LANError(status: 401, code: "removed") }
        if let current, current.renewAt > now, current.reply.token != failedToken { return current.reply }
        if let renewal {
            let reply = try await renewal.value
            if removed { throw LANError(status: 401, code: "removed") }
            return reply
        }
        let task = Task {
            let reply = try await acquire()
            guard !reply.token.isEmpty, reply.expires_in > 0 else {
                throw LANError(status: 401, code: "session_expired")
            }
            return reply
        }
        renewal = task
        defer { renewal = nil }
        let reply: SessionReply
        do { reply = try await task.value }
        catch let error as LANError where error.code == "removed" {
            invalidateForRemoval()
            throw error
        }
        if removed { throw LANError(status: 401, code: "removed") }
        let early = min(60.0, Double(reply.expires_in) / 2)
        current = (reply, now.addingTimeInterval(Double(reply.expires_in) - early))
        return reply
    }

    static func open(on lan: LAN) async throws -> SessionReply {
        let identity = try PhoneIdentity.load()
        let disk = try Disk(pairing: lan.pairing)
        let list = try GroupStore(disk: disk).load()
        guard let own = list.records[identity.id], own.live, list.records[lan.pairing.fingerprint]?.live == true else {
            throw LANError(status: 401, code: "inactive_device")
        }
        let nonce = try JSONDecoder().decode(Challenge.self, from: await lan.data("mesh/challenge",
            method: "POST", json: ["id": identity.id], authenticated: false)).nonce
        guard Data(base64Encoded: nonce)?.count == 32 else { throw LANError(status: 401, code: "bad_challenge") }
        let signature = try identity.sign("slipstream-session/1\n\(lan.pairing.fingerprint)\n\(identity.id)\n\(nonce)")
        let member = try JSONSerialization.jsonObject(with: JSONEncoder().encode(own))
        return try JSONDecoder().decode(SessionReply.self, from: await lan.data("mesh/session", method: "POST",
            json: ["id": identity.id, "nonce": nonce, "sig": signature, "member": member], authenticated: false))
    }
}
