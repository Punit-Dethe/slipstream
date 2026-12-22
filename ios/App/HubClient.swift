import Foundation

@MainActor
protocol HubSocket: AnyObject {
    var closeCode: Int { get }
    func receive() async throws -> String?
    func send(_ text: String) async throws
    func ping(_ reply: @escaping (Bool) -> Void)
    func close()
}

private final class HubRedirects: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

@MainActor
private final class URLSessionHubSocket: HubSocket {
    private let session: URLSession
    private let task: URLSessionWebSocketTask

    init(_ request: URLRequest) {
        session = URLSession(configuration: .ephemeral, delegate: HubRedirects(), delegateQueue: nil)
        task = session.webSocketTask(with: request)
        task.maximumMessageSize = HubFrame.limit
        task.resume()
    }

    var closeCode: Int { task.closeCode.rawValue }

    func receive() async throws -> String? {
        if case .string(let text) = try await task.receive() { return text }
        return nil
    }

    func send(_ text: String) async throws { try await task.send(.string(text)) }

    func ping(_ reply: @escaping (Bool) -> Void) {
        task.sendPing { error in
            Task { @MainActor in reply(error == nil) }
        }
    }

    func close() {
        task.cancel(with: .goingAway, reason: nil)
        session.invalidateAndCancel()
    }
}

@MainActor
final class HubClient {
    typealias Connect = (URLRequest) -> any HubSocket
    typealias Sleep = (Duration) async throws -> Void

    nonisolated static func endpoint(_ raw: String, allowLocal: Bool = false) -> URL? {
        guard var url = URLComponents(string: raw.trimmingCharacters(in: .whitespacesAndNewlines)),
              let scheme = url.scheme?.lowercased(), let host = url.host, !host.isEmpty,
              url.user == nil, url.password == nil, url.query == nil, url.fragment == nil else { return nil }
        switch scheme {
        case "https", "wss": url.scheme = "wss"
        case "http", "ws":
            guard allowLocal && host == "localhost" else { return nil }
            url.scheme = "ws"
        default: return nil
        }
        url.path = url.path.hasSuffix("/") ? url.path + "v1/connect" : url.path + "/v1/connect"
        return url.url
    }

    var connectedChanged: ((Bool) -> Void)?
    var onlineChanged: ((Set<String>) -> Void)?
    var received: ((HubMessage, String, Bool) async -> Void)?
    var clockChanged: ((Int64) -> Void)?
    private(set) var connected = false
    private(set) var online = Set<String>()
    private(set) var key: HubKey?

    private let url: URL
    private let own: String
    private let connect: Connect
    private let sleep: Sleep
    private let jitter: (Double) -> Double
    private var active = false
    private var socket: (any HubSocket)?
    private var loop: Task<Void, Never>?
    private var heartbeat: Task<Void, Never>?
    private var epoch = 0
    private var pong = false

    init(url: URL, own: String, connect: Connect? = nil, sleep: @escaping Sleep = { try await Task.sleep(for: $0) },
         jitter: @escaping (Double) -> Double = { $0 * Double.random(in: 0.8...1.2) }) {
        self.url = url
        self.own = own
        self.connect = connect ?? { URLSessionHubSocket($0) }
        self.sleep = sleep
        self.jitter = jitter
    }

    func update(active: Bool, key: HubKey?, wake: Bool = false) {
        let changed = self.active != active || self.key != key
        self.active = active
        self.key = key
        if changed || (wake && !connected) {
            stop()
            if active, let key { start(key) }
        }
    }

    func send(_ data: Data, to: String? = nil) async throws {
        guard connected, !online.isEmpty, let key, let socket, to.map(online.contains) ?? true else { return }
        let address = key.address(own)
        let frame = HubFrame(t: "msg", to: to, b: try key.seal(data, from: address, to: to))
        let encoded = try JSONEncoder().encode(frame)
        guard encoded.count <= HubFrame.limit, let text = String(data: encoded, encoding: .utf8) else { return }
        do { try await socket.send(text) }
        catch { socket.close(); throw error }
    }

    private func stop() {
        epoch += 1
        loop?.cancel()
        loop = nil
        endConnection()
    }

    private func endConnection() {
        heartbeat?.cancel()
        heartbeat = nil
        socket?.close()
        socket = nil
        setOnline([])
        if connected {
            connected = false
            connectedChanged?(false)
        }
    }

    private func setOnline(_ next: Set<String>) {
        if next != online {
            online = next
            onlineChanged?(next)
        }
    }

    private func start(_ key: HubKey) {
        let epoch = self.epoch
        let address = key.address(own)
        loop = Task { [weak self] in
            guard let self else { return }
            var delay = 1.0
            while epoch == self.epoch, !Task.isCancelled {
                var request = URLRequest(url: url)
                request.setValue("Bearer " + key.secret, forHTTPHeaderField: "Authorization")
                request.setValue(address, forHTTPHeaderField: "X-Slipstream-Address")
                let started = ContinuousClock.now
                let connection = connect(request)
                socket = connection
                startHeartbeat(connection)
                do {
                    while !Task.isCancelled {
                        let raw = try await connection.receive()
                        guard epoch == self.epoch, !Task.isCancelled else { return }
                        guard let raw, raw.utf8.count <= HubFrame.limit,
                              let frame = try? JSONDecoder().decode(HubFrame.self, from: Data(raw.utf8)) else {
                            if !connected { throw CloudError.invalid }
                            continue
                        }
                        if !connected {
                            guard frame.t == "hello", frame.v == 1, let now = frame.now, now > 0,
                                  now <= 0xffffffffffff, let peers = frame.online else { throw CloudError.invalid }
                            let duration = started.duration(to: .now).components
                            let halfRTT = duration.seconds * 500 + duration.attoseconds / 2_000_000_000_000_000
                            let local = Int64(Date().timeIntervalSince1970 * 1_000)
                            let offset = now + halfRTT - local
                            clockChanged?(abs(offset) >= 2_000 ? offset : 0)
                            delay = 1
                            connected = true
                            setOnline(Set(peers.filter { self.validAddress($0, own: address) }.prefix(64)))
                            connectedChanged?(true)
                            continue
                        }
                        await accept(frame, key: key, own: address)
                    }
                } catch {}
                guard epoch == self.epoch, !Task.isCancelled else { return }
                let replaced = connection.closeCode == 4001
                endConnection()
                if replaced { break }
                do { try await sleep(.seconds(jitter(delay))) }
                catch { break }
                delay = min(300, delay * 2)
            }
            if epoch == self.epoch { loop = nil }
        }
    }

    private func validAddress(_ value: String, own: String) -> Bool {
        value != own && CloudWire.isHex(value[...], 32)
    }

    private func accept(_ frame: HubFrame, key: HubKey, own: String) async {
        switch frame.t {
        case "on", "off":
            guard let id = frame.id, validAddress(id, own: own) else { return }
            if frame.t == "on", online.count < 64 { setOnline(online.union([id])) }
            if frame.t == "off" { setOnline(online.subtracting([id])) }
        case "msg":
            guard let from = frame.from, validAddress(from, own: own), online.contains(from), frame.to == nil || frame.to == own,
                  let sealed = frame.b, let body = key.open(sealed, from: from, to: frame.to),
                  body.count <= HubMessage.recordLimit,
                  let message = try? JSONDecoder().decode(HubMessage.self, from: body) else { return }
            if message.k == "records" || message.k == "members" {
                await received?(message, from, frame.to != nil)
            } else if message.k == "look", let keys = message.keys, keys.count <= 64 {
                await received?(HubMessage(k: "look", keys: keys.filter(HubMessage.validLookKey)), from, frame.to != nil)
            }
        default: break
        }
    }

    private func startHeartbeat(_ connection: any HubSocket) {
        heartbeat = Task { [weak self] in
            guard let self else { return }
            do {
                try await sleep(.seconds(15))
                guard !Task.isCancelled else { return }
                guard connected else { connection.close(); return }
                try await sleep(.seconds(45))
                while !Task.isCancelled {
                    pong = false
                    connection.ping { [weak self, weak connection] ok in
                        guard let self, let connection, socket === connection else { return }
                        pong = ok
                    }
                    try await sleep(.seconds(15))
                    guard !Task.isCancelled else { return }
                    guard pong else { connection.close(); return }
                    try await sleep(.seconds(45))
                }
            } catch {}
        }
    }
}
