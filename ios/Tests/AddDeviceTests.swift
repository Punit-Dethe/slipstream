import CryptoKit
import Foundation
import XCTest
@testable import Slipstream

final class AddDeviceTests: XCTestCase {
    private struct Fixture: Decodable {
        struct CodeCase: Decodable {
            let input: String
            let normalized: String?
        }
        struct ClearPayload: Decodable {
            let plain: String
            let padded: String
            let b: String
        }
        struct SealedPayload: Decodable {
            let from: String
            let to: String?
            let nonce: String
            let plain: String
            let b: String
        }
        struct Payloads: Decodable {
            let clear: ClearPayload
            let scan_broadcast: SealedPayload
            let scan_reply: SealedPayload
        }
        struct QR: Decodable {
            let fingerprint: String
            let offer: String
            let name: String
            let addrs: [String]
            let port: Int
            let meeting: String
            let uri: String
            let custom_port: Int
            let custom_port_uri: String
            let invalid: [String]
        }

        let v: Int
        let codes: [CodeCase]
        let meeting: String
        let room_secret: String
        let room: String
        let mdns_add: String
        let offer: String
        let scan_seal_key: String
        let payloads: Payloads
        let qr: QR
    }

    private func loadFixture() throws -> Fixture {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "add_device", withExtension: "json"))
        return try JSONDecoder().decode(Fixture.self, from: Data(contentsOf: url))
    }

    func testSharedAddDeviceFixtureVectors() throws {
        let fixture = try loadFixture()
        XCTAssertEqual(fixture.v, 1)

        for codeCase in fixture.codes {
            XCTAssertEqual(Pairing.normalizeAddCode(codeCase.input), codeCase.normalized, "input=\(codeCase.input)")
        }

        let secret = PhoneInvitation.roomSecret(fixture.meeting)
        XCTAssertEqual(secret, fixture.room_secret)
        XCTAssertEqual(CloudWire.hash(secret), fixture.room)
        XCTAssertEqual(PhoneInvitation.mdnsAddMarker(secret), fixture.mdns_add)
        XCTAssertEqual(PhoneInvitation.scanSealKey(fixture.offer).base64EncodedString(), fixture.scan_seal_key)

        XCTAssertEqual(PhoneInvitation.encodeClear(fixture.payloads.clear.plain), fixture.payloads.clear.b)
        XCTAssertEqual(PhoneInvitation.decodeClear(fixture.payloads.clear.b), fixture.payloads.clear.plain)

        let sb = fixture.payloads.scan_broadcast
        let sbNonce = try AES.GCM.Nonce(data: try XCTUnwrap(Data(base64Encoded: sb.nonce)))
        let sbPlain = Data(sb.plain.utf8)
        XCTAssertEqual(
            try PhoneInvitation.sealType2(offer: fixture.offer, from: sb.from, to: nil, plain: sbPlain, nonce: sbNonce),
            sb.b
        )
        XCTAssertEqual(PhoneInvitation.openType2(offer: fixture.offer, from: sb.from, to: nil, encoded: sb.b), sbPlain)
        XCTAssertNil(PhoneInvitation.openType2(offer: fixture.offer, from: String(repeating: "0", count: 32), to: nil, encoded: sb.b))
        XCTAssertNil(PhoneInvitation.openType2(offer: fixture.offer, from: sb.from, to: String(repeating: "0", count: 32), encoded: sb.b))
        XCTAssertNil(PhoneInvitation.openType2(offer: "wrong-offer", from: sb.from, to: nil, encoded: sb.b))

        let sr = fixture.payloads.scan_reply
        let srNonce = try AES.GCM.Nonce(data: try XCTUnwrap(Data(base64Encoded: sr.nonce)))
        let srPlain = Data(sr.plain.utf8)
        XCTAssertEqual(
            try PhoneInvitation.sealType2(offer: fixture.offer, from: sr.from, to: sr.to, plain: srPlain, nonce: srNonce),
            sr.b
        )
        XCTAssertEqual(PhoneInvitation.openType2(offer: fixture.offer, from: sr.from, to: sr.to, encoded: sr.b), srPlain)
        XCTAssertNil(PhoneInvitation.openType2(offer: fixture.offer, from: sr.from, to: nil, encoded: sr.b))
        XCTAssertNil(PhoneInvitation.openType2(offer: fixture.offer, from: String(repeating: "0", count: 32), to: sr.to, encoded: sr.b))
        XCTAssertNil(PhoneInvitation.openType2(offer: "wrong-offer", from: sr.from, to: sr.to, encoded: sr.b))

        let parsed = try XCTUnwrap(Pairing.parse(fixture.qr.uri))
        XCTAssertEqual(parsed.fingerprint, fixture.qr.fingerprint)
        XCTAssertEqual(parsed.offer, fixture.qr.offer)
        XCTAssertEqual(parsed.pcName, fixture.qr.name)
        XCTAssertEqual(parsed.addresses, fixture.qr.addrs)
        XCTAssertEqual(parsed.port, fixture.qr.port)
        XCTAssertEqual(parsed.meeting, fixture.qr.meeting)

        let custom = try XCTUnwrap(Pairing.parse(fixture.qr.custom_port_uri))
        XCTAssertEqual(custom.port, fixture.qr.custom_port)

        for bad in fixture.qr.invalid {
            XCTAssertNil(Pairing.parse(bad), "should reject invalid QR: \(bad)")
        }
    }

    @MainActor
    func testPhoneInvitationThroughHubRetriesIgnoresHostileFramesAndMapsRefusals() async throws {
        let fixture = try loadFixture()
        let pairing = try XCTUnwrap(Pairing.parse(fixture.qr.uri))
        let offer = try XCTUnwrap(pairing.offer)
        let endpoint = try XCTUnwrap(HubClient.endpoint("https://hub.example.invalid"))
        let hostAddr = String(repeating: "b", count: 32)
        let request = Data(#"{"pair_token":"\#(offer)","device_name":"Alex iPhone","kind":"phone","os":"ios"}"#.utf8)

        // 1. First send dropped + hostile/tampered frames injected -> succeeds on retry.
        var sendCount = 0
        var seenAuth: String?
        let okAnswer = try await PhoneInvitation.enrollThroughHub(
            pairing,
            request: request,
            endpoint: endpoint,
            connect: { req in
                seenAuth = req.value(forHTTPHeaderField: "Authorization")
                let phoneAddr = req.value(forHTTPHeaderField: "X-Slipstream-Address") ?? ""
                return FakeInvitationSocket { text, enqueue in
                    XCTAssertFalse(text.contains("Alex iPhone"))
                    XCTAssertFalse(text.contains(offer))
                    let frame = try JSONDecoder().decode(HubFrame.self, from: Data(text.utf8))
                    XCTAssertEqual(frame.t, "msg")
                    XCTAssertNil(frame.to)
                    let opened = try XCTUnwrap(PhoneInvitation.openType2(offer: offer, from: phoneAddr, to: nil, encoded: try XCTUnwrap(frame.b)))
                    let openedText = String(decoding: opened, as: UTF8.self)
                    XCTAssertTrue(openedText.contains("\"k\":\"pair\""))

                    sendCount += 1
                    if sendCount == 1 {
                        let wrongKey = try PhoneInvitation.sealType2(
                            offer: "wrong-offer", from: hostAddr, to: phoneAddr,
                            plain: Data(#"{"k":"paired","status":409,"body":{"error":"account_conflict"}}"#.utf8)
                        )
                        let wrongTo = try PhoneInvitation.sealType2(
                            offer: offer, from: hostAddr, to: String(repeating: "0", count: 32),
                            plain: Data(#"{"k":"paired","status":409,"body":{"error":"account_conflict"}}"#.utf8)
                        )
                        let clearJunk = PhoneInvitation.encodeClear(#"{"k":"paired","status":200,"body":{}}"#)
                        enqueue(HubFrame(t: "msg", from: hostAddr, to: phoneAddr, b: wrongKey))
                        enqueue(HubFrame(t: "msg", from: hostAddr, to: phoneAddr, b: wrongTo))
                        enqueue(HubFrame(t: "msg", from: hostAddr, to: phoneAddr, b: clearJunk))
                        return
                    }
                    let replyPlain = Data(#"{"k":"paired","status":200,"body":{"pc_name":"Studio PC","addrs":["192.168.1.5"]}}"#.utf8)
                    let sealed = try PhoneInvitation.sealType2(offer: offer, from: hostAddr, to: phoneAddr, plain: replyPlain)
                    enqueue(HubFrame(t: "msg", from: hostAddr, to: phoneAddr, b: sealed))
                }
            },
            timeout: .seconds(4),
            retry: .milliseconds(60)
        )
        XCTAssertEqual(seenAuth, "Bearer " + fixture.room_secret)
        XCTAssertGreaterThanOrEqual(sendCount, 2)
        if case .reply(let receipt, let remote) = okAnswer {
            XCTAssertTrue(remote)
            XCTAssertEqual(receipt.pc_name, "Studio PC")
        } else {
            XCTFail("Expected .reply")
        }

        // 2. 409 account_conflict -> .refused
        let conflictAnswer = try await PhoneInvitation.enrollThroughHub(
            pairing,
            request: request,
            endpoint: endpoint,
            connect: { req in
                let phoneAddr = req.value(forHTTPHeaderField: "X-Slipstream-Address") ?? ""
                return FakeInvitationSocket { _, enqueue in
                    let plain = Data(#"{"k":"paired","status":409,"body":{"error":"account_conflict"}}"#.utf8)
                    let sealed = try PhoneInvitation.sealType2(offer: offer, from: hostAddr, to: phoneAddr, plain: plain)
                    enqueue(HubFrame(t: "msg", from: hostAddr, to: phoneAddr, b: sealed))
                }
            },
            timeout: .seconds(2),
            retry: .milliseconds(80)
        )
        if case .refused(let err) = conflictAnswer {
            XCTAssertEqual(err.status, 409)
            XCTAssertEqual(err.code, "account_conflict")
        } else {
            XCTFail("Expected 409 account_conflict refusal")
        }

        // 3. 410 offer_closed -> .refused
        let closedAnswer = try await PhoneInvitation.enrollThroughHub(
            pairing,
            request: request,
            endpoint: endpoint,
            connect: { req in
                let phoneAddr = req.value(forHTTPHeaderField: "X-Slipstream-Address") ?? ""
                return FakeInvitationSocket { _, enqueue in
                    let plain = Data(#"{"k":"paired","status":410,"body":{"error":"offer_closed"}}"#.utf8)
                    let sealed = try PhoneInvitation.sealType2(offer: offer, from: hostAddr, to: phoneAddr, plain: plain)
                    enqueue(HubFrame(t: "msg", from: hostAddr, to: phoneAddr, b: sealed))
                }
            },
            timeout: .seconds(2),
            retry: .milliseconds(80)
        )
        if case .refused(let err) = closedAnswer {
            XCTAssertEqual(err.status, 410)
            XCTAssertEqual(err.code, "offer_closed")
        } else {
            XCTFail("Expected 410 offer_closed refusal")
        }
    }

    func testPairingConflictsDetectsDifferentGoogleAccounts() {
        let ownKey = P256.Signing.PrivateKey()
        let ownPub = ownKey.publicKey.derRepresentation
        let ownID = hex(SHA256.hash(data: ownPub))
        let stamp = "019773f00000-0001-\(ownID.prefix(16))"
        let selfProof = DeviceMember.Attestation(by: ownID, t: stamp, sig: "")
        var list = DeviceList()
        list.records[ownID] = DeviceMember(
            id: ownID, kind: "phone", os: "ios", key: ownPub.base64EncodedString(),
            name: Field(v: "iPhone", t: stamp), addrs: [], port: 0, added: selfProof
        )
        list.setAccount(DeviceAccount.digest("work-acct"), own: ownID, now: 1_750_000_000_000)

        let anchor = String(repeating: "a", count: 64)
        let anchorStamp = "019773f00064-0001-\(anchor.prefix(16))"
        XCTAssertTrue(list.pairingConflicts(
            incomingMembers: [],
            incomingAccounts: [anchor: DeviceAccount(v: DeviceAccount.digest("personal-acct"), t: anchorStamp)],
            anchorID: anchor
        ))
        XCTAssertFalse(list.pairingConflicts(
            incomingMembers: [],
            incomingAccounts: [anchor: DeviceAccount(v: DeviceAccount.digest("work-acct"), t: anchorStamp)],
            anchorID: anchor
        ))
        XCTAssertFalse(list.pairingConflicts(
            incomingMembers: [],
            incomingAccounts: [:],
            anchorID: anchor
        ))
    }
}

@MainActor
private final class FakeInvitationSocket: HubSocket {
    var closeCode = 0
    private var pending: [String] = []
    private var reader: CheckedContinuation<String?, Error>?
    private let onSend: (String, (HubFrame) -> Void) throws -> Void

    init(onSend: @escaping (String, (HubFrame) -> Void) throws -> Void) {
        self.onSend = onSend
        enqueue(HubFrame(t: "hello", v: 1, now: 1_770_000_000_000, online: []))
    }

    private func enqueue(_ frame: HubFrame) {
        guard closeCode == 0, let data = try? JSONEncoder().encode(frame) else { return }
        let text = String(decoding: data, as: UTF8.self)
        if let reader {
            self.reader = nil
            reader.resume(returning: text)
        } else {
            pending.append(text)
        }
    }

    func receive() async throws -> String? {
        if closeCode != 0 { throw CancellationError() }
        if !pending.isEmpty { return pending.removeFirst() }
        return try await withCheckedThrowingContinuation { reader = $0 }
    }

    func send(_ text: String) async throws {
        guard closeCode == 0 else { throw CancellationError() }
        try onSend(text) { [weak self] frame in self?.enqueue(frame) }
    }

    func ping(_ reply: @escaping (Bool) -> Void) { reply(closeCode == 0) }

    func close() {
        guard closeCode == 0 else { return }
        closeCode = 1001
        let waiting = reader
        reader = nil
        waiting?.resume(throwing: CancellationError())
    }
}
