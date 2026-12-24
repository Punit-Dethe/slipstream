import Foundation

@MainActor
final class HubSync {
    let client: HubClient
    private let sleep: HubClient.Sleep
    var checkDrive: ((Set<String>) async -> Set<String>)?
    var merge: ((HubMessage) async -> Void)?
    var records: ((Int64) async throws -> [Data])?
    var connectionChanged: ((Bool) -> Void)?
    var cloudEnabled: (() -> Bool)?
    var devices: (() -> DeviceList?)?
    var receiveDevices: ((HubMessage, String) -> DeviceList?)?
    var own: String?
    private var memberUpdate: Task<Void, Never>?
    private var fullMembers = false
    /// Whether a removed device can still read this room and write in it.
    private var awaitsKey: Bool { devices?()?.awaitsKey == true }
    private var eligible: [String: String] = [:]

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
            if connected { if cloudEnabled?() ?? true { look([]) }; membershipChanged(full: true) }
            else { clear(); eligible.removeAll() }
        }
        client.received = { [weak self] message, from, directed in
            guard let self else { return }
            if message.k == "members" {
                var message = message
                if awaitsKey {
                    // The rest comes from the local network, from Drive or with the new key.
                    message.members = message.members?.map { offered -> DeviceMember in
                        var member = offered
                        member.keepOwnRemoval()
                        return member
                    }
                    message.accounts = nil
                }
                guard let key = client.key, let own, let sender = devices?()?.wire.first(where: {
                    $0.live && key.address($0.id) == from
                }), let list = receiveDevices?(message, sender.id) else { return }
                if message.backup == true, list.cloudWith(sender.id, own: own) {
                    eligible[from] = sender.id
                    if !published.isEmpty { await flushPublications() }
                }
                else { eligible.removeValue(forKey: from) }
                return
            }
            guard cloudEnabled?() ?? true else { return }
            let allowed = devices == nil || (directed && cloudSender(from))
            switch message.k {
            case "look":
                let known = client.key.map { key in self.devices?()?.wire.contains { key.address($0.id) == from } == true } ?? true
                if allowed || (directed && !known), let keys = message.keys, !keys.isEmpty { look(Set(keys)) }
            case "records": if allowed, !awaitsKey { await merge?(message) }
            default: break
            }
        }
    }

    func onlineChanged() {
        eligible = eligible.filter { client.online.contains($0.key) }
        if cloudEnabled?() ?? true, awaitingDevices() { look([]) }
        membershipChanged(full: true)
    }

    func membershipChanged(full: Bool = false) {
        guard devices != nil, client.connected, !client.online.isEmpty else { return }
        fullMembers = fullMembers || full
        guard memberUpdate == nil else { return }
        memberUpdate = Task { [weak self] in
            guard let self else { return }
            do { try await sleep(.seconds(1)) } catch { return }
            let sendFull = fullMembers
            fullMembers = false
            memberUpdate = nil
            await sendMembers(full: sendFull)
        }
    }

    func sendMembers(_ proposed: DeviceList? = nil, full: Bool = false) async {
        guard let list = proposed ?? devices?(), let own, !client.online.isEmpty else { return }
        let records = list.wire.filter { $0.id == own || (!$0.live && (full || $0.removed?.by == own)) }
        let message = HubMessage(k: "members", members: records, accounts: list.accounts, backup: cloudEnabled?() ?? false)
        guard let body = try? JSONEncoder().encode(message), body.count <= HubMessage.recordLimit else { return }
        try? await client.send(body)
    }

    private func cloudSender(_ address: String) -> Bool {
        guard let own, let id = eligible[address], let list = devices?() else { return false }
        return list.records[id]?.live == true && list.cloudWith(id, own: own)
    }

    private func sendCloud(_ body: Data) async throws {
        guard cloudEnabled?() ?? true else { return }
        if devices == nil { try await client.send(body); return }
        for to in eligible.keys.sorted() where client.online.contains(to) && cloudSender(to) {
            guard cloudEnabled?() ?? true else { return }
            try await client.send(body, to: to)
        }
    }

    func localChange(after revision: Int64) {
        guard cloudEnabled?() ?? true, client.connected, !client.online.isEmpty else { return }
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
                    if !awaitsKey { try await sendCloud(body) }
                }
            } catch {}
        }
    }

    func publish(_ keys: Set<String>) {
        guard cloudEnabled?() ?? true, client.connected, !client.online.isEmpty, !keys.isEmpty else { return }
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
        if devices != nil && eligible.isEmpty { return }
        let keys = published.sorted()
        published.removeAll()
        for index in stride(from: 0, to: keys.count, by: 64) {
            let chunk = Array(keys[index..<min(index + 64, keys.count)])
            guard let body = try? JSONEncoder().encode(HubMessage(k: "look", keys: chunk)) else { continue }
            try? await sendCloud(body)
        }
    }

    func awaitKey() {
        guard cloudEnabled?() ?? true, client.connected else { return }
        look([])
    }

    private func awaitingDevices() -> Bool {
        guard let list = devices?(), let key = client.key else { return false }
        if list.awaitsKey { return true }
        let known = Set(list.wire.map { key.address($0.id) })
        return !client.online.isSubset(of: known)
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
                if waiting.isEmpty && !awaitingDevices() { break }
            }
            waiting.removeAll()
            looking = nil
        }
    }

    private func clear() {
        memberUpdate?.cancel()
        memberUpdate = nil
        fullMembers = false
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
