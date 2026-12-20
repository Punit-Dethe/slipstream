import Foundation
import Network
import SwiftUI

@MainActor
final class ShelfModel: ObservableObject {
    @Published private(set) var pairing: Pairing?
    @Published private(set) var shelf = Shelf()
    @Published private(set) var inbox = Inbox()
    @Published private(set) var progress: TransferProgress?
    @Published private(set) var connectionState: ConnectionState = .needsPairing
    @Published private(set) var multiCategory = false
    @Published private(set) var pairingInProgress = false
    @Published private(set) var lastSync: Date?
    @Published private(set) var queued = 0
    @Published var message: String?
    @Published var phoneName = SharedConfig.deviceName

    var connected: Bool { connectionState == .connected }

    private let discovery = Discovery()
    private var batchProgress = BatchProgress()
    private var disk: Disk?
    private var lan: LAN?
    private var loop: Task<Void, Never>?
    private var active = false
    private var approved = Set<String>()
    private var wakeWait: (() -> Void)?
    private var resetBackoffOnWake = false
    private var pendingManual = false
    private var pendingWork = false
    private var pendingMDNSHints: [LANEndpoint] = []

    private var pathMonitor: NWPathMonitor?
    private let pathQueue = DispatchQueue(label: "app.slipstream.ios.net")
    private var lastPathSignature: String?

    let demo: String?

    init(demo: String? = nil) {
        self.demo = demo
        if demo != nil {
            seedDemo()
        } else if let pairing = PairingStore.load() {
            open(pairing)
        } else {
            connectionState = .needsPairing
        }
    }

    private func open(_ pairing: Pairing) {
        self.pairing = pairing
        connectionState = .offline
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
        if active {
            startNetworkMonitor()
            restart()
        } else {
            stopNetworkMonitor()
            let prior = loop
            prior?.cancel()
            loop = nil
            wakeWait?()
            wakeWait = nil
            lan?.session.invalidateAndCancel()
            lan = nil
            progress = nil
            connectionState = pairing == nil ? .needsPairing : .offline
        }
    }

    func onForegroundActive() {
        guard active, demo == nil, pairing != nil else { return }
        if connectionState == .offline {
            resetBackoffOnWake = true
            wakeWait?()
        }
    }

    func syncNow() {
        guard active, demo == nil, pairing != nil else { return }
        if lan != nil {
            pendingWork = true
            pendingManual = true
            wakeWait?()
        } else if loop != nil {
            pendingManual = true
            resetBackoffOnWake = true
            wakeWait?()
        } else {
            restart(manual: true)
        }
    }

    private func nudgeWork() {
        guard active, demo == nil, pairing != nil else { return }
        if lan != nil {
            pendingWork = true
            wakeWait?()
        } else if loop != nil {
            resetBackoffOnWake = true
            wakeWait?()
        } else {
            restart(manual: true)
        }
    }

    private func restart(manual: Bool = false) {
        let prior = loop
        prior?.cancel()
        wakeWait?()
        wakeWait = nil
        guard active, demo == nil, let pairing, let disk else {
            connectionState = pairing == nil ? .needsPairing : .offline
            return
        }
        loop = Task { [weak self] in
            await prior?.value
            guard let self, !Task.isCancelled else { return }
            await self.run(pairing, disk: disk, manual: manual)
        }
    }

    private func startNetworkMonitor() {
        guard active, demo == nil, pairing != nil, pathMonitor == nil else { return }
        lastPathSignature = nil
        let monitor = NWPathMonitor()
        monitor.pathUpdateHandler = { [weak self] path in
            let localInterfaces = path.availableInterfaces
                .filter { $0.type == .wifi || $0.type == .wiredEthernet }
                .map(\.name)
                .sorted()
                .joined(separator: ",")
            let signature = "\(path.status)-\(localInterfaces)"
            let hasLocal = path.status == .satisfied && !localInterfaces.isEmpty
            Task { @MainActor [weak self] in
                self?.handleNetworkPath(signature: signature, hasLocal: hasLocal)
            }
        }
        pathMonitor = monitor
        monitor.start(queue: pathQueue)
    }

    private func stopNetworkMonitor() {
        pathMonitor?.pathUpdateHandler = nil
        pathMonitor?.cancel()
        pathMonitor = nil
        lastPathSignature = nil
    }

    private func handleNetworkPath(signature: String, hasLocal: Bool) {
        guard active, pairing != nil else { return }
        let previous = lastPathSignature
        lastPathSignature = signature
        guard previous != nil, previous != signature else { return }
        resetBackoffOnWake = true
        pendingMDNSHints.removeAll()
        if lan != nil {
            // Local interface/network changed while connected: drop stale sockets and reconnect immediately.
            lan?.session.invalidateAndCancel()
            lan = nil
            restart()
        } else if hasLocal {
            if loop != nil {
                wakeWait?()
            } else {
                restart()
            }
        }
    }

    private func handleMDNSFound(_ endpoint: LANEndpoint) {
        guard active, pairing != nil, connectionState == .offline else { return }
        if !pendingMDNSHints.contains(endpoint) {
            pendingMDNSHints.insert(endpoint, at: 0)
        }
        resetBackoffOnWake = true
        wakeWait?()
    }

    func pair(_ code: String) async {
        guard pairing == nil, !pairingInProgress else { return }
        guard let offer = Pairing.parse(code) else {
            message = "Scan the pairing QR code shown on the PC."
            return
        }
        pairingInProgress = true
        connectionState = .connecting
        defer { pairingInProgress = false }
        do {
            let (_, paired) = try await discovery.connect(offer, name: phoneName, manual: true)
            try PairingStore.save(paired)
            open(paired)
            startNetworkMonitor()
            restart()
        } catch {
            connectionState = .needsPairing
            message = error.localizedDescription
        }
    }

    func rename() {
        SharedConfig.deviceName = phoneName
        phoneName = SharedConfig.deviceName
        lan?.session.invalidateAndCancel()
        lan = nil
        restart(manual: true)
    }

    func unpair() {
        guard demo == nil else { return }
        do { try PairingStore.clear() } catch { message = error.localizedDescription; return }
        stopNetworkMonitor()
        let prior = loop
        let oldDisk = disk
        prior?.cancel()
        loop = nil
        wakeWait?()
        wakeWait = nil
        lan?.session.invalidateAndCancel()
        lan = nil
        disk = nil
        pairing = nil
        shelf = Shelf()
        inbox = Inbox()
        progress = nil
        connectionState = .needsPairing
        multiCategory = false
        lastSync = nil
        queued = 0
        approved.removeAll()
        pendingMDNSHints.removeAll()
        pendingWork = false
        pendingManual = false
        resetBackoffOnWake = false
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
        nudgeWork()
    }

    func edit(_ path: String, _ data: [String: Any]? = nil) {
        guard let disk else { return }
        do {
            let body = try data.map { try JSONSerialization.data(withJSONObject: $0) }
            try disk.enqueue([], mutation: Mutation(path: path, body: body))
            updateQueue()
            nudgeWork()
        } catch { message = error.localizedDescription }
    }

    func createCategory(_ name: String) {
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        edit("shelf/categories", ["client_id": UUID().uuidString, "name": name])
    }

    func toggleCategory(_ categoryID: String, for clip: Clip) {
        let endpoint = "shelf/items/\(wireEncode(clip.id))/update"
        if multiCategory {
            if clip.isInCategory(categoryID) {
                guard clip.effectiveCategories.count > 1 else { return }
                edit(endpoint, ["remove_category": categoryID])
            } else {
                edit(endpoint, ["add_category": categoryID])
            }
        } else {
            guard categoryID != clip.category else { return }
            edit(endpoint, ["category": categoryID])
        }
    }

    func approve(_ item: OutboxItem) {
        approved.insert(item.id)
        nudgeWork()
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

    private func wakeableSleep(seconds: Double) async {
        let sleepTask = Task {
            try? await Task.sleep(for: .seconds(seconds))
        }
        wakeWait = { sleepTask.cancel() }
        defer { wakeWait = nil }
        await withTaskCancellationHandler {
            await sleepTask.value
        } onCancel: {
            sleepTask.cancel()
        }
    }

    private func waitOfflineBackoff(attempt: Int, fingerprint: String) async {
        let seconds = ConnectionPolicy.backoffSeconds(attempt: attempt, jitterUnit: Double.random(in: 0...1))
        let browser = MDNSBrowser(fingerprint: fingerprint, onEndpoint: { [weak self] endpoint in
            Task { @MainActor [weak self] in
                self?.handleMDNSFound(endpoint)
            }
        })
        browser.start()
        defer { browser.stop() }
        await wakeableSleep(seconds: seconds)
    }

    private func fetchEvents(
        lan: LAN,
        afterOutbox: String? = nil,
        after: String? = nil,
        sinceShelf: String? = nil,
        waitSecs: Int,
        useLegacy: Bool
    ) async throws -> LANEvent {
        if useLegacy {
            var query: [String: String] = [:]
            if let cursor = after ?? afterOutbox { query["after"] = cursor }
            return try JSONDecoder().decode(LANEvent.self, from: await lan.data("outbox/events", query: query))
        }
        var query = ["wait": String(waitSecs)]
        if let afterOutbox {
            query["after_outbox"] = afterOutbox
        } else if let after {
            query["after"] = after
        }
        if let sinceShelf { query["since_shelf"] = sinceShelf }
        return try JSONDecoder().decode(LANEvent.self, from: await lan.data("events", query: query))
    }

    private func waitForEvents(
        lan: LAN,
        afterOutbox: String?,
        after: String?,
        sinceShelf: String?,
        waitSecs: Int,
        useLegacy: Bool
    ) async throws -> LANEvent? {
        let pollTask = Task { [self] in
            try await self.fetchEvents(
                lan: lan,
                afterOutbox: afterOutbox,
                after: after,
                sinceShelf: sinceShelf,
                waitSecs: waitSecs,
                useLegacy: useLegacy
            )
        }
        wakeWait = { pollTask.cancel() }
        defer { wakeWait = nil }
        return try await withTaskCancellationHandler {
            do {
                return try await pollTask.value
            } catch is CancellationError {
                // Distinguish an intentional local wake (enqueue/edit/syncNow) from loop cancellation.
                if Task.isCancelled { throw CancellationError() }
                return nil
            } catch let error as URLError where error.code == .cancelled {
                if Task.isCancelled { throw CancellationError() }
                return nil
            }
        } onCancel: {
            pollTask.cancel()
        }
    }

    private func run(_ original: Pairing, disk: Disk, manual: Bool) async {
        var manual = manual
        var attempt = 0
        while !Task.isCancelled, let current = pairing, current.storageID == original.storageID {
            do {
                connectionState = .connecting
                let hints = pendingMDNSHints
                pendingMDNSHints.removeAll()
                let forceManual = manual || pendingManual
                pendingManual = false
                let (lan, updated) = try await discovery.connect(current, name: phoneName, manual: forceManual, mdnsHints: hints)
                try Task.checkCancellation()
                self.lan = lan
                connectionState = .connected
                multiCategory = lan.multiCategory
                if updated != current {
                    try PairingStore.save(updated)
                    self.pairing = updated
                }
                manual = false
                attempt = 0
                resetBackoffOnWake = false

                // Take an initial /events snapshot BEFORE draining/pulling so no outbox enqueue
                // or shelf mutation can slip in between the initial pull and the parked listener.
                var useLegacyEvents = false
                var eventsAvailable = true
                var lastEvent: LANEvent?
                do {
                    lastEvent = try await fetchEvents(lan: lan, waitSecs: 0, useLegacy: false)
                } catch let error as LANError where error.status == 404 {
                    if error.code != "outbox_unavailable" {
                        do {
                            lastEvent = try await fetchEvents(lan: lan, waitSecs: 0, useLegacy: true)
                            useLegacyEvents = true
                        } catch let legacyError as LANError where legacyError.status == 404 {
                            eventsAvailable = false
                        }
                    } else {
                        eventsAvailable = false
                    }
                } catch let error as LANError where error.status == 409 {
                    lastEvent = nil
                }

                var forceShelf = true
                var forceInbox = true

                while !Task.isCancelled {
                    if let name = lan.pcName, var activePairing = self.pairing, activePairing.pcName != name {
                        activePairing.pcName = name
                        try PairingStore.save(activePairing)
                        self.pairing = activePairing
                    }

                    let hadQueued = ((try? disk.queued().isEmpty) == false)
                    do {
                        let errors = try await Transfers.drain(disk, over: lan, isCurrent: {
                            PairingStore.load()?.storageID == lan.pairing.storageID
                        }) { self.progress = $0 }
                        if let first = errors.first { message = first }
                        if hadQueued { forceShelf = true }
                    } catch let error as LANError where error.status == 423 || error.status == 409 {
                        // PC still owns a live transfer for this job. Leave it in the FIFO.
                    }
                    updateQueue()

                    if !approved.isEmpty {
                        inbox.approved.formUnion(approved)
                        try disk.save(inbox, "inbox.json")
                        approved.removeAll()
                        forceInbox = true
                    }

                    if forceShelf {
                        try await pullShelf(disk, lan: lan)
                    }
                    if forceInbox {
                        try await pullInbox(disk, lan: lan)
                    }
                    if forceShelf || forceInbox {
                        lastSync = Date()
                    }
                    forceShelf = false
                    forceInbox = false

                    if pendingWork {
                        pendingWork = false
                        forceShelf = true
                        forceInbox = true
                        continue
                    }

                    if eventsAvailable {
                        let waitSecs = lastEvent == nil ? 0 : 45
                        let afterOutbox = lastEvent?.outbox_generation
                        let after = afterOutbox == nil ? lastEvent?.generation : nil
                        let sinceShelf = lastEvent == nil ? nil : shelf.cursor
                        let started = Date()
                        do {
                            if let nextEvent = try await waitForEvents(
                                lan: lan,
                                afterOutbox: afterOutbox,
                                after: after,
                                sinceShelf: sinceShelf,
                                waitSecs: waitSecs,
                                useLegacy: useLegacyEvents
                            ) {
                                if nextEvent.isLegacy {
                                    let changed = lastEvent == nil || nextEvent.generation != lastEvent?.generation
                                    forceInbox = changed
                                    forceShelf = changed
                                } else {
                                    forceShelf = nextEvent.hasShelf
                                    forceInbox = nextEvent.hasOutbox
                                }
                                let mergedOutboxGen = nextEvent.outbox_generation ?? lastEvent?.outbox_generation
                                lastEvent = LANEvent(
                                    v: nextEvent.v,
                                    generation: nextEvent.generation,
                                    kind: nextEvent.kind,
                                    kinds: nextEvent.kinds,
                                    outbox_generation: mergedOutboxGen,
                                    shelf_cursor: nextEvent.shelf_cursor
                                )
                                if !forceShelf && !forceInbox && waitSecs > 0 && Date().timeIntervalSince(started) < 2 {
                                    await wakeableSleep(seconds: 1)
                                }
                            } else {
                                // Woken intentionally by enqueue/edit/approve/syncNow while parked.
                                pendingWork = false
                                forceShelf = true
                                forceInbox = true
                            }
                        } catch let error as LANError where error.status == 404 {
                            if !useLegacyEvents && error.code != "outbox_unavailable" {
                                useLegacyEvents = true
                                lastEvent = nil
                            } else {
                                eventsAvailable = false
                                await wakeableSleep(seconds: 5)
                                forceShelf = true
                                forceInbox = true
                            }
                        } catch let error as LANError where error.status == 409 {
                            await wakeableSleep(seconds: 5)
                            forceShelf = true
                            forceInbox = true
                        }
                    } else {
                        await wakeableSleep(seconds: 5)
                        forceShelf = true
                        forceInbox = true
                    }
                }
            } catch let error as LANError where ["device_revoked", "invalid_pair_token"].contains(error.code) {
                unpair()
                message = error.localizedDescription
                return
            } catch {
                if Task.isCancelled { break }
                connectionState = .offline
                lan?.session.invalidateAndCancel()
                lan = nil
                progress = nil
                if let error = error as? LANError, ["storage", "integrity"].contains(error.code) {
                    message = error.localizedDescription
                }
                await waitOfflineBackoff(attempt: attempt, fingerprint: current.fingerprint)
                if resetBackoffOnWake {
                    attempt = 0
                    resetBackoffOnWake = false
                } else {
                    attempt += 1
                }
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
            let removedIDs = updated.apply(page)
            try disk.save(updated, "shelf.json")
            shelf = updated
            if !removedIDs.isEmpty {
                let cacheRoot = disk.root.appendingPathComponent("cache")
                for id in removedIDs {
                    try? FileManager.default.removeItem(at: cacheRoot.appendingPathComponent(wireEncode(id)))
                }
            }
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
        connectionState = .connected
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
