import Darwin
import Foundation
import Network
import SwiftUI
import UIKit

struct PhoneNetworkPath: Equatable {
    let status: NWPath.Status
    let interfaces: [String]
    let subnets: [Subnet]
    let wifi: Bool

    init(status: NWPath.Status, interfaces: [String], subnets: [Subnet], wifi: Bool) {
        self.status = status
        self.interfaces = interfaces.sorted()
        self.subnets = subnets.sorted { ($0.address, $0.mask) < ($1.address, $1.mask) }
        self.wifi = wifi
    }

    var hasLocal: Bool { status == .satisfied && !interfaces.isEmpty }
}

@MainActor
final class ShelfModel: ObservableObject {
    @Published private(set) var pairing: Pairing?
    @Published private(set) var shelf = Shelf() { didSet { home = HomeShelf(shelf) } }
    /// What the first page shows of `shelf`.
    private(set) var home = HomeShelf()
    @Published private(set) var pendingDeletion: PendingDeletion?
    @Published private(set) var inbox = Inbox()
    @Published private(set) var progress: TransferProgress?
    @Published private(set) var connectionState: ConnectionState = .needsPairing
    @Published private(set) var multiCategory = false
    @Published private(set) var pairingInProgress = false
    @Published private(set) var lastSync: Date?
    @Published private(set) var queued = 0
    @Published var message: String?
    @Published var phoneName = SharedConfig.deviceName
    @Published private(set) var devices = DeviceList()
    @Published private(set) var deviceStates: [String: ConnectionState] = [:]
    @Published private(set) var cloudState = CloudBackup.ViewState()
    /// A sign-in to another Google account waits for the user here (ACCOUNT_AND_ALL.md section 3).
    @Published private(set) var accountSwitch: AccountSwitchRequest?
    /// A saved copy waiting for the user to pick where it goes.
    @Published private(set) var copyToSave: URL?
    /// What is in locked collections, after the unlock and until the app leaves the screen.
    @Published var opened: OpenedItems?
    /// The protected item that is shown after its own unlock.
    @Published var shown: Clip?
    @Published private(set) var hasLockKey = false

    struct AccountSwitchRequest: Identifiable {
        let id = UUID()
        let email: String
        /// The devices this device will leave.
        let devices: [String]
        /// Changes made here that have not reached another device yet.
        let unsynced: Int
        var groupConflict = false
    }

    var connected: Bool { connectionState == .connected }
    func deviceOnline(_ id: String) -> Bool { deviceStates[id] == .connected || cloud.hubOnline(id) }
    var usesGroup: Bool { pairing?.group == true }
    var hasLocalLibrary: Bool { library != nil || demoLocks }
    /// True when this iPhone or any other device in the group is signed in to Google.
    var anyDeviceSignedIn: Bool { cloud.signedIn || cloudState.email != nil || devices.groupAccount != nil }
    var computersForSending: [DeviceMember] {
        let last = SharedConfig.lastComputer
        return devices.computers.filter { groupLAN[$0.id] != nil }.sorted {
            ($0.id == last ? 0 : 1, $0.name.v.lowercased(), $0.id) <
                ($1.id == last ? 0 : 1, $1.name.v.lowercased(), $1.id)
        }
    }

    private let discovery = Discovery()
    private lazy var cloud = CloudBackup()
    private var batchProgress = BatchProgress()
    private var disk: Disk?
    private(set) var library: LibraryStore?
    let phoneUnlock = PhoneUnlock()
    var unlocking = false
    /// Goes up with every lock, so that work from before it shows nothing any more.
    var lockSession = 0
    var reading: Task<Void, Never>?
    var settling: Task<Void, Never>?
    var settlePause: Task<Void, Never>?
    var settleDue = false
    var settleFirst = Set<String>()
    var waitingItems: [String: Date] = [:]
    /// Readable copies of locked files, by the digest of the encrypted one.
    var readableFiles: [String: URL] = [:]
    var cover: UIWindow?
    private var rawShelf = Shelf()
    private var pendingDeleteTask: Task<Void, Never>?
    private var displayedRevision: Int64?
    private var lan: LAN?
    private var groupLAN: [String: LAN] = [:]
    private var links: [String: Task<Void, Never>] = [:]
    private var linkPolls: [String: Task<LANEvent, Error>] = [:]
    private var linkWakes: [String: Task<Void, Never>] = [:]
    private var downloadTasks: [String: Task<URL, Error>] = [:]
    private var restoringCopy = false
    private var loop: Task<Void, Never>?
    private(set) var active = false
    private var approved = Set<String>()
    private var wakeWait: (() -> Void)?
    private var resetBackoffOnWake = false
    private var pendingManual = false
    private var pendingWork = false
    private var pendingMDNSHints: [LANEndpoint] = []
    private var switchReply: CheckedContinuation<Bool?, Never>?
    private var copyReply: CheckedContinuation<Bool, Never>?

    private var pathMonitor: NWPathMonitor?
    private let pathQueue = DispatchQueue(label: "app.slipstream.ios.net")
    private var lastPath: PhoneNetworkPath?

    let demo: String?
    private var demoFiles: [String: URL] = [:]

    init(demo: String? = nil) {
        self.demo = demo
        Self.wipeReadableFiles()
        if demo != nil {
            seedDemo()
        } else if let pairing = PairingStore.load() {
            open(pairing)
        } else {
            connectionState = .needsPairing
            if let storageID = SharedConfig.retainedLibrary, let identity = try? PhoneIdentity.load() {
                let local = Pairing(fingerprint: "", port: 0, addresses: [], storageID: storageID)
                if let disk = try? Disk(pairing: local) {
                    let store = LibraryStore(disk: disk, writer: identity.id)
                    try? store.checkKeys()
                    self.disk = disk
                    library = store
                    updateShelf((try? store.shelf()) ?? Shelf())
                    inbox = disk.load(Inbox.self, "inbox.json", fallback: Inbox())
                    multiCategory = true
                }
            } else if SharedConfig.retainedLibrary == nil {
                // The Keychain outlives an app that was deleted.
                try? KeychainVaultKeys.shared.forgetAll()
            }
        }
        if demo == nil {
            cloud.changed = { [weak self] in self?.cloudState = $0 }
            cloud.devicesChanged = { [weak self] in self?.applyCloudDevices($0) }
            cloud.removed = { [weak self] in self?.forgetGroup(retainDevices: true) }
            cloud.accountSwitch = CloudBackup.AccountSwitch(
                confirm: { [weak self] email, groupConflict in await self?.confirmAccountSwitch(email, groupConflict: groupConflict) ?? false },
                wipe: { [weak self] in try await self?.wipeForAccountSwitch() })
            cloud.merged = { [weak self] in
                guard let self else { return }
                let previous = self.displayedRevision
                self.refreshLocalLibrary()
                if previous != self.displayedRevision { self.nudgeGroup() }
            }
            cloudState = cloud.state
            if cloud.signedIn || usesGroup {
                do { try cloud.attach(openLocalLibrary()) }
                catch { message = error.localizedDescription }
            }
        }
    }

    private func updateShelf(_ next: Shelf) {
        rawShelf = next
        shelf = next.applying(pendingDeletion)
        guard let library else { return }
        let hasKey = (try? library.hasKey()) ?? false
        if hasKey != hasLockKey { hasLockKey = hasKey }
        readOpenedAgain()
        settleSoon()
    }

    private func openLocalLibrary() throws -> LibraryStore {
        if let library { return library }
        let local = Pairing(fingerprint: "", port: 0, addresses: [],
                            storageID: pairing?.storageID ?? SharedConfig.retainedLibrary ?? UUID())
        let disk = try self.disk ?? Disk(pairing: local)
        let store = LibraryStore(disk: disk, writer: try PhoneIdentity.load().id)
        try store.migrate()
        try? store.checkKeys()
        self.disk = disk
        library = store
        displayedRevision = nil
        updateShelf(try store.shelf())
        multiCategory = true
        SharedConfig.retainedLibrary = local.storageID
        return store
    }

    func signInToCloud() async {
        guard !restoringCopy else { return }
        commitPendingDelete()
        await cloud.signIn { try openLocalLibrary() }
    }

    func signOutOfCloud(deleteBackup: Bool = false) {
        commitPendingDelete()
        cloud.signOut(deleteBackup: deleteBackup) { [weak self] err in self?.message = err }
    }

    func giveUpCloudDeletion() {
        commitPendingDelete()
        cloud.signOut(givingUpDeletion: true) { [weak self] in self?.message = $0 }
    }

    func deleteCloudBackup() {
        commitPendingDelete()
        cloud.deleteBackup(signOut: false) { [weak self] in self?.message = $0 }
    }

    func resumeCloudBackup() { cloud.resumeBackup() }
    func syncCloudNow() { cloud.syncNow() }

    private func applyCloudDevices(_ list: DeviceList) {
        guard let disk, let own = library?.writer else { return }
        if pairing == nil, list.records[own]?.live == true {
            guard let storageID = SharedConfig.retainedLibrary else { return }
            let connection = Pairing(fingerprint: "", port: 0, deviceID: own, addresses: [],
                                     storageID: storageID, group: true, authorizationID: UUID())
            do {
                try PairingStore.save(connection)
                pairing = connection
                updateQueue()
            } catch { message = error.localizedDescription }
        }
        // A legacy pairing can still upgrade through its existing connection.
        if usesGroup {
            devices = (try? GroupStore(disk: disk).load()) ?? list
            reconcileGroupLinks()
        }
    }

    private func open(_ pairing: Pairing) {
        lockNow()
        self.pairing = pairing
        library = nil
        displayedRevision = nil
        connectionState = .offline
        do {
            let disk = try Disk(pairing: pairing)
            self.disk = disk
            updateShelf(disk.load(Shelf.self, "shelf.json", fallback: Shelf()))
            inbox = disk.load(Inbox.self, "inbox.json", fallback: Inbox())
            if pairing.group == true {
                let store = LibraryStore(disk: disk, writer: try PhoneIdentity.load().id)
                try store.migrate()
                try? store.checkKeys()
                library = store
                updateShelf(try store.shelf())
                devices = try GroupStore(disk: disk).load()
                multiCategory = true
                SharedConfig.retainedLibrary = pairing.storageID
            }
            updateQueue()
        } catch { message = error.localizedDescription }
    }

    func setActive(_ value: Bool) {
        guard active != value else { return }
        if !value { commitPendingDelete() }
        active = value
        if active {
            startNetworkMonitor()
            restart()
        } else {
            if demo == nil { cloud.onBackground() }
            lockNow()
            settling?.cancel()
            settling = nil
            stopNetworkMonitor()
            let prior = loop
            prior?.cancel()
            loop = nil
            wakeWait?()
            wakeWait = nil
            lan?.session.invalidateAndCancel()
            lan = nil
            stopGroupLinks()
            progress = nil
            connectionState = pairing == nil ? .needsPairing : .offline
        }
    }

    func onForegroundActive() {
        guard active, demo == nil else { return }
        if usesGroup, PairingStore.load()?.group != true {
            forgetGroup(LANError(status: 401, code: "removed").localizedDescription)
            return
        }
        let previousRevision = displayedRevision
        if let library, pairing == nil {
            do { try library.migrate() }
            catch { message = error.localizedDescription }
            refreshLocalLibrary()
        }
        cloud.onForeground()
        settleSoon()
        if pairing == nil {
            if let previousRevision, previousRevision != displayedRevision {
                cloud.localChange(after: previousRevision)
            }
            return
        }
        if usesGroup {
            refreshLocalLibrary()
            if let previousRevision, previousRevision != displayedRevision {
                cloud.localChange(after: previousRevision)
            }
            nudgeGroup()
            return
        }
        if connectionState == .offline {
            resetBackoffOnWake = true
            wakeWait?()
        }
    }

    func syncNow() {
        guard active, demo == nil else { return }
        cloud.syncNow()
        guard pairing != nil else { return }
        if usesGroup { nudgeGroup(); return }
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

    func nudgeWork(after revision: Int64? = nil) {
        guard active, demo == nil else { return }
        cloud.localChange(after: revision)
        guard pairing != nil else { return }
        if usesGroup { nudgeGroup(); return }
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
        // The sample library keeps the state it was made with.
        guard demo == nil else { return }
        let prior = loop
        prior?.cancel()
        wakeWait?()
        wakeWait = nil
        guard active, demo == nil, let pairing, let disk else {
            connectionState = pairing == nil ? .needsPairing : .offline
            return
        }
        if pairing.group == true {
            loop = nil
            reconcileGroupLinks()
            return
        }
        loop = Task { [weak self] in
            await prior?.value
            guard let self, !Task.isCancelled else { return }
            await self.run(pairing, disk: disk, manual: manual)
        }
    }

    private func startNetworkMonitor() {
        guard active, demo == nil, pathMonitor == nil else { return }
        lastPath = nil
        let monitor = NWPathMonitor()
        monitor.pathUpdateHandler = { [weak self, weak monitor] path in
            let interfaces = path.availableInterfaces.filter { $0.type == .wifi || $0.type == .wiredEthernet }.map(\.name)
            let next = PhoneNetworkPath(status: path.status, interfaces: interfaces, subnets: Subnet.interfaces(),
                                        wifi: path.status == .satisfied && path.usesInterfaceType(.wifi))
            Task { @MainActor [weak self, weak monitor] in
                guard let self, let monitor, self.pathMonitor === monitor else { return }
                self.handleNetworkPath(next)
            }
        }
        pathMonitor = monitor
        monitor.start(queue: pathQueue)
    }

    private func stopNetworkMonitor() {
        pathMonitor?.pathUpdateHandler = nil
        pathMonitor?.cancel()
        pathMonitor = nil
        lastPath = nil
    }

    private func handleNetworkPath(_ path: PhoneNetworkPath) {
        guard active else { return }
        let changedWiFi = cloud.wifi != path.wifi
        cloud.wifi = path.wifi
        let previous = lastPath
        lastPath = path
        if changedWiFi && path.wifi { cloud.localChange() }
        guard previous != nil, previous != path else { return }
        cloud.networkChanged()
        guard pairing != nil else { return }
        if usesGroup {
            stopGroupLinks()
            reconcileGroupLinks()
            return
        }
        resetBackoffOnWake = true
        pendingMDNSHints.removeAll()
        if lan != nil {
            // Local interface/network changed while connected: drop stale sockets and reconnect immediately.
            lan?.session.invalidateAndCancel()
            lan = nil
            restart()
        } else if path.hasLocal {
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
        guard pairing == nil || usesGroup, !pairingInProgress else { return }
        guard var offer = Pairing.parse(code) else {
            message = "That isn't a Perch code. Open Add a device in Perch on your computer and use the code shown there."
            return
        }
        let alreadyInGroup = usesGroup
        let priorState = connectionState
        if let existing = pairing?.storageID ?? SharedConfig.retainedLibrary { offer.storageID = existing }
        pairingInProgress = true
        if !alreadyInGroup { connectionState = .connecting }
        defer { pairingInProgress = false }
        do {
            let paired: Pairing
            let offNetwork: Bool
            if offer.meeting != nil {
                (paired, offNetwork) = try await PhoneInvitation.enroll(offer, name: phoneName)
            } else {
                (_, paired) = try await discovery.connect(offer, name: phoneName, manual: true)
                offNetwork = false
            }
            if alreadyInGroup, paired.group != true {
                message = "Update Perch on \(paired.pcName ?? "that computer") first."
                return
            }
            try PairingStore.save(paired)
            if alreadyInGroup, let disk {
                pairing = paired
                devices = try GroupStore(disk: disk).load()
                try cloud.attach(openLocalLibrary())
                cloud.membershipChanged()
                reconcileGroupLinks()
                nudgeGroup()
            } else {
                open(paired)
                if cloud.signedIn || usesGroup {
                    try cloud.attach(openLocalLibrary())
                    cloud.membershipChanged()
                }
                startNetworkMonitor()
                restart()
            }
            if offNetwork, !devices.cloudWith(paired.fingerprint, own: paired.deviceID ?? "") {
                message = "Added. They sync when both are on the same Wi-Fi. To sync from anywhere, sign in with Google on both."
            } else if let name = paired.pcName {
                message = "\(name) joined your devices"
            }
        } catch {
            connectionState = alreadyInGroup ? priorState : .needsPairing
            message = error.localizedDescription
        }
    }

    func rename() {
        SharedConfig.deviceName = phoneName
        phoneName = SharedConfig.deviceName
        if usesGroup, let disk {
            do {
                let identity = try PhoneIdentity.load()
                devices = try GroupStore(disk: disk).change { try $0.rename(phoneName, identity: identity) }
                cloud.membershipChanged()
                nudgeGroup()
            } catch { message = error.localizedDescription }
            return
        }
        lan?.session.invalidateAndCancel()
        lan = nil
        restart(manual: true)
    }

    func unpair() {
        guard demo == nil else { return }
        commitPendingDelete()
        do { try PairingStore.clear() } catch { message = error.localizedDescription; return }
        if !cloud.signedIn {
            lockNow()
            try? KeychainVaultKeys.shared.forgetAll()
        }
        stopNetworkMonitor()
        let prior = loop
        let oldDisk = disk
        prior?.cancel()
        loop = nil
        wakeWait?()
        wakeWait = nil
        lan?.session.invalidateAndCancel()
        lan = nil
        if cloud.signedIn {
            pairing = nil
            connectionState = .needsPairing
            startNetworkMonitor()
            return
        }
        disk = nil
        pairing = nil
        updateShelf(Shelf())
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

    func enqueue(_ input: [Incoming], category: String?, computer: String? = nil) async throws {
        guard let disk else { throw LANError(status: 0, code: "offline") }
        let now = Date()
        let revision = category == nil ? nil : try? library?.revision()
        if let library, let category {
            updateShelf(try await Task.detached(priority: .userInitiated) { try library.add(input, category: category, now: now) }.value)
        } else {
            guard pairing != nil else { throw LANError(status: 0, code: "offline") }
            let lastValid = SharedConfig.lastComputer.flatMap { devices.records[$0]?.live == true ? $0 : nil }
            let computer = computer ?? (usesGroup ? computersForSending.first?.id ?? lastValid : nil)
            _ = try await Task.detached(priority: .userInitiated) {
                try disk.enqueue(input, category: category, computer: computer, created: now)
            }.value
            if let computer { SharedConfig.lastComputer = computer }
        }
        updateQueue()
        nudgeWork(after: revision)
    }

    func edit(_ path: String, _ data: [String: Any]? = nil) {
        guard let disk else { return }
        do {
            let revision = try? library?.revision()
            let body = try data.map { try JSONSerialization.data(withJSONObject: $0) }
            let mutation = Mutation(path: path, body: body)
            if let library { updateShelf(try library.edit(mutation)) }
            else { try disk.enqueue([], mutation: mutation) }
            updateQueue()
            if library == nil || (try? library?.revision()) != revision {
                nudgeWork(after: revision)
            }
        } catch { message = error.localizedDescription }
    }

    func setCategoryShared(_ id: String, _ shared: Bool) {
        edit("shelf/categories/\(wireEncode(id))/update", ["shared": shared])
    }

    /// Turning backup off asks first: keep what is in Drive, or remove it from Drive (ACCOUNT_AND_ALL.md section 4).
    func setCategoryCloud(_ id: String, _ cloud: Bool, removeFromDrive: Bool = false) {
        var body: [String: Any] = ["cloud": cloud]
        if !cloud && removeFromDrive { body["drive"] = "remove" }
        edit("shelf/categories/\(wireEncode(id))/update", body)
    }

    static let undoDuration: Duration = .milliseconds(4200)

    /// Deletes a clip from one place (All or a category), or everywhere when `place` is nil, with a 4.2 s Undo window.
    func delete(_ clip: Clip, from place: String?) {
        scheduleDelete([clip], from: place)
    }

    /// Schedules single or multi-item deletion with a 4.2 s Undo window before committing to library, sync, or disk.
    func scheduleDelete(_ clips: [Clip], from place: String?) {
        let eligible = clips.filter { !$0.favorite }
        guard !eligible.isEmpty else {
            message = "Unstar to delete"
            return
        }
        commitPendingDelete()
        let effectivePlace = hasLocalLibrary ? place : nil
        let text = PendingDeletion.toastMessage(clips: eligible, place: effectivePlace, in: rawShelf)
        stagePendingDeletion(PendingDeletion(target: .items(ids: eligible.map(\.id), place: effectivePlace), message: text))
    }

    /// Deletes what is in the collection, with Undo; the collection stays. `everywhere` also deletes what is in
    /// other places too.
    func scheduleClear(_ category: Category, everywhere: Bool) {
        commitPendingDelete()
        let (ids, kept) = PendingDeletion.cleared(category.id, in: category.isLocked ? openedShelf : rawShelf)
        guard !ids.isEmpty else {
            message = kept > 0 ? "Starred kept" : "Nothing to clear"
            return
        }
        stagePendingDeletion(PendingDeletion(target: .items(ids: ids, place: everywhere ? nil : category.id),
                                             message: kept > 0 ? "Cleared · starred kept" : "Cleared"))
    }

    /// Schedules deleting a category with a 4.2 s Undo window before committing to library, sync, or disk.
    func scheduleDeleteCategory(_ category: Category) {
        commitPendingDelete()
        stagePendingDeletion(PendingDeletion(target: .category(id: category.id, name: category.name), message: "Deleted"))
    }

    private func stagePendingDeletion(_ pending: PendingDeletion) {
        pendingDeletion = pending
        shelf = rawShelf.applying(pending)
        let pendingID = pending.id
        pendingDeleteTask?.cancel()
        pendingDeleteTask = Task { [weak self] in
            do { try await Task.sleep(for: Self.undoDuration) } catch { return }
            guard let self, self.pendingDeletion?.id == pendingID else { return }
            self.commitPendingDelete()
        }
    }

    func undoPendingDelete() {
        pendingDeleteTask?.cancel()
        pendingDeleteTask = nil
        guard pendingDeletion != nil else { return }
        pendingDeletion = nil
        shelf = rawShelf
    }

    /// Commits any waiting delete immediately (called on Undo expiry, app background/termination, or destructive transitions).
    func commitPendingDelete() {
        pendingDeleteTask?.cancel()
        pendingDeleteTask = nil
        guard let pending = pendingDeletion else { return }
        opened?.items = openedShelf.items
        pendingDeletion = nil
        if library == nil { updateShelf(rawShelf.applying(pending)) }
        switch pending.target {
        case .items(let ids, let place):
            for id in ids {
                let path = "shelf/items/\(wireEncode(id))/delete"
                if let place {
                    // Without the library a delete takes the item away everywhere, which was not asked for.
                    if hasLocalLibrary { edit(path, ["place": place]) }
                } else { edit(path) }
            }
        case .category(let id, _):
            edit("shelf/categories/\(wireEncode(id))/delete")
        }
    }

    /// Puts a clip in All or takes it out. The last place a clip is in is left to Delete.
    func toggleAll(for clip: Clip) {
        let places = shelf.places(of: clip)
        let inAll = places.contains(LibraryState.allUID)
        guard hasLocalLibrary, !inAll || places.count > 1 else { return }
        edit("shelf/items/\(wireEncode(clip.id))/update", [inAll ? "remove_category" : "add_category": LibraryState.allUID])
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
                let last = hasLocalLibrary ? shelf.places(of: clip).count <= 1 : clip.effectiveCategories.count <= 1
                guard !last else { return }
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

    func receivedFile(_ entry: Received) -> URL? { demo == nil ? disk?.receivedFile(entry) : demoFiles[entry.id] }

    func cachedClipFile(_ clip: Clip) -> URL? {
        guard let library, let hash = clip.blobHash else { return nil }
        if clip.isOpened, (try? library.sealedFile(clip.id)) != nil { return readableFiles[hash] }
        let files = FileManager.default
        let target = library.blob(hash)
        if files.fileExists(atPath: target.path) { return try? library.namedBlob(target, for: clip, hash: hash) }
        let pending = library.awaiting(hash)
        if files.fileExists(atPath: pending.path) { return try? library.namedBlob(pending, for: clip, hash: hash) }
        return nil
    }

    func cloudFileIsRemote(_ clip: Clip) -> Bool {
        if demo != nil, clip.blobHash == "demo-remote" { return true }
        guard let library, let hash = clip.blobHash, cloudState.blobs.contains(hash) else { return false }
        let files = FileManager.default
        return !files.fileExists(atPath: library.blob(hash).path) && !files.fileExists(atPath: library.awaiting(hash).path)
    }

    func hasThumbnail(_ clip: Clip) -> Bool {
        clip.has_thumb || (clip.blobHash.map(cloudState.thumbnails.contains) ?? false)
    }

    func clipFile(_ clip: Clip, thumbnail: Bool = false) async throws -> URL {
        guard let disk else { throw LANError(status: 0, code: "offline") }
        if clip.isOpened, !thumbnail, let file = try await readableFile(clip) { return file }
        if let library, let hash = clip.blobHash, !thumbnail {
            let file = try await blob(hash, of: clip.syncUID ?? clip.id, size: clip.size, in: library)
            return try library.namedBlob(file, for: clip, hash: hash)
        }
        let legacyID = try library?.legacyID(for: clip.syncUID ?? clip.id) ?? clip.id
        let version = disk.root.appendingPathComponent("cache").appendingPathComponent(wireEncode(legacyID))
            .appendingPathComponent(String(clip.updated))
        let name = safeName(clip.name ?? (clip.has_file && clip.text != nil ? "Note.txt" : "Item"))
        let target = version.appendingPathComponent(thumbnail ? "thumbnail" : name)
        if FileManager.default.fileExists(atPath: target.path) { return target }
        let computers = lan.map { [$0] } ?? computersForSending.compactMap { groupLAN[$0.id] }
        for lan in computers {
            let partial = version.appendingPathComponent(UUID().uuidString)
            defer { try? FileManager.default.removeItem(at: partial) }
            do {
                try FileManager.default.createDirectory(at: version, withIntermediateDirectories: true)
                try await lan.download("shelf/items/\(wireEncode(legacyID))/\(thumbnail ? "thumb" : "file")",
                                       to: partial, expectedSize: thumbnail ? nil : clip.size)
                if !FileManager.default.fileExists(atPath: target.path) { try FileManager.default.moveItem(at: partial, to: target) }
                return target
            } catch let error as LANError where error.code == "removed" {
                forgetGroup(error.localizedDescription)
                throw error
            } catch let error as LANError where error.code == "storage" {
                throw error
            } catch { try Task.checkCancellation() }
        }
        if thumbnail, let hash = clip.blobHash, cloudState.thumbnails.contains(hash) {
            if let task = downloadTasks["thumb:" + hash] { return try await task.value }
            let target = disk.root.appendingPathComponent("cache").appendingPathComponent("thumb-" + hash)
            let task = Task { try await cloud.fetch(.thumbnail, hash: hash, size: 0, target: target) }
            downloadTasks["thumb:" + hash] = task
            defer { downloadTasks["thumb:" + hash] = nil }
            return try await task.value
        }
        throw LANError(status: 0, code: "offline")
    }

    /// A file as it is stored, from this phone, a computer nearby or Google Drive.
    func blob(_ hash: String, of uid: String, size: Int64, in library: LibraryStore) async throws -> URL {
        if let task = downloadTasks[hash] { return try await task.value }
        let computers = computersForSending.compactMap { groupLAN[$0.id] }
        let task = Task {
            do { return try await GroupSync.download(uid, hash: hash, size: size, store: library, computers: computers) }
            catch let error as LANError where error.code == "removed" || error.code == "storage" { throw error }
            catch {
                try Task.checkCancellation()
                if !cloud.signedIn { throw error }
            }
            return try await cloud.fetch(.blob, hash: hash, size: size, target: library.blob(hash))
        }
        downloadTasks[hash] = task
        defer { downloadTasks[hash] = nil }
        do {
            let file = try await task.value
            if cloudState.blobs.contains(hash) { objectWillChange.send() }
            return file
        } catch let error as LANError where error.code == "removed" { forgetGroup(error.localizedDescription); throw error }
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
            var query = ["wait": String(waitSecs)]
            if let cursor = afterOutbox ?? after { query["after"] = cursor }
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
                if try await upgradeLegacyConnection(lan, disk: disk) { return }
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
                            lan.pairing.matchesConnection(PairingStore.load())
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
            } catch let error as LANError where ["device_revoked", "invalid_pair_token", "removed"].contains(error.code) {
                if error.code == "removed" { forgetGroup(error.localizedDescription); return }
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

    private func upgradeLegacyConnection(_ lan: LAN, disk: Disk) async throws -> Bool {
        // Legacy uploads must finish before their remaining jobs are imported as stamped writes.
        guard let lock = disk.drainLock() else { return false }
        defer { close(lock) }
        guard let upgraded = try await lan.upgrade() else { return false }
        try Task.checkCancellation()
        let store = LibraryStore(disk: disk, writer: try PhoneIdentity.load().id)
        try store.migrate()
        try PairingStore.save(upgraded)
        open(upgraded)
        if cloud.signedIn || usesGroup { try cloud.attach(openLocalLibrary()) }
        lan.session.invalidateAndCancel()
        self.lan = nil
        loop = nil
        reconcileGroupLinks()
        return true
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
            var updated = rawShelf
            let removedIDs = updated.apply(page)
            try disk.save(updated, "shelf.json")
            updateShelf(updated)
            if !removedIDs.isEmpty {
                let cacheRoot = disk.root.appendingPathComponent("cache")
                for id in removedIDs {
                    try? FileManager.default.removeItem(at: cacheRoot.appendingPathComponent(wireEncode(id)))
                }
            }
            if !page.more { return }
        } while !Task.isCancelled
    }

    func refreshLocalLibrary() {
        guard let library else { return }
        do {
            let revision = try library.revision()
            guard revision != displayedRevision else { return }
            updateShelf(try library.shelf())
            displayedRevision = revision
        }
        catch { message = LANError(status: 0, code: "storage").localizedDescription }
    }

    private func nudgeGroup(except: String? = nil) {
        for (id, poll) in linkPolls where id != except { poll.cancel() }
        for (id, wait) in linkWakes where id != except { wait.cancel() }
    }

    private func stopGroupLinks() {
        links.values.forEach { $0.cancel() }
        groupLAN.values.forEach { $0.session.invalidateAndCancel() }
        downloadTasks.values.forEach { $0.cancel() }
        links.removeAll()
        linkPolls.removeAll()
        linkWakes.removeAll()
        groupLAN.removeAll()
        deviceStates.removeAll()
    }

    private func reconcileGroupLinks() {
        guard active, !restoringCopy, let pairing, pairing.group == true, let disk, let library else { return }
        let members = devices.dialableComputers
        let ids = Set(members.map(\.id))
        for id in Array(links.keys) where !ids.contains(id) {
            links.removeValue(forKey: id)?.cancel()
            linkPolls.removeValue(forKey: id)?.cancel()
            linkWakes.removeValue(forKey: id)?.cancel()
            groupLAN.removeValue(forKey: id)?.session.invalidateAndCancel()
            deviceStates[id] = nil
        }
        for member in members where links[member.id] == nil {
            links[member.id] = Task { [weak self] in
                guard let self else { return }
                await self.runComputer(member.id, pairing: pairing, disk: disk, store: library)
            }
        }
        updateGroupState()
    }

    private func updateGroupState() {
        if !groupLAN.isEmpty { connectionState = .connected }
        else if deviceStates.values.contains(.connecting) { connectionState = .connecting }
        else { connectionState = pairing == nil ? .needsPairing : .offline }
    }

    private func runComputer(_ id: String, pairing: Pairing, disk: Disk, store: LibraryStore) async {
        let discovery = Discovery()
        let group = GroupStore(disk: disk)
        var attempt = 0
        var hints: [LANEndpoint] = []
        var lastHost: String?
        while !Task.isCancelled, let member = devices.records[id], member.live {
            do {
                // Later attempts are frequent and stay quiet, or the state would flicker.
                if attempt < 4 { deviceStates[id] = .connecting }
                updateGroupState()
                let extra = lastHost.map { [$0] } ?? []
                let (lan, _) = try await discovery.connect(member.endpoint(for: pairing, extraAddresses: extra),
                                                           name: phoneName, mdnsHints: hints)
                try Task.checkCancellation()
                lastHost = lan.host
                groupLAN[id] = lan
                deviceStates[id] = .connected
                updateGroupState()
                attempt = 0
                // Take an initial /events snapshot before syncing so no outbox or collection update slips between pull and wait.
                var event = try? JSONDecoder().decode(LANEvent.self, from: await lan.data("events", query: ["wait": "0"]))
                var exchangedRevision: String?
                var lastExchange = Date.distantPast
                while !Task.isCancelled {
                    var current = try group.load()
                    guard let own = pairing.deviceID, current.records[own]?.live == true else {
                        throw LANError(status: 401, code: "removed")
                    }
                    if exchangedRevision != current.metadataRevision || Date().timeIntervalSince(lastExchange) >= 15 {
                        let sentRevision = current.metadataRevision
                        current = try await lan.exchangeDevices(group, force: exchangedRevision != nil)
                        try Task.checkCancellation()
                        // If a local edit landed while the exchange was in flight, send it on the next pass.
                        let latestRevision = (try? group.load().metadataRevision) ?? current.metadataRevision
                        exchangedRevision = latestRevision == current.metadataRevision ? current.metadataRevision : sentRevision
                        lastExchange = Date()
                        if current != devices {
                            devices = current
                            reconcileGroupLinks()
                            nudgeGroup(except: id)
                            cloud.membershipChanged()
                        }
                    }
                    let changed: Bool
                    do { changed = try await GroupSync.sync(store, with: lan) }
                    catch let failure as LANError where [403, 404].contains(failure.status) { changed = false }
                    try Task.checkCancellation()
                    if changed { nudgeGroup(except: id) }
                    let previousRevision = displayedRevision
                    refreshLocalLibrary()
                    if changed || displayedRevision != previousRevision { cloud.localChange() }
                    do {
                        let failures = try await Transfers.drain(disk, over: lan, isCurrent: {
                            pairing.matchesConnection(PairingStore.load())
                        }) { self.progress = $0 }
                        if let failure = failures.first { message = failure }
                    } catch let error as LANError where [409, 423].contains(error.status) {}
                    updateQueue()
                    if !approved.isEmpty {
                        inbox.approved.formUnion(approved)
                        try disk.save(inbox, "inbox.json")
                        approved.removeAll()
                    }
                    try await pullInbox(disk, lan: lan)
                    lastSync = Date()
                    var query = ["wait": event == nil ? "0" : "15"]
                    if let last = event?.outbox_generation { query["after_outbox"] = last }
                    else if let last = event?.generation { query["after"] = last }
                    if let shelfCursor = event?.shelf_cursor { query["since_shelf"] = shelfCursor }
                    let poll = Task { [query] in
                        try JSONDecoder().decode(LANEvent.self, from: await lan.data("events", query: query))
                    }
                    linkPolls[id] = poll
                    let started = Date()
                    do {
                        let nextEvent = try await withTaskCancellationHandler {
                            try await poll.value
                        } onCancel: { poll.cancel() }
                        event = LANEvent(
                            v: nextEvent.v,
                            generation: nextEvent.generation,
                            kind: nextEvent.kind,
                            kinds: nextEvent.kinds,
                            outbox_generation: nextEvent.outbox_generation ?? event?.outbox_generation,
                            shelf_cursor: nextEvent.shelf_cursor ?? event?.shelf_cursor
                        )
                    } catch is CancellationError {
                        try Task.checkCancellation()
                    } catch let error as URLError where error.code == .cancelled {
                        try Task.checkCancellation()
                    } catch let error as LANError where [404, 409].contains(error.status) {
                        await groupSleep(id, seconds: 5)
                    }
                    if !poll.isCancelled, Date().timeIntervalSince(started) < 0.5 {
                        await groupSleep(id, seconds: 0.5)
                    }
                    linkPolls[id] = nil
                }
            } catch let error as LANError where error.code == "removed" && !removalIsOlder {
                if !Task.isCancelled { forgetGroup(error.localizedDescription) }
                return
            } catch {
                guard !Task.isCancelled else { return }
                groupLAN.removeValue(forKey: id)?.session.invalidateAndCancel()
                deviceStates[id] = .offline
                updateGroupState()
                let browser = MDNSBrowser(fingerprint: id, onEndpoint: { [weak self] endpoint in
                    Task { @MainActor [weak self] in
                        self?.groupHints[id] = endpoint
                        self?.linkWakes[id]?.cancel()
                    }
                })
                browser.start()
                let longest = groupLAN.isEmpty ? ConnectionPolicy.maxAloneSeconds : ConnectionPolicy.maxBackoffSeconds
                await groupSleep(id, seconds: ConnectionPolicy.backoffSeconds(attempt: attempt, jitterUnit: Double.random(in: 0...1),
                                                                              longest: longest))
                browser.stop()
                hints = groupHints.removeValue(forKey: id).map { [$0] } ?? []
                attempt = min(attempt + 1, 12)
            }
        }
    }

    private var groupHints: [String: LANEndpoint] = [:]

    private func groupSleep(_ id: String, seconds: Double) async {
        let wait = Task<Void, Never> {
            do { try await Task.sleep(for: .seconds(seconds)) } catch {}
        }
        linkWakes[id] = wait
        await withTaskCancellationHandler { await wait.value } onCancel: { wait.cancel() }
        if !Task.isCancelled { linkWakes[id] = nil }
    }

    func removeDevice(_ id: String) {
        guard let disk, let own = pairing?.deviceID, id != own else { return }
        let group = GroupStore(disk: disk)
        do {
            let identity = try PhoneIdentity.load()
            devices = try group.change { try $0.remove(id, identity: identity) }
            reconcileGroupLinks()
            nudgeGroup()
            Task {
                do { try await cloud.replaceHubKey() } catch {
                    cloud.membershipChanged()
                    message = error.localizedDescription
                }
            }
        } catch { message = error.localizedDescription }
    }

    func leaveDevices() async {
        commitPendingDelete()
        if cloud.signedIn && !cloudState.needsSignIn {
            do {
                try await cloud.leave()
                if usesGroup, let disk {
                    let group = GroupStore(disk: disk)
                    if let leaving = try? group.load() {
                        for lan in Array(groupLAN.values) {
                            do {
                                _ = try await lan.sendDevices(leaving, store: group, leaving: true)
                                break
                            } catch { continue }
                        }
                    }
                }
                forgetGroup(retainDevices: true)
            } catch { message = error.localizedDescription }
            return
        }
        if cloud.signedIn { cloud.signOut(withdraw: false) }
        guard usesGroup else { unpair(); return }
        guard let disk, let own = pairing?.deviceID else { return }
        let group = GroupStore(disk: disk)
        do {
            let identity = try PhoneIdentity.load()
            var leaving = try group.load()
            try leaving.remove(own, identity: identity)
            await cloud.sendLeaving(leaving)
            for lan in Array(groupLAN.values) {
                do {
                    _ = try await lan.sendDevices(leaving, store: group, leaving: true)
                    break
                } catch let error as LANError where error.code == "removed" {
                    break
                } catch { try Task.checkCancellation() }
            }
            forgetGroup()
        } catch { message = error.localizedDescription }
    }

    /// A computer that has not read a new sign-in yet answers with the removal before it. A signed removal is in the list.
    private var removalIsOlder: Bool {
        guard cloud.justJoined, let disk, let own = pairing?.deviceID else { return false }
        return (try? GroupStore(disk: disk).load().records[own]?.live) == true
    }

    private func forgetGroup(_ reason: String? = nil, retainDevices: Bool = false) {
        guard let disk, reason == nil || !removalIsOlder else { return }
        do {
            let own = pairing?.deviceID ?? ""
            if let pairing { SharedConfig.retainedLibrary = pairing.storageID }
            SharedConfig.lastComputer = nil
            try PairingStore.clear()
            stopGroupLinks()
            loop?.cancel()
            loop = nil
            stopNetworkMonitor()
            self.pairing = nil
            devices = DeviceList()
            connectionState = .needsPairing
            // Only a signed removal is worth keeping, for signing in again. With the old computers still listed as
            // they were, the phone would dial them after signing in and get the same removal before they read it.
            let group = GroupStore(disk: disk)
            let stillListed = try group.load().records[own]?.live != false
            if !retainDevices, stillListed || !cloud.signedIn { try group.clear() }
            try library?.resetLinks()
            if reason != nil { cloud.signOut() }
            cloud.forgetGroupHub()
            startNetworkMonitor()
            message = reason
        } catch { message = error.localizedDescription }
    }

    private func pullInbox(_ disk: Disk, lan: LAN) async throws {
        defer { progress = nil }
        for _ in 0..<5 {
            let data: Data
            do { data = try await lan.data("outbox", query: ["wait": "0"]) }
            catch let error as LANError where error.status == 404 { return }
            let source = lan.pairing.group == true ? lan.pairing.fingerprint : nil
            let listing = try JSONDecoder().decode(OutboxListing.self, from: data).validItems.map { item in
                var item = item
                item.computer = source
                return item
            }
            try Task.checkCancellation()
            var updated = inbox
            updated.reconcile(listing, computer: source, originalComputer: pairing?.fingerprint)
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

    // MARK: - Switching Google accounts (ACCOUNT_AND_ALL.md section 3)

    private func confirmAccountSwitch(_ email: String, groupConflict: Bool) async -> Bool {
        commitPendingDelete()
        let own = pairing?.deviceID
        var names = devices.wire.filter { $0.live && $0.id != own }.map(\.name.v)
        if names.isEmpty, !usesGroup, let pcName = pairing?.pcName { names = [pcName] }
        let backedUp = await cloud.backedUpRevision()
        let unsynced = (try? library?.unsyncedChanges(driveRevision: backedUp)) ?? 0
        let choice: Bool? = await withCheckedContinuation { reply in
            switchReply?.resume(returning: nil)
            switchReply = reply
            accountSwitch = AccountSwitchRequest(email: email, devices: names.sorted(), unsynced: unsynced, groupConflict: groupConflict)
        }
        // The warning stays up while the copy is saved, so picking where it goes happens on top of it.
        defer { accountSwitch = nil }
        guard let saveCopy = choice else { return false }
        if saveCopy { return await saveCopyFirst() }
        return true
    }

    /// Answers the warning: nil cancels, otherwise whether to save a copy first.
    func answerAccountSwitch(saveCopy: Bool?) {
        let reply = switchReply
        switchReply = nil
        reply?.resume(returning: saveCopy)
    }

    /// Writes the copy and waits until the user has put it somewhere. Not saving it cancels the switch.
    private func saveCopyFirst() async -> Bool {
        guard let library else { return true }
        let name = phoneName
        do {
            let file = try await Task.detached(priority: .userInitiated) { try CopyArchive.write(library, device: name) }.value
            defer { try? FileManager.default.removeItem(at: file.deletingLastPathComponent()) }
            return await withCheckedContinuation { reply in
                copyReply?.resume(returning: false)
                copyReply = reply
                copyToSave = file
            }
        } catch {
            message = error.localizedDescription
            return false
        }
    }

    func finishSavingCopy(_ saved: Bool) {
        let reply = copyReply
        copyReply = nil
        copyToSave = nil
        reply?.resume(returning: saved)
    }

    /// Leaves the old group over the local network, stops every transfer and removes this device's data. Settings
    /// that are not data (name, Google account digest) stay.
    private func wipeForAccountSwitch() async throws {
        commitPendingDelete()
        if let disk { try DriveStore.discardLocalBackup(in: disk.root) }
        if usesGroup, let disk, let own = pairing?.deviceID {
            let group = GroupStore(disk: disk)
            do {
                let identity = try PhoneIdentity.load()
                var leaving = try group.load()
                try leaving.remove(own, identity: identity)
                for lan in Array(groupLAN.values) {
                    do {
                        _ = try await lan.sendDevices(leaving, store: group, leaving: true)
                        break
                    } catch { continue }
                }
            } catch {}
        }
        lockNow()
        settling?.cancel()
        let running = Array(links.values) + [loop, settling].compactMap { $0 }
        settling = nil
        settleFirst = []
        waitingItems = [:]
        let downloads = Array(downloadTasks.values)
        stopGroupLinks()
        downloadTasks.removeAll()
        loop?.cancel()
        loop = nil
        wakeWait?()
        wakeWait = nil
        lan?.session.invalidateAndCancel()
        lan = nil
        for task in running { await task.value }
        for task in downloads { _ = try? await task.value }
        try? PairingStore.clear()
        let oldRoot = disk?.root
        disk = nil
        library = nil
        displayedRevision = nil
        pairing = nil
        devices = DeviceList()
        updateShelf(Shelf())
        inbox = Inbox()
        progress = nil
        queued = 0
        lastSync = nil
        multiCategory = false
        approved.removeAll()
        pendingMDNSHints.removeAll()
        pendingWork = false
        pendingManual = false
        batchProgress = BatchProgress()
        connectionState = .needsPairing
        SharedConfig.retainedLibrary = nil
        SharedConfig.lastComputer = nil
        SharedConfig.clockOffset = 0
        if let oldRoot { try? FileManager.default.removeItem(at: oldRoot) }
        SavedFiles().forgetAll()
        try? KeychainVaultKeys.shared.forgetAll()
        hasLockKey = false
    }

    var canRestoreCopy: Bool {
        demo == nil && (pairing == nil || usesGroup) && !cloud.signedIn && !cloudState.deletionPending &&
            !cloudState.signingIn && !restoringCopy
    }

    func restoreCopy(from url: URL) async {
        commitPendingDelete()
        guard canRestoreCopy else { return }
        restoringCopy = true
        defer { restoringCopy = false; reconcileGroupLinks() }
        do {
            _ = try await Task.detached(priority: .userInitiated) { try CopyArchive.manifest(url) }.value
            let running = Array(links.values)
            let transfers = Array(downloadTasks.values)
            stopGroupLinks()
            for task in running { await task.value }
            for task in transfers { _ = try? await task.value }
            let library = try openLocalLibrary()
            try await Task.detached(priority: .userInitiated) { try CopyArchive.restore(url, into: library) }.value
            displayedRevision = nil
            refreshLocalLibrary()
            try DriveStore.discardLocalBackup(in: library.disk.root)
        } catch { message = error.localizedDescription }
    }

    /// Tells the screenshot run that the page is on the screen. A busy simulator can take many seconds to get there.
    func reportFirstFrame() {
        #if DEBUG
        guard demo != nil else { return }
        let frames = FrameCounter { try? Data().write(to: FileManager.default.temporaryDirectory.appendingPathComponent("screen-is-up")) }
        CADisplayLink(target: frames, selector: #selector(FrameCounter.tick(_:))).add(to: .main, forMode: .common)
        #endif
    }

    private func seedDemo() {
        #if DEBUG
        let screen = demo?.dropFirst("--screenshot-".count) ?? ""
        let now = Int64(Date().timeIntervalSince1970)
        phoneName = "iPhone"
        if screen.hasPrefix("home-new") { return }
        let crowded = screen.contains("-long")
        pairing = Pairing(fingerprint: String(repeating: "a", count: 64), port: 47615,
                          pcName: crowded ? "Workstation in the attic studio by the window" : "Studio PC", addresses: [])
        connectionState = crowded ? .offline : .connected
        queued = crowded ? 2 : 0
        lastSync = Date()
        if screen.hasPrefix("home-empty") { return }

        var categories = [
            Category(id: "ideas", name: "Ideas", color: nil, order: 0, updated: 1),
            Category(id: "travel", name: "Travel", color: "#18353B", order: 1, updated: 1),
            Category(id: "studio", name: "Studio", color: "#40271E", order: 2, updated: 1),
            Category(id: "reading", name: "Reading", color: "#3A2E1B", order: 3, updated: 1)
        ]
        // "home-7" has seven collections, and so on.
        let wanted = screen.split(separator: "-").dropFirst().first.flatMap { Int($0) } ?? (screen.hasPrefix("collections") ? 30 : nil)
        if let wanted {
            let names = ["Recipes for long winter evenings", "Garden", "Gift ideas", "Workshop", "Music"]
            let colors = ["#1A2B45", "#3E1D24", "#1B3328", "#2B3321"]
            for index in categories.count..<max(wanted, categories.count) {
                categories.append(Category(id: "more-\(index)", name: index == 4 ? "Private" : names[index % 5], color: colors[index % 4],
                                           order: index, updated: 1, locked: index == 4))
            }
            categories = Array(categories.prefix(wanted))
        }
        if crowded {
            categories[0].name = "Everything we might still want to do with the old boathouse"
            for index in 0..<14 {
                let colors = ["#1A2B45", "#3E1D24", "#1B3328", "#2B3321", nil]
                categories.append(Category(id: "more-\(index)", name: ["Recipes", "Gift ideas", "Garden", "Workshop drawings 2026"][index % 4],
                                           color: colors[index % 5], order: 4 + index, updated: 1))
            }
        }
        func item(_ id: String, _ kind: String, _ minutes: Int64, _ places: [String], text: String? = nil, title: String? = nil,
                  name: String? = nil, mime: String? = nil, source: String, rich: String? = nil, size: Int64 = 40,
                  star: Bool = false, remote: Bool = false, picture: Data? = nil) -> Clip {
            Clip(id: "demo-" + id, kind: kind, category: places.first, text: text, title: title, url: kind == "link" ? text : nil,
                 color: kind == "color" ? text : nil, name: name, mime: mime, source: source, rich_html: rich, size: size,
                 created: (now - minutes * 60) * 1000, updated: 1, favorite: star, has_file: name != nil, has_thumb: false,
                 has_rich: rich != nil, categories: places, blobHash: remote ? "demo-remote" : nil, inAll: true, picture: picture,
                 image_kind: kind == "link" && picture != nil ? "preview" : nil)
        }
        var items: [Clip] = [
            item("photo", "image", 3, ["travel"], name: "Dunes at noon.jpg", mime: "image/jpeg", source: "Photos", size: 2_430_000,
                 star: true, picture: DemoArt.dunes),
            item("text", "text", 12, ["ideas"], text: "Keep the header quiet. The pictures do the talking.", source: "Notes"),
            item("link", "link", 26, ["reading"], text: "https://fieldnotes.example.org/north-coast",
                 title: "Walking the North Coast in Nine Days", source: "Safari", picture: DemoArt.walk),
            item("code", "code", 48, ["studio"], text: "func newest(_ items: [Clip], limit: Int) -> [Clip] {\n  // The newest come first.\n  let ready = items.filter(\\.isReady)\n  let sorted = ready.sorted {\n    $0.created > $1.created\n  }\n  return Array(sorted.prefix(limit))\n}",
                 source: "Xcode", size: 260),
            item("color", "color", 75, ["studio"], text: "#E4572E", source: "Figma", star: true),
            item("video", "file", 130, ["travel"], name: "Fog lifting.mp4", mime: "video/mp4", source: "Photos", size: 48_200_000,
                 remote: true, picture: DemoArt.pines),
            item("file", "file", 190, ["studio"], name: "Boathouse plans.pdf", mime: "application/pdf", source: "Finder", size: 2_400_000),
            item("note", "text", 300, ["ideas"], text: "For the cabin: two lamps, the long table, wool blankets, matches, the good knife, coffee for six mornings and the map with the pencil marks. Ask Sam about the boat before Thursday.",
                 source: "Notes", size: 180),
            item("site", "link", 1_500, ["reading"], text: "https://example.org/type/spacing", source: "Safari"),
            item("rich", "text", 1_700, ["reading"], text: "Release notes: calmer cards, larger pictures and a page that starts with what came last.",
                 source: "Docs", rich: "<b>Release notes</b>: calmer cards, <i>larger pictures</i> and a page that starts with <a href=\"https://example.org\">what came last</a>."),
            item("coast", "image", 2_900, ["travel"], name: "Harbour.jpg", mime: "image/jpeg", source: "Photos", size: 3_100_000,
                 star: true, picture: DemoArt.coast),
            item("short", "text", 4_400, ["ideas"], text: "Oat milk", source: "iPhone"),
            item("tiles", "image", 5_900, ["studio"], name: "Tile pattern.png", mime: "image/png", source: "Figma", size: 640_000, picture: DemoArt.tiles),
            item("snow", "image", 7_300, ["travel"], name: "First snow.jpg", mime: "image/jpeg", source: "Photos", size: 2_900_000, picture: DemoArt.snow)
        ]
        if crowded {
            items[0].name = "A very long file name that somebody forgot to shorten before sending it (final, really final) 2.jpg"
            items[1].text = "https://example.org is not a link here, only a word that is much too long: Donaudampfschifffahrtsgesellschaftskapitän."
        }
        if screen.hasPrefix("home-one") {
            items = [items[1]]
            categories = [categories[0]]
        }
        var seeded = Shelf()
        seeded.categories = Dictionary(uniqueKeysWithValues: categories.map { ($0.id, $0) })
        seeded.items = Dictionary(uniqueKeysWithValues: items.map { ($0.id, $0) })
        shelf = seeded
        if demoLocks { seedLocks() }
        rawShelf = shelf
        if screen.hasPrefix("home-one") { return }

        func sent(_ mark: String, _ kind: String, _ minutes: Int64, text: String? = nil, name: String? = nil, mime: String? = nil,
                  size: Int64 = 40) -> OutboxItem {
            OutboxItem(id: String(repeating: mark, count: 32), kind: kind, name: name, mime: mime, text: text, size: size,
                       created: now - minutes * 60)
        }
        inbox.pending = [sent("a", "file", 2, name: "Boathouse walkthrough.mov", mime: "video/quicktime", size: 1_420_000_000)]
        let photo = sent("b", "file", 9, name: "Ridge line.jpg", mime: "image/jpeg", size: 1_900_000)
        inbox.received = [
            Received(item: photo, filename: photo.name),
            Received(item: sent("c", "text", 34, text: "Bring the revised notes to the next review.")),
            Received(item: sent("d", "link", 180, text: "https://example.org/tickets")),
            Received(item: sent("e", "file", 1_600, name: "Budget 2027.xlsx", mime: "application/vnd.ms-excel", size: 48_000),
                     filename: "Budget 2027.xlsx")
        ]
        let file = FileManager.default.temporaryDirectory.appendingPathComponent("demo-ridge.jpg")
        try? DemoArt.pines.write(to: file)
        demoFiles[photo.id] = file
        #endif
    }

    private func seedLocks() {
        hasLockKey = true
        shelf.categories["private"] = Category(id: "private", name: "Private", color: "#3E1D24", order: 4, updated: 1, locked: true)
        let protected: [(String, String?, Bool)] = [("api_key", "Payment test key", false), ("password", nil, false),
                                                    (SecretKind.file, "Rental agreement", true)]
        for (index, sample) in protected.enumerated() {
            let id = "protected-\(index)"
            shelf.items[id] = Clip(id: id, kind: LibraryContent.lockedKind, category: "ideas",
                                   title: SecretKind.label(sample.0, isFile: sample.2), custom_title: sample.1,
                                   source: "Studio PC", size: 0,
                                   created: Int64(Date().timeIntervalSince1970 * 1000) - Int64(60_000 * (3 - index)), updated: 1,
                                   favorite: false, has_file: false, has_thumb: false, secret: sample.0)
        }
        guard demo == "--screenshot-locked-open" else { return }
        var items = OpenedItems()
        let inside: [(String, String?, String?, String?)] = [
            ("text", "Alarm code for the studio: ask Sam before changing it.", nil, nil),
            ("link", "https://example.org/bank", nil, nil),
            ("file", nil, "Insurance 2026.pdf", "application/pdf")
        ]
        for (index, sample) in inside.enumerated() {
            let id = "locked-\(index)"
            items.items[id] = Clip(id: id, kind: sample.0, category: "private", text: sample.1, name: sample.2, mime: sample.3,
                                   source: "Studio PC", size: 184_320, created: Int64(index), updated: 1, favorite: false,
                                   has_file: sample.2 != nil, has_thumb: false, opened: true)
        }
        opened = items
    }
}

#if DEBUG
/// Waits until the first frames have gone to the screen. The display link keeps it until then.
private final class FrameCounter: NSObject {
    private var frames = 0
    private let done: () -> Void

    init(done: @escaping () -> Void) { self.done = done }

    @objc func tick(_ link: CADisplayLink) {
        frames += 1
        guard frames == 5 else { return }
        link.invalidate()
        done()
    }
}
#endif
