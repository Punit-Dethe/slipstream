import CryptoKit
import Foundation
import Security
import XCTest
@testable import Slipstream

// MARK: - Minimal X.509 v3 DER Certificate Builder for Multi-Algorithm Verification Tests

private enum TestCert {
    enum Algorithm {
        case p256(P256.Signing.PrivateKey)
        case p384(P384.Signing.PrivateKey)
        case rsa(SecKey)
        case ed25519(Curve25519.Signing.PrivateKey)
    }

    struct ComputerIdentity {
        let algorithm: Algorithm
        let certDER: Data
        var id: String { hex(SHA256.hash(data: certDER)) }
        var keyBase64: String { certDER.base64EncodedString() }

        func sign(_ message: Data) throws -> String {
            let sig: Data
            switch algorithm {
            case .p256(let key):
                sig = try key.signature(for: message).derRepresentation
            case .p384(let key):
                sig = try key.signature(for: message).derRepresentation
            case .rsa(let key):
                var error: Unmanaged<CFError>?
                guard let raw = SecKeyCreateSignature(key, .rsaSignatureMessagePKCS1v15SHA256,
                                                      message as CFData, &error) as Data? else {
                    throw error?.takeRetainedValue() ?? NSError(domain: "TestCert", code: 1)
                }
                sig = raw
            case .ed25519(let key):
                sig = try key.signature(for: message)
            }
            return sig.base64EncodedString()
        }

        func sign(_ message: String) throws -> String { try sign(Data(message.utf8)) }
    }

    static func makeP256() throws -> ComputerIdentity {
        let key = P256.Signing.PrivateKey()
        let sigAlg = seq([oid([0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02])])
        let cert = try wrapCert(spki: key.publicKey.derRepresentation, sigAlg: sigAlg) { tbs in
            try key.signature(for: tbs).derRepresentation
        }
        return ComputerIdentity(algorithm: .p256(key), certDER: cert)
    }

    static func makeP384() throws -> ComputerIdentity {
        let key = P384.Signing.PrivateKey()
        let sigAlg = seq([oid([0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03])])
        let cert = try wrapCert(spki: key.publicKey.derRepresentation, sigAlg: sigAlg) { tbs in
            try key.signature(for: tbs).derRepresentation
        }
        return ComputerIdentity(algorithm: .p384(key), certDER: cert)
    }

    static func makeRSA2048() throws -> ComputerIdentity {
        let attrs: [String: Any] = [
            kSecAttrKeyType as String: kSecAttrKeyTypeRSA,
            kSecAttrKeySizeInBits as String: 2048
        ]
        var error: Unmanaged<CFError>?
        guard let priv = SecKeyCreateRandomKey(attrs as CFDictionary, &error),
              let pub = SecKeyCopyPublicKey(priv),
              let pkcs1 = SecKeyCopyExternalRepresentation(pub, &error) as Data? else {
            throw error?.takeRetainedValue() ?? NSError(domain: "TestCert", code: 2)
        }
        let spki = seq([
            seq([oid([0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01]), Data([0x05, 0x00])]),
            bitString(pkcs1)
        ])
        let sigAlg = seq([oid([0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b]), Data([0x05, 0x00])])
        let cert = try wrapCert(spki: spki, sigAlg: sigAlg) { tbs in
            var signErr: Unmanaged<CFError>?
            guard let sig = SecKeyCreateSignature(priv, .rsaSignatureMessagePKCS1v15SHA256,
                                                  tbs as CFData, &signErr) as Data? else {
                throw signErr?.takeRetainedValue() ?? NSError(domain: "TestCert", code: 3)
            }
            return sig
        }
        return ComputerIdentity(algorithm: .rsa(priv), certDER: cert)
    }

    static func makeEd25519() throws -> ComputerIdentity {
        let key = Curve25519.Signing.PrivateKey()
        let spki = seq([
            seq([oid([0x2b, 0x65, 0x70])]),
            bitString(key.publicKey.rawRepresentation)
        ])
        let sigAlg = seq([oid([0x2b, 0x65, 0x70])])
        let cert = try wrapCert(spki: spki, sigAlg: sigAlg) { tbs in
            try key.signature(for: tbs)
        }
        return ComputerIdentity(algorithm: .ed25519(key), certDER: cert)
    }

    private static func wrapCert(spki: Data, sigAlg: Data, sign: (Data) throws -> Data) throws -> Data {
        let version = tlv(0xa0, tlv(0x02, Data([0x02])))
        let serial = tlv(0x02, Data([0x01]))
        let name = seq([tlv(0x31, seq([oid([0x55, 0x04, 0x03]), tlv(0x0c, Data("slipstream-test".utf8))]))])
        let validity = seq([tlv(0x17, Data("250101000000Z".utf8)), tlv(0x17, Data("450101000000Z".utf8))])
        let tbs = seq([version, serial, sigAlg, name, validity, name, spki])
        let sig = try sign(tbs)
        return seq([tbs, sigAlg, bitString(sig)])
    }

    private static func tlv(_ tag: UInt8, _ content: Data) -> Data {
        var out = Data([tag])
        let n = content.count
        if n < 0x80 {
            out.append(UInt8(n))
        } else {
            var lenBytes: [UInt8] = []
            var rem = n
            while rem > 0 {
                lenBytes.insert(UInt8(rem & 0xff), at: 0)
                rem >>= 8
            }
            out.append(0x80 | UInt8(lenBytes.count))
            out.append(contentsOf: lenBytes)
        }
        out.append(content)
        return out
    }

    private static func seq(_ parts: [Data]) -> Data {
        tlv(0x30, parts.reduce(into: Data()) { $0.append($1) })
    }

    private static func oid(_ bytes: [UInt8]) -> Data { tlv(0x06, Data(bytes)) }

    private static func bitString(_ bytes: Data) -> Data {
        var body = Data([0x00])
        body.append(bytes)
        return tlv(0x03, body)
    }
}

final class DeviceGroupTests: XCTestCase {
    // MARK: - Bundled Fixtures (docs/fixtures/collection_merge.json & device_group.json)

    func testSharedLibraryMergeFixtures() throws {
        struct Fixture: Decodable {
            struct Case: Decodable {
                struct Expected: Decodable {
                    let clock: LibraryClock
                    let collections: [LibraryCollection]
                    let items: [Slipstream.LibraryItem]
                    let collection_count, visible_item_count, history_item_count: Int
                }
                let name: String
                let starting: LibraryPage
                let pages: [LibraryPage]
                let expected: Expected
            }
            let cases: [Case]
        }
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "collection_merge", withExtension: "json"))
        let fixture = try JSONDecoder().decode(Fixture.self, from: Data(contentsOf: url))
        XCTAssertFalse(fixture.cases.isEmpty)
        for scenario in fixture.cases {
            var state = LibraryState(replica: "01234567890123456789012345678901")
            for page in [scenario.starting] + scenario.pages {
                state.apply(page, now: 1_713_691_951_104)
            }
            let expected = scenario.expected
            XCTAssertEqual(state.clock, expected.clock, scenario.name)
            XCTAssertEqual(state.collections.values.sorted { $0.uid < $1.uid }, expected.collections, scenario.name)
            XCTAssertEqual(state.items.values.map(\.wire).sorted { $0.uid < $1.uid }, expected.items, scenario.name)
            let shelf = state.shelf()
            XCTAssertEqual(shelf.categories.count, expected.collection_count, scenario.name)
            XCTAssertEqual(shelf.items.values.filter { !$0.effectiveCategories.isEmpty }.count, expected.visible_item_count, scenario.name)
            XCTAssertEqual(shelf.items.values.filter { $0.effectiveCategories.isEmpty }.count, expected.history_item_count, scenario.name)
        }
    }

    func testSharedGroupAccountAndKeyExchange() throws {
        struct Exchange: Decodable {
            let members: [DeviceMember]
            let accounts: [String: DeviceAccount]?
            let hub: GroupHubKey?
        }
        struct Example: Decodable {
            let permission, account, accounts_digest: String
            let exchange, old_exchange: Exchange
        }
        struct Fixture: Decodable { let group_exchange: Example }
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "device_group", withExtension: "json"))
        let example = try JSONDecoder().decode(Fixture.self, from: Data(contentsOf: url)).group_exchange
        let account = DeviceAccount.digest(example.permission)
        XCTAssertTrue(account == example.account)
        var list = DeviceList(records: Dictionary(uniqueKeysWithValues: example.exchange.members.map { ($0.id, $0) }))
        list.accounts = example.exchange.accounts
        list.hub = example.exchange.hub
        XCTAssertTrue(list.groupAccount == account)
        XCTAssertTrue(list.accountDigest == example.accounts_digest)
        list.accounts?[String(repeating: "0", count: 64)] = example.exchange.accounts?.values.first
        XCTAssertTrue(list.accountDigest == example.accounts_digest)
        let revisionBefore = list.metadataRevision
        list.hub = GroupHubKey.next(after: list.hub)
        XCTAssertNotEqual(list.metadataRevision, revisionBefore)
        list.hub = example.exchange.hub
        XCTAssertEqual(list.hub?.bytes?.count, 32)
        for id in list.records.keys { list.setAccount(nil, own: id) }
        XCTAssertNil(list.groupAccount)
        XCTAssertNil(example.old_exchange.accounts)
        XCTAssertNil(example.old_exchange.hub)
        XCTAssertFalse(String(reflecting: list.accounts).contains(account))
    }

    func testDeviceGroupFixtures() throws {
        struct Fixture: Decodable {
            struct Case: Decodable {
                let name: String
                let record: DeviceMember
                let accepted: Bool
            }
            struct DigestCase: Decodable {
                let members: [DeviceMember]
                let sha256: String
            }
            struct SessionCase: Decodable {
                let server_id, client_id, nonce, input, sig, key: String
            }
            let v: Int
            let trusted: [DeviceMember]
            let cases: [Case]
            let digest: DigestCase
            let session: SessionCase
        }
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "device_group", withExtension: "json"))
        let fixture = try JSONDecoder().decode(Fixture.self, from: Data(contentsOf: url))
        XCTAssertEqual(fixture.v, 1)
        XCTAssertFalse(fixture.cases.isEmpty)

        var trusted = DeviceList()
        for member in fixture.trusted {
            trusted.records[member.id] = member
        }
        for member in fixture.trusted {
            XCTAssertTrue(member.valid, "trusted member \(member.id) should be valid")
            XCTAssertTrue(member.validProfile(in: trusted.records), "trusted member \(member.id) profile should verify")
        }
        for scenario in fixture.cases {
            XCTAssertEqual(trusted.authorizes(scenario.record), scenario.accepted, scenario.name)
        }

        var digestList = DeviceList()
        for member in fixture.digest.members {
            digestList.records[member.id] = member
        }
        XCTAssertEqual(digestList.digest, fixture.digest.sha256)

        let sessionInput = "slipstream-session/1\n\(fixture.session.server_id)\n\(fixture.session.client_id)\n\(fixture.session.nonce)"
        XCTAssertEqual(sessionInput, fixture.session.input)
        let phoneKey = try XCTUnwrap(Data(base64Encoded: fixture.session.key))
        let sigBytes = try XCTUnwrap(Data(base64Encoded: fixture.session.sig))
        XCTAssertTrue(DeviceMember.verifySignature(kind: "phone", keyBytes: phoneKey,
                                                   message: Data(sessionInput.utf8), sigBytes: sigBytes))
        XCTAssertFalse(DeviceMember.verifySignature(kind: "phone", keyBytes: phoneKey,
                                                    message: Data("changed session".utf8), sigBytes: sigBytes))
    }

    // MARK: - DeviceGroup Contract: Multi-Algorithm Certs, Signed Removal, Signed Profile, Grants, 19334ad Compat

    func testMultiAlgorithmComputerCertificatesVerify() throws {
        let computers: [(String, TestCert.ComputerIdentity)] = [
            ("P-256", try TestCert.makeP256()),
            ("P-384", try TestCert.makeP384()),
            ("RSA-2048", try TestCert.makeRSA2048()),
            ("Ed25519", try TestCert.makeEd25519())
        ]
        let phone = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let now = LibraryClock.wallTime()

        for (label, computer) in computers {
            let addStamp = LibraryClock.at(now, 0, computer.id)
            let profStamp = LibraryClock.at(now, 1, computer.id)
            let compRecord = try makeComputerMember(computer, os: "macos", name: "Mac \(label)",
                                                    addrs: ["192.168.1.10"], port: 47615,
                                                    signer: computer, addStamp: addStamp, profileStamp: profStamp)
            let phoneRecord = try makePhoneMember(phone, os: "ios", name: "iPhone",
                                                  signer: computer, addStamp: LibraryClock.at(now, 2, computer.id),
                                                  profileStamp: LibraryClock.at(now, 3, computer.id))
            XCTAssertTrue(compRecord.valid, label)
            XCTAssertTrue(compRecord.verifies(using: compRecord), label)
            XCTAssertTrue(phoneRecord.verifies(using: compRecord), label)
            XCTAssertTrue(compRecord.validProfile(in: [compRecord.id: compRecord]), label)
            XCTAssertTrue(phoneRecord.validProfile(in: [compRecord.id: compRecord]), label)

            var list = DeviceList()
            try list.acceptPairing([compRecord, phoneRecord], selfRecord: phoneRecord,
                                   serverID: compRecord.id, phoneID: phone.id, now: now)
            XCTAssertEqual(list.records[compRecord.id]?.live, true, label)
            XCTAssertEqual(list.records[phone.id]?.live, true, label)
        }
    }

    func testSignedRemovalProfileRenameGrantsAndLegacyDevicesJSON() throws {
        let compA = try TestCert.makeP256()
        let compB = try TestCert.makeEd25519()
        let phone = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let otherPhone = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let now = LibraryClock.wallTime()

        let recA = try makeComputerMember(compA, os: "windows", name: "PC A", addrs: ["192.168.1.10"], port: 47615,
                                          signer: compA, addStamp: LibraryClock.at(now, 0, compA.id),
                                          profileStamp: LibraryClock.at(now, 1, compA.id))
        let recB = try makeComputerMember(compB, os: "linux", name: "PC B", addrs: ["192.168.1.11"], port: 47615,
                                          signer: compA, addStamp: LibraryClock.at(now, 2, compA.id),
                                          profileStamp: LibraryClock.at(now, 3, compA.id))
        let recPhone = try makePhoneMember(phone, os: "ios", name: "My iPhone",
                                           signer: compA, addStamp: LibraryClock.at(now, 4, compA.id),
                                           profileStamp: LibraryClock.at(now, 5, compA.id))

        var list = DeviceList()
        try list.acceptPairing([recA, recB, recPhone], selfRecord: recPhone,
                               serverID: compA.id, phoneID: phone.id, now: now)

        // Grants: otherPhone admitted first by A, then re-signed newer by B; both grants preserved across merges and JSON round-trip.
        let grantAStamp = LibraryClock.at(now + 10, 0, compA.id)
        let grantBStamp = LibraryClock.at(now + 20, 0, compB.id)
        let grantA = DeviceMember.Attestation(by: compA.id, t: grantAStamp,
                                              sig: try compA.sign(DeviceMember.additionInput(id: otherPhone.id, kind: "phone", stamp: grantAStamp)))
        var recOther = try makePhoneMember(otherPhone, os: "android", name: "Pixel \"Pro\"/1\\2",
                                           signer: compB, addStamp: grantBStamp,
                                           profileStamp: LibraryClock.at(now + 20, 1, compB.id),
                                           push: PushRegistration(fcm_token: String(repeating: "a", count: 32),
                                                                  ticket: String(repeating: "b", count: 43),
                                                                  updated_at: 1_700_000_000))
        recOther.grants = [grantA]

        // JSON round-trip must preserve profile, push, and grants without losing any field.
        let roundTripped = try JSONDecoder().decode(DeviceMember.self, from: JSONEncoder().encode(recOther))
        XCTAssertEqual(roundTripped, recOther)

        list.merge([roundTripped], sender: compA.id, now: now + 30)
        XCTAssertEqual(list.records[otherPhone.id]?.added, recOther.added)
        XCTAssertEqual(list.records[otherPhone.id]?.grants, [grantA])
        XCTAssertEqual(list.records[otherPhone.id]?.push, recOther.push)
        XCTAssertEqual(list.records[otherPhone.id]?.name.v, "Pixel \"Pro\"/1\\2")

        // A receiver that only accepts A (does not know B) can still admit otherPhone via its older grant from A.
        var onlyA = DeviceList(records: [compA.id: recA])
        onlyA.merge([roundTripped], sender: compA.id, now: now + 30)
        XCTAssertEqual(onlyA.records[otherPhone.id]?.live, true)
        XCTAssertEqual(onlyA.records[otherPhone.id]?.added, grantA)

        // Renaming signs a new profile (including quotes, slash, backslash, Unicode) whose stamp equals name.t.
        let specialName = "Punit's \"iPhone\" / Work \\ café"
        try list.rename(specialName, identity: phone, now: now + 40)
        let renamedOwn = try XCTUnwrap(list.records[phone.id])
        XCTAssertEqual(renamedOwn.name.v, specialName)
        XCTAssertEqual(renamedOwn.name.t, renamedOwn.profile?.t)
        XCTAssertEqual(renamedOwn.profile?.by, phone.id)
        XCTAssertTrue(renamedOwn.validProfile(in: list.records))

        // Unsigned or forged removal is rejected; properly signed removal is accepted and propagates with matching digest.
        var forged = try XCTUnwrap(list.records[otherPhone.id])
        forged.removed = DeviceMember.Attestation(by: phone.id, t: LibraryClock.at(now + 50, 0, phone.id), sig: "AAAA")
        list.merge([forged], sender: compA.id, now: now + 50)
        XCTAssertEqual(list.records[otherPhone.id]?.live, true)

        try list.remove(otherPhone.id, identity: phone, now: now + 60)
        XCTAssertEqual(list.records[otherPhone.id]?.live, false)
        XCTAssertFalse(try XCTUnwrap(list.records[otherPhone.id]?.removed?.sig).isEmpty)

        var receiver = DeviceList(records: [compA.id: recA])
        receiver.merge(list.wire, sender: compA.id, now: now + 70)
        XCTAssertEqual(receiver.digest, list.digest)
        XCTAssertEqual(receiver.records[phone.id]?.name.v, specialName)
        XCTAssertEqual(receiver.records[otherPhone.id]?.live, false)

        // Stored devices.json from 19334ad (no profile, no grants, Removal without sig) must still decode cleanly.
        let legacyJSON = """
        {
          "records": {
            "\(recPhone.id)": {
              "id": "\(recPhone.id)",
              "kind": "phone",
              "os": "ios",
              "key": "\(recPhone.key)",
              "name": {"v": "Old iPhone", "t": "\(recPhone.name.t)"},
              "addrs": [],
              "port": 0,
              "push": null,
              "added": {"by": "\(recPhone.added.by)", "t": "\(recPhone.added.t)", "sig": "\(recPhone.added.sig)"},
              "removed": {"by": "\(compA.id)", "t": "\(LibraryClock.at(now + 100, 0, compA.id))"}
            }
          },
          "clock": {"millis": \(now), "counter": 5}
        }
        """
        let decodedLegacy = try JSONDecoder().decode(DeviceList.self, from: Data(legacyJSON.utf8))
        let legacyMember = try XCTUnwrap(decodedLegacy.records[recPhone.id])
        XCTAssertNil(legacyMember.profile)
        XCTAssertTrue(legacyMember.grants.isEmpty)
        XCTAssertEqual(legacyMember.removed?.sig, "")
        XCTAssertFalse(legacyMember.live)
    }

    func testAnApprovalTakenOverKeepsItsStampAndNeverUndoesARemoval() throws {
        let a = try TestCert.makeP256(), b = try TestCert.makeP256()
        let other = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let now = LibraryClock.wallTime()
        func computer(_ it: TestCert.ComputerIdentity, _ at: Int64) throws -> DeviceMember {
            try makeComputerMember(it, os: "windows", name: "PC", addrs: ["192.168.1.10"], port: 47615, signer: a,
                                   addStamp: LibraryClock.at(at, 0, a.id), profileStamp: LibraryClock.at(at, 1, a.id))
        }
        func removal(of id: String, by signer: TestCert.ComputerIdentity, _ at: Int64) throws -> DeviceMember.Attestation {
            let stamp = LibraryClock.at(at, 0, signer.id)
            return .init(by: signer.id, t: stamp, sig: try signer.sign(DeviceMember.removalInput(id: id, stamp: stamp)))
        }
        let recA = try computer(a, now), recB = try computer(b, now + 1)
        let first = try makePhoneMember(other, os: "android", name: "Pixel", signer: a,
                                        addStamp: LibraryClock.at(now + 3, 0, a.id), profileStamp: LibraryClock.at(now + 3, 1, a.id))
        var takenOver = first
        takenOver.added = .init(by: b.id, t: first.added.t,
                                sig: try b.sign(DeviceMember.additionInput(id: other.id, kind: "phone", stamp: first.added.t)))
        takenOver.grants = [first.added]
        let start = [a.id: recA, b.id: recB]
        // Known before: both approvals are kept, in the same order on every device.
        for order in [[first, takenOver], [takenOver, first]] {
            var list = DeviceList(records: start)
            for record in order { list.merge([record], sender: b.id, now: now + 4) }
            XCTAssertEqual(list.records[other.id]?.admissions.map(\.by), [a.id, b.id].sorted(by: >))
        }
        // First heard of after the computer that had approved it was removed.
        var removedA = recA
        removedA.removed = try removal(of: a.id, by: b, now + 5)
        var later = DeviceList(records: start)
        later.merge([removedA], sender: b.id, now: now + 6)
        later.merge([takenOver], sender: b.id, now: now + 6)
        XCTAssertEqual(later.records[other.id]?.live, true)
        // Taking over an approval does not bring a removed phone back.
        var gone = first
        gone.removed = try removal(of: other.id, by: a, now + 4)
        var list = DeviceList(records: start)
        list.merge([gone], sender: b.id, now: now + 5)
        list.merge([takenOver], sender: b.id, now: now + 6)
        XCTAssertEqual(list.records[other.id]?.live, false)
    }

    func testEverythingStampedTooFarAheadIsAbsent() throws {
        struct Fixture: Decodable {
            struct Case: Decodable {
                let name, device_name: String
                let record: DeviceMember
                let admitted, live: Bool
            }
            struct Account: Decodable { let id: String; let account: DeviceAccount; let counts: Bool }
            struct Key: Decodable { let name: String; let counts: Bool }
            struct Removal: Decodable { let record: DeviceMember; let after: String }
            struct Digest: Decodable { let members: [DeviceMember]; let sha256: String }
            let now, latest: Int64
            let trusted: [DeviceMember]
            let members: [Case]
            let accounts: [Account]
            let keys: [Key]
            let removal: Removal
            let digest: Digest
        }
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "time_limit", withExtension: "json"))
        let fixture = try JSONDecoder().decode(Fixture.self, from: Data(contentsOf: url))
        let now = fixture.now
        let phone = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let trusted = Dictionary(uniqueKeysWithValues: fixture.trusted.map { ($0.id, $0) })
        XCTAssertEqual(LibraryClock().latest(now: now), fixture.latest)
        for scenario in fixture.members {
            var received = DeviceList(records: trusted)
            received.merge([scenario.record], sender: fixture.trusted[0].id, now: now)
            var stored = DeviceList(records: trusted)
            stored.records[scenario.record.id] = scenario.record
            try stored.settle(identity: phone, now: now)
            for list in [received, stored] {
                let kept = list.records[scenario.record.id]
                XCTAssertEqual(kept != nil, scenario.admitted, scenario.name)
                guard let kept else { continue }
                XCTAssertEqual(kept.live, scenario.live, scenario.name)
                XCTAssertEqual(kept.name.v, scenario.device_name, scenario.name)
            }
        }
        for scenario in fixture.accounts {
            var list = DeviceList(records: trusted)
            list.accounts = [scenario.id: scenario.account]
            try list.settle(identity: phone, now: now)
            XCTAssertEqual(list.accounts?.count, scenario.counts ? 1 : 0)
        }
        for scenario in fixture.keys {
            XCTAssertEqual(GroupHubKey.counts(scenario.name, latest: fixture.latest), scenario.counts, scenario.name)
            XCTAssertEqual(HubKey.counts(HubKey.prefix + scenario.name + ".json", latest: fixture.latest), scenario.counts)
        }
        let stamp = LibraryClock.at(now, 0, phone.id)
        var list = DeviceList(records: trusted)
        list.records[fixture.removal.record.id] = fixture.removal.record
        list.records[phone.id] = DeviceMember(id: phone.id, kind: "phone", os: "ios", key: phone.publicKey.base64EncodedString(),
            name: Field(v: "iPhone", t: stamp), addrs: [], port: 0, added: .init(by: phone.id, t: stamp, sig: "AAAA"))
        try list.remove(fixture.removal.record.id, identity: phone, now: now)
        XCTAssertEqual(list.records[fixture.removal.record.id]?.removed.map { String($0.t.prefix(17)) }, fixture.removal.after)
        let removed = Dictionary(uniqueKeysWithValues: fixture.digest.members.map { ($0.id, $0) })
        XCTAssertEqual(DeviceList(records: removed).digest, fixture.digest.sha256)
    }

    /// A computer, this phone and another phone, each admitted by the computer.
    private func makeGroup(now: Int64) throws -> (computer: TestCert.ComputerIdentity, phone: PhoneIdentity, other: PhoneIdentity,
                                                  list: DeviceList) {
        let computer = try TestCert.makeP256()
        let phone = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let other = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let stamp = { LibraryClock.at(now, $0, computer.id) }
        let records = [
            try makeComputerMember(computer, os: "macos", name: "Mac", addrs: [], port: 1, signer: computer,
                                   addStamp: stamp(0), profileStamp: stamp(1)),
            try makePhoneMember(phone, os: "ios", name: "iPhone", signer: computer, addStamp: stamp(2), profileStamp: stamp(3)),
            try makePhoneMember(other, os: "android", name: "Pixel", signer: computer, addStamp: stamp(4), profileStamp: stamp(5))
        ]
        let list = DeviceList(records: Dictionary(uniqueKeysWithValues: records.map { ($0.id, $0) }),
                              clock: LibraryClock(millis: now, counter: 5))
        return (computer, phone, other, list)
    }

    func testWhatThisPhoneSaidWithAWrongClockIsSaidAgain() throws {
        let now: Int64 = 1_900_000_000_000
        let day = LibraryClock.maximumAhead
        let (computer, phone, other, start) = try makeGroup(now: now)
        let account = String(repeating: "a", count: 64)
        var wrong = start
        wrong.clock = LibraryClock(millis: now + 3 * day)
        wrong.setAccount(account, own: phone.id, now: now + 3 * day)
        try wrong.rename("Mine", identity: phone, now: now + 3 * day)
        try wrong.remove(other.id, identity: phone, now: now + 3 * day)
        // The time falls back without the hub: nothing is lost here, and the others do not take it.
        XCTAssertFalse(wrong.ahead(now: now - 400 * day))
        var elsewhere = start
        elsewhere.merge(wrong.wire, sender: phone.id, now: now + 10)
        elsewhere.mergeMetadata(accounts: wrong.accounts, hub: nil, sender: phone.id, own: computer.id, now: now + 10)
        XCTAssertEqual(elsewhere, start)

        wrong.correctClock(now: now + 10, tolerance: 2_000)
        XCTAssertTrue(wrong.ahead(now: now + 10))
        try wrong.settle(identity: phone, now: now + 10)
        XCTAssertFalse(wrong.ahead(now: now + 10))
        XCTAssertEqual(wrong.records[phone.id]?.name.v, "Mine")
        XCTAssertEqual(wrong.records[other.id]?.live, false)
        XCTAssertEqual(wrong.accounts?[phone.id]?.v, account)
        elsewhere.merge(wrong.wire, sender: phone.id, now: now + 20)
        elsewhere.mergeMetadata(accounts: wrong.accounts, hub: nil, sender: phone.id, own: computer.id, now: now + 20)
        XCTAssertEqual(elsewhere.records[other.id]?.live, false)
        XCTAssertEqual(elsewhere.digest, wrong.digest)
        XCTAssertEqual(elsewhere.accountDigest, wrong.accountDigest)
    }

    func testAfterARemovalTheKeyIsReplaced() throws {
        let now: Int64 = 1_900_000_000_000
        let (computer, phone, other, start) = try makeGroup(now: now)
        var list = start
        try list.renewKey(now: now)
        let key = try XCTUnwrap(list.hub)
        XCTAssertFalse(list.awaitsKey)
        let stamp = LibraryClock.at(now + 5, 0, computer.id)
        var gone = try XCTUnwrap(list.records[other.id])
        gone.removed = .init(by: computer.id, t: stamp, sig: try computer.sign(DeviceMember.removalInput(id: other.id, stamp: stamp)))
        var told = list
        told.merge([gone], sender: computer.id, now: now + 6)
        var heard = try JSONDecoder().decode(DeviceList.self, from: JSONEncoder().encode(told))
        XCTAssertEqual(heard, told)
        XCTAssertTrue(heard.awaitsKey)
        XCTAssertEqual(heard.keyDue(now: now + 6), 3_600_000)
        XCTAssertEqual(heard.keyDue(now: now + 3_600_006), 0)
        heard.mergeMetadata(accounts: nil, hub: key, sender: computer.id, own: phone.id, now: now + 7)
        XCTAssertTrue(heard.awaitsKey)
        let next = GroupHubKey.next(after: key)
        heard.mergeMetadata(accounts: nil, hub: next, sender: computer.id, own: phone.id, now: now + 8)
        XCTAssertEqual(heard.hub, next)
        XCTAssertFalse(heard.awaitsKey)
        XCTAssertNil(heard.keyDue(now: now + 8))
        // Whoever removes a device makes the key at once.
        var removed = list
        try removed.remove(other.id, identity: phone, now: now + 5)
        XCTAssertEqual(removed.keyDue(now: now + 5), 0)
        try removed.renewKey(now: now + 5)
        XCTAssertFalse(removed.awaitsKey)

        func numbered(_ number: Int64) -> GroupHubKey {
            GroupHubKey(name: String(format: "%08llx", number) + "-" + String(repeating: "0", count: 32), key: key.key)
        }
        let limit = (now + LibraryClock.maximumAhead) / 1_000
        for number in [limit + 1, 0xffff_ffff] {
            var other = list
            other.mergeMetadata(accounts: nil, hub: numbered(number), sender: computer.id, own: phone.id, now: now)
            XCTAssertEqual(other, list)
            other.hub = numbered(number)
            try other.settle(identity: phone, now: now)
            XCTAssertNil(other.hub)
        }
        // Also after a jump up to the limit there is a next key, a second later.
        list.mergeMetadata(accounts: nil, hub: numbered(limit), sender: computer.id, own: phone.id, now: now)
        XCTAssertEqual(list.hub, numbered(limit))
        try list.remove(other.id, identity: phone, now: now)
        XCTAssertThrowsError(try list.renewKey(now: now)) { XCTAssertEqual(($0 as? LANError)?.code, "key_kept") }
        try list.renewKey(now: now + 1_000)
        XCTAssertFalse(list.awaitsKey)
    }

    func testNullableFieldEncodesExplicitNull() throws {
        let field = Field<String?>(v: nil, t: "018f00000000-0001-0000000000000001")
        let json = String(data: try JSONEncoder().encode(field), encoding: .utf8) ?? ""
        XCTAssertTrue(json.contains("\"v\":null"), "Expected explicit null for Field<String?>, got \(json)")
    }

    // MARK: - Randomized Ideal-Timeline & Convergence Tests

    func testOfflineDevicesEndUpAsIfAllHadBeenOnlineOnOneTimeline() throws {
        struct Dice {
            var state: UInt64
            mutating func roll(_ sides: Int) -> Int {
                state ^= state << 13
                state ^= state >> 7
                state ^= state << 17
                return Int((state >> 16) % UInt64(sides))
            }
            mutating func pick<T>(_ all: [T]) -> T? {
                all.isEmpty ? nil : all[roll(all.count)]
            }
        }
        struct IdealItem: Equatable {
            var text: String
            var title: String?
            var favorite = false
            var deleted = false
            var within: [String: Bool] = [:]
        }
        struct ShownItem: Equatable {
            var text: String
            var title: String?
            var favorite: Bool
            var within: Set<String>
        }
        struct Shown: Equatable {
            var collections: [String: String]
            var items: [String: ShownItem]
        }
        struct Timeline {
            var collections: [String: (name: String, deleted: Bool)] = [:]
            var items: [String: IdealItem] = [:]

            func shown() -> Shown {
                var live: [String: String] = [:]
                for (uid, entry) in collections where !entry.deleted { live[uid] = entry.name }
                var visible: [String: ShownItem] = [:]
                for (uid, item) in items where !item.deleted {
                    let cats = Set(item.within.compactMap { cat, present in present && live[cat] != nil ? cat : nil })
                    if !cats.isEmpty {
                        visible[uid] = ShownItem(text: item.text, title: item.title, favorite: item.favorite, within: cats)
                    }
                }
                return Shown(collections: live, items: visible)
            }
        }

        func shown(_ store: LibraryStore) throws -> Shown {
            let shelf = try store.shelf()
            var live: [String: String] = [:]
            var idToUID: [String: String] = [:]
            for cat in shelf.categories.values {
                let uid = cat.syncUID ?? cat.id
                live[uid] = cat.name
                idToUID[cat.id] = uid
            }
            var visible: [String: ShownItem] = [:]
            for clip in shelf.items.values {
                let cats = Set(clip.effectiveCategories.compactMap { idToUID[$0] })
                if !cats.isEmpty {
                    let uid = clip.syncUID ?? clip.id
                    visible[uid] = ShownItem(text: clip.text ?? "", title: clip.custom_title, favorite: clip.favorite, within: cats)
                }
            }
            return Shown(collections: live, items: visible)
        }

        func transfer(from source: LibraryStore, to target: LibraryStore, sourceName: String, limit: Int) throws {
            let cursorKey = "cursor-\(sourceName)"
            let previousPull = try target.progress(cursorKey).pull
            let after = previousPull.flatMap(Int64.init) ?? 0
            let (tip, collections, items) = try source.everything(after: after)
            var cIdx = 0
            var iIdx = 0
            var chunk = 0
            var since = previousPull
            repeat {
                let cEnd = min(cIdx + limit, collections.count)
                let rem = limit - (cEnd - cIdx)
                let iEnd = min(iIdx + rem, items.count)
                let more = cEnd < collections.count || iEnd < items.count
                chunk += 1
                let cursor = more ? "\(after).p\(chunk)" : "\(tip)"
                let page = LibraryPage(cursor: cursor, full: after == 0 && chunk == 1, more: more,
                                       collections: Array(collections[cIdx..<cEnd]),
                                       items: Array(items[iIdx..<iEnd]))
                _ = try target.apply(page, from: cursorKey, since: since)
                since = cursor
                cIdx = cEnd
                iIdx = iEnd
            } while cIdx < collections.count || iIdx < items.count
        }

        let startSeconds = Int64(Date().timeIntervalSince1970) + 3_600
        for seed in UInt64(1)...10 {
            let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            defer { try? FileManager.default.removeItem(at: root) }
            let devices = try (0..<4).map { idx -> LibraryStore in
                let dir = root.appendingPathComponent(String(format: "%032x", idx + 1))
                let disk = try Disk(root: dir)
                let store = LibraryStore(disk: disk, writer: String(format: "%064x", idx + 1))
                try store.migrate()
                return store
            }
            var dice = Dice(state: seed &* 0x9E37_79B9_7F4A_7C15)
            var ideal = Timeline()
            var late: [(String, LibraryPage)] = []

            for step in 0..<120 {
                let who = dice.roll(devices.count)
                let store = devices[who]
                let now = Date(timeIntervalSince1970: TimeInterval(startSeconds + Int64(step) * 2))
                let current = try shown(store)
                let choice = dice.roll(14)
                let sortedCats = current.collections.keys.sorted()
                let sortedItems = current.items.keys.sorted()

                if sortedCats.isEmpty || choice == 0 {
                    let name = "collection \(step)"
                    let body = try JSONSerialization.data(withJSONObject: ["name": name])
                    let updated = try store.edit(Mutation(path: "shelf/categories", body: body), now: now)
                    let created = try XCTUnwrap(updated.categories.values.first { $0.name == name })
                    ideal.collections[created.syncUID ?? created.id] = (name, false)
                } else {
                    let catUID = try XCTUnwrap(dice.pick(sortedCats))
                    if sortedItems.isEmpty || choice < 4 {
                        let text = "text \(step)"
                        let updated = try store.add([.text(text)], category: catUID, now: now)
                        let added = try XCTUnwrap(updated.items.values.first { $0.text == text })
                        ideal.items[added.syncUID ?? added.id] = IdealItem(text: text, within: [catUID: true])
                    } else if choice == 4 {
                        _ = try store.edit(Mutation(path: "shelf/categories/\(catUID)/delete"), now: now)
                        ideal.collections[catUID]?.deleted = true
                    } else if choice == 5 {
                        let name = "renamed \(step)"
                        let body = try JSONSerialization.data(withJSONObject: ["name": name])
                        _ = try store.edit(Mutation(path: "shelf/categories/\(catUID)/update", body: body), now: now)
                        ideal.collections[catUID] = (name, false)
                    } else {
                        let itemUID = try XCTUnwrap(dice.pick(sortedItems))
                        let itemState = try XCTUnwrap(current.items[itemUID])
                        ideal.items[itemUID]?.deleted = false
                        switch choice {
                        case 6, 7:
                            _ = try store.edit(Mutation(path: "shelf/items/\(itemUID)/delete"), now: now)
                            ideal.items[itemUID]?.deleted = true
                        case 8, 9:
                            let title = "title \(step)"
                            let body = try JSONSerialization.data(withJSONObject: ["title": title])
                            _ = try store.edit(Mutation(path: "shelf/items/\(itemUID)/update", body: body), now: now)
                            ideal.items[itemUID]?.title = title
                        case 10, 11:
                            let fav = !itemState.favorite
                            let body = try JSONSerialization.data(withJSONObject: ["favorite": fav])
                            _ = try store.edit(Mutation(path: "shelf/items/\(itemUID)/update", body: body), now: now)
                            ideal.items[itemUID]?.favorite = fav
                        default:
                            let present = !itemState.within.contains(catUID)
                            let key = present ? "add_category" : "remove_category"
                            let body = try JSONSerialization.data(withJSONObject: [key: catUID])
                            _ = try store.edit(Mutation(path: "shelf/items/\(itemUID)/update", body: body), now: now)
                            ideal.items[itemUID]?.within[catUID] = present
                        }
                    }
                }

                // Some devices meet sporadically; most stay offline for a while.
                if dice.roll(3) == 0 {
                    let from = dice.roll(devices.count)
                    let to = dice.roll(devices.count)
                    if from != to {
                        let limit = [1, 3, 500][dice.roll(3)]
                        try transfer(from: devices[from], to: devices[to], sourceName: "d\(from)", limit: limit)
                    }
                }
                switch dice.roll(12) {
                case 0:
                    let (tip, cols, items) = try store.everything(after: 0)
                    late.append(("late-\(who)", LibraryPage(cursor: "\(tip)", full: true, more: false, collections: cols, items: items)))
                case 1 where !late.isEmpty:
                    let (src, page) = late[dice.roll(late.count)]
                    _ = try store.apply(page, from: src, since: try store.progress(src).pull)
                default:
                    break
                }
            }

            func exchangeAll() throws {
                for (fromIdx, source) in devices.enumerated() {
                    for (toIdx, target) in devices.enumerated() where fromIdx != toIdx {
                        try transfer(from: source, to: target, sourceName: "d\(fromIdx)", limit: 500)
                    }
                }
            }

            let expected = ideal.shown()
            func assertSettled() throws {
                for _ in 0..<3 { try exchangeAll() }
                for (idx, device) in devices.enumerated() {
                    XCTAssertEqual(try shown(device), expected, "seed \(seed), device \(idx)")
                }
                let before = try devices.map { try $0.revision() }
                try exchangeAll()
                let after = try devices.map { try $0.revision() }
                XCTAssertEqual(before, after, "seed \(seed): traffic did not stop")
            }

            try assertSettled()
            // Replaying every old snapshot on every device changes nothing.
            for target in devices {
                for (src, page) in late {
                    _ = try target.apply(page, from: src, since: try target.progress(src).pull)
                }
            }
            try assertSettled()
        }
    }

    /// Devices make collections of the same name while apart, also several on one device.
    func testSameNamesMadeWhileApartEndUpTheSameEverywhere() throws {
        for seed in UInt64(1)...20 {
            var random = seed &* 0x9E37_79B9_7F4A_7C15
            func roll(_ sides: Int) -> Int {
                random ^= random << 13
                random ^= random >> 7
                random ^= random << 17
                return Int((random >> 16) % UInt64(sides))
            }
            func uid() -> String { (0..<4).map { _ in String(format: "%08x", roll(1 << 32)) }.joined() }
            var devices = (1...4).map { LibraryState(replica: String(format: "%032x", $0)) }
            func page(collections: [LibraryCollection] = [], items: [Slipstream.LibraryItem] = []) -> LibraryPage {
                LibraryPage(cursor: "test", full: false, more: false, collections: collections, items: items)
            }
            func send(_ from: Int, _ to: Int) {
                devices[to].apply(page(collections: devices[from].collections.values.sorted { $0.uid < $1.uid },
                                       items: devices[from].items.values.map(\.wire).sorted { $0.uid < $1.uid }))
            }
            for step in 0..<40 {
                let who = roll(devices.count)
                let stamp = LibraryClock.at(1_700_000_000_000 + Int64(step), 0, String(format: "%016x", who + 1))
                let visible = devices[who].collections.values.filter(\.visible).map(\.uid).sorted()
                if visible.isEmpty || roll(3) == 0 {
                    var row = LibraryCollection(uid: uid())
                    row.name = Field(v: ["Ideas", "Work"][roll(2)], t: stamp)
                    row.deleted = Field(v: false, t: stamp)
                    row.sources = [devices[who].replica: row.uid]
                    devices[who].apply(page(collections: [row]))
                } else {
                    var row = Slipstream.LibraryItem(uid: uid())
                    row.content = Field(v: LibraryContent(kind: "text", text: "text \(roll(12))"), t: stamp)
                    row.deleted = Field(v: false, t: stamp)
                    row.membership = [visible[roll(visible.count)]: Field(v: true, t: stamp)]
                    devices[who].apply(page(items: [row]))
                }
                let (from, to) = (roll(devices.count), roll(devices.count))
                if roll(3) == 0, from != to { send(from, to) }
            }
            for _ in 0..<6 {
                for from in devices.indices {
                    for to in devices.indices where from != to { send(from, to) }
                }
            }
            for device in devices.dropFirst() {
                XCTAssertEqual(device.collections, devices[0].collections, "seed \(seed)")
                XCTAssertEqual(device.items.mapValues(\.wire), devices[0].items.mapValues(\.wire), "seed \(seed)")
            }
        }
    }

    func testRandomizedOfflineConvergenceWithContentEdits() throws {
        struct Random {
            var seed: UInt64
            mutating func next(_ limit: Int) -> Int {
                seed = seed &* 2_862_933_555_777_941_757 &+ 3_037_000_493
                return Int((seed >> 32) % UInt64(limit))
            }
        }
        let wall: Int64 = 1_713_691_951_104
        let category = String(repeating: "a", count: 32)
        let otherCategory = String(repeating: "c", count: 32)
        let item = String(repeating: "b", count: 32)
        let start = LibraryClock.at(wall, 0, "0000000000000000")
        let base = LibraryPage(cursor: "", full: true, more: false,
            collections: [LibraryCollection(uid: category, name: Field(v: "Ideas", t: start)),
                          LibraryCollection(uid: otherCategory, name: Field(v: "Work", t: start))],
            items: [Slipstream.LibraryItem(uid: item, content: Field(v: LibraryContent(kind: "text", text: "Note"), t: start),
                                membership: [category: Field(v: true, t: start)])])
        for seed in 1...30 {
            var random = Random(seed: UInt64(seed))
            var devices = (1...4).map { index -> LibraryState in
                var device = LibraryState(replica: String(format: "%032x", index))
                device.apply(base, now: wall)
                return device
            }
            var sent: [LibraryPage] = []
            var idealText = "Note"
            var idealTitle: String?
            var idealFavorite = false
            var idealDeleted = false
            var idealMembership = [category: true, otherCategory: false]
            for step in 1...100 {
                let actor = random.next(devices.count)
                let time = wall + Int64(step * 1_000 + random.next(100) - 50)
                let writer = String(format: "%016x", actor + 1)
                let stamp = devices[actor].clock.stamp(writer: writer, now: time)
                var edit = Slipstream.LibraryItem(uid: item)
                idealDeleted = false
                switch random.next(5) {
                case 0:
                    idealTitle = "Title \(step)"
                    edit.title = Field(v: idealTitle, t: stamp)
                case 1:
                    idealFavorite = random.next(2) == 0
                    edit.favorite = Field(v: idealFavorite, t: stamp)
                case 2:
                    idealDeleted = true
                    edit.deleted = Field(v: true, t: stamp)
                case 3:
                    idealText = "Changed \(step)"
                    edit.content = Field(v: LibraryContent(kind: "text", text: idealText), t: stamp)
                default:
                    let target = random.next(2) == 0 ? category : otherCategory
                    let present = random.next(2) == 0
                    idealMembership[target] = present
                    edit.membership = [target: Field(v: present, t: stamp)]
                }
                let page = LibraryPage(cursor: "", full: false, more: false, collections: [], items: [edit])
                sent.append(page)
                devices[actor].apply(page, now: time)
                for receiver in devices.indices where receiver % 2 == actor % 2 && random.next(2) == 0 {
                    devices[receiver].apply(sent[random.next(sent.count)], now: time)
                }
            }
            for index in devices.indices {
                var reordered = sent
                while !reordered.isEmpty {
                    let page = reordered.remove(at: random.next(reordered.count))
                    devices[index].apply(page, now: wall)
                    devices[index].apply(page, now: wall)
                }
                XCTAssertEqual(devices[index].items, devices[0].items)
                let actual = devices[index].shelf().items[item]
                if idealDeleted {
                    XCTAssertNil(actual, "seed \(seed), device \(index)")
                } else {
                    XCTAssertEqual(actual?.text, idealText, "seed \(seed), device \(index)")
                    XCTAssertEqual(actual?.custom_title, idealTitle, "seed \(seed), device \(index)")
                    XCTAssertEqual(actual?.favorite, idealFavorite, "seed \(seed), device \(index)")
                    XCTAssertEqual(Set(actual?.effectiveCategories ?? []), Set(idealMembership.filter(\.value).keys))
                }
            }
        }
    }

    // MARK: - Both Stamping Rules

    func testFarFutureStampOnlyAdvancesTheEditedObject() throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        let writer = String(repeating: "a", count: 64)
        let remote = String(repeating: "b", count: 64)
        let store = LibraryStore(disk: disk, writer: writer)
        try store.migrate()
        let now = LibraryClock.wallTime()
        let future = LibraryClock.at(now + 400 * 86_400_000, 0xffff, remote)
        let normal = LibraryClock.at(now, 0, remote)
        let collection = String(repeating: "1", count: 32)
        let first = String(repeating: "2", count: 32)
        let second = String(repeating: "3", count: 32)
        let page = LibraryPage(cursor: "incoming", full: true, more: false,
            collections: [LibraryCollection(uid: collection, name: Field(v: "Ideas", t: normal))],
            items: [Slipstream.LibraryItem(uid: first, content: Field(v: LibraryContent(kind: "text", text: "First"), t: future),
                                membership: [collection: Field(v: true, t: normal)]),
                    Slipstream.LibraryItem(uid: second, content: Field(v: LibraryContent(kind: "text", text: "Second"), t: normal),
                                membership: [collection: Field(v: true, t: normal)])])
        XCTAssertTrue(try store.apply(page, from: remote, since: nil))
        let body = try JSONSerialization.data(withJSONObject: ["favorite": true])
        for id in [first, second] {
            _ = try store.edit(Mutation(path: "shelf/items/\(id)/update", body: body))
        }
        let (_, _, items) = try store.everything(after: 0)
        let edited = try XCTUnwrap(items.first { $0.uid == first })
        XCTAssertEqual(edited.content?.t, future)
        XCTAssertEqual(stampMillis(edited.favorite?.t), stampMillis(future) + 1)
        let unrelated = try XCTUnwrap(items.first { $0.uid == second })
        XCTAssertLessThan(unrelated.favorite?.t ?? "", future)
        _ = try store.edit(Mutation(path: "shelf/items/\(first)/delete"))
        XCTAssertNil(try store.shelf().items[first])
    }

    func testMembershipChangesLeavePayloadStampsAloneAndHoldHistoryEdits() throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        let writer = String(repeating: "a", count: 64)
        let store = LibraryStore(disk: disk, writer: writer)
        try store.migrate()
        let time = LibraryClock.at(LibraryClock.wallTime(), 0, writer)
        let first = String(repeating: "1", count: 32)
        let second = String(repeating: "2", count: 32)
        let item = String(repeating: "3", count: 32)
        let page = LibraryPage(cursor: "incoming", full: true, more: false,
            collections: [LibraryCollection(uid: first, name: Field(v: "Ideas", t: time)),
                          LibraryCollection(uid: second, name: Field(v: "Work", t: time))],
            items: [Slipstream.LibraryItem(uid: item, content: Field(v: LibraryContent(kind: "text", text: "Original"), t: time),
                                title: Field(v: nil, t: time), membership: [first: Field(v: true, t: time)])])
        _ = try store.apply(page, from: "desktop", since: nil)
        func edit(_ fields: [String: Any]) throws -> Shelf {
            try store.edit(Mutation(path: "shelf/items/\(item)/update", body: JSONSerialization.data(withJSONObject: fields)))
        }
        _ = try edit(["add_category": second])
        let shared = try XCTUnwrap(store.everything(after: 0).2.first)
        XCTAssertEqual(shared.content?.t, time)
        XCTAssertEqual(shared.title?.t, time)
        XCTAssertEqual(shared.membership?[first]?.t, time)
        XCTAssertGreaterThan(shared.membership?[second]?.t ?? "", time)
        _ = try edit(["remove_category": second])
        _ = try edit(["remove_category": first])
        let titleView = try edit(["title": "Local History edit"])
        XCTAssertEqual(titleView.items[item]?.custom_title, "Local History edit")
        let history = try XCTUnwrap(store.everything(after: 0).2.first)
        XCTAssertNil(history.content)
        XCTAssertNil(history.title)
        XCTAssertEqual(history.membership?[first]?.v, false)
        XCTAssertEqual(history.membership?[second]?.v, false)
        _ = try edit(["add_category": first])
        let promoted = try XCTUnwrap(store.everything(after: 0).2.first)
        XCTAssertEqual(promoted.title?.v, "Local History edit")
        XCTAssertGreaterThan(promoted.title?.t ?? "", time)
        XCTAssertLessThan(promoted.title?.t ?? "", promoted.membership?[first]?.t ?? "")
        XCTAssertEqual(promoted.content?.t, time)
    }

    // MARK: - Session Renewal & Removal, Migration, Concurrency, Cursors, 5 000 Items

    func testProtectedElsewhereLeavesNoContentAndOlderDetailsStillArrive() throws {
        let folder = String(repeating: "c", count: 32), uid = String(repeating: "d", count: 32)
        func stamp(_ millis: Int64) -> String { LibraryClock.at(millis, 0, String(repeating: "a", count: 16)) }
        func page(_ item: String) throws -> LibraryPage {
            try JSONDecoder().decode(LibraryPage.self, from: Data("""
            {"v":1,"cursor":"x","full":false,"more":false,"collections":[
              {"uid":"\(folder)","name":{"v":"Work","t":"\(stamp(1))"},"order":{"v":1,"t":"\(stamp(1))"}}],
             "items":[{"uid":"\(uid)",\(item)}]}
            """.utf8))
        }
        var state = LibraryState(replica: String(repeating: "b", count: 32))
        let saved = """
        "content":{"v":{"kind":"text","text":"private words"},"t":"\(stamp(2))"},
        "in":{"\(folder)":{"v":true,"t":"\(stamp(2))"}}
        """
        state.apply(try page(saved + #","app":"Firefox","meta_t":"\#(stamp(3))""#), now: 10)
        state.apply(try page(saved + #","origin":"Work PC","created":5,"meta_t":"\#(stamp(2))""#), now: 10)
        XCTAssertEqual(state.items[uid]?.app, "Firefox")
        XCTAssertEqual(state.items[uid]?.origin, "Work PC")
        XCTAssertEqual(state.items[uid]?.created, 5)

        state.apply(try page(#""withdrawn":{"v":true,"t":"\#(stamp(4))"}"#), now: 10)
        state.apply(try page(saved + #","origin":"Work PC","meta_t":"\#(stamp(2))""#), now: 10)
        let row = try XCTUnwrap(state.items[uid])
        XCTAssertNil(row.content)
        XCTAssertNil(row.keys)
        XCTAssertNil(row.origin)
        XCTAssertEqual(row.membership?[folder]?.v, true)
        XCTAssertFalse(String(decoding: try JSONEncoder().encode(row), as: UTF8.self).contains("private words"))

        state.apply(try page(#""content":{"v":{"kind":"text","text":"public words"},"t":"\#(stamp(5))"},"#
            + #""withdrawn":{"v":false,"t":"\#(stamp(5))"}"#), now: 10)
        XCTAssertEqual(state.items[uid]?.content?.v.text, "public words")
        XCTAssertFalse(try XCTUnwrap(state.items[uid]).suppressed)
    }

    func testAnItemMovedBetweenCollectionsThatBecomeOneStaysInIt() throws {
        let one = String(repeating: "1", count: 32), two = String(repeating: "2", count: 32)
        let item = String(repeating: "3", count: 32)
        let time = LibraryClock.at(1, 0, String(repeating: "a", count: 16)), moved = LibraryClock.at(2, 0, String(repeating: "a", count: 16))
        for (from, to) in [(one, two), (two, one)] {
            var state = LibraryState(replica: String(repeating: "b", count: 32))
            state.apply(LibraryPage(cursor: "1", full: true, more: false,
                collections: [LibraryCollection(uid: one, name: Field(v: "Ideas", t: time)), LibraryCollection(uid: two, name: Field(v: "Work", t: time))],
                items: [Slipstream.LibraryItem(uid: item, content: Field(v: LibraryContent(kind: "text", text: "a"), t: time),
                                               membership: [from: Field(v: false, t: moved), to: Field(v: true, t: moved)])]), now: 10)
            state.apply(LibraryPage(cursor: "2", full: false, more: false,
                collections: [LibraryCollection(uid: one, name: Field(v: "Ideas", t: time), aliases: [two])], items: []), now: 10)
            XCTAssertEqual(state.items[item]?.membership, [one: Field(v: true, t: moved)])
        }
    }

    func testLANJoinsIdenticalItemsAlreadySeenSeparatelyInDrive() throws {
        let one = String(repeating: "1", count: 32), two = String(repeating: "2", count: 32)
        let folder = String(repeating: "3", count: 32), writer = String(repeating: "a", count: 32)
        let time = LibraryClock.at(1, 0, writer)
        let items = [one, two].map { uid in
            Slipstream.LibraryItem(uid: uid, content: Field(v: LibraryContent(kind: "text", text: "same note"), t: time),
                                   membership: [folder: Field(v: true, t: time)])
        }
        var state = LibraryState(replica: writer)
        let cloud = LibraryPage(cursor: "", full: true, more: false,
            collections: [LibraryCollection(uid: folder, name: Field(v: "Ideas", t: time))], items: items)
        state.applyTracking(cloud, now: 10, cloudCollections: [folder])
        XCTAssertEqual(Set(state.items.keys), [one, two])

        let lan = LibraryPage(cursor: "1", full: true, more: false, collections: [], items: [items[1]])
        state.apply(lan, now: 10)

        XCTAssertEqual(Set(state.items.keys), [one])
        XCTAssertEqual(state.items[one]?.aliases, [two])
        XCTAssertTrue(state.applyTracking(lan, now: 10).isEmpty)

        // Also when the computer knows the collection by another id, as on Android and the computers.
        let other = String(repeating: "4", count: 32)
        var renamed = LibraryState(replica: writer)
        renamed.applyTracking(cloud, now: 10, cloudCollections: [folder])
        var moved = items[1]
        moved.membership = [other: Field(v: true, t: time)]
        renamed.apply(LibraryPage(cursor: "1", full: true, more: false,
            collections: [LibraryCollection(uid: folder, name: Field(v: "Ideas", t: time), aliases: [other])], items: [moved]), now: 10)
        XCTAssertEqual(Set(renamed.items.keys), [one])

        // A withdrawn item stays apart.
        var apart = LibraryState(replica: writer)
        apart.applyTracking(cloud, now: 10, cloudCollections: [folder])
        var gone = items[1]
        gone.withdrawn = Field(v: true, t: LibraryClock.at(2, 0, writer))
        apart.apply(LibraryPage(cursor: "1", full: true, more: false, collections: [], items: [gone]), now: 10)
        XCTAssertEqual(Set(apart.items.keys), [one, two])
    }

    func testOutgoingPagesAreBoundedAndComplete() throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        let writer = String(repeating: "a", count: 64)
        let store = LibraryStore(disk: disk, writer: writer)
        try store.migrate()
        let time = LibraryClock.at(1, 0, writer), folder = String(repeating: "f", count: 32)
        let items = (0..<25).map { index in
            Slipstream.LibraryItem(uid: String(format: "%032x", index + 1),
                content: Field(v: LibraryContent(kind: "text", text: "\(index) " + String(repeating: "x", count: 1_000)), t: time),
                membership: [folder: Field(v: true, t: time)])
        }
        _ = try store.apply(LibraryPage(cursor: "1", full: true, more: false,
            collections: [LibraryCollection(uid: folder, name: Field(v: "Work", t: time))], items: items), from: "pc", since: nil)
        var rest = try store.outgoing(after: 0)
        var seen: [String] = []
        var pages = 0
        while !rest.isEmpty {
            let (collections, rows) = try store.nextPage(&rest, limit: 10, maxBytes: 5_000)
            XCTAssertEqual(collections.contains { $0.uid == folder }, pages == 0)
            XCTAssertLessThanOrEqual(rows.count, 4)
            XCTAssertFalse(rows.isEmpty)
            seen += rows.map(\.uid)
            pages += 1
        }
        XCTAssertEqual(seen, items.map(\.uid))
        XCTAssertTrue(try store.outgoing(after: rest.revision).isEmpty)
    }

    func testSessionRenewalAndRemoval() async throws {
        let session = ComputerSession()
        let now = Date(timeIntervalSince1970: 100)
        let first = try await session.credentials(now: now) {
            SessionReply(token: "first", expires_in: 120, members: "")
        }
        let cached = try await session.credentials(now: now.addingTimeInterval(59)) {
            XCTFail("Renewed while the session was still valid")
            return SessionReply(token: "unexpected", expires_in: 120, members: "")
        }
        XCTAssertEqual(first.token, cached.token)
        let renewed = try await session.credentials(now: now.addingTimeInterval(60)) {
            SessionReply(token: "renewed", expires_in: 120, members: "")
        }
        XCTAssertEqual(renewed.token, "renewed")
        do {
            _ = try await session.credentials(failedToken: renewed.token, now: now.addingTimeInterval(61)) {
                throw LANError(status: 401, code: "removed")
            }
            XCTFail("Expected removal")
        } catch let error as LANError { XCTAssertEqual(error.code, "removed") }
        do {
            _ = try await session.credentials(now: now.addingTimeInterval(62)) {
                XCTFail("Must not renew after removal")
                return SessionReply(token: "after-removal", expires_in: 120, members: "")
            }
            XCTFail("Expected sticky removal")
        } catch let error as LANError { XCTAssertEqual(error.code, "removed") }
    }

    func testMigrationWithPendingOfflineEdits() throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        var mirror = Shelf()
        mirror.categories["cat-ideas"] = Category(id: "cat-ideas", name: "Ideas", order: 1, updated: 1_000)
        let item = "it-000000000001-123456789abc"
        mirror.items[item] = Clip(id: item, kind: "text", category: "cat-ideas", text: "Old note",
            size: 8, created: 1_000, updated: 1_000, favorite: false, has_file: false, has_thumb: false)
        try disk.save(mirror, "shelf.json")
        let body = try JSONSerialization.data(withJSONObject: ["favorite": true])
        try disk.enqueue([], mutation: Mutation(path: "shelf/items/\(item)/update", body: body),
                         created: Date(timeIntervalSince1970: 2))
        try disk.enqueue([.text("Offline note")], category: "cat-ideas", created: Date(timeIntervalSince1970: 3))
        let store = LibraryStore(disk: disk, writer: String(repeating: "a", count: 64))
        try store.migrate()
        try store.migrate()
        let shelf = try store.shelf()
        XCTAssertEqual(shelf.items.count, 2)
        XCTAssertEqual(shelf.items[item]?.favorite, true)
        XCTAssertTrue(try disk.queued().isEmpty)
        let (_, _, rows) = try store.everything(after: 0)
        XCTAssertEqual(stampMillis(rows.first(where: { $0.uid == item })?.favorite?.t), 2_000)
        XCTAssertTrue(rows.contains { $0.content?.v.text == "Offline note" && stampMillis($0.content?.t) == 3_000 })
    }

    func testAppAndExtensionTransactionsShareOneLibrary() async throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        let writer = String(repeating: "a", count: 64)
        let app = LibraryStore(disk: disk, writer: writer)
        let sharedDisk = try Disk(root: disk.root)
        let share = LibraryStore(disk: sharedDisk, writer: writer)
        try app.migrate()
        let body = try JSONSerialization.data(withJSONObject: ["name": "Ideas"])
        let initial = try app.edit(Mutation(path: "shelf/categories", body: body))
        let id = try XCTUnwrap(initial.ordered.first?.id)
        try await withThrowingTaskGroup(of: Void.self) { group in
            for index in 0..<30 {
                group.addTask {
                    let store = index.isMultiple(of: 2) ? app : share
                    _ = try store.add([.text("Note \(index)")], category: id)
                }
            }
            try await group.waitForAll()
        }
        XCTAssertEqual(try app.shelf().items.count, 30)
        XCTAssertEqual(try share.shelf().items.count, 30)
        XCTAssertTrue(try disk.queued().isEmpty)
    }

    func testOpaqueCursorsAreIndependentAndFullPagesMerge() throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        let writer = String(repeating: "a", count: 64)
        let store = LibraryStore(disk: disk, writer: writer)
        try store.migrate()
        let body = try JSONSerialization.data(withJSONObject: ["name": "Local"])
        _ = try store.edit(Mutation(path: "shelf/categories", body: body))
        let stamp = LibraryClock.at(1_713_691_951_104, 0, writer)
        let id = String(repeating: "b", count: 32)
        let page = LibraryPage(cursor: "page/one+1:", full: true, more: false,
            collections: [LibraryCollection(uid: id, name: Field(v: "Remote", t: stamp))], items: [])
        XCTAssertTrue(try store.apply(page, from: "A", since: nil))
        let revision = try store.revision()
        XCTAssertFalse(try store.apply(page, from: "B", since: nil))
        XCTAssertEqual(try store.revision(), revision)
        XCTAssertEqual(Set(try store.shelf().ordered.map(\.name)), ["Local", "Remote"])

        let delta = LibraryPage(cursor: "delta-opaque?", full: false, more: false, collections: [], items: [])
        XCTAssertFalse(try store.apply(delta, from: "A", since: page.cursor))
        XCTAssertEqual(try store.progress("A").pull, delta.cursor)
        XCTAssertEqual(try store.progress("B").pull, page.cursor)
    }

    func testFiveThousandItemsStayFast() throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        let writer = String(repeating: "a", count: 64)
        let store = LibraryStore(disk: disk, writer: writer)
        try store.migrate()
        let stamp = LibraryClock.at(LibraryClock.wallTime(), 0, writer)
        let categories = (0..<10).map { idx in
            LibraryCollection(uid: String(format: "%032x", idx + 1),
                              name: Field(v: "Collection \(idx)", t: stamp),
                              order: Field(v: idx * 1_000, t: stamp))
        }
        var items: [Slipstream.LibraryItem] = []
        items.reserveCapacity(5_000)
        for idx in 0..<5_000 {
            let catUID = categories[idx % categories.count].uid
            items.append(Slipstream.LibraryItem(
                uid: String(format: "%032x", 10_000 + idx),
                content: Field(v: LibraryContent(kind: "text", text: "Item body #\(idx)"), t: stamp),
                title: Field(v: nil, t: stamp),
                favorite: Field(v: idx.isMultiple(of: 10), t: stamp),
                deleted: Field(v: false, t: stamp),
                membership: [catUID: Field(v: true, t: stamp), LibraryState.allUID: Field(v: true, t: stamp)],
                origin: "PC", meta_t: stamp, created: Int64(idx)
            ))
        }
        XCTAssertTrue(try store.apply(LibraryPage(cursor: "seed", full: true, more: false,
                                                  collections: categories, items: items),
                                      from: "pc", since: nil))
        let start = Date()
        for idx in 0..<25 {
            let uid = String(format: "%032x", 10_000 + idx)
            let body = try JSONSerialization.data(withJSONObject: ["favorite": true])
            _ = try store.edit(Mutation(path: "shelf/items/\(uid)/update", body: body))
        }
        let shelf = try store.shelf()
        let counts = shelf.counts()
        let elapsed = Date().timeIntervalSince(start)
        XCTAssertEqual(shelf.items.count, 5_000)
        XCTAssertEqual(counts.all, 5_000)
        XCTAssertEqual(counts.byCategory.values.reduce(0, +), 5_000)
        XCTAssertLessThan(elapsed, 2.0, "25 edits + shelf + counts on 5,000 items took \(elapsed)s")
    }

    func testCloudSwitchStampsOnlyOnChangeAndDoesNotReviveDeletedCollection() throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        let store = LibraryStore(disk: disk, writer: String(repeating: "a", count: 64))
        try store.migrate()

        let created = try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Ideas"}"#.utf8)))
        let category = try XCTUnwrap(created.ordered.first)
        XCTAssertTrue(category.isShared)
        XCTAssertTrue(category.isCloudBackedUp)
        XCTAssertNil(try store.everything(after: 0).1.first?.cloud)

        // Setting cloud=true when already default on must not stamp the field.
        let beforeRev = try store.revision()
        _ = try store.edit(Mutation(path: "shelf/categories/\(category.id)/update",
                                    body: Data(#"{"cloud":true}"#.utf8)))
        XCTAssertEqual(try store.revision(), beforeRev)
        XCTAssertNil(try store.everything(after: 0).1.first?.cloud)

        // Turning cloud off stamps cloud=false.
        let cloudOff = try store.edit(Mutation(path: "shelf/categories/\(category.id)/update",
                                               body: Data(#"{"cloud":false}"#.utf8)))
        XCTAssertEqual(cloudOff.categories[category.id]?.isCloudBackedUp, false)
        XCTAssertEqual(try store.everything(after: 0).1.first?.cloud?.v, false)

        // Deleting then changing cloud must not revive the deleted collection.
        _ = try store.edit(Mutation(path: "shelf/categories/\(category.id)/delete"))
        XCTAssertNil(try store.shelf().categories[category.id])
        let afterToggle = try store.edit(Mutation(path: "shelf/categories/\(category.id)/update",
                                                  body: Data(#"{"cloud":true}"#.utf8)))
        XCTAssertNil(afterToggle.categories[category.id])
    }

    func testPrivateCollectionStaysLocalAndIgnoresIncomingChanges() throws {
        let disk = try makeDisk()
        defer { try? FileManager.default.removeItem(at: disk.root) }
        let writer = String(repeating: "a", count: 64)
        let remote = String(repeating: "b", count: 64)
        let store = LibraryStore(disk: disk, writer: writer)
        try store.migrate()
        // Items made here are in All too, and All syncs on its own (ACCOUNT_AND_ALL.md section 1). Keep All on this
        // device so this test sees only the collections' rules.
        _ = try store.edit(Mutation(path: "shelf/categories/all/update", body: Data(#"{"shared":false}"#.utf8)))

        // 1. A collection created private never leaves on LAN (collections, items, or unsent files).
        let createdPrivate = try store.edit(Mutation(path: "shelf/categories",
                                                     body: Data(#"{"name":"Secret","shared":false}"#.utf8)))
        let secret = try XCTUnwrap(createdPrivate.ordered.first { $0.name == "Secret" })
        XCTAssertFalse(secret.isShared)
        XCTAssertTrue(try store.isPrivateCategory(secret.id))
        let file = disk.root.appendingPathComponent("local-secret.bin")
        try Data([9, 8, 7, 6]).write(to: file)
        let afterAdd = try store.add([.text("Private note"), .file(file, name: "local-secret.bin", mime: "application/octet-stream")],
                                     category: secret.id)
        XCTAssertEqual(afterAdd.categoryCount(secret.id), 2)
        let (_, lanCols, lanItems) = try store.everything(after: 0)
        XCTAssertTrue(lanCols.isEmpty)
        XCTAssertTrue(lanItems.isEmpty)
        XCTAssertTrue(try store.unsent().isEmpty)

        // 2. Shared collection turned private stops sending and ignores incoming changes.
        let withShared = try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Work"}"#.utf8)))
        let work = try XCTUnwrap(withShared.ordered.first { $0.name == "Work" })
        let withOther = try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Public"}"#.utf8)))
        let pub = try XCTUnwrap(withOther.ordered.first { $0.name == "Public" })
        let added = try store.add([.text("Work only")], category: work.id)
        let workItem = try XCTUnwrap(added.items.values.first { $0.text == "Work only" })
        let addedMixed = try store.add([.text("Shared and private")], category: work.id)
        let mixed = try XCTUnwrap(addedMixed.items.values.first { $0.text == "Shared and private" })
        _ = try store.edit(Mutation(path: "shelf/items/\(mixed.id)/update",
                                    body: try JSONSerialization.data(withJSONObject: ["add_category": pub.id])))

        let revBeforePrivate = try store.revision()
        let toggled = try store.edit(Mutation(path: "shelf/categories/\(work.id)/update",
                                              body: Data(#"{"shared":false}"#.utf8)))
        XCTAssertEqual(toggled.categories[work.id]?.isShared, false)
        XCTAssertEqual(try store.revision(), revBeforePrivate)

        // Outgoing LAN excludes Work and workItem, and sends mixed with ONLY Public membership.
        let (_, colsAfter, itemsAfter) = try store.everything(after: 0)
        XCTAssertEqual(colsAfter.map(\.uid), [pub.id])
        XCTAssertEqual(itemsAfter.map(\.uid), [mixed.id])
        XCTAssertEqual(itemsAfter.first?.membership?.keys.sorted(), [pub.id])

        // Persist and reload from disk to confirm privacy survives restart.
        let reloaded = LibraryStore(disk: disk, writer: writer)
        XCTAssertTrue(try reloaded.isPrivateCategory(work.id))
        XCTAssertEqual(try reloaded.shelf().categories[work.id]?.isShared, false)

        // Incoming changes to private collection Work, its item, a new item in Work, and a same-named collection.
        let later = LibraryClock.at(LibraryClock.wallTime() + 60_000, 1, remote)
        let foreignWorkUID = String(repeating: "9", count: 32)
        let remoteItemUID = String(repeating: "8", count: 32)
        let incoming = LibraryPage(cursor: "pc.1", full: false, more: false,
            collections: [
                LibraryCollection(uid: work.id, name: Field(v: "Renamed Remotely", t: later)),
                LibraryCollection(uid: foreignWorkUID, name: Field(v: "Work", t: later))
            ],
            items: [
                Slipstream.LibraryItem(uid: workItem.id, deleted: Field(v: true, t: later),
                                       membership: [work.id: Field(v: true, t: later)]),
                Slipstream.LibraryItem(uid: remoteItemUID,
                                       content: Field(v: LibraryContent(kind: "text", text: "From PC"), t: later),
                                       membership: [work.id: Field(v: true, t: later)]),
                Slipstream.LibraryItem(uid: mixed.id, title: Field(v: "Edited on PC", t: later),
                                       membership: [pub.id: Field(v: true, t: later)])
            ])
        _ = try reloaded.apply(incoming, from: "pc", since: nil)
        XCTAssertEqual(try reloaded.progress("pc").pull, "pc.1")
        let shelfAfter = try reloaded.shelf()
        XCTAssertEqual(shelfAfter.categories[work.id]?.name, "Work")
        XCTAssertEqual(shelfAfter.categories[foreignWorkUID]?.name, "Work")
        XCTAssertEqual(shelfAfter.items[workItem.id]?.text, "Work only")
        XCTAssertNil(shelfAfter.items[remoteItemUID])
        XCTAssertEqual(shelfAfter.items[mixed.id]?.custom_title, "Edited on PC")
        XCTAssertEqual(Set(shelfAfter.items[mixed.id]?.effectiveCategories ?? []), [work.id, pub.id])

        // Turning sync back on for Secret exposes it, its items, its unsent file, and resets pull cursors.
        let beforeUnprivate = try reloaded.revision()
        _ = try reloaded.edit(Mutation(path: "shelf/categories/\(secret.id)/update",
                                       body: Data(#"{"shared":true}"#.utf8)))
        XCTAssertNil(try reloaded.progress("pc").pull)
        let (_, unprivateCols, unprivateItems) = try reloaded.everything(after: beforeUnprivate)
        XCTAssertEqual(unprivateCols.map(\.uid), [secret.id])
        XCTAssertEqual(unprivateItems.count, 2)
        XCTAssertEqual(try reloaded.unsent().count, 1)
    }

    func testCloudRejoinAcceptsSelfGrantInGrantsWhenHigherIDCosignerIsInAdded() throws {
        let pair = try [TestCert.makeP256(), TestCert.makeP256()].sorted { $0.id < $1.id }
        let computer = pair[0]
        let cosigner = pair[1]
        let phone = PhoneIdentity(privateKey: P256.Signing.PrivateKey())

        var list = DeviceList()
        _ = try list.cloudSignIn(identity: phone, name: "iPhone", now: 100, explicit: true)
        let original = try makeComputerMember(
            computer, os: "macos", name: "Mac", addrs: ["192.168.1.10"], port: 4433,
            signer: computer, addStamp: LibraryClock.at(100, 0, computer.id),
            profileStamp: LibraryClock.at(100, 1, computer.id)
        )
        list.records[computer.id] = original
        try list.remove(computer.id, identity: phone, now: 200)
        XCTAssertEqual(list.records[computer.id]?.live, false)

        // Computer rejoins Drive at since = 300; a higher-ID computer co-signs the same stamp so
        // keepGrant promotes the co-signer into `added` and moves the computer's self-grant into `grants`.
        let since: Int64 = 300
        let rejoinStamp = LibraryClock.at(since, 0, computer.id)
        let profileStamp = LibraryClock.at(since, 1, computer.id)
        var rejoined = try makeComputerMember(
            computer, os: "macos", name: "Mac", addrs: ["192.168.1.10"], port: 4433,
            signer: computer, addStamp: rejoinStamp, profileStamp: profileStamp
        )
        let cosignSig = try cosigner.sign(DeviceMember.additionInput(id: computer.id, kind: "computer", stamp: rejoinStamp))
        rejoined.keepGrant(.init(by: cosigner.id, t: rejoinStamp, sig: cosignSig))
        XCTAssertEqual(rejoined.added.by, cosigner.id)
        XCTAssertTrue(rejoined.grants.contains { $0.by == computer.id && $0.t == rejoinStamp })

        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        let array = try encoder.encode([rejoined])
        let hash = hex(SHA256.hash(data: array))
        let sig = try computer.sign("slipstream-device/1\n\(computer.id)\n\(since)\n\(since)\n\(hash)")
        var body = Data("{\"v\":1,\"id\":\"\(computer.id)\",\"since\":\(since),\"at\":\(since),\"members\":".utf8)
        body.append(array)
        body.append(Data(",\"sig\":\"\(sig)\"}".utf8))
        let key = CloudIntroduction.prefix + computer.id + "/" + CloudWire.id() + ".json"
        let intro = try XCTUnwrap(CloudIntroduction(key: key, body: body, now: since))

        list.resolveCloud([intro], own: phone.id, now: since)
        XCTAssertEqual(list.records[computer.id]?.live, true)
    }

    // MARK: - Wi-Fi / Google starting orders & device-group migration (Cases 2, 7, 9, 10, 12, 13)

    func testInstallGroupPreservesExistingCloudGroupWhenPairingComputerByCode() throws {
        let compA = try TestCert.makeP256()
        let compB = try TestCert.makeP256()
        let phone = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let now = LibraryClock.wallTime()
        let storageID = UUID()

        let basePairing = Pairing(fingerprint: compA.id, port: 47615, offer: nil, addresses: ["192.168.1.10"],
                                  storageID: storageID, group: true, authorizationID: UUID())
        let disk = try Disk(pairing: basePairing)
        addTeardownBlock { try? FileManager.default.removeItem(at: disk.root) }

        let recA = try makeComputerMember(compA, os: "windows", name: "PC A", addrs: ["192.168.1.10"], port: 47615,
                                          signer: compA, addStamp: LibraryClock.at(now, 0, compA.id),
                                          profileStamp: LibraryClock.at(now, 1, compA.id))
        let phoneByA = try makePhoneMember(phone, os: "ios", name: "My iPhone",
                                           signer: compA, addStamp: LibraryClock.at(now, 2, compA.id),
                                           profileStamp: LibraryClock.at(now, 3, compA.id))
        try GroupStore(disk: disk).change {
            try $0.acceptPairing([recA, phoneByA], selfRecord: phoneByA, serverID: compA.id, phoneID: phone.id, now: now)
        }

        // Case 9: scanning PC A's QR code while already in the same group via Drive keeps each device once.
        let offerA = Pairing(fingerprint: compA.id, port: 47615, offer: "tok-a", addresses: ["192.168.1.10"],
                             storageID: storageID)
        let enrollA = Enrollment(device_id: nil, lan_token: nil, pc_name: "PC A", addrs: ["192.168.1.10"],
                                 member: phoneByA, members: [recA, phoneByA])
        let pairedA = try XCTUnwrap(try enrollA.installGroup(offerA, identity: phone))
        XCTAssertEqual(pairedA.group, true)
        XCTAssertEqual(pairedA.deviceID, phone.id)
        XCTAssertNil(pairedA.offer)
        let afterA = try GroupStore(disk: disk).load()
        XCTAssertEqual(Set(afterA.records.values.filter(\.live).map(\.id)), [compA.id, phone.id])

        // Case 12: scanning an unsigned-in computer (PC B) preserves PC A and adds PC B into the same group.
        let recB = try makeComputerMember(compB, os: "macos", name: "PC B", addrs: ["192.168.1.11"], port: 47615,
                                          signer: compB, addStamp: LibraryClock.at(now + 1000, 0, compB.id),
                                          profileStamp: LibraryClock.at(now + 1000, 1, compB.id))
        let phoneByB = try makePhoneMember(phone, os: "ios", name: "My iPhone",
                                           signer: compB, addStamp: LibraryClock.at(now + 1000, 2, compB.id),
                                           profileStamp: LibraryClock.at(now + 1000, 3, compB.id))
        let offerB = Pairing(fingerprint: compB.id, port: 47615, offer: "tok-b", addresses: ["192.168.1.11"],
                             storageID: storageID)
        let enrollB = Enrollment(device_id: nil, lan_token: nil, pc_name: "PC B", addrs: ["192.168.1.11"],
                                 member: phoneByB, members: [recB, phoneByB])
        let pairedB = try XCTUnwrap(try enrollB.installGroup(offerB, identity: phone))
        XCTAssertEqual(pairedB.group, true)
        XCTAssertEqual(pairedB.storageID, storageID)
        let afterB = try GroupStore(disk: disk).load()
        XCTAssertEqual(Set(afterB.records.values.filter(\.live).map(\.id)), [compA.id, compB.id, phone.id])
    }

    func testAwaitingOriginalStaysUntilEveryPairedComputerSignsIn() async throws {
        // Bug I2 (Cases 2 & 12): iPhone must keep awaiting original files on disk even after uploading
        // to Drive while any live paired computer has not signed in to Google Drive.
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: root) }

        let compSigned = try TestCert.makeP256()
        let compUnsigned = try TestCert.makeP256()
        let phone = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let now = LibraryClock.wallTime()

        let recSigned = try makeComputerMember(compSigned, os: "windows", name: "Signed PC",
                                               addrs: ["192.168.1.10"], port: 47615,
                                               signer: compSigned, addStamp: LibraryClock.at(now - 5_000, 0, compSigned.id),
                                               profileStamp: LibraryClock.at(now - 5_000, 1, compSigned.id))
        let recUnsigned = try makeComputerMember(compUnsigned, os: "macos", name: "Unsigned Mac",
                                                 addrs: ["192.168.1.11"], port: 47615,
                                                 signer: compSigned, addStamp: LibraryClock.at(now - 4_000, 0, compSigned.id),
                                                 profileStamp: LibraryClock.at(now - 4_000, 1, compSigned.id))
        let recPhone = try makePhoneMember(phone, os: "ios", name: "My iPhone",
                                           signer: compSigned, addStamp: LibraryClock.at(now - 3_000, 0, compSigned.id),
                                           profileStamp: LibraryClock.at(now - 3_000, 1, compSigned.id))

        let disk = try Disk(root: root.appendingPathComponent("phone"))
        try GroupStore(disk: disk).change {
            try $0.acceptPairing([recSigned, recUnsigned, recPhone], selfRecord: recPhone,
                                 serverID: compSigned.id, phoneID: phone.id, now: now)
        }
        let store = LibraryStore(disk: disk, writer: phone.id)
        try store.migrate()
        let s1 = try store.edit(Mutation(path: "shelf/categories", body: Data(#"{"name":"Files"}"#.utf8)))
        let colID = try XCTUnwrap(s1.ordered.first?.id)
        let source = root.appendingPathComponent("note.bin")
        try Data(repeating: 7, count: 4096).write(to: source)
        let hash = try fileDigest(source).sha
        _ = try store.add([.file(source, name: "note.bin", mime: "application/octet-stream")], category: colID)
        XCTAssertTrue(FileManager.default.fileExists(atPath: store.awaiting(hash).path))

        let driveDir = root.appendingPathComponent("drive")
        try FileManager.default.createDirectory(at: driveDir, withIntermediateDirectories: true)
        let fake = try FakeDrive(root: driveDir)
        try seedComputerIntro(fake, computer: compSigned, members: [recSigned, recUnsigned, recPhone], since: now - 2_000, at: now - 2_000)

        let engine = try CloudEngine(store: store, drive: fake.store(), account: "account", identity: phone)
        _ = try await engine.sync()
        let firstBackup = try await engine.backupFiles(wifi: true)
        XCTAssertTrue(firstBackup.blobs.contains(hash))
        XCTAssertTrue(FileManager.default.fileExists(atPath: store.awaiting(hash).path),
                      "Original file hold must remain while compUnsigned has not signed in to Drive")

        // Once compUnsigned signs in to Google Drive, the hold is confirmed and released.
        let unsignedSelf = try makeComputerMember(compUnsigned, os: "macos", name: "Unsigned Mac",
                                                  addrs: ["192.168.1.11"], port: 47615,
                                                  signer: compUnsigned, addStamp: LibraryClock.at(now, 0, compUnsigned.id),
                                                  profileStamp: LibraryClock.at(now, 1, compUnsigned.id))
        try seedComputerIntro(fake, computer: compUnsigned, members: [recSigned, unsignedSelf, recPhone],
                              since: now, at: now, changed: true)
        _ = try await engine.sync()
        _ = try await engine.backupFiles(wifi: true)
        XCTAssertFalse(FileManager.default.fileExists(atPath: store.awaiting(hash).path),
                       "Original file hold should be released once every computer is signed in")
    }

    func testDeviceIdentityPreservedAndRemovedDeviceDoesNotReturnFromOfflinePeerSignIn() throws {
        // Case 7: Wi-Fi paired group removes desk while paired-only. An offline phone signs in first with
        // stale live desk, then founder laptop signs in with signed removal: desk stays removed and can
        // only return by its own sign-in after the removal.
        let laptop = try TestCert.makeP256()
        let desk = try TestCert.makeP256()
        let phone1 = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let phone2 = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let now = LibraryClock.wallTime()

        let recLaptop = try makeComputerMember(laptop, os: "windows", name: "Laptop",
                                               addrs: ["192.168.1.10"], port: 47615,
                                               signer: laptop, addStamp: LibraryClock.at(now - 5_000, 0, laptop.id),
                                               profileStamp: LibraryClock.at(now - 5_000, 1, laptop.id))
        let recDesk = try makeComputerMember(desk, os: "linux", name: "Desk",
                                             addrs: ["192.168.1.11"], port: 47615,
                                             signer: laptop, addStamp: LibraryClock.at(now - 4_000, 0, laptop.id),
                                             profileStamp: LibraryClock.at(now - 4_000, 1, laptop.id))
        let recP1 = try makePhoneMember(phone1, os: "ios", name: "Phone 1",
                                        signer: laptop, addStamp: LibraryClock.at(now - 3_000, 0, laptop.id),
                                        profileStamp: LibraryClock.at(now - 3_000, 1, laptop.id))
        let recP2 = try makePhoneMember(phone2, os: "ios", name: "Phone 2",
                                        signer: laptop, addStamp: LibraryClock.at(now - 3_000, 2, laptop.id),
                                        profileStamp: LibraryClock.at(now - 3_000, 3, laptop.id))

        let removeStamp = LibraryClock.at(now - 2_000, 0, laptop.id)
        var removedDesk = recDesk
        removedDesk.removed = DeviceMember.Attestation(
            by: laptop.id, t: removeStamp,
            sig: try laptop.sign(DeviceMember.removalInput(id: desk.id, stamp: removeStamp))
        )

        // Phone 1 knows the removal; offline Phone 2 still has stale live desk.
        var list1 = DeviceList()
        try list1.acceptPairing([recLaptop, removedDesk, recP1, recP2], selfRecord: recP1,
                                serverID: laptop.id, phoneID: phone1.id, now: now)
        var list2 = DeviceList()
        try list2.acceptPairing([recLaptop, recDesk, recP1, recP2], selfRecord: recP2,
                                serverID: laptop.id, phoneID: phone2.id, now: now)

        let p2Since = try list2.cloudSignIn(identity: phone2, name: "Phone 2", now: now - 1_000, explicit: true)
        let p2Body = try XCTUnwrap(CloudIntroduction.encode(list2.wire, identity: phone2, since: p2Since, at: now - 1_000))
        let p2Intro = try XCTUnwrap(CloudIntroduction(key: CloudIntroduction.prefix + phone2.id + "/" + CloudWire.id() + ".json",
                                                      body: p2Body, now: now))
        let laptopIntro = try makeComputerIntro(computer: laptop, members: [recLaptop, removedDesk, recP1, recP2],
                                                since: now - 500, at: now - 500)

        // Even when Phone 2's stale introduction arrives before Laptop's, desk stays removed on both phones.
        list1.resolveCloud([p2Intro, laptopIntro], own: phone1.id, now: now)
        list2.resolveCloud([p2Intro, laptopIntro], own: phone2.id, now: now)
        XCTAssertEqual(list1.records[desk.id]?.live, false)
        XCTAssertEqual(list2.records[desk.id]?.live, false)
        XCTAssertEqual(Set(list1.wire.filter(\.live).map(\.id)), [laptop.id, phone1.id, phone2.id])
        XCTAssertEqual(Set(list2.wire.filter(\.live).map(\.id)), [laptop.id, phone1.id, phone2.id])

        // Desk can come back by its own sign-in after the removal.
        let rejoinSince = now + 1_000
        var deskBack = try makeComputerMember(desk, os: "linux", name: "Desk",
                                              addrs: ["192.168.1.11"], port: 47615,
                                              signer: desk, addStamp: LibraryClock.at(rejoinSince, 0, desk.id),
                                              profileStamp: LibraryClock.at(rejoinSince, 1, desk.id))
        deskBack.removed = removedDesk.removed
        let deskIntro = try makeComputerIntro(computer: desk, members: [deskBack], since: rejoinSince, at: rejoinSince)
        list1.resolveCloud([p2Intro, laptopIntro, deskIntro], own: phone1.id, now: rejoinSince)
        list2.resolveCloud([p2Intro, laptopIntro, deskIntro], own: phone2.id, now: rejoinSince)
        XCTAssertEqual(list1.records[desk.id]?.live, true)
        XCTAssertEqual(list2.records[desk.id]?.live, true)
        XCTAssertEqual(list1.wire.filter(\.live).count, 4)
    }

    func testLongAbsentPairedOnlyDeviceMeetsGroupMovedToGoogle() throws {
        // Case 10: paired phone goes offline for 60 days while laptop and desk move to Google,
        // rename laptop, and add a tablet. Phone returns over LAN and then signs in cleanly.
        let laptop = try TestCert.makeP256()
        let desk = try TestCert.makeP256()
        let phone = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let tablet = PhoneIdentity(privateKey: P256.Signing.PrivateKey())
        let start = LibraryClock.wallTime() - 60 * 86_400_000

        let recLaptop = try makeComputerMember(laptop, os: "windows", name: "Laptop",
                                               addrs: ["192.168.1.10"], port: 47615,
                                               signer: laptop, addStamp: LibraryClock.at(start, 0, laptop.id),
                                               profileStamp: LibraryClock.at(start, 1, laptop.id))
        let recDesk = try makeComputerMember(desk, os: "macos", name: "Desk",
                                             addrs: ["192.168.1.11"], port: 47615,
                                             signer: laptop, addStamp: LibraryClock.at(start, 2, laptop.id),
                                             profileStamp: LibraryClock.at(start, 3, laptop.id))
        let recPhone = try makePhoneMember(phone, os: "ios", name: "My iPhone",
                                           signer: laptop, addStamp: LibraryClock.at(start, 4, laptop.id),
                                           profileStamp: LibraryClock.at(start, 5, laptop.id))

        var phoneList = DeviceList()
        try phoneList.acceptPairing([recLaptop, recDesk, recPhone], selfRecord: recPhone,
                                    serverID: laptop.id, phoneID: phone.id, now: start)

        // 60 days later, laptop renamed itself and admitted tablet on Google.
        let later = LibraryClock.wallTime()
        var renamedLaptop = recLaptop
        let renameStamp = LibraryClock.at(later, 0, laptop.id)
        renamedLaptop.name = Field(v: "Laptop Pro", t: renameStamp)
        renamedLaptop.profile = DeviceMember.Attestation(by: laptop.id, t: renameStamp,
                                                         sig: try laptop.sign(renamedLaptop.profileInput(stamp: renameStamp)))
        let recTablet = try makePhoneMember(tablet, os: "android", name: "Tablet",
                                            signer: laptop, addStamp: LibraryClock.at(later, 1, laptop.id),
                                            profileStamp: LibraryClock.at(later, 2, laptop.id))
        let groupAfter = [renamedLaptop, recDesk, recPhone, recTablet]

        // Phone meets laptop over LAN first, then signs in to Google.
        phoneList.merge(groupAfter, sender: laptop.id, now: later)
        XCTAssertEqual(phoneList.records[laptop.id]?.name.v, "Laptop Pro")
        XCTAssertEqual(Set(phoneList.wire.filter(\.live).map(\.id)), [laptop.id, desk.id, phone.id, tablet.id])

        _ = try phoneList.cloudSignIn(identity: phone, name: "My iPhone", now: later + 1_000, explicit: true)
        let laptopIntro = try makeComputerIntro(computer: laptop, members: groupAfter, since: later, at: later)
        phoneList.resolveCloud([laptopIntro], own: phone.id, now: later + 1_000)
        XCTAssertEqual(Set(phoneList.wire.filter(\.live).map(\.id)), [laptop.id, desk.id, phone.id, tablet.id])
        XCTAssertEqual(phoneList.wire.filter(\.live).count, 4)
    }

    private func makeComputerIntro(computer: TestCert.ComputerIdentity, members: [DeviceMember],
                                   since: Int64, at: Int64) throws -> CloudIntroduction {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        let array = try encoder.encode(members)
        let hash = hex(SHA256.hash(data: array))
        let sig = try computer.sign("slipstream-device/1\n\(computer.id)\n\(since)\n\(at)\n\(hash)")
        var body = Data("{\"v\":1,\"id\":\"\(computer.id)\",\"since\":\(since),\"at\":\(at),\"members\":".utf8)
        body.append(array)
        body.append(Data(",\"sig\":\"\(sig)\"}".utf8))
        let key = CloudIntroduction.prefix + computer.id + "/" + CloudWire.id() + ".json"
        return try XCTUnwrap(CloudIntroduction(key: key, body: body, now: at))
    }

    private func seedComputerIntro(_ fake: FakeDrive, computer: TestCert.ComputerIdentity,
                                   members: [DeviceMember], since: Int64, at: Int64,
                                   changed: Bool = false) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        let array = try encoder.encode(members)
        let hash = hex(SHA256.hash(data: array))
        let sig = try computer.sign("slipstream-device/1\n\(computer.id)\n\(since)\n\(at)\n\(hash)")
        var body = Data("{\"v\":1,\"id\":\"\(computer.id)\",\"since\":\(since),\"at\":\(at),\"members\":".utf8)
        body.append(array)
        body.append(Data(",\"sig\":\"\(sig)\"}".utf8))
        let key = CloudIntroduction.prefix + computer.id + "/" + CloudWire.id() + ".json"
        try fake.seed(key, body, changed: changed)
    }

    // MARK: - Helpers

    private func makeDisk() throws -> Disk {
        try Disk(root: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
    }

    private func makeComputerMember(_ computer: TestCert.ComputerIdentity, os: String, name: String,
                                    addrs: [String], port: Int, signer: TestCert.ComputerIdentity,
                                    addStamp: String, profileStamp: String) throws -> DeviceMember {
        let addSig = try signer.sign(DeviceMember.additionInput(id: computer.id, kind: "computer", stamp: addStamp))
        var member = DeviceMember(id: computer.id, kind: "computer", os: os, key: computer.keyBase64,
                                  name: Field(v: name, t: profileStamp), addrs: addrs, port: port,
                                  added: .init(by: signer.id, t: addStamp, sig: addSig))
        let profSig = try signer.sign(member.profileInput(stamp: profileStamp))
        member.profile = .init(by: signer.id, t: profileStamp, sig: profSig)
        return member
    }

    private func makePhoneMember(_ phone: PhoneIdentity, os: String, name: String,
                                 signer: TestCert.ComputerIdentity, addStamp: String, profileStamp: String,
                                 push: PushRegistration? = nil) throws -> DeviceMember {
        let addSig = try signer.sign(DeviceMember.additionInput(id: phone.id, kind: "phone", stamp: addStamp))
        var member = DeviceMember(id: phone.id, kind: "phone", os: os, key: phone.publicKey.base64EncodedString(),
                                  name: Field(v: name, t: profileStamp), addrs: [], port: 0, push: push,
                                  added: .init(by: signer.id, t: addStamp, sig: addSig))
        let profSig = try signer.sign(member.profileInput(stamp: profileStamp))
        member.profile = .init(by: signer.id, t: profileStamp, sig: profSig)
        return member
    }
}

private extension LibraryStore {
    func everything(after revision: Int64) throws -> (Int64, [LibraryCollection], [Slipstream.LibraryItem]) {
        var rest = try outgoing(after: revision)
        let (collections, items) = try nextPage(&rest, limit: .max, maxBytes: .max / 2)
        return (rest.revision, collections, items)
    }
}
