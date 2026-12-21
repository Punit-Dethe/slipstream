import Foundation

@MainActor
final class HubSync {
    let client: HubClient
    private let sleep: HubClient.Sleep
    var checkDrive: ((Set<String>) async -> Set<String>)?
    var merge: ((HubMessage) async -> Void)?
    var records: ((Int64) async throws -> [Data])?
    var connectionChanged: ((Bool) -> Void)?

    private var looking: Task<Void, Never>?
    private var waiting = Set<String>()
    private var publishing: Task<Void, Never>?
    private var published = Set<String>()
    private var edits: Task<Void, Never>?
    private var firstEdit: ContinuousClock.Instant?
    private var after: Int64?

    init(client: HubClient, sleep: @escaping HubClient.Sleep = { try await Task.sleep(for: $0) }) {
        self.client = client
        self.sleep = sleep
        client.connectedChanged = { [weak self] connected in
            guard let self else { return }
            connectionChanged?(connected)
            if connected { look([]) }
            else { clear() }
        }
        client.received = { [weak self] message in
            guard let self else { return }
            switch message.k {
            case "look": if let keys = message.keys, !keys.isEmpty { look(Set(keys)) }
            case "records": await merge?(message)
            default: break
            }
        }
    }

    func localChange(after revision: Int64) {
        guard client.connected, !client.online.isEmpty else { return }
        let now = ContinuousClock.now
        let first = firstEdit ?? now
        firstEdit = first
        after = min(after ?? revision, revision)
        let delay = min(now.advanced(by: .milliseconds(300)), first.advanced(by: .seconds(1)))
        edits?.cancel()
        edits = Task { [weak self] in
            guard let self else { return }
            do { try await sleep(max(.zero, now.duration(to: delay))) }
            catch { return }
            guard !Task.isCancelled, let revision = after else { return }
            after = nil
            firstEdit = nil
            edits = nil
            do {
                for body in try await records?(revision) ?? [] {
                    try Task.checkCancellation()
                    try await client.send(body)
                }
            } catch {}
        }
    }

    func publish(_ keys: Set<String>) {
        guard client.connected, !client.online.isEmpty, !keys.isEmpty else { return }
        published.formUnion(keys)
        guard publishing == nil else { return }
        publishing = Task { [weak self] in
            guard let self else { return }
            do { try await sleep(.seconds(1)) }
            catch { return }
            guard !Task.isCancelled else { return }
            publishing = nil
            await flushPublications()
        }
    }

    func flushPublications() async {
        publishing?.cancel()
        publishing = nil
        let keys = published.sorted()
        published.removeAll()
        for index in stride(from: 0, to: keys.count, by: 64) {
            let chunk = Array(keys[index..<min(index + 64, keys.count)])
            guard let body = try? JSONEncoder().encode(HubMessage(k: "look", keys: chunk)) else { continue }
            try? await client.send(body)
        }
    }

    private func look(_ keys: Set<String>) {
        waiting.formUnion(keys)
        if waiting.count > 256 { waiting = Set(waiting.sorted().prefix(256)) }
        looking?.cancel()
        looking = Task { [weak self] in
            guard let self else { return }
            for seconds in [0, 2, 2, 4] {
                do { if seconds > 0 { try await sleep(.seconds(seconds)) } }
                catch { return }
                guard !Task.isCancelled else { return }
                let missing = await checkDrive?(waiting) ?? []
                guard !Task.isCancelled else { return }
                waiting = missing
                if waiting.isEmpty { break }
            }
            waiting.removeAll()
            looking = nil
        }
    }

    private func clear() {
        looking?.cancel()
        looking = nil
        waiting.removeAll()
        publishing?.cancel()
        publishing = nil
        published.removeAll()
        edits?.cancel()
        edits = nil
        firstEdit = nil
        after = nil
    }
}
