import Foundation
import SwiftUI

@MainActor
final class ShelfModel: ObservableObject {
    @Published private(set) var pairing: Pairing?
    @Published private(set) var shelf = Shelf()
    @Published private(set) var inbox = Inbox()
    @Published private(set) var progress: TransferProgress?
    @Published private(set) var connected = false
    @Published private(set) var pairingInProgress = false
    @Published private(set) var lastSync: Date?
    @Published private(set) var queued = 0
    @Published var message: String?
    @Published var phoneName = SharedConfig.deviceName

    private let discovery = Discovery()
    private var batchProgress = BatchProgress()
    private var disk: Disk?
    private var lan: LAN?
    private var loop: Task<Void, Never>?
    private var active = false
    private var approved = Set<String>()
    let demo: String?

    init(demo: String? = nil) {
        self.demo = demo
        if demo != nil {
            seedDemo()
        } else if let pairing = PairingStore.load() {
            open(pairing)
        }
    }

    private func open(_ pairing: Pairing) {
        self.pairing = pairing
        do {
            let disk = try Disk(pairing: pairing)
            self.disk = disk
            shelf = disk.load(Shelf.self, "shelf.json", fallback: Shelf())
            inbox = disk.load(Inbox.self, "inbox.json", fallback: Inbox())
            updateQueue()
        } catch { message = error.localizedDescription }
    }

    func setActive(_ value: Bool) {
        guard active != value else { return }
        active = value
        restart()
        if !active {
            lan?.session.invalidateAndCancel()
            lan = nil
            connected = false
        }
    }

    func syncNow() { restart(manual: true) }

    private func restart(manual: Bool = false) {
        let prior = loop
        prior?.cancel()
        guard active, demo == nil, let pairing, let disk else { return }
        loop = Task { [weak self] in
            await prior?.value
            guard let self, !Task.isCancelled else { return }
            await self.run(pairing, disk: disk, manual: manual)
        }
    }

    func pair(_ code: String) async {
        guard pairing == nil, !pairingInProgress else { return }
        guard let offer = Pairing.parse(code) else {
            message = "Scan the pairing QR code shown on the PC."
            return
        }
        pairingInProgress = true
        defer { pairingInProgress = false }
        do {
            let (_, paired) = try await discovery.connect(offer, name: phoneName, manual: true)
            try PairingStore.save(paired)
            open(paired)
            restart()
        } catch { message = error.localizedDescription }
    }

    func rename() {
        SharedConfig.deviceName = phoneName
        phoneName = SharedConfig.deviceName
        restart(manual: true)
    }

    func unpair() {
        guard demo == nil else { return }
        do { try PairingStore.clear() } catch { message = error.localizedDescription; return }
        let prior = loop
        let oldDisk = disk
        prior?.cancel()
        loop = nil
        lan?.session.invalidateAndCancel()
        lan = nil
        disk = nil
        pairing = nil
        shelf = Shelf()
        inbox = Inbox()
        progress = nil
        connected = false
        lastSync = nil
        queued = 0
        approved.removeAll()
        batchProgress = BatchProgress()
        Task {
            await prior?.value
            if let oldDisk { try? FileManager.default.removeItem(at: oldDisk.root) }
        }
    }

    func enqueue(_ input: [Incoming], category: String?) async throws {
        guard let disk else { throw LANError(status: 0, code: "offline") }
        _ = try await Task.detached(priority: .userInitiated) { try disk.enqueue(input, category: category) }.value
        updateQueue()
        restart(manual: true)
    }

    func edit(_ path: String, _ data: [String: Any]? = nil) {
        guard let disk else { return }
        do {
            let body = try data.map { try JSONSerialization.data(withJSONObject: $0) }
            try disk.enqueue([], mutation: Mutation(path: path, body: body))
            updateQueue()
            restart(manual: true)
        } catch { message = error.localizedDescription }
    }

    func createCategory(_ name: String) {
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        edit("shelf/categories", ["client_id": UUID().uuidString, "name": name])
    }

    func approve(_ item: OutboxItem) {
        approved.insert(item.id)
        restart(manual: true)
    }

    func receivedFile(_ entry: Received) -> URL? { disk?.receivedFile(entry) }

    func clipFile(_ clip: Clip, thumbnail: Bool = false) async throws -> URL {
        guard let disk else { throw LANError(status: 0, code: "offline") }
        let version = disk.root.appendingPathComponent("cache").appendingPathComponent(wireEncode(clip.id))
            .appendingPathComponent(String(clip.updated))
        let name = safeName(clip.name ?? (clip.has_file && clip.text != nil ? "Note.txt" : "Item"))
        let target = version.appendingPathComponent(thumbnail ? "thumbnail" : name)
        if FileManager.default.fileExists(atPath: target.path) { return target }
        guard let lan else { throw LANError(status: 0, code: "offline") }
        try FileManager.default.createDirectory(at: version, withIntermediateDirectories: true)
        let partial = version.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: partial) }
        try await lan.download("shelf/items/\(wireEncode(clip.id))/\(thumbnail ? "thumb" : "file")",
                               to: partial, expectedSize: thumbnail ? nil : clip.size)
        if !FileManager.default.fileExists(atPath: target.path) { try FileManager.default.moveItem(at: partial, to: target) }
        return target
    }

    private func updateQueue() {
        queued = (try? disk?.queued().count) ?? 0
    }

    private struct Event: Decodable {
        var generation: String
        var outbox_generation: String?
        var kind: String?
    }

    private func run(_ original: Pairing, disk: Disk, manual: Bool) async {
        var manual = manual
        var delay = 3
        while !Task.isCancelled, let pairing, pairing.storageID == original.storageID {
            do {
                let (lan, updated) = try await discovery.connect(pairing, name: phoneName, manual: manual)
                try Task.checkCancellation()
                self.lan = lan
                connected = true
                if updated != pairing {
                    try PairingStore.save(updated)
                    self.pairing = updated
                }
                manual = false
                delay = 3
                var event: Event?
                var eventsAvailable = true
                while !Task.isCancelled {
                    if let name = lan.pcName, var current = self.pairing, current.pcName != name {
                        current.pcName = name
                        try PairingStore.save(current)
                        self.pairing = current
                    }
                    do {
                        let errors = try await Transfers.drain(disk, over: lan, isCurrent: {
                            PairingStore.load()?.storageID == lan.pairing.storageID
                        }) { self.progress = $0 }
                        if let first = errors.first { message = first }
                    } catch let error as LANError where error.status == 423 || error.status == 409 {
                        // PC still owns a live transfer for this job. Leave it in the FIFO.
                    }
                    updateQueue()
                    if !approved.isEmpty {
                        inbox.approved.formUnion(approved)
                        try disk.save(inbox, "inbox.json")
                        approved.removeAll()
                    }
                    let kind = event?.kind
                    if event == nil || kind == nil || kind == "shelf" || kind == "both" {
                        try await pullShelf(disk, lan: lan)
                    }
                    if event == nil || kind == nil || kind == "outbox" || kind == "both" {
                        try await pullInbox(disk, lan: lan)
                    }
                    lastSync = Date()
                    if eventsAvailable {
                        let waitSecs = event == nil ? "0" : "45"
                        var query = ["wait": waitSecs]
                        if let generation = event?.outbox_generation {
                            query["after_outbox"] = generation
                        } else if let generation = event?.generation {
                            query["after"] = generation
                        }
                        if let cursor = shelf.cursor { query["since_shelf"] = cursor }
                        do {
                            let started = Date()
                            event = try JSONDecoder().decode(Event.self, from: await lan.data("events", query: query))
                            if event?.kind == "none", waitSecs != "0", Date().timeIntervalSince(started) < 2 {
                                try await Task.sleep(for: .seconds(1))
                            }
                        } catch let error as LANError where [404, 409].contains(error.status) {
                            eventsAvailable = error.status != 404
                            try await Task.sleep(for: .seconds(5))
                        }
                    } else {
                        try await Task.sleep(for: .seconds(5))
                    }
                }
            } catch let error as LANError where error.code == "device_revoked" {
                unpair()
                message = error.localizedDescription
                return
            } catch {
                if Task.isCancelled { break }
                connected = false
                lan = nil
                progress = nil
                if let error = error as? LANError, ["storage", "integrity"].contains(error.code) {
                    message = error.localizedDescription
                }
                try? await Task.sleep(for: .seconds(delay))
                delay = min(delay * 2, 30)
            }
        }
        progress = nil
    }

    private func pullShelf(_ disk: Disk, lan: LAN) async throws {
        repeat {
            var query = ["wait": "0"]
            if let cursor = shelf.cursor { query["since"] = cursor }
            let data: Data
            do { data = try await lan.data("shelf/changes", query: query) }
            catch let error as LANError where error.status == 404 { return }
            let page = try JSONDecoder().decode(Changes.self, from: data)
            try Task.checkCancellation()
            var updated = shelf
            updated.apply(page)
            try disk.save(updated, "shelf.json")
            shelf = updated
            if !page.more { return }
        } while !Task.isCancelled
    }

    private func pullInbox(_ disk: Disk, lan: LAN) async throws {
        defer { progress = nil }
        for _ in 0..<5 {
            let data: Data
            do { data = try await lan.data("outbox", query: ["wait": "0"]) }
            catch let error as LANError where error.status == 404 { return }
            let listing = try JSONDecoder().decode(OutboxListing.self, from: data).validItems
            try Task.checkCancellation()
            var updated = inbox
            updated.reconcile(listing)
            if updated.pending.map(\.id) != inbox.pending.map(\.id) || updated.approved != inbox.approved {
                try disk.save(updated, "inbox.json")
                inbox = updated
            }
            let unbatched = listing.filter { $0.batch == nil && inbox.delivered[$0.id] == nil && (!$0.isLarge || inbox.approved.contains($0.id)) }
            let legacy = unbatched.count > 1 ? Batch(id: "legacy-\(unbatched[0].id)", total_items: unbatched.count,
                                                    total_bytes: unbatched.reduce(0) { $0 + $1.size }) : nil
            var acknowledged = false
            for item in listing {
                try Task.checkCancellation()
                if inbox.delivered[item.id] == nil {
                    if item.isLarge && !inbox.approved.contains(item.id) { continue }
                    progress = batchProgress.before(item, legacy: legacy)
                    do {
                        let entry = try await Receiver.receive(item, disk: disk, lan: lan)
                        try Task.checkCancellation()
                        var updated = inbox
                        updated.record(entry)
                        try disk.save(updated, "inbox.json")
                        inbox = updated
                        batchProgress.finish(item, legacy: legacy)
                    } catch let error as LANError where error.status == 404 {
                        continue
                    }
                }
                try await lan.data("outbox/\(item.id)/ack", method: "POST")
                acknowledged = true
            }
            if listing.count < 100 || !acknowledged { break }
        }
    }

    private func seedDemo() {
        pairing = Pairing(fingerprint: String(repeating: "a", count: 64), port: 47615,
                          pcName: "Studio PC", addresses: [])
        connected = true
        phoneName = "iPhone"
        lastSync = Date()
        let categories = [
            Category(id: "ideas", name: "Ideas", color: "#91A5B9", order: 0, updated: 1),
            Category(id: "references", name: "References", color: "#8A9E90", order: 1, updated: 1),
            Category(id: "projects", name: "Projects", color: "#A297AF", order: 2, updated: 1)
        ]
        shelf.categories = Dictionary(uniqueKeysWithValues: categories.map { ($0.id, $0) })
        for (index, sample) in [
            ("text", "Use the quieter layout with a single header and more space around the content."),
            ("link", "https://example.org/design"),
            ("color", "#91A5B9"),
            ("text", "Sketch the shelf layout before Friday.")
        ].enumerated() {
            let id = "sample-\(index)"
            shelf.items[id] = Clip(id: id, kind: sample.0, category: "ideas", text: sample.1,
                                   color: sample.0 == "color" ? sample.1 : nil, source: "Studio PC",
                                   size: Int64(sample.1.utf8.count), created: Int64(index), updated: 1,
                                   favorite: index == 0, has_file: false, has_thumb: false)
        }
        let sample = OutboxItem(id: String(repeating: "a", count: 32), kind: "text",
                                text: "Bring the revised notes to the next review.", size: 43, created: 1)
        inbox.received = [Received(item: sample)]
    }
}
