import CryptoKit
import Foundation
import Security

@MainActor
private final class InvitationSignal {
    private var done = false
    private var waiter: CheckedContinuation<Void, Never>?

    func fire() {
        guard !done else { return }
        done = true
        waiter?.resume()
        waiter = nil
    }

    private func suspend() async {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            if done {
                continuation.resume()
            } else {
                waiter = continuation
            }
        }
    }

    func wait(timeout: Duration) async {
        if done { return }
        let timer = Task { @MainActor [weak self] in
            try? await Task.sleep(for: timeout)
            self?.fire()
        }
        defer { timer.cancel() }
        await withTaskCancellationHandler {
            await self.suspend()
        } onCancel: {
            Task { @MainActor [weak self] in self?.fire() }
        }
    }
}

/// A phone presents the scanned offer through pinned LAN TLS or through the temporary room.
@MainActor
enum PhoneInvitation {
    enum Answer {
        case reply(Enrollment, remote: Bool)
        case refused(LANError)
        case unavailable
    }

    private struct ErrorBody: Decodable {
        let error: String?
    }

    private struct Reply: Decodable {
        let k: String
        let status: Int
        let body: Lossy<Enrollment>?
        let errorBody: Lossy<ErrorBody>?

        private enum CodingKeys: String, CodingKey { case k, status, body }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            k = try c.decode(String.self, forKey: .k)
            status = try c.decode(Int.self, forKey: .status)
            body = try c.decodeIfPresent(Lossy<Enrollment>.self, forKey: .body)
            errorBody = try c.decodeIfPresent(Lossy<ErrorBody>.self, forKey: .body)
        }
    }

    nonisolated static func roomSecret(_ meeting: String) -> String {
        hmac("slipstream-add/1", "room\n" + meeting).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    nonisolated static func mdnsAddMarker(_ roomSecret: String) -> String {
        String(CloudWire.hash(roomSecret).prefix(16))
    }

    nonisolated static func scanSealKey(_ offer: String) -> Data {
        hmac(offer, "slipstream-add/1 seal")
    }

    nonisolated static func encodeClear(_ json: String) -> String {
        var body = Data([0])
        let raw = Data(json.utf8)
        body.append(raw)
        if raw.count < 40 {
            body.append(Data(repeating: 0x20, count: 40 - raw.count))
        }
        return body.base64EncodedString()
    }

    nonisolated static func decodeClear(_ encoded: String) -> String? {
        guard let bytes = Data(base64Encoded: encoded),
              bytes.count >= 41, bytes.count <= HubMessage.recordLimit + 1,
              bytes.first == 0,
              let text = String(data: bytes.dropFirst(), encoding: .utf8) else { return nil }
        return text.trimmingCharacters(in: .whitespaces)
    }

    nonisolated static func sealType2(
        offer: String,
        from: String,
        to: String?,
        plain: Data,
        nonce: AES.GCM.Nonce? = nil
    ) throws -> String {
        let key = SymmetricKey(data: scanSealKey(offer))
        let box = try AES.GCM.seal(plain, using: key, nonce: nonce, authenticating: aad(from, to ?? "*"))
        guard let combined = box.combined else { throw LANError(status: 0, code: "offer_unreachable") }
        var body = Data([2])
        body.append(combined)
        return body.base64EncodedString()
    }

    nonisolated static func openType2(offer: String, from: String, to: String?, encoded: String) -> Data? {
        guard let bytes = Data(base64Encoded: encoded),
              bytes.count >= 29, bytes.count <= HubMessage.recordLimit + 29,
              bytes.first == 2,
              let box = try? AES.GCM.SealedBox(combined: bytes.dropFirst()),
              let plain = try? AES.GCM.open(
                  box,
                  using: SymmetricKey(data: scanSealKey(offer)),
                  authenticating: aad(from, to ?? "*")
              ),
              plain.count <= HubMessage.recordLimit else { return nil }
        return plain
    }

    static func enroll(_ pairing: Pairing, name: String) async throws -> (Pairing, Bool) {
        let identity = try PhoneIdentity.load()
        let request = try JSONSerialization.data(withJSONObject: LAN.enrollmentFields(
            pairing: pairing, name: name, identity: identity
        ))
        let networks = Subnet.interfaces()
        let candidates = MDNSMatch.orderCandidates(mdns: [], storedHosts: pairing.addresses,
                                                   defaultPort: pairing.port, subnets: networks)
        let lanDone = InvitationSignal()
        let answer = try await withThrowingTaskGroup(of: Answer.self) { group in
            if !candidates.isEmpty {
                group.addTask {
                    do {
                        let result = try await withThrowingTaskGroup(of: Answer.self) { lanGroup in
                            for endpoint in candidates.prefix(4) {
                                lanGroup.addTask {
                                    try await Self.onLAN(pairing, endpoint: endpoint, name: name, request: request)
                                }
                            }
                            while let result = try await lanGroup.next() {
                                if case .unavailable = result { continue }
                                lanGroup.cancelAll()
                                return result
                            }
                            return .unavailable
                        }
                        await lanDone.fire()
                        return result
                    } catch {
                        await lanDone.fire()
                        throw error
                    }
                }
            }
            group.addTask {
                if !candidates.isEmpty {
                    await lanDone.wait(timeout: .milliseconds(1500))
                    try Task.checkCancellation()
                }
                return try await Self.onHub(pairing, request: request)
            }
            while let answer = try await group.next() {
                if case .unavailable = answer { continue }
                group.cancelAll()
                return answer
            }
            return .unavailable
        }
        switch answer {
        case .reply(let reply, let remote):
            guard var joined = try reply.installGroup(pairing, identity: identity) else {
                throw LANError(status: 0, code: "invalid_device_list")
            }
            joined.pcName = reply.pc_name ?? pairing.pcName
            joined.addresses = unique((reply.addrs ?? []) + pairing.addresses)
            return (joined, remote)
        case .refused(let error): throw error
        case .unavailable: throw LANError(status: 0, code: "offer_unreachable")
        }
    }

    private static func onLAN(_ pairing: Pairing, endpoint: LANEndpoint, name: String, request: Data) async throws -> Answer {
        var target = pairing
        target.port = endpoint.port
        let lan = LAN(host: endpoint.host, pairing: target, name: name, probe: true)
        do {
            let data = try await lan.payload("pair", method: "POST", body: request, authenticated: false)
            return .reply(try JSONDecoder().decode(Enrollment.self, from: data), remote: false)
        } catch let error as LANError where ["account_conflict", "offer_closed", "invalid_pair_token"].contains(error.code) {
            return .refused(error)
        } catch {
            try Task.checkCancellation()
            return .unavailable
        }
    }

    private static func onHub(_ pairing: Pairing, request: Data) async throws -> Answer {
        let config = Bundle.main.object(forInfoDictionaryKey: "SlipstreamHubURL") as? String ?? ""
        guard let endpoint = HubClient.endpoint(config) else { return .unavailable }
        return try await enrollThroughHub(pairing, request: request, endpoint: endpoint)
    }

    static func enrollThroughHub(
        _ pairing: Pairing,
        request: Data,
        endpoint: URL,
        connect: HubClient.Connect? = nil,
        timeout: Duration = .seconds(6),
        retry: Duration = .milliseconds(500)
    ) async throws -> Answer {
        guard let meeting = pairing.meeting, let offer = pairing.offer else {
            return .unavailable
        }
        let room = roomSecret(meeting)
        let address = randomAddress()
        var auth = URLRequest(url: endpoint)
        auth.setValue("Bearer " + room, forHTTPHeaderField: "Authorization")
        auth.setValue(address, forHTTPHeaderField: "X-Slipstream-Address")
        let socket = (connect ?? { URLSessionHubSocket($0) })(auth)
        let deadline = Task { @MainActor in
            do { try await Task.sleep(for: timeout) } catch { return }
            socket.close()
        }
        defer { deadline.cancel(); socket.close() }
        return try await withTaskCancellationHandler {
            do {
                guard let text = try await socket.receive(),
                      let hello = try? JSONDecoder().decode(HubFrame.self, from: Data(text.utf8)),
                      hello.t == "hello", hello.v == 1 else { return .unavailable }
                var plain = Data("{\"k\":\"pair\",\"body\":".utf8)
                plain.append(request)
                plain.append(125)
                guard plain.count <= HubMessage.recordLimit else {
                    plain.resetBytes(in: 0..<plain.count)
                    return .unavailable
                }
                let sealed = try sealType2(offer: offer, from: address, to: nil, plain: plain)
                plain.resetBytes(in: 0..<plain.count)
                let frame = HubFrame(t: "msg", b: sealed)
                let encoded = try JSONEncoder().encode(frame)
                let outgoing = String(decoding: encoded, as: UTF8.self)
                let resending = Task { @MainActor in
                    while !Task.isCancelled {
                        do {
                            try await socket.send(outgoing)
                            try await Task.sleep(for: retry)
                        } catch { return }
                    }
                }
                defer { resending.cancel() }
                while let text = try await socket.receive() {
                    try Task.checkCancellation()
                    guard let frame = try? JSONDecoder().decode(HubFrame.self, from: Data(text.utf8)),
                          frame.t == "msg", frame.to == address, let from = frame.from, from != address,
                          CloudWire.isHex(from[...], 32), let payload = frame.b,
                          let opened = openType2(offer: offer, from: from, to: address, encoded: payload),
                          let reply = try? JSONDecoder().decode(Reply.self, from: opened),
                          reply.k == "paired" else { continue }
                    if reply.status == 200, let receipt = reply.body?.value {
                        return .reply(receipt, remote: true)
                    }
                    let fallback = reply.status == 409 ? "account_conflict"
                        : ((reply.status == 410 || reply.status == 401) ? "offer_closed" : "http_error")
                    let code = reply.errorBody?.value?.error ?? fallback
                    return .refused(LANError(status: reply.status, code: code))
                }
                return .unavailable
            } catch {
                try Task.checkCancellation()
                return .unavailable
            }
        } onCancel: { Task { @MainActor in socket.close() } }
    }

    private nonisolated static func randomAddress() -> String {
        var bytes = [UInt8](repeating: 0, count: 16)
        if SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes) == errSecSuccess {
            return hex(bytes)
        }
        return UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
    }

    private nonisolated static func hmac(_ key: String, _ message: String) -> Data {
        Data(HMAC<SHA256>.authenticationCode(for: Data(message.utf8), using: SymmetricKey(data: Data(key.utf8))))
    }

    private nonisolated static func aad(_ from: String, _ to: String) -> Data {
        Data("slipstream-add/1\n\(from)\n\(to)".utf8)
    }
}
