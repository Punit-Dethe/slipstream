import CryptoKit
import Darwin
import Foundation
import Security

struct LANError: LocalizedError {
    var status: Int
    var code: String
    var errorDescription: String? {
        switch code {
        case "device_revoked": "The PC removed this phone."
        case "invalid_pair_token": "Scan a new pairing code on the PC."
        case "too_large": "This item is too large for a category."
        case "offline": "The PC is offline."
        case "storage": "There is not enough free storage."
        case "integrity": "The received file could not be verified."
        default: "The transfer could not be completed."
        }
    }

    var permanent: Bool { [400, 403, 404, 411, 413, 415, 422].contains(status) }
}

private final class PinDelegate: NSObject, URLSessionTaskDelegate {
    let fingerprint: String

    init(_ fingerprint: String) { self.fingerprint = fingerprint }

    func urlSession(_ session: URLSession, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust,
              let trust = challenge.protectionSpace.serverTrust,
              let leaf = (SecTrustCopyCertificateChain(trust) as? [SecCertificate])?.first,
              hex(SHA256.hash(data: SecCertificateCopyData(leaf) as Data)) == fingerprint else {
            completionHandler(.cancelAuthenticationChallenge, nil)
            return
        }
        completionHandler(.useCredential, URLCredential(trust: trust))
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

struct Hello: Decodable {
    var v: Int?
    var service, pc_name, device_id: String?
    var addrs: [String]?
    var quick_text: Bool?
}

struct Enrollment: Decodable {
    var device_id, lan_token: String
    var pc_name: String?
    var addrs: [String]?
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
    private(set) var pcName: String?
    private(set) var quickText = false

    init(host: String, pairing: Pairing, name: String, probe: Bool = false) {
        self.host = host
        self.pairing = pairing
        self.deviceName = name
        pcName = pairing.pcName
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.allowsCellularAccess = false
        config.timeoutIntervalForRequest = probe ? 1.5 : 55
        config.timeoutIntervalForResource = probe ? 1.5 : 60 * 60
        session = URLSession(configuration: config, delegate: PinDelegate(pairing.fingerprint), delegateQueue: nil)
    }

    deinit { session.invalidateAndCancel() }

    private func request(_ path: String, method: String, query: [String: String],
                         headers: [String: String], authenticated: Bool = true) throws -> URLRequest {
        let tail = query.sorted { $0.key < $1.key }.map { "\($0.key)=\(wireEncode($0.value))" }.joined(separator: "&")
        let suffix = tail.isEmpty ? "" : "?" + tail
        guard let url = URL(string: "https://\(host):\(pairing.port)/lan/v1/\(path)\(suffix)") else {
            throw LANError(status: 0, code: "offline")
        }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue(wireEncode(deviceName), forHTTPHeaderField: Self.deviceNameHeader)
        request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        if authenticated, let bearer = pairing.bearer {
            request.setValue("Bearer \(bearer)", forHTTPHeaderField: "Authorization")
        }
        for (key, value) in headers { request.setValue(value, forHTTPHeaderField: key) }
        return request
    }

    private func checked(_ response: URLResponse, body: Data) throws -> HTTPURLResponse {
        guard let http = response as? HTTPURLResponse else { throw LANError(status: 0, code: "offline") }
        guard (200...299).contains(http.statusCode) else {
            let error = (try? JSONSerialization.jsonObject(with: body)) as? [String: String]
            throw LANError(status: http.statusCode, code: error?["error"] ?? "http_error")
        }
        return http
    }

    private func noteName(_ response: HTTPURLResponse) {
        if let raw = response.value(forHTTPHeaderField: Self.pcNameHeader)?.removingPercentEncoding,
           !raw.isEmpty { pcName = raw }
    }

    @discardableResult
    func data(_ path: String, method: String = "GET", query: [String: String] = [:],
              json: [String: Any]? = nil, authenticated: Bool = true) async throws -> Data {
        var request = try request(path, method: method, query: query, headers: [:], authenticated: authenticated)
        if let json {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONSerialization.data(withJSONObject: json)
        }
        let (data, response) = try await session.data(for: request)
        noteName(try checked(response, body: data))
        return data
    }

    func upload(_ path: String, method: String, query: [String: String],
                file: URL, size: Int64, mime: String) async throws -> Data {
        let request = try request(path, method: method, query: query, headers: [
            "Content-Type": mime, "Content-Length": String(size)
        ])
        let (data, response) = try await session.upload(for: request, fromFile: file)
        noteName(try checked(response, body: data))
        return data
    }

    // Commit completed downloads to the caller's partial file before integrity verification.
    func download(_ path: String, to partial: URL, offset: Int64 = 0, etag: String? = nil,
                  expectedSize: Int64? = nil) async throws {
        var headers: [String: String] = [:]
        if offset > 0 {
            headers["Range"] = "bytes=\(offset)-"
            if let etag { headers["If-Range"] = "\"\(etag)\"" }
        }
        let request = try request(path, method: "GET", query: [:], headers: headers)
        let (bytes, response) = try await session.bytes(for: request)
        guard let http = response as? HTTPURLResponse else { throw LANError(status: 0, code: "offline") }
        if !(200...299).contains(http.statusCode) {
            var body = Data()
            for try await byte in bytes {
                body.append(byte)
                if body.count == 4096 { break }
            }
            _ = try checked(http, body: body)
        }
        noteName(http)
        let append = http.statusCode == 206
        if append {
            guard offset > 0, let expectedSize,
                  http.value(forHTTPHeaderField: "Content-Range") == "bytes \(offset)-\(expectedSize - 1)/\(expectedSize)",
                  etag == nil || http.value(forHTTPHeaderField: "ETag")?.lowercased() == "\"\(etag ?? "")\"" else {
                throw LANError(status: 416, code: "integrity")
            }
        } else {
            try Data().write(to: partial, options: .atomic)
        }
        let handle = try FileHandle(forWritingTo: partial)
        defer { try? handle.close() }
        if append { try handle.seekToEnd() }
        var buffer = Data()
        buffer.reserveCapacity(64 * 1024)
        var length = append ? offset : 0
        for try await byte in bytes {
            length += 1
            if let expectedSize, length > expectedSize { throw LANError(status: 0, code: "integrity") }
            buffer.append(byte)
            if buffer.count == 64 * 1024 {
                try handle.write(contentsOf: buffer)
                buffer.removeAll(keepingCapacity: true)
                try Task.checkCancellation()
            }
        }
        try handle.write(contentsOf: buffer)
        if let expectedSize, length != expectedSize { throw LANError(status: 0, code: "integrity") }
    }

    func hello() async throws -> Hello {
        let hello = try JSONDecoder().decode(Hello.self, from: await data("hello"))
        if hello.service != nil && hello.service != Self.service { throw LANError(status: 0, code: "offline") }
        pcName = hello.pc_name ?? pcName
        quickText = hello.quick_text == true
        return hello
    }

    func enroll() async throws -> Enrollment {
        guard let offer = pairing.offer else { throw LANError(status: 0, code: "offline") }
        return try JSONDecoder().decode(Enrollment.self, from: await data("pair", method: "POST",
            json: ["pair_token": offer, "device_name": deviceName], authenticated: false))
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

    func connect(_ pairing: Pairing, name: String, manual: Bool = false) async throws -> (LAN, Pairing) {
        let networks = Subnet.interfaces()
        let known = unique(pairing.addresses.compactMap(Subnet.parse)).filter { ip in
            !networks.contains { $0.address == ip }
        }
        func tier(_ ip: UInt32) -> Int { networks.map { $0.tier(ip) }.min() ?? 2 }
        let ordered = known.enumerated().sorted {
            let a = tier($0.element), b = tier($1.element)
            return a == b ? $0.offset < $1.offset : a < b
        }.map(\.element)
        for ip in ordered {
            let result = try await Self.attempt(ip, pairing: pairing, name: name)
            if let match = result {
                lastScan = nil
                misses = 0
                return try await Self.connected(match, name: name)
            }
        }
        if networks != lastNetworks {
            lastNetworks = networks
            lastScan = nil
            misses = 0
        }
        let delay = manual ? 10 : [60, 180, 420, 900][misses]
        if let lastScan, Date().timeIntervalSince(lastScan) < Double(delay) {
            throw LANError(status: 0, code: "offline")
        }
        let candidates = unique(networks.flatMap { $0.candidates(known: known) }).filter { !known.contains($0) }
        guard !candidates.isEmpty else { throw LANError(status: 0, code: "offline") }
        lastScan = Date()
        let result = try await scan(candidates, pairing: pairing, name: name)
        if let match = result {
            lastScan = nil
            misses = 0
            return try await Self.connected(match, name: name)
        }
        lastScan = Date()
        misses = min(misses + 1, 3)
        throw LANError(status: 0, code: "offline")
    }

    private func scan(_ ips: [UInt32], pairing: Pairing, name: String) async throws -> Match? {
        try await withThrowingTaskGroup(of: Match?.self) { group in
            var remaining = ips.makeIterator()
            for _ in 0..<16 {
                guard let ip = remaining.next() else { break }
                group.addTask { try await Self.attempt(ip, pairing: pairing, name: name) }
            }
            while true {
                let next = try await group.next()
                guard let result = next else { break }
                if let result {
                    group.cancelAll()
                    return result
                }
                if let ip = remaining.next() {
                    group.addTask { try await Self.attempt(ip, pairing: pairing, name: name) }
                }
            }
            return nil
        }
    }

    private struct Match {
        var host: String
        var pairing: Pairing
    }

    private static func attempt(_ ip: UInt32, pairing: Pairing, name: String) async throws -> Match? {
        try Task.checkCancellation()
        let host = Subnet.format(ip)
        let probe = LAN(host: host, pairing: pairing, name: name, probe: true)
        do {
            var updated = pairing
            let advertised: [String]
            if pairing.offer != nil {
                // Locate the pinned endpoint before redeeming the single-use offer.
                do { _ = try await probe.data("hello", authenticated: false) }
                catch let error as LANError where error.status == 401 {}
                advertised = []
            } else {
                let hello = try await probe.hello()
                updated.pcName = probe.pcName
                updated.deviceID = hello.device_id ?? pairing.deviceID
                advertised = hello.addrs ?? []
            }
            updated.addresses = Array(unique([host] + advertised.filter {
                Subnet.parse($0).map(Subnet.local) == true
            } + pairing.addresses).prefix(8))
            return Match(host: host, pairing: updated)
        } catch let error as LANError where ["device_revoked", "invalid_pair_token"].contains(error.code) {
            throw error
        } catch {
            try Task.checkCancellation()
            return nil
        }
    }

    private static func connected(_ match: Match, name: String) async throws -> (LAN, Pairing) {
        var pairing = match.pairing
        if pairing.offer != nil {
            let probe = LAN(host: match.host, pairing: pairing, name: name)
            let reply = try await probe.enroll()
            pairing.token = reply.lan_token
            pairing.deviceID = reply.device_id
            pairing.offer = nil
            pairing.pcName = reply.pc_name ?? pairing.pcName
            pairing.addresses = Array(unique([match.host] + (reply.addrs ?? []).filter {
                Subnet.parse($0).map(Subnet.local) == true
            } + pairing.addresses).prefix(8))
        }
        let lan = LAN(host: match.host, pairing: pairing, name: name)
        // Enrollment is single-use. Return its credentials even if the follow-up hello fails.
        _ = try? await lan.hello()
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
    Int64((try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0)
}
