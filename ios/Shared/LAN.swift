import CryptoKit
import Darwin
import Foundation
import Network
import Security

struct LANError: LocalizedError {
    var status: Int
    var code: String
    var errorDescription: String? {
        switch code {
        case "device_revoked": "This iPhone is no longer connected to your computer. Open Add a device there and scan the new code."
        case "removed": "This iPhone was removed. Scan the code on any of your computers to join again."
        case "account_conflict": "These devices use different Google accounts. Sign in with the same one on both."
        case "invalid_pair_token", "offer_closed": "That code is no longer shown. Open Add a device on the other computer again."
        case "wrong_time": "The date is wrong on this phone or on the computer. Correct it, then try again."
        case "key_kept": "The device was removed, but for now it can still reach your other devices over the internet. Slipstream keeps trying to end that."
        case "too_large": "This item is too large for a collection (50 MB at most)."
        case "offline": "Couldn't reach your computer. Check that it's on and on the same Wi-Fi."
        case "offer_unreachable": "Couldn't reach the other device. Check the internet connection, or connect both to the same Wi-Fi."
        case "storage": "This phone is low on space. Free some up, then try again."
        case "integrity": "This file didn't arrive complete. Try again."
        default: "That didn't work. Try again."
        }
    }

    var permanent: Bool { [400, 403, 404, 411, 413, 415, 422].contains(status) }
}

private func verifyPinnedServerTrust(
    _ challenge: URLAuthenticationChallenge,
    fingerprint: String,
    completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
) {
    guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust,
          let trust = challenge.protectionSpace.serverTrust,
          let leaf = (SecTrustCopyCertificateChain(trust) as? [SecCertificate])?.first,
          hex(SHA256.hash(data: SecCertificateCopyData(leaf) as Data)) == fingerprint else {
        completionHandler(.cancelAuthenticationChallenge, nil)
        return
    }
    completionHandler(.useCredential, URLCredential(trust: trust))
}

private final class PinDelegate: NSObject, URLSessionTaskDelegate {
    let fingerprint: String

    init(_ fingerprint: String) { self.fingerprint = fingerprint }

    func urlSession(_ session: URLSession, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        verifyPinnedServerTrust(challenge, fingerprint: fingerprint, completionHandler: completionHandler)
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

enum DownloadResumePolicy {
    enum Action: Equatable {
        case append(offset: Int64)
        case overwrite
        case invalidResume
    }

    static func decide(
        statusCode: Int,
        offset: Int64,
        expectedSize: Int64?,
        expectedEtag: String?,
        contentRange: String?,
        responseEtag: String?
    ) -> Action {
        if statusCode == 206 {
            guard offset > 0, let expectedSize,
                  contentRange == "bytes \(offset)-\(expectedSize - 1)/\(expectedSize)" else {
                return .invalidResume
            }
            if let expectedEtag {
                let normalized = responseEtag?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                guard normalized == "\"\(expectedEtag.lowercased())\"" else {
                    return .invalidResume
                }
            }
            return .append(offset: offset)
        }
        return .overwrite
    }
}

private func checkHTTPResponse(_ response: URLResponse, body: Data) throws -> HTTPURLResponse {
    guard let http = response as? HTTPURLResponse else { throw LANError(status: 0, code: "offline") }
    guard (200...299).contains(http.statusCode) else {
        let error = (try? JSONSerialization.jsonObject(with: body)) as? [String: String]
        throw LANError(status: http.statusCode, code: error?["error"] ?? "http_error")
    }
    return http
}

private func isOutOfSpaceError(_ error: Error) -> Bool {
    let ns = error as NSError
    if ns.domain == NSCocoaErrorDomain && ns.code == NSFileWriteOutOfSpaceError { return true }
    if ns.domain == NSPOSIXErrorDomain && ns.code == Int(ENOSPC) { return true }
    return false
}

// Streams URLSession data chunks straight into the partial file without byte-by-byte iteration
// or whole-file buffering, preserving Range/ETag resume checks, size limits, and cancellation.
private final class StreamDownloadDelegate: NSObject, URLSessionDataDelegate {
    private static let maxErrorBodyBytes = 4096

    private let fingerprint: String
    private let partial: URL
    private let offset: Int64
    private let etag: String?
    private let expectedSize: Int64?

    private let lock = NSLock()
    private var task: URLSessionDataTask?
    private var continuation: CheckedContinuation<HTTPURLResponse, Error>?
    private var httpResponse: HTTPURLResponse?
    private var handle: FileHandle?
    private var writtenLength: Int64 = 0
    private var isErrorBody = false
    private var errorBody = Data()
    private var finished = false
    private var cancelled = false

    init(fingerprint: String, partial: URL, offset: Int64, etag: String?, expectedSize: Int64?) {
        self.fingerprint = fingerprint
        self.partial = partial
        self.offset = offset
        self.etag = etag
        self.expectedSize = expectedSize
    }

    func start(task: URLSessionDataTask, continuation: CheckedContinuation<HTTPURLResponse, Error>) {
        var alreadyCancelled = false
        lock.lock()
        if cancelled || finished {
            finished = true
            alreadyCancelled = true
        } else {
            self.task = task
            self.continuation = continuation
        }
        lock.unlock()

        if alreadyCancelled {
            continuation.resume(throwing: CancellationError())
        } else {
            task.resume()
        }
    }

    func cancel() {
        var taskToCancel: URLSessionDataTask?
        var contToFail: CheckedContinuation<HTTPURLResponse, Error>?

        lock.lock()
        cancelled = true
        if !finished {
            finished = true
            taskToCancel = task
            task = nil
            contToFail = continuation
            continuation = nil
            try? handle?.close()
            handle = nil
        }
        lock.unlock()

        taskToCancel?.cancel()
        contToFail?.resume(throwing: CancellationError())
    }

    private func finish(with result: Result<HTTPURLResponse, Error>) -> URLSessionDataTask? {
        var cont: CheckedContinuation<HTTPURLResponse, Error>?
        var taskToCancel: URLSessionDataTask?

        lock.lock()
        if !finished {
            finished = true
            cont = continuation
            continuation = nil
            taskToCancel = task
            task = nil
            try? handle?.close()
            handle = nil
        }
        lock.unlock()

        if let cont {
            switch result {
            case .success(let http): cont.resume(returning: http)
            case .failure(let error): cont.resume(throwing: error)
            }
        }
        return taskToCancel
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        verifyPinnedServerTrust(challenge, fingerprint: fingerprint, completionHandler: completionHandler)
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse,
                    completionHandler: @escaping (URLSession.ResponseDisposition) -> Void) {
        var disposition: URLSession.ResponseDisposition = .allow
        var immediateError: Error?

        lock.lock()
        if finished || cancelled {
            disposition = .cancel
        } else if let http = response as? HTTPURLResponse {
            httpResponse = http
            if !(200...299).contains(http.statusCode) {
                isErrorBody = true
                errorBody.removeAll(keepingCapacity: true)
                disposition = .allow
            } else {
                let decision = DownloadResumePolicy.decide(
                    statusCode: http.statusCode,
                    offset: offset,
                    expectedSize: expectedSize,
                    expectedEtag: etag,
                    contentRange: http.value(forHTTPHeaderField: "Content-Range"),
                    responseEtag: http.value(forHTTPHeaderField: "ETag")
                )
                switch decision {
                case .invalidResume:
                    disposition = .cancel
                    immediateError = LANError(status: 416, code: "integrity")
                case .append(let resumeOffset):
                    do {
                        let fh = try FileHandle(forWritingTo: partial)
                        try fh.seek(toOffset: UInt64(resumeOffset))
                        handle = fh
                        writtenLength = resumeOffset
                        disposition = .allow
                    } catch {
                        disposition = .cancel
                        immediateError = isOutOfSpaceError(error) ? LANError(status: 0, code: "storage") : error
                    }
                case .overwrite:
                    do {
                        try Data().write(to: partial, options: .atomic)
                        let fh = try FileHandle(forWritingTo: partial)
                        handle = fh
                        writtenLength = 0
                        disposition = .allow
                    } catch {
                        disposition = .cancel
                        immediateError = isOutOfSpaceError(error) ? LANError(status: 0, code: "storage") : error
                    }
                }
            }
        } else {
            disposition = .cancel
            immediateError = LANError(status: 0, code: "offline")
        }
        lock.unlock()

        if let immediateError {
            _ = finish(with: .failure(immediateError))
        }
        completionHandler(disposition)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        if data.isEmpty { return }
        var failureToReport: Error?

        lock.lock()
        if !finished && !cancelled {
            if isErrorBody {
                let remaining = Self.maxErrorBodyBytes - errorBody.count
                if remaining > 0 {
                    errorBody.append(data.prefix(remaining))
                }
                if errorBody.count >= Self.maxErrorBodyBytes, let http = httpResponse {
                    do {
                        _ = try checkHTTPResponse(http, body: errorBody)
                    } catch {
                        failureToReport = error
                    }
                }
            } else if let fh = handle {
                let nextLength = writtenLength + Int64(data.count)
                if let expectedSize, nextLength > expectedSize {
                    failureToReport = LANError(status: 0, code: "integrity")
                } else {
                    do {
                        try fh.write(contentsOf: data)
                        writtenLength = nextLength
                    } catch {
                        failureToReport = isOutOfSpaceError(error) ? LANError(status: 0, code: "storage") : error
                    }
                }
            }
        }
        lock.unlock()

        if let failureToReport {
            let taskToCancel = finish(with: .failure(failureToReport))
            taskToCancel?.cancel()
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        var result: Result<HTTPURLResponse, Error>?

        lock.lock()
        if !finished {
            if cancelled {
                result = .failure(CancellationError())
            } else if isErrorBody, let http = httpResponse {
                do {
                    _ = try checkHTTPResponse(http, body: errorBody)
                    result = .failure(LANError(status: http.statusCode, code: "http_error"))
                } catch let checkedError {
                    result = .failure(checkedError)
                }
            } else if let error {
                result = .failure(error)
            } else if let http = httpResponse {
                if let expectedSize, writtenLength != expectedSize {
                    result = .failure(LANError(status: 0, code: "integrity"))
                } else {
                    result = .success(http)
                }
            } else {
                result = .failure(LANError(status: 0, code: "offline"))
            }
        }
        lock.unlock()

        if let result {
            _ = finish(with: result)
        }
    }
}

struct Hello: Decodable {
    var v: Int?
    var service, pc_name, device_id: String?
    var addrs: [String]?
    var quick_text: Bool?
    var multi_category: Bool?
}

struct Enrollment: Decodable {
    var device_id, lan_token: String?
    var pc_name: String?
    var addrs: [String]?
    var member: DeviceMember?
    var members: [DeviceMember]?
    var accounts: [String: DeviceAccount]?
    var hub: GroupHubKey?

    func installGroup(_ pairing: Pairing, identity: PhoneIdentity) throws -> Pairing? {
        guard member != nil || members != nil else { return nil }
        guard let member, let members else { throw LANError(status: 0, code: "invalid_device_list") }
        let disk = try Disk(pairing: pairing)
        try GroupStore(disk: disk).change {
            // A list this phone was removed from says nothing about its devices today.
            if pairing.offer != nil, $0.records[identity.id]?.live != true { $0 = DeviceList() }
            if $0.pairingConflicts(incomingMembers: members, incomingAccounts: accounts, anchorID: pairing.fingerprint) {
                throw LANError(status: 409, code: "account_conflict")
            }
            try $0.acceptPairing(members, selfRecord: member, serverID: pairing.fingerprint, phoneID: identity.id)
            $0.mergeMetadata(accounts: accounts, hub: hub, sender: pairing.fingerprint, own: identity.id)
        }
        var result = pairing
        result.group = true
        result.authorizationID = UUID()
        result.offer = nil
        result.meeting = nil
        result.deviceID = identity.id
        result.key = nil
        result.token = nil
        return result
    }
}

struct LANEvent: Decodable, Equatable {
    var v: Int?
    var generation: String
    var kind: String?
    var kinds: [String]?
    var outbox_generation: String?
    var shelf_cursor: String?
    var library: String? = nil

    var isLegacy: Bool {
        outbox_generation == nil && kind == nil && (kinds ?? []).isEmpty
    }

    var hasOutbox: Bool {
        (kinds ?? []).contains("outbox") || kind == "outbox" || kind == "both"
    }

    var hasShelf: Bool {
        (kinds ?? []).contains("shelf") || kind == "shelf" || kind == "both"
    }
}

final class LAN {
    // Existing PC agents use these names on the wire.
    private static let deviceNameHeader = "X-Cloudwind-Device-Name"
    private static let pcNameHeader = "X-Cloudwind-Pc-Name"
    private static let service = "cloudwind"

    let host: String
    let pairing: Pairing
    let deviceName: String
    let session: URLSession
    private let nameLock = NSLock()
    private var latestPCName: String?
    var pcName: String? { nameLock.withLock { latestPCName } }
    private(set) var quickText = false
    private(set) var multiCategory = false
    private let computerSession = ComputerSession()

    init(host: String, pairing: Pairing, name: String, probe: Bool = false) {
        self.host = host
        self.pairing = pairing
        self.deviceName = name
        latestPCName = pairing.pcName
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.allowsCellularAccess = false
        config.timeoutIntervalForRequest = probe ? 1.5 : 65
        config.timeoutIntervalForResource = probe ? 1.5 : 60 * 60
        session = URLSession(configuration: config, delegate: PinDelegate(pairing.fingerprint), delegateQueue: nil)
    }

    deinit { session.invalidateAndCancel() }

    private func request(_ path: String, method: String, query: [String: String],
                         headers: [String: String], bearer: String?) throws -> URLRequest {
        let tail = query.sorted { $0.key < $1.key }.map { "\($0.key)=\(wireEncode($0.value))" }.joined(separator: "&")
        let suffix = tail.isEmpty ? "" : "?" + tail
        guard let url = URL(string: "https://\(host):\(pairing.port)/lan/v1/\(path)\(suffix)") else {
            throw LANError(status: 0, code: "offline")
        }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue(wireEncode(deviceName), forHTTPHeaderField: Self.deviceNameHeader)
        request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        if let bearer {
            request.setValue("Bearer \(bearer)", forHTTPHeaderField: "Authorization")
        }
        for (key, value) in headers { request.setValue(value, forHTTPHeaderField: key) }
        return request
    }

    func sessionCredentials(failedToken: String? = nil) async throws -> SessionReply {
        try await computerSession.credentials(failedToken: failedToken) { try await ComputerSession.open(on: self) }
    }

    private func authorized<T>(authenticated: Bool = true, metadata: Bool = false,
                               _ perform: (String?) async throws -> T) async throws -> T {
        guard authenticated else { return try await perform(nil) }
        guard pairing.group == true else { return try await perform(pairing.bearer) }
        if !metadata {
            let list = try GroupStore(disk: Disk(pairing: pairing)).load()
            guard !list.setAside(pairing.fingerprint, own: pairing.deviceID) else {
                throw LANError(status: 403, code: "account_conflict")
            }
        }
        let token = try await sessionCredentials().token
        do {
            do { return try await perform(token) }
            catch let error as LANError where error.status == 401 && error.code == "session_expired" {
                let fresh = try await sessionCredentials(failedToken: token)
                return try await perform(fresh.token)
            }
        } catch let error as LANError where error.code == "removed" {
            await computerSession.invalidateForRemoval()
            throw error
        }
    }

    private func checked(_ response: URLResponse, body: Data) throws -> HTTPURLResponse {
        try checkHTTPResponse(response, body: body)
    }

    private func noteName(_ response: HTTPURLResponse) {
        if let raw = response.value(forHTTPHeaderField: Self.pcNameHeader)?.removingPercentEncoding,
           !raw.isEmpty { nameLock.withLock { latestPCName = raw } }
    }

    @discardableResult
    func data(_ path: String, method: String = "GET", query: [String: String] = [:],
              json: [String: Any]? = nil, authenticated: Bool = true) async throws -> Data {
        let body = try json.map { try JSONSerialization.data(withJSONObject: $0) }
        return try await payload(path, method: method, query: query, body: body, authenticated: authenticated)
    }

    @discardableResult
    func payload(_ path: String, method: String, query: [String: String] = [:],
                 body: Data?, authenticated: Bool = true) async throws -> Data {
        try await authorized(authenticated: authenticated, metadata: path == "mesh/members") { bearer in
            var request = try request(path, method: method, query: query, headers: [:], bearer: bearer)
            if let body {
                request.setValue("application/json", forHTTPHeaderField: "Content-Type")
                request.httpBody = body
            }
            let (data, response) = try await session.data(for: request)
            noteName(try checked(response, body: data))
            return data
        }
    }

    func upload(_ path: String, method: String, query: [String: String],
                file: URL, size: Int64, mime: String) async throws -> Data {
        try await uploadResponse(path, method: method, query: query, file: file, size: size, mime: mime).data
    }

    func uploadResponse(_ path: String, method: String, query: [String: String], file: URL,
                        size: Int64, mime: String, allowConflict: Bool = false) async throws -> (data: Data, status: Int) {
        try await authorized { bearer in
            let request = try request(path, method: method, query: query, headers: [
                "Content-Type": mime, "Content-Length": String(size)
            ], bearer: bearer)
            let (data, response) = try await session.upload(for: request, fromFile: file)
            if allowConflict, let http = response as? HTTPURLResponse, http.statusCode == 409 {
                return (data, http.statusCode)
            }
            let http = try checked(response, body: data)
            noteName(http)
            return (data, http.statusCode)
        }
    }

    // Commit completed downloads to the caller's partial file before integrity verification.
    func download(_ path: String, query: [String: String] = [:], to partial: URL, offset: Int64 = 0, etag: String? = nil,
                  expectedSize: Int64? = nil) async throws {
        try await authorized { bearer in
            try await download(path, query: query, to: partial, offset: offset, etag: etag,
                               expectedSize: expectedSize, bearer: bearer)
        }
    }

    private func download(_ path: String, query: [String: String], to partial: URL, offset: Int64, etag: String?,
                          expectedSize: Int64?, bearer: String?) async throws {
        try Task.checkCancellation()
        var headers: [String: String] = [:]
        if offset > 0 {
            headers["Range"] = "bytes=\(offset)-"
            if let etag { headers["If-Range"] = "\"\(etag)\"" }
        }
        let request = try request(path, method: "GET", query: query, headers: headers, bearer: bearer)
        let delegate = StreamDownloadDelegate(
            fingerprint: pairing.fingerprint,
            partial: partial,
            offset: offset,
            etag: etag,
            expectedSize: expectedSize
        )
        let task = session.dataTask(with: request)
        task.delegate = delegate
        let http = try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                delegate.start(task: task, continuation: continuation)
            }
        } onCancel: {
            delegate.cancel()
        }
        noteName(http)
    }

    func hello() async throws -> Hello {
        let hello = try JSONDecoder().decode(Hello.self, from: await data("hello"))
        if hello.service != nil && hello.service != Self.service { throw LANError(status: 0, code: "offline") }
        if let name = hello.pc_name { nameLock.withLock { latestPCName = name } }
        quickText = hello.quick_text == true
        multiCategory = hello.multi_category == true
        return hello
    }

    static func enrollmentFields(pairing: Pairing, name: String, identity: PhoneIdentity?) throws -> [String: Any] {
        guard let offer = pairing.offer else { throw LANError(status: 0, code: "offline") }
        var fields: [String: Any] = ["pair_token": offer, "device_name": name]
        if let identity {
            fields["key"] = identity.publicKey.base64EncodedString()
            fields["kind"] = "phone"
            fields["os"] = "ios"
            let existing = [pairing, PairingStore.load()].lazy.compactMap { known -> DeviceList? in
                guard let known, let disk = try? Disk(pairing: known),
                      let list = try? GroupStore(disk: disk).load(),
                      list.records[identity.id]?.live == true else { return nil }
                return list
            }.first
            if let list = existing {
                fields["members"] = try JSONSerialization.jsonObject(with: JSONEncoder().encode(list.wire))
                fields["accounts"] = try JSONSerialization.jsonObject(with: JSONEncoder().encode(list.accounts ?? [:]))
            } else {
                fields["members"] = [Any]()
            }
        }
        return fields
    }

    func enroll(identity: PhoneIdentity?) async throws -> Enrollment {
        let fields = try Self.enrollmentFields(pairing: pairing, name: deviceName, identity: identity)
        return try JSONDecoder().decode(Enrollment.self, from: await data("pair", method: "POST",
            json: fields, authenticated: false))
    }

    func upgrade() async throws -> Pairing? {
        let identity = try PhoneIdentity.load()
        let disk = try Disk(pairing: pairing)
        let existing = try GroupStore(disk: disk).load()
        // The signed reply is durable before switching credentials or requesting the first session.
        if existing.records[identity.id]?.live == true, existing.records[pairing.fingerprint]?.live == true {
            var result = pairing
            result.group = true
            result.authorizationID = UUID()
            result.deviceID = identity.id
            result.key = nil
            result.token = nil
            return result
        }
        do {
            let body = try await data("mesh/upgrade", method: "POST",
                json: ["key": identity.publicKey.base64EncodedString(), "os": "ios", "name": deviceName])
            let reply = try JSONDecoder().decode(Enrollment.self, from: body)
            return try reply.installGroup(pairing, identity: identity)
        } catch let error as LANError where [404, 405, 501].contains(error.status)
            || (error.status == 401 && error.code == "unknown_device" && pairing.token == nil) { return nil }
    }
}

struct LANEndpoint: Equatable, Hashable {
    var host: String
    var port: Int
}

enum MDNSMatch {
    static let serviceType = "_slipstream._tcp"
    static let raceGraceSeconds: TimeInterval = 2.0

    static func normalizeFingerprint(_ raw: String?) -> String? {
        guard let clean = raw?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(),
              matches(clean, #"^[0-9a-f]{64}$"#) else { return nil }
        return clean
    }

    static func matchesTXT(_ txt: [String: String], pinnedFingerprint: String) -> Bool {
        guard let pin = normalizeFingerprint(pinnedFingerprint) else { return false }
        let rawId = txt["id"] ?? txt.first(where: { $0.key.caseInsensitiveCompare("id") == .orderedSame })?.value
        guard let candidate = normalizeFingerprint(rawId) else { return false }
        return candidate == pin
    }

    static func extractIPv4(_ rawBytes: Data) -> String? {
        guard rawBytes.count == 4 else { return nil }
        let bytes = [UInt8](rawBytes)
        let ip = (UInt32(bytes[0]) << 24) | (UInt32(bytes[1]) << 16) | (UInt32(bytes[2]) << 8) | UInt32(bytes[3])
        guard Subnet.local(ip) else { return nil }
        return Subnet.format(ip)
    }

    static func orderCandidates(
        mdns: [LANEndpoint],
        storedHosts: [String],
        defaultPort: Int,
        subnets: [Subnet]
    ) -> [LANEndpoint] {
        func tier(_ host: String) -> Int {
            guard let ip = Subnet.parse(host) else { return 2 }
            return subnets.map { $0.tier(ip) }.min() ?? 2
        }
        func isSelf(_ host: String) -> Bool {
            guard let ip = Subnet.parse(host) else { return false }
            return subnets.contains { $0.address == ip }
        }

        let validMdns = unique(mdns.filter { ep in
            let host = ep.host.trimmingCharacters(in: .whitespacesAndNewlines)
            return !host.isEmpty && (1...65535).contains(ep.port) && !isSelf(host)
        }.map { LANEndpoint(host: $0.host.trimmingCharacters(in: .whitespacesAndNewlines), port: $0.port) })
            .enumerated()
            .sorted {
                let a = tier($0.element.host), b = tier($1.element.host)
                return a == b ? $0.offset < $1.offset : a < b
            }
            .map(\.element)

        let storedIPs = unique(storedHosts.compactMap(Subnet.parse))
        let localIPs = Set(subnets.map(\.address))
        let ranked = storedIPs.enumerated().compactMap { (index, ip) -> (ip: UInt32, rank: Int, index: Int)? in
            guard !localIPs.contains(ip), (1...65535).contains(defaultPort) else { return nil }
            let rank = subnets.map { subnet in subnet.tier(ip) }.min() ?? 2
            return (ip, rank, index)
        }
        let stored = ranked.sorted { ($0.rank, $0.index) < ($1.rank, $1.index) }.map {
            LANEndpoint(host: Subnet.format($0.ip), port: defaultPort)
        }

        return unique(validMdns + stored)
    }
}

enum ConnectionState: String, Equatable {
    case connecting
    case connected
    case offline
    case needsPairing

    var label: String {
        switch self {
        case .connecting: "Connecting…"
        case .connected: "Connected"
        case .offline: "Offline"
        case .needsPairing: "Not Connected"
        }
    }
}

enum ConnectionEvent: Equatable {
    case unpaired
    case revoked
    case startConnect
    case connected
    case disconnected
    case offline
    case networkChanged
    case foregrounded
    case mdnsFound
}

enum ConnectionPolicy {
    static let initialBackoffSeconds: Double = 0.5
    static let maxBackoffSeconds: Double = 60.0
    /// Somebody looks at the app and no computer is there. One that was there a moment ago is often back soon.
    static let maxAloneSeconds: Double = 8.0
    static let maxJitterFraction: Double = 0.2

    static func backoffSeconds(attempt: Int, jitterUnit: Double = 0.0, longest: Double = maxBackoffSeconds) -> Double {
        let clamped = max(0, min(attempt, 10))
        let base = min(initialBackoffSeconds * pow(2.0, Double(clamped)), longest)
        let jitter = max(0.0, min(jitterUnit, 1.0))
        return min(base * (1.0 + maxJitterFraction * jitter), longest)
    }

    static func reduce(_ state: ConnectionState, event: ConnectionEvent) -> ConnectionState {
        switch event {
        case .unpaired, .revoked:
            return .needsPairing
        case .startConnect:
            return .connecting
        case .connected:
            return state == .needsPairing ? .needsPairing : .connected
        case .disconnected, .offline:
            return state == .needsPairing ? .needsPairing : .offline
        case .networkChanged:
            return state == .needsPairing ? .needsPairing : .connecting
        case .foregrounded, .mdnsFound:
            return state == .offline ? .connecting : state
        }
    }

    static func resetsBackoff(_ event: ConnectionEvent) -> Bool {
        switch event {
        case .connected, .foregrounded, .networkChanged, .mdnsFound: true
        default: false
        }
    }
}

// Network.framework Bonjour browser + TCP endpoint resolver for `_slipstream._tcp`.
// Started only in the foreground while offline/connecting or while the share extension is sending.
final class MDNSBrowser {
    private let fingerprint: String
    private let queue = DispatchQueue(label: "app.slipstream.ios.mdns")
    private let onEndpoint: (LANEndpoint) -> Void
    private let onUnavailable: () -> Void

    private let lock = NSLock()
    private var browser: NWBrowser?
    private var resolvers: [UUID: NWConnection] = [:]
    private var stopped = false

    init(fingerprint: String, onEndpoint: @escaping (LANEndpoint) -> Void, onUnavailable: @escaping () -> Void = {}) {
        self.fingerprint = fingerprint
        self.onEndpoint = onEndpoint
        self.onUnavailable = onUnavailable
    }

    deinit { stop() }

    func start() {
        guard MDNSMatch.normalizeFingerprint(fingerprint) != nil else {
            onUnavailable()
            return
        }
        lock.lock()
        guard !stopped, browser == nil else {
            lock.unlock()
            return
        }
        let params = NWParameters()
        params.includePeerToPeer = false
        params.prohibitedInterfaceTypes = [.cellular]
        let nwBrowser = NWBrowser(for: .bonjourWithTXTRecord(type: MDNSMatch.serviceType, domain: nil), using: params)
        browser = nwBrowser
        lock.unlock()

        nwBrowser.stateUpdateHandler = { [weak self] state in
            guard let self else { return }
            if case .failed = state {
                self.onUnavailable()
                self.stop()
            }
        }
        nwBrowser.browseResultsChangedHandler = { [weak self] _, changes in
            guard let self else { return }
            for change in changes {
                switch change {
                case .added(let result):
                    self.inspect(result)
                case .changed(old: _, new: let result, flags: _):
                    self.inspect(result)
                case .removed, .identical:
                    break
                @unknown default:
                    break
                }
            }
        }
        nwBrowser.start(queue: queue)
    }

    func stop() {
        lock.lock()
        if stopped {
            lock.unlock()
            return
        }
        stopped = true
        let activeBrowser = browser
        browser = nil
        let activeResolvers = Array(resolvers.values)
        resolvers.removeAll()
        lock.unlock()

        activeBrowser?.stateUpdateHandler = nil
        activeBrowser?.browseResultsChangedHandler = nil
        activeBrowser?.cancel()
        for connection in activeResolvers {
            connection.stateUpdateHandler = nil
            connection.cancel()
        }
    }

    private func inspect(_ result: NWBrowser.Result) {
        guard case .bonjour(let txtRecord) = result.metadata else { return }
        var dict = txtRecord.dictionary
        if dict["id"] == nil, let entry = txtRecord.getEntry(for: "id") {
            switch entry {
            case .string(let value): dict["id"] = value
            case .data(let data):
                if let value = String(data: data, encoding: .utf8) { dict["id"] = value }
            default: break
            }
        }
        guard MDNSMatch.matchesTXT(dict, pinnedFingerprint: fingerprint) else { return }
        resolve(result.endpoint)
    }

    private func resolve(_ endpoint: NWEndpoint) {
        let id = UUID()
        let params = NWParameters.tcp
        params.includePeerToPeer = false
        params.prohibitedInterfaceTypes = [.cellular]
        if let ip = params.defaultProtocolStack.internetProtocol as? NWProtocolIP.Options {
            ip.version = .v4
        }
        let connection = NWConnection(to: endpoint, using: params)

        lock.lock()
        if stopped {
            lock.unlock()
            return
        }
        resolvers[id] = connection
        lock.unlock()

        connection.stateUpdateHandler = { [weak self, weak connection] state in
            guard let self, let connection else { return }
            switch state {
            case .ready:
                let resolved = Self.extractEndpoint(from: connection.currentPath?.remoteEndpoint)
                self.finishResolver(id: id, connection: connection)
                if let resolved {
                    self.onEndpoint(resolved)
                }
            case .failed, .cancelled:
                self.finishResolver(id: id, connection: connection)
            default:
                break
            }
        }
        connection.start(queue: queue)

        queue.asyncAfter(deadline: .now() + 2.0) { [weak self, weak connection] in
            guard let self, let connection else { return }
            self.finishResolver(id: id, connection: connection)
        }
    }

    private func finishResolver(id: UUID, connection: NWConnection) {
        lock.lock()
        let removed = resolvers.removeValue(forKey: id)
        lock.unlock()
        if removed != nil {
            connection.stateUpdateHandler = nil
            connection.cancel()
        }
    }

    private static func extractEndpoint(from endpoint: NWEndpoint?) -> LANEndpoint? {
        guard case .hostPort(let host, let port) = endpoint,
              case .ipv4(let v4) = host,
              let ip = MDNSMatch.extractIPv4(v4.rawValue) else { return nil }
        let portInt = Int(port.rawValue)
        guard (1...65535).contains(portInt) else { return nil }
        return LANEndpoint(host: ip, port: portInt)
    }
}

struct Subnet: Equatable {
    var address: UInt32
    var mask: UInt32
    var scanMask: UInt32 { max(mask, 0xffffff00) }

    static func parse(_ host: String) -> UInt32? {
        let pieces = host.split(separator: ".", omittingEmptySubsequences: false)
        let bytes = pieces.compactMap { part -> UInt8? in
            guard let byte = UInt8(part), String(byte) == part else { return nil }
            return byte
        }
        guard pieces.count == 4, bytes.count == 4 else { return nil }
        return bytes.reduce(0) { ($0 << 8) | UInt32($1) }
    }

    static func format(_ address: UInt32) -> String {
        [24, 16, 8, 0].map { String((address >> $0) & 255) }.joined(separator: ".")
    }

    static func local(_ address: UInt32) -> Bool {
        let a = address >> 24
        let b = (address >> 16) & 255
        return a == 10 || (a == 192 && b == 168) || (a == 172 && (16...31).contains(b))
            || (a == 100 && (64...127).contains(b)) || (a == 169 && b == 254)
    }

    static func interfaces() -> [Subnet] {
        var addresses: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&addresses) == 0, let addresses else { return [] }
        defer { freeifaddrs(addresses) }
        var result: [Subnet] = []
        var next: UnsafeMutablePointer<ifaddrs>? = addresses
        while let entry = next {
            let interface = entry.pointee
            next = interface.ifa_next
            guard String(cString: interface.ifa_name).hasPrefix("en"),
                  interface.ifa_flags & UInt32(IFF_UP) != 0,
                  let ip = interface.ifa_addr, ip.pointee.sa_family == AF_INET,
                  let netmask = interface.ifa_netmask else { continue }
            let address = UInt32(bigEndian: UnsafeRawPointer(ip).assumingMemoryBound(to: sockaddr_in.self).pointee.sin_addr.s_addr)
            let mask = UInt32(bigEndian: UnsafeRawPointer(netmask).assumingMemoryBound(to: sockaddr_in.self).pointee.sin_addr.s_addr)
            if mask != 0, local(address) { result.append(Subnet(address: address, mask: mask)) }
        }
        return Array(result.prefix(2))
    }

    func tier(_ host: UInt32) -> Int {
        if host & scanMask == address & scanMask { return 0 }
        if host & mask == address & mask { return 1 }
        return 2
    }

    func candidates(known: [UInt32]) -> [UInt32] {
        let network = Int(address & scanMask)
        let broadcast = Int(address | ~scanMask)
        guard network < broadcast else { return [] }
        let pointToPoint = broadcast - network == 1
        let first = pointToPoint ? network : network + 1
        let last = pointToPoint ? broadcast : broadcast - 1
        let preferred = known.map { Int((address & 0xffffff00) | ($0 & 255)) }
            .filter { (first...last).contains($0) }
        let anchors = Array(preferred.prefix(1)) + [Int(address)]
        var ordered = (pointToPoint ? [] : [first]) + preferred
        for distance in 1...max(1, last - first + 1) {
            for anchor in anchors { ordered += [anchor + distance, anchor - distance] }
        }
        return unique(ordered.filter { (first...last).contains($0) && $0 != Int(address) }.map(UInt32.init))
    }
}

actor Discovery {
    private var misses = 0
    private var lastScan: Date?
    private var lastNetworks: [Subnet] = []

    func connect(_ pairing: Pairing, name: String, manual: Bool = false,
                 mdnsHints: [LANEndpoint] = [], enrollForGroup: Bool = true) async throws -> (LAN, Pairing) {
        let networks = Subnet.interfaces()
        let ordered = MDNSMatch.orderCandidates(
            mdns: mdnsHints,
            storedHosts: pairing.addresses,
            defaultPort: pairing.port,
            subnets: networks
        )
        let known = unique(pairing.addresses.compactMap(Subnet.parse)).filter { ip in
            !networks.contains { $0.address == ip }
        }

        // Phase 1: Race last-good/known addresses against live mDNS discovery (mDNS wins over stale addresses).
        if let match = try await raceKnownAndMDNS(ordered, pairing: pairing, name: name) {
            lastScan = nil
            misses = 0
            return try await Self.connected(match, name: name, enrollForGroup: enrollForGroup)
        }

        // Phase 2: Existing rate-limited /24 subnet scan as last fallback.
        if networks != lastNetworks {
            lastNetworks = networks
            lastScan = nil
            misses = 0
        }
        let delay = manual ? 10 : [60, 180, 420, 900][misses]
        if let lastScan, Date().timeIntervalSince(lastScan) < Double(delay) {
            throw LANError(status: 0, code: "offline")
        }
        let candidates = unique(networks.flatMap { $0.candidates(known: known) })
            .filter { !known.contains($0) }
            .map { LANEndpoint(host: Subnet.format($0), port: pairing.port) }
        guard !candidates.isEmpty else { throw LANError(status: 0, code: "offline") }
        lastScan = Date()
        let result = try await scan(candidates, pairing: pairing, name: name)
        if let match = result {
            lastScan = nil
            misses = 0
            return try await Self.connected(match, name: name, enrollForGroup: enrollForGroup)
        }
        lastScan = Date()
        misses = min(misses + 1, 3)
        throw LANError(status: 0, code: "offline")
    }

    private func raceKnownAndMDNS(_ ordered: [LANEndpoint], pairing: Pairing, name: String) async throws -> Match? {
        try await withThrowingTaskGroup(of: Match?.self) { group in
            if !ordered.isEmpty {
                group.addTask {
                    try await self.scan(ordered, pairing: pairing, name: name)
                }
            }
            group.addTask {
                try await Self.probeViaMDNS(pairing: pairing, name: name)
            }
            while let result = try await group.next() {
                if let result {
                    group.cancelAll()
                    return result
                }
            }
            return nil
        }
    }

    private enum MDNSRaceEvent {
        case endpoint(LANEndpoint)
        case matched(Match)
        case probeFinished
        case fatal(Error)
        case unavailable
        case graceElapsed
        case hardTimeout
    }

    private static func probeViaMDNS(pairing: Pairing, name: String) async throws -> Match? {
        guard MDNSMatch.normalizeFingerprint(pairing.fingerprint) != nil else { return nil }
        var streamContinuation: AsyncStream<MDNSRaceEvent>.Continuation?
        let stream = AsyncStream<MDNSRaceEvent> { continuation in
            streamContinuation = continuation
        }
        guard let continuation = streamContinuation else { return nil }

        let browser = MDNSBrowser(
            fingerprint: pairing.fingerprint,
            onEndpoint: { endpoint in continuation.yield(.endpoint(endpoint)) },
            onUnavailable: { continuation.yield(.unavailable) }
        )
        continuation.onTermination = { _ in browser.stop() }
        browser.start()

        return try await withTaskCancellationHandler {
            defer {
                browser.stop()
                continuation.finish()
            }
            return try await withThrowingTaskGroup(of: Void.self, returning: Match?.self) { group in
                group.addTask {
                    try? await Task.sleep(for: .seconds(MDNSMatch.raceGraceSeconds))
                    if !Task.isCancelled { continuation.yield(.graceElapsed) }
                    try? await Task.sleep(for: .seconds(1.5))
                    if !Task.isCancelled { continuation.yield(.hardTimeout) }
                }

                var seen = Set<LANEndpoint>()
                var inFlight = 0
                var graceExpired = false

                for await event in stream {
                    if Task.isCancelled { break }
                    switch event {
                    case .endpoint(let ep):
                        guard seen.insert(ep).inserted else { continue }
                        inFlight += 1
                        group.addTask {
                            do {
                                if let match = try await Self.attempt(ep, pairing: pairing, name: name) {
                                    continuation.yield(.matched(match))
                                } else {
                                    continuation.yield(.probeFinished)
                                }
                            } catch is CancellationError {
                                continuation.yield(.probeFinished)
                            } catch {
                                if !Task.isCancelled {
                                    continuation.yield(.fatal(error))
                                } else {
                                    continuation.yield(.probeFinished)
                                }
                            }
                        }
                    case .matched(let match):
                        group.cancelAll()
                        return match
                    case .fatal(let error):
                        group.cancelAll()
                        throw error
                    case .probeFinished:
                        inFlight = max(0, inFlight - 1)
                        if graceExpired && inFlight == 0 {
                            group.cancelAll()
                            return nil
                        }
                    case .unavailable:
                        if inFlight == 0 {
                            group.cancelAll()
                            return nil
                        }
                        graceExpired = true
                    case .graceElapsed:
                        graceExpired = true
                        if inFlight == 0 {
                            group.cancelAll()
                            return nil
                        }
                    case .hardTimeout:
                        group.cancelAll()
                        return nil
                    }
                }
                group.cancelAll()
                return nil
            }
        } onCancel: {
            browser.stop()
            continuation.finish()
        }
    }

    private func scan(_ endpoints: [LANEndpoint], pairing: Pairing, name: String) async throws -> Match? {
        try await withThrowingTaskGroup(of: Match?.self) { group in
            var remaining = endpoints.makeIterator()
            for _ in 0..<16 {
                guard let endpoint = remaining.next() else { break }
                group.addTask { try await Self.attempt(endpoint, pairing: pairing, name: name) }
            }
            while true {
                let next = try await group.next()
                guard let result = next else { break }
                if let result {
                    group.cancelAll()
                    return result
                }
                if let endpoint = remaining.next() {
                    group.addTask { try await Self.attempt(endpoint, pairing: pairing, name: name) }
                }
            }
            return nil
        }
    }

    private struct Match {
        var host: String
        var pairing: Pairing
    }

    private static func attempt(_ endpoint: LANEndpoint, pairing: Pairing, name: String) async throws -> Match? {
        try Task.checkCancellation()
        var target = pairing
        target.port = endpoint.port
        let probe = LAN(host: endpoint.host, pairing: target, name: name, probe: true)
        do {
            var updated = target
            let advertised: [String]
            if target.offer != nil || target.group == true {
                // Locate the pinned endpoint before redeeming the single-use offer.
                do { _ = try await probe.data("hello", authenticated: false) }
                catch let error as LANError where error.status == 401 {}
                advertised = []
            } else {
                let hello = try await probe.hello()
                updated.pcName = probe.pcName
                updated.deviceID = hello.device_id ?? target.deviceID
                advertised = hello.addrs ?? []
            }
            updated.addresses = Array(unique([endpoint.host] + advertised.filter {
                Subnet.parse($0).map(Subnet.local) == true
            } + target.addresses).prefix(8))
            return Match(host: endpoint.host, pairing: updated)
        } catch let error as LANError where ["device_revoked", "invalid_pair_token"].contains(error.code) {
            throw error
        } catch {
            try Task.checkCancellation()
            return nil
        }
    }

    private static func connected(_ match: Match, name: String, enrollForGroup: Bool) async throws -> (LAN, Pairing) {
        var pairing = match.pairing
        if pairing.offer != nil {
            let probe = LAN(host: match.host, pairing: pairing, name: name)
            let identity = enrollForGroup ? try PhoneIdentity.load() : nil
            let reply = try await probe.enroll(identity: identity)
            if let identity, let joined = try reply.installGroup(pairing, identity: identity) {
                pairing = joined
            } else {
                guard let token = reply.lan_token, !token.isEmpty else {
                    throw LANError(status: 0, code: "invalid_receipt")
                }
                if pairing.storageID == SharedConfig.retainedLibrary { pairing.storageID = UUID() }
                pairing.token = token
            }
            pairing.deviceID = pairing.deviceID ?? reply.device_id
            pairing.offer = nil
            pairing.pcName = reply.pc_name ?? pairing.pcName
            pairing.addresses = Array(unique([match.host] + (reply.addrs ?? []).filter {
                Subnet.parse($0).map(Subnet.local) == true
            } + pairing.addresses).prefix(8))
        }
        let lan = LAN(host: match.host, pairing: pairing, name: name)
        // Enrollment is single-use. Return its credentials even if the follow-up hello fails.
        if pairing.group != true { _ = try? await lan.hello() }
        else if match.pairing.offer == nil {
            let store = GroupStore(disk: try Disk(pairing: pairing))
            _ = try await lan.exchangeDevices(store)
            _ = try await lan.hello()
        }
        return (lan, pairing)
    }
}

func fileDigest(_ url: URL) throws -> (size: Int64, sha: String) {
    let handle = try FileHandle(forReadingFrom: url)
    defer { try? handle.close() }
    var size: Int64 = 0
    var sha = SHA256()
    while let bytes = try handle.read(upToCount: 64 * 1024), !bytes.isEmpty {
        try Task.checkCancellation()
        size += Int64(bytes.count)
        sha.update(data: bytes)
    }
    return (size, hex(sha.finalize()))
}

func fileSize(_ url: URL) -> Int64 {
    // URLs remember resource values, so a growing file would keep its first size.
    var url = url
    url.removeAllCachedResourceValues()
    return Int64((try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0)
}
