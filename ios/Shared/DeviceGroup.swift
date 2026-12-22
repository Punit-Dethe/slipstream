import CryptoKit
import Darwin
import Foundation
import Security

struct PhoneIdentity {
    let privateKey: P256.Signing.PrivateKey
    var publicKey: Data { privateKey.publicKey.derRepresentation }
    var id: String { hex(SHA256.hash(data: publicKey)) }

    static func load() throws -> Self {
        do {
            return try loadFromKeychain(includeAccessGroup: true)
        } catch let error as NSError where error.domain == NSOSStatusErrorDomain
            && error.code == Int(errSecMissingEntitlement) {
            do {
                return try loadFromKeychain(includeAccessGroup: false)
            } catch let fallbackError as NSError where fallbackError.domain == NSOSStatusErrorDomain
                && fallbackError.code == Int(errSecMissingEntitlement) {
                #if targetEnvironment(simulator)
                return try loadSimulatorFallback()
                #else
                throw fallbackError
                #endif
            }
        }
    }

    private static func loadFromKeychain(includeAccessGroup: Bool) throws -> Self {
        var query = PairingStore.query(account: "phone-signing-key")
        if !includeAccessGroup { query.removeValue(forKey: kSecAttrAccessGroup as String) }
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
        entry[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let status = SecItemAdd(entry as CFDictionary, nil)
        if status == errSecDuplicateItem, let winner = try existing() { return winner }
        guard status == errSecSuccess else { throw NSError(domain: NSOSStatusErrorDomain, code: Int(status)) }
        return identity
    }

    #if targetEnvironment(simulator)
    private static func loadSimulatorFallback() throws -> Self {
        let dir = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                              appropriateFor: nil, create: true)
        let url = dir.appendingPathComponent("phone-signing-key.raw")
        if let data = try? Data(contentsOf: url),
           let key = try? P256.Signing.PrivateKey(rawRepresentation: data) {
            return Self(privateKey: key)
        }
        let identity = Self(privateKey: P256.Signing.PrivateKey())
        try identity.privateKey.rawRepresentation.write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
        return identity
    }
    #endif

    func sign(_ message: String) throws -> String {
        try sign(Data(message.utf8))
    }

    func sign(_ message: Data) throws -> String {
        try privateKey.signature(for: message).derRepresentation.base64EncodedString()
    }
}

struct PushRegistration: Codable, Equatable {
    var fcm_token: String
    var ticket: String
    var updated_at: UInt64

    var valid: Bool {
        let token = fcm_token.trimmingCharacters(in: .whitespacesAndNewlines)
        let ticketTrimmed = ticket.trimmingCharacters(in: .whitespacesAndNewlines)
        guard token == fcm_token, ticketTrimmed == ticket,
              (20...4096).contains(token.utf8.count),
              ticketTrimmed.utf8.count == 43 else { return false }
        let tokenOK = token.utf8.allSatisfy { b in
            (48...57).contains(b) || (65...90).contains(b) || (97...122).contains(b)
                || b == 95 || b == 58 || b == 46 || b == 45
        }
        let ticketOK = ticketTrimmed.utf8.allSatisfy { b in
            (48...57).contains(b) || (65...90).contains(b) || (97...122).contains(b)
                || b == 95 || b == 45
        }
        return tokenOK && ticketOK
    }
}

func cleanDeviceName(_ raw: String) -> String? {
    let scalars = raw.unicodeScalars.filter { $0.properties.generalCategory != .control }.prefix(64)
    let cleaned = String(String.UnicodeScalarView(scalars)).trimmingCharacters(in: .whitespacesAndNewlines)
    return cleaned.isEmpty ? nil : cleaned
}

func validMemberStamp(_ stamp: String, by: String) -> Bool {
    validApprovalStamp(stamp, by: by) && stamp.hasSuffix("-" + by.prefix(16))
}

/// A computer that takes over an approval keeps the stamp of the one that gave it.
func validApprovalStamp(_ stamp: String, by: String) -> Bool {
    matches(by, #"^[0-9a-f]{64}$"#) && matches(stamp, #"^[0-9a-f]{12}-[0-9a-f]{4}-[0-9a-f]{16}$"#)
}

private func encodeProfileJSONString(_ value: String) -> String {
    var out = "\""
    for scalar in value.unicodeScalars {
        switch scalar.value {
        case 0x22: out += "\\\""
        case 0x5c: out += "\\\\"
        case 0x08: out += "\\b"
        case 0x0c: out += "\\f"
        case 0x0a: out += "\\n"
        case 0x0d: out += "\\r"
        case 0x09: out += "\\t"
        case 0x00..<0x20:
            out += String(format: "\\u%04x", scalar.value)
        default:
            out.unicodeScalars.append(scalar)
        }
    }
    out += "\""
    return out
}

private struct DERReader {
    let data: Data
    var index: Data.Index

    init(_ data: Data) {
        self.data = data
        self.index = data.startIndex
    }

    var isAtEnd: Bool { index == data.endIndex }

    mutating func readTLV() -> (tag: UInt8, content: Data)? {
        guard index < data.endIndex else { return nil }
        let tag = data[index]
        index = data.index(after: index)
        guard index < data.endIndex else { return nil }
        let firstLen = data[index]
        index = data.index(after: index)
        let length: Int
        if firstLen & 0x80 == 0 {
            length = Int(firstLen)
        } else {
            let count = Int(firstLen & 0x7f)
            guard count > 0, count <= 4,
                  data.distance(from: index, to: data.endIndex) >= count else { return nil }
            var value = 0
            for offset in 0..<count {
                let byte = data[data.index(index, offsetBy: offset)]
                if offset == 0 && byte == 0 { return nil }
                value = (value << 8) | Int(byte)
            }
            if value < 0x80 { return nil }
            index = data.index(index, offsetBy: count)
            length = value
        }
        guard data.distance(from: index, to: data.endIndex) >= length else { return nil }
        let end = data.index(index, offsetBy: length)
        let content = data[index..<end]
        index = end
        return (tag, Data(content))
    }

    mutating func readTag(_ expected: UInt8) -> Data? {
        guard let (tag, content) = readTLV(), tag == expected else { return nil }
        return content
    }
}

private func extractEd25519KeyFromCert(_ der: Data) -> Curve25519.Signing.PublicKey? {
    var root = DERReader(der)
    guard let certBytes = root.readTag(0x30), root.isAtEnd else { return nil }
    var cert = DERReader(certBytes)
    guard let tbsBytes = cert.readTag(0x30),
          cert.readTag(0x30) != nil,
          cert.readTag(0x03) != nil,
          cert.isAtEnd else { return nil }
    var tbs = DERReader(tbsBytes)
    guard let first = tbs.readTLV() else { return nil }
    if first.tag == 0xa0 {
        guard tbs.readTag(0x02) != nil else { return nil }
    } else if first.tag != 0x02 {
        return nil
    }
    guard tbs.readTag(0x30) != nil,
          tbs.readTag(0x30) != nil,
          tbs.readTag(0x30) != nil,
          tbs.readTag(0x30) != nil,
          let spkiBytes = tbs.readTag(0x30) else { return nil }
    var spki = DERReader(spkiBytes)
    guard let algBytes = spki.readTag(0x30),
          let keyBits = spki.readTag(0x03),
          spki.isAtEnd else { return nil }
    var alg = DERReader(algBytes)
    // OID 1.3.101.112 (id-Ed25519) with absent parameters per RFC 8410.
    guard let oid = alg.readTag(0x06), alg.isAtEnd,
          oid == Data([0x2b, 0x65, 0x70]) else { return nil }
    guard keyBits.count == 33, keyBits[keyBits.startIndex] == 0x00 else { return nil }
    return try? Curve25519.Signing.PublicKey(rawRepresentation: keyBits.dropFirst())
}

struct DeviceMember: Codable, Equatable, Identifiable {
    struct Attestation: Codable, Equatable {
        var by, t, sig: String

        init(by: String, t: String, sig: String) {
            self.by = by
            self.t = t
            self.sig = sig
        }

        private enum CodingKeys: String, CodingKey { case by, t, sig }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            by = try values.decode(String.self, forKey: .by)
            t = try values.decode(String.self, forKey: .t)
            // Keep stored devices.json from 19334ad (where Removal had no sig) readable.
            sig = try values.decodeIfPresent(String.self, forKey: .sig) ?? ""
        }
    }

    typealias Addition = Attestation
    typealias Removal = Attestation

    var id, kind, os, key: String
    var name: Field<String>
    var addrs: [String]
    var port: Int
    var push: PushRegistration?
    var added: Attestation
    var removed: Attestation?
    var profile: Attestation?
    var grants: [Attestation]

    private enum CodingKeys: String, CodingKey {
        case id, kind, os, key, name, addrs, port, push, added, removed, profile, grants
    }

    init(id: String, kind: String, os: String, key: String, name: Field<String>,
         addrs: [String], port: Int, push: PushRegistration? = nil,
         added: Attestation, removed: Attestation? = nil,
         profile: Attestation? = nil, grants: [Attestation] = []) {
        self.id = id
        self.kind = kind
        self.os = os
        self.key = key
        self.name = name
        self.addrs = addrs
        self.port = port
        self.push = push
        self.added = added
        self.removed = removed
        self.profile = profile
        self.grants = grants
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        id = try values.decode(String.self, forKey: .id)
        kind = try values.decode(String.self, forKey: .kind)
        os = try values.decode(String.self, forKey: .os)
        key = try values.decode(String.self, forKey: .key)
        name = try values.decode(Field<String>.self, forKey: .name)
        addrs = try values.decode([String].self, forKey: .addrs)
        port = try values.decode(Int.self, forKey: .port)
        push = try values.decodeIfPresent(PushRegistration.self, forKey: .push)
        added = try values.decode(Attestation.self, forKey: .added)
        removed = try values.decodeIfPresent(Attestation.self, forKey: .removed)
        profile = try values.decodeIfPresent(Attestation.self, forKey: .profile)
        grants = try values.decodeIfPresent([Attestation].self, forKey: .grants) ?? []
    }

    func encode(to encoder: Encoder) throws {
        var values = encoder.container(keyedBy: CodingKeys.self)
        try values.encode(id, forKey: .id)
        try values.encode(kind, forKey: .kind)
        try values.encode(os, forKey: .os)
        try values.encode(key, forKey: .key)
        try values.encode(name, forKey: .name)
        try values.encode(addrs, forKey: .addrs)
        try values.encode(port, forKey: .port)
        try values.encode(push, forKey: .push)
        try values.encode(added, forKey: .added)
        try values.encode(removed, forKey: .removed)
        try values.encodeIfPresent(profile, forKey: .profile)
        if !grants.isEmpty { try values.encode(grants, forKey: .grants) }
    }

    var live: Bool { (removed?.t ?? "") < added.t }

    func activeAt(_ stamp: String) -> Bool {
        live || (removed.map { stamp < $0.t } ?? false)
    }

    var newest: String {
        [added.t, name.t, removed?.t, profile?.t].compactMap { $0 }.max() ?? ""
    }

    var keyBytes: Data? {
        guard key.utf8.count <= 8192 else { return nil }
        return Data(base64Encoded: key)
    }

    var validID: Bool {
        guard let keyBytes, id == hex(SHA256.hash(data: keyBytes)) else { return false }
        switch kind {
        case "computer":
            guard ["windows", "macos", "linux"].contains(os) else { return false }
            return SecCertificateCreateWithData(nil, keyBytes as CFData) != nil
                || extractEd25519KeyFromCert(keyBytes) != nil
        case "phone":
            guard ["android", "ios"].contains(os) else { return false }
            return (try? P256.Signing.PublicKey(derRepresentation: keyBytes)) != nil
        default:
            return false
        }
    }

    var valid: Bool {
        validID && validApprovalStamp(added.t, by: added.by)
    }

    var admissions: [Attestation] {
        [added] + Array(grants.prefix(DeviceList.limit))
    }

    mutating func keepGrant(_ incoming: Attestation) {
        if admissions.contains(where: { $0.by == incoming.by && $0.t >= incoming.t }) { return }
        var grant = incoming
        // Approvals of one admission share its stamp; every device then shows the same one first.
        if (grant.t, grant.by) > (added.t, added.by) { swap(&added, &grant) }
        if grant.by == added.by || grant.by.isEmpty {
            grants.removeAll { $0.by == added.by }
            return
        }
        grants.removeAll { $0.by == grant.by || $0.by == added.by }
        grants.append(grant)
        grants.sort { $0.by < $1.by }
    }

    static func additionInput(id: String, kind: String, stamp: String) -> Data {
        Data("slipstream-member/1\n\(id)\n\(kind)\n\(stamp)".utf8)
    }

    static func removalInput(id: String, stamp: String) -> Data {
        Data("slipstream-remove/1\n\(id)\n\(stamp)".utf8)
    }

    var additionMessage: String { "slipstream-member/1\n\(id)\n\(kind)\n\(added.t)" }

    func profileInput(stamp: String) -> Data {
        let osJSON = encodeProfileJSONString(os)
        let nameJSON = encodeProfileJSONString(name.v)
        let addrsJSON = "[" + addrs.map(encodeProfileJSONString).joined(separator: ",") + "]"
        let pushJSON: String
        if let push {
            pushJSON = "[\(encodeProfileJSONString(push.fcm_token)),\(encodeProfileJSONString(push.ticket)),\(push.updated_at)]"
        } else {
            pushJSON = "null"
        }
        let body = "slipstream-profile/1\n\(id)\n\(stamp)\n[\(osJSON),\(nameJSON),\(addrsJSON),\(port),\(pushJSON)]"
        return Data(body.utf8)
    }

    func verify(_ message: Data, sig: String) -> Bool {
        guard sig.utf8.count <= 1500, let keyBytes, let sigBytes = Data(base64Encoded: sig) else { return false }
        return Self.verifySignature(kind: kind, keyBytes: keyBytes, message: message, sigBytes: sigBytes)
    }

    static func verifySignature(kind: String, keyBytes: Data, message: Data, sigBytes: Data) -> Bool {
        guard keyBytes.count <= 8192, sigBytes.count <= 1500 else { return false }
        switch kind {
        case "computer":
            if let edKey = extractEd25519KeyFromCert(keyBytes) {
                return edKey.isValidSignature(sigBytes, for: message)
            }
            if let cert = SecCertificateCreateWithData(nil, keyBytes as CFData),
               let key = SecCertificateCopyKey(cert),
               let attributes = SecKeyCopyAttributes(key) as? [String: Any],
               let keyType = attributes[kSecAttrKeyType as String] as? String,
               let keySize = attributes[kSecAttrKeySizeInBits as String] as? Int {
                if keyType == (kSecAttrKeyTypeECSECPrimeRandom as String) {
                    if keySize == 256 {
                        return SecKeyVerifySignature(key, .ecdsaSignatureMessageX962SHA256,
                                                     message as CFData, sigBytes as CFData, nil)
                    }
                    if keySize == 384 {
                        return SecKeyVerifySignature(key, .ecdsaSignatureMessageX962SHA384,
                                                     message as CFData, sigBytes as CFData, nil)
                    }
                    return false
                }
                if keyType == (kSecAttrKeyTypeRSA as String) {
                    guard (2048...8192).contains(keySize) else { return false }
                    return SecKeyVerifySignature(key, .rsaSignatureMessagePKCS1v15SHA256,
                                                 message as CFData, sigBytes as CFData, nil)
                }
                return false
            }
            return false
        case "phone":
            guard let key = try? P256.Signing.PublicKey(derRepresentation: keyBytes),
                  let signature = try? P256.Signing.ECDSASignature(derRepresentation: sigBytes) else { return false }
            return key.isValidSignature(signature, for: message)
        default:
            return false
        }
    }

    func validGrant(_ grant: Attestation, using signer: Self) -> Bool {
        guard validID, signer.validID, signer.kind == "computer",
              grant.by == signer.id, validApprovalStamp(grant.t, by: grant.by) else { return false }
        return signer.verify(Self.additionInput(id: id, kind: kind, stamp: grant.t), sig: grant.sig)
    }

    func verifies(using adder: Self) -> Bool {
        validGrant(added, using: adder)
    }

    func validProfile(in list: [String: Self]) -> Bool {
        guard let profile, addrs.count <= 8, name.t == profile.t,
              cleanDeviceName(name.v) == name.v,
              push.map(\.valid) ?? true,
              validMemberStamp(profile.t, by: profile.by) else { return false }
        let signer = list[profile.by] ?? (profile.by == id ? self : nil)
        guard let signer, signer.id == id || signer.kind == "computer",
              signer.activeAt(profile.t) else { return false }
        return signer.verify(profileInput(stamp: profile.t), sig: profile.sig)
    }

    mutating func applyProfile(from source: Self) {
        os = source.os
        name = source.name
        addrs = source.addrs
        port = source.port
        push = source.push
        profile = source.profile
    }

    mutating func blankProfile() {
        name = Field(v: kind == "phone" ? "Phone" : "Computer", t: added.t)
        addrs = []
        port = 0
        push = nil
        profile = nil
    }
}

struct DeviceAccount: Codable, Equatable, CustomReflectable {
    let v: String?
    let t: String

    private enum CodingKeys: CodingKey { case v, t }

    func encode(to encoder: Encoder) throws {
        var fields = encoder.container(keyedBy: CodingKeys.self)
        try fields.encode(v, forKey: .v)
        try fields.encode(t, forKey: .t)
    }

    static func digest(_ permissionID: String) -> String {
        hex(SHA256.hash(data: Data(("slipstream-account/1\n" + permissionID).utf8)))
    }

    func valid(for id: String) -> Bool {
        matches(id, #"^[0-9a-f]{64}$"#) && matches(t, #"^[0-9a-f]{12}-[0-9a-f]{4}-[0-9a-f]{16}$"#) &&
            t.hasSuffix(String(id.prefix(16))) && (v.map { matches($0, #"^[0-9a-f]{64}$"#) } ?? true)
    }

    var customMirror: Mirror { Mirror(self, unlabeledChildren: [t]) }
}

struct GroupHubKey: Codable, Equatable, CustomReflectable {
    let name: String
    let key: String

    var bytes: Data? {
        guard matches(name, #"^[0-9a-f]{8}-[0-9a-f]{32}$"#), !name.hasPrefix("00000000-"),
              let data = Data(base64Encoded: key), data.count == 32, data.base64EncodedString() == key else { return nil }
        return data
    }

    static func next(after key: GroupHubKey?) throws -> GroupHubKey {
        let generation = key.flatMap { UInt32($0.name.prefix(8), radix: 16) } ?? 0
        guard generation < UInt32.max else { throw LANError(status: 0, code: "storage") }
        let random = UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
        let bytes = SymmetricKey(size: .bits256).withUnsafeBytes { Data($0) }
        return GroupHubKey(name: String(format: "%08x", generation + 1) + "-" + random,
                           key: bytes.base64EncodedString())
    }

    var customMirror: Mirror { Mirror(self, unlabeledChildren: [String]()) }
}

struct DeviceList: Codable, Equatable {
    static let limit = 128

    var records: [String: DeviceMember] = [:]
    var clock = LibraryClock()
    var awaitingCloudAdmission: Set<String>?
    var accounts: [String: DeviceAccount]?
    var hub: GroupHubKey?

    var wire: [DeviceMember] { records.values.sorted { $0.id < $1.id } }
    var computers: [DeviceMember] { wire.filter { $0.kind == "computer" && $0.live } }
    var dialableComputers: [DeviceMember] {
        let own = (try? PhoneIdentity.load())?.id
        return computers.filter { awaitingCloudAdmission?.contains($0.id) != true && !setAside($0.id, own: own) }
    }
    var digest: String {
        let lines = wire.map { "\($0.id) \($0.newest)\n" }.joined()
        return hex(SHA256.hash(data: Data(lines.utf8)))
    }

    /// Removed devices do not count: a device that joined later never hears of their entries.
    var accountDigest: String {
        let entries = (accounts ?? [:]).filter { id, _ in records[id]?.live == true }
        let lines = entries.keys.sorted().compactMap { id in entries[id].map { "\(id) \($0.t)\n" } }.joined()
        return hex(SHA256.hash(data: Data(lines.utf8)))
    }

    var metadataRevision: String { "\(digest)/\(accountDigest)/\(hub?.name ?? "")" }

    var groupAccount: String? {
        (accounts ?? [:]).filter { id, account in
            records[id]?.live == true && account.v != nil && account.valid(for: id)
        }.min { ($0.value.t, $0.key) < ($1.value.t, $1.key) }?.value.v
    }

    func pairingConflicts(incomingMembers: [DeviceMember], incomingAccounts: [String: DeviceAccount]?, anchorID: String) -> Bool {
        guard let own = groupAccount, let incomingAccounts else { return false }
        let incoming = incomingAccounts.filter { id, account in
            account.v != nil && account.valid(for: id) &&
                (id == anchorID || incomingMembers.contains { $0.id == id && $0.live })
        }.min { ($0.value.t, $0.key) < ($1.value.t, $1.key) }?.value.v
        guard let incoming else { return false }
        return incoming != own
    }

    func setAside(_ id: String, own: String?) -> Bool {
        guard let group = groupAccount else { return false }
        return [id, own ?? id].contains { accounts?[$0]?.v.map { $0 != group } == true }
    }

    func cloudWith(_ id: String, own: String) -> Bool {
        guard let account = accounts?[own]?.v else { return false }
        return !setAside(id, own: own) && accounts?[id]?.v == account
    }

    mutating func setAccount(_ value: String?, own: String, now: Int64 = LibraryClock.wallTime()) {
        guard records[own]?.live == true, accounts?[own]?.v != value else { return }
        let entry = DeviceAccount(v: value, t: clock.stamp(writer: own, now: now))
        accounts = (accounts ?? [:]).merging([own: entry]) { _, new in new }
    }

    mutating func mergeMetadata(accounts incoming: [String: DeviceAccount]?, hub key: GroupHubKey?,
                                sender: String, own: String, now: Int64 = LibraryClock.wallTime()) {
        guard records[sender]?.live == true, records[own]?.live == true else { return }
        for (id, account) in incoming ?? [:] where id != own && records[id]?.live == true &&
            account.valid(for: id) && account.t > (accounts?[id]?.t ?? "") {
            if accounts == nil { accounts = [:] }
            accounts?[id] = account
            clock.observe(account.t, now: now)
        }
        if !setAside(sender, own: own), let key, key.name > (hub?.name ?? ""), key.bytes != nil { hub = key }
    }

    func authorizes(_ offered: DeviceMember) -> Bool {
        offered.valid && offered.admissions.contains { usableGrant(offered, grant: $0) }
    }

    private func usableGrant(_ offered: DeviceMember, grant: DeviceMember.Attestation) -> Bool {
        guard grant.by != offered.id,
              let signer = records[grant.by], signer.live else { return false }
        return offered.validGrant(grant, using: signer)
    }

    mutating func acceptPairing(_ incoming: [DeviceMember], selfRecord: DeviceMember, serverID: String,
                                phoneID: String, now: Int64 = LibraryClock.wallTime()) throws {
        var approved: [String: DeviceMember] = [:]
        for record in incoming where record.valid {
            if let existing = approved[record.id], existing.added.t >= record.added.t { continue }
            approved[record.id] = record
        }
        guard selfRecord.valid, selfRecord.id == phoneID, selfRecord.kind == "phone", selfRecord.live,
              let server = approved[serverID], server.live, server.kind == "computer",
              selfRecord.admissions.contains(where: { grant in
                  guard let signer = approved[grant.by], signer.live else { return false }
                  return selfRecord.validGrant(grant, using: signer)
              }),
              server.admissions.contains(where: { grant in
                  guard let signer = approved[grant.by], signer.live else { return false }
                  return server.validGrant(grant, using: signer)
              }),
              server.validProfile(in: approved),
              selfRecord.validProfile(in: approved) else {
            throw LANError(status: 0, code: "invalid_device_list")
        }

        seedComputers(from: approved, startingAt: serverID, now: now, replaceExisting: true)
        merge(Array(approved.values) + [selfRecord], sender: serverID, now: now)
        awaitingCloudAdmission?.remove(serverID)
        guard records[phoneID]?.live == true, records[serverID]?.live == true else {
            throw LANError(status: 401, code: "removed")
        }
    }

    // Seed a computer and the computer chain that issued its grant, after authenticating the introduction.
    mutating func seedComputers(from approved: [String: DeviceMember], startingAt serverID: String,
                                now: Int64, replaceExisting: Bool = false) {
        var seedIDs: [String] = [serverID]
        var seeded: Set<String> = []
        while let currentID = seedIDs.popLast() {
            guard seeded.insert(currentID).inserted, let candidate = approved[currentID],
                  candidate.kind == "computer", candidate.live else { continue }
            var trusted = candidate
            let validGrants = candidate.admissions.filter { grant in
                guard let signer = approved[grant.by] else { return false }
                return candidate.validGrant(grant, using: signer)
            }
            guard let newestGrant = validGrants.max(by: { ($0.t, $0.by) < ($1.t, $1.by) }) else { continue }
            for grant in validGrants where grant.by != currentID && approved[grant.by]?.live == true {
                seedIDs.append(grant.by)
            }
            if records[candidate.id] != nil {
                guard replaceExisting else { continue }
            } else if records.count >= Self.limit { continue }
            trusted.added = newestGrant
            trusted.grants = []
            for grant in validGrants where grant != newestGrant { trusted.keepGrant(grant) }
            if let removal = candidate.removed {
                let validRemoval = validMemberStamp(removal.t, by: removal.by)
                    && (approved[removal.by].map {
                        $0.activeAt(removal.t) && $0.verify(DeviceMember.removalInput(id: candidate.id, stamp: removal.t), sig: removal.sig)
                    } ?? false)
                if !validRemoval { trusted.removed = nil }
            }
            if !trusted.validProfile(in: approved) { trusted.blankProfile() }
            records[trusted.id] = trusted
            clock.observe(trusted.newest, now: now)
        }
    }

    mutating func merge(_ incoming: [DeviceMember], sender: String, now: Int64 = LibraryClock.wallTime(),
                        allowRejoin: Bool = false) {
        guard records[sender]?.live == true || (allowRejoin && incoming.contains(where: {
            $0.id == sender && canRejoin($0)
        })) else { return }
        let batch = incoming.filter(\.valid)
        // Authenticate additions and grants against accepted computers, growing trust one pass at a time.
        while true {
            var advanced = false
            for member in batch {
                let previous = records[member.id]
                if previous == nil && records.count >= Self.limit { continue }
                if let previous, previous.key != member.key || previous.kind != member.kind { continue }
                let newGrants = member.admissions.filter { grant in
                    let alreadyHeld = previous?.admissions.contains { $0.by == grant.by && $0.t >= grant.t } ?? false
                    return !alreadyHeld && usableGrant(member, grant: grant)
                }
                for grant in newGrants {
                    clock.observe(grant.t, now: now)
                    if var known = records[member.id] {
                        known.keepGrant(grant)
                        records[member.id] = known
                    } else {
                        var accepted = member
                        accepted.added = grant
                        accepted.grants = []
                        accepted.removed = nil
                        accepted.blankProfile()
                        records[accepted.id] = accepted
                    }
                    advanced = true
                }
            }
            if !advanced { break }
        }
        // Apply signed removals and signed profiles independently of whether an admission was newer.
        for member in batch {
            guard var current = records[member.id],
                  current.key == member.key, current.kind == member.kind else { continue }
            let validRemoval: DeviceMember.Attestation? = member.removed.flatMap { removal in
                guard (current.removed?.t ?? "") < removal.t,
                      validMemberStamp(removal.t, by: removal.by),
                      let signer = records[removal.by], signer.activeAt(removal.t),
                      signer.verify(DeviceMember.removalInput(id: member.id, stamp: removal.t), sig: removal.sig) else {
                    return nil
                }
                return removal
            }
            let validProfile: DeviceMember.Attestation? = member.profile.flatMap { profile in
                guard (current.profile?.t ?? "") < profile.t,
                      member.validProfile(in: records) else { return nil }
                return profile
            }
            if let removal = validRemoval {
                clock.observe(removal.t, now: now)
                current.removed = removal
            }
            if let profile = validProfile {
                clock.observe(profile.t, now: now)
                current.applyProfile(from: member)
            }
            records[member.id] = current
        }
    }

    func canRejoin(_ writer: DeviceMember) -> Bool {
        guard let known = records[writer.id], !known.live, let removed = known.removed else { return false }
        return writer.admissions.contains { $0.t > removed.t && usableGrant(writer, grant: $0) }
    }

    mutating func remove(_ id: String, identity: PhoneIdentity, now: Int64 = LibraryClock.wallTime()) throws {
        guard records[identity.id]?.live == true, var member = records[id], member.live else { return }
        clock.observe(member.newest, now: now)
        let stamp = LibraryClock.advancing(clock.stamp(writer: identity.id, now: now),
                                           beyond: member.newest, writer: identity.id)
        let sig = try identity.sign(DeviceMember.removalInput(id: id, stamp: stamp))
        member.removed = DeviceMember.Attestation(by: identity.id, t: stamp, sig: sig)
        records[id] = member
    }

    mutating func rename(_ name: String, identity: PhoneIdentity, now: Int64 = LibraryClock.wallTime()) throws {
        guard let clean = cleanDeviceName(name), var member = records[identity.id],
              member.live, clean != member.name.v else { return }
        clock.observe(member.newest, now: now)
        let stamp = LibraryClock.advancing(clock.stamp(writer: identity.id, now: now),
                                           beyond: member.newest, writer: identity.id)
        member.name = Field(v: clean, t: stamp)
        let sig = try identity.sign(member.profileInput(stamp: stamp))
        member.profile = DeviceMember.Attestation(by: identity.id, t: stamp, sig: sig)
        records[identity.id] = member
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
        let previous = try load()
        var list = previous
        try update(&list)
        guard list != previous else { return list }
        try JSONEncoder().encode(list).write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        return list
    }

    func clear() throws { try change { $0 = DeviceList() } }
}

struct SessionReply: Decodable, CustomReflectable {
    let token: String
    let expires_in: Int
    let members: String
    var accounts: String? = nil
    var hub: String? = nil

    var customMirror: Mirror { Mirror(self, unlabeledChildren: [String]()) }
}

actor ComputerSession {
    private struct Challenge: Decodable { var nonce: String }
    private struct LoginRequest: Encodable {
        var id, nonce, sig: String
        var member: DeviceMember
    }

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
        guard let own = list.records[identity.id], own.live, list.records[lan.pairing.fingerprint]?.live == true,
              list.awaitingCloudAdmission?.contains(lan.pairing.fingerprint) != true else {
            throw LANError(status: 401, code: "inactive_device")
        }
        let nonce = try JSONDecoder().decode(Challenge.self, from: await lan.data("mesh/challenge",
            method: "POST", json: ["id": identity.id], authenticated: false)).nonce
        guard Data(base64Encoded: nonce)?.count == 32 else { throw LANError(status: 401, code: "bad_challenge") }
        let signature = try identity.sign("slipstream-session/1\n\(lan.pairing.fingerprint)\n\(identity.id)\n\(nonce)")
        let body = try JSONEncoder().encode(LoginRequest(id: identity.id, nonce: nonce, sig: signature, member: own))
        return try JSONDecoder().decode(SessionReply.self, from: await lan.payload("mesh/session", method: "POST",
            body: body, authenticated: false))
    }
}
