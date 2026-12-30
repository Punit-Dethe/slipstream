import Foundation
import UIKit

@MainActor
final class CloudPoll {
    private let interval: Duration
    private var task: Task<Void, Never>?
    private var scheduledInterval: Duration?

    init(interval: Duration = .seconds(60)) { self.interval = interval }

    func update(active: Bool, signedIn: Bool, allComputersConnected: Bool, every custom: Duration? = nil,
                tick: @escaping @MainActor () -> Void) {
        let interval = custom ?? self.interval
        if !active || !signedIn || allComputersConnected {
            stop()
        } else if task == nil || interval != scheduledInterval {
            stop()
            scheduledInterval = interval
            task = Task {
                while !Task.isCancelled {
                    do { try await Task.sleep(for: interval) }
                    catch { return }
                    guard !Task.isCancelled else { return }
                    tick()
                }
            }
        }
    }

    func stop() {
        task?.cancel()
        task = nil
        scheduledInterval = nil
    }

    deinit { task?.cancel() }
}

/// Which Google account this device used last (ACCOUNT_AND_ALL.md sections 2 and 3).
enum AccountMemory {
    static func digest(_ account: String) -> String { CloudWire.hash("slipstream-account\n" + account) }

    /// Signing in to an account other than the one this device last used starts fresh. A device that was never signed
    /// in, or was last signed in to this account, combines what it has.
    static func isSwitch(last: String?, to account: String) -> Bool {
        guard let last else { return false }
        return last != digest(account)
    }
}

@MainActor
final class CloudBackup {
    /// What the app does when a sign-in is a switch to another account.
    struct AccountSwitch {
        /// Shows the warning and saves a copy if asked. Nothing has changed yet; false cancels.
        var confirm: @MainActor (_ email: String, _ groupConflict: Bool) async -> Bool
        /// Leaves the old group over the local network and removes this device's data.
        var wipe: @MainActor () async -> Void
    }

    struct ViewState: Equatable {
        var email: String?
        var status = ""
        var signingIn = false
        var needsSignIn = false
        var blobs: Set<String> = []
        var thumbnails: Set<String> = []
        var online = Set<String>()
    }

    var changed: ((ViewState) -> Void)?
    var merged: (() -> Void)?
    var devicesChanged: ((DeviceList) -> Void)?
    var removed: (() -> Void)?
    var accountSwitch: AccountSwitch?
    var state = ViewState() { didSet { if state != oldValue { changed?(state) } } }
    var wifi = false

    private var account: DriveStore.Account?
    private var drive: DriveStore?
    private var engine: CloudEngine?
    private var root: URL?
    private var active = false
    private let poll = CloudPoll()
    private var hub: HubSync?
    private var groupLibrary: LibraryStore?
    private var groupStore: GroupStore? { groupLibrary.map { GroupStore(disk: $0.disk) } }
    private var groupList: DeviceList? { try? groupStore?.load() }
    private var setAside: Bool {
        guard let own = groupLibrary?.writer else { return false }
        return groupList?.setAside(own, own: own) == true
    }
    private var cloudEnabled: Bool { engine != nil && !state.needsSignIn && !signingOut && !setAside }
    private let hubURL = HubClient.endpoint(Bundle.main.object(forInfoDictionaryKey: "SlipstreamHubURL") as? String ?? "")
    private var work: Task<Void, Never>?
    private var files: Task<Void, Never>?
    private var wake: Task<Void, Never>?
    private var relayWake: Task<Void, Never>?
    private var keyWake: Task<Void, Never>?
    private var firstEdit: Date?
    private var pending = false
    private var retryDelay: Double = 0
    private var background: UIBackgroundTaskIdentifier = .invalid
    private var generation = 0
    private var downloads = 0
    private var signingOut = false
    private var signOutTask: Task<Void, Never>?
    private var committing = false
    private var fastPollingUntil: Date?
    private let client = Bundle.main.object(forInfoDictionaryKey: "SlipstreamGoogleClientID") as? String ?? ""

    var signedIn: Bool { account != nil }

    /// Right after a sign-in the computers have not read it yet. Until then they may answer with an earlier removal.
    var justJoined: Bool { committing || (fastPollingUntil.map { $0 > Date() } ?? false) }

    init() {
        do {
            account = try DriveStore.savedAccount()
            state.email = account?.email
            if let account, SharedConfig.lastCloudAccount == nil {
                SharedConfig.lastCloudAccount = AccountMemory.digest(account.id)
            }
        } catch {
            state.status = error.localizedDescription
        }
        if hubURL == nil, SharedConfig.clockOffset != 0 { SharedConfig.clockOffset = 0 }
    }

    func attach(_ library: LibraryStore) throws {
        if groupLibrary?.disk.root != library.disk.root || groupLibrary?.writer != library.writer {
            hub?.client.update(active: false, key: nil)
            hub = nil
        }
        groupLibrary = library
        if let hubURL, hub == nil { attachHub(url: hubURL, library: library) }
        if account == nil { try groupStore?.change { $0.setAccount(nil, own: library.writer) } }
        if let account, root != library.disk.root || engine == nil {
            let drive = drive ?? DriveStore(client: client, account: account)
            engine = try CloudEngine(store: library, drive: drive, account: account.id,
                                     identity: PhoneIdentity.load(), hubEnabled: hubURL != nil)
            self.drive = drive
            root = library.disk.root
            try groupStore?.change { $0.setAccount(DeviceAccount.digest(account.id), own: library.writer) }
        }
        updateGroupHub()
    }

    private func attachHub(url: URL, library: LibraryStore) {
        let client = HubClient(url: url, own: library.writer)
        let sync = HubSync(client: client)
        sync.own = library.writer
        sync.cloudEnabled = { [weak self] in self?.cloudEnabled == true }
        sync.devices = { [weak self] in self?.groupList }
        sync.receiveDevices = { [weak self] message, sender in
            guard let self, let store = groupStore else { return nil }
            let own = library.writer
            guard let original = groupList, let list = try? store.change({ list in
                list.merge(message.members ?? [], sender: sender)
                list.mergeMetadata(accounts: message.accounts, hub: nil, sender: sender, own: own)
            }) else { return nil }
            if list.records[own]?.live != true {
                signOut()
                removed?()
                return nil
            }
            if list != original {
                let removedOther = original.wire.contains { $0.live && $0.id != own && list.records[$0.id]?.live != true }
                if setAside { work?.cancel(); files?.cancel() }
                updateGroupHub()
                devicesChanged?(list)
                if removedOther && cloudEnabled { self.hub?.awaitKey() }
            }
            return list
        }
        sync.connectionChanged = { [weak self] _ in self?.updatePolling() }
        sync.checkDrive = { [weak self] keys in
            guard let self, active, cloudEnabled, let engine else { return keys }
            if let work { await work.value }
            guard !Task.isCancelled, active, cloudEnabled, self.engine === engine else { return keys }
            run()
            await work?.value
            return await engine.missingHubKeys(keys)
        }
        sync.merge = { [weak self] message in
            guard let self, active, cloudEnabled, let engine else { return }
            if (try? await engine.mergeHubRecords(message)) == true, self.engine === engine, cloudEnabled {
                merged?()
                scheduleRelay()
            }
        }
        sync.records = { [weak self] revision in
            guard let self, cloudEnabled, let engine else { return [] }
            return try await engine.liveRecords(after: revision)
        }
        client.clockChanged = { offset in
            let changed = SharedConfig.clockOffset != offset
            try? library.applyClockOffset(offset)
            // The time of the phone itself may have been set as well.
            _ = try? GroupStore(disk: library.disk).change {
                $0.correctClock(tolerance: changed ? 2_000 : LibraryClock.maximumAhead)
            }
        }
        client.onlineChanged = { [weak self, weak sync] addresses in
            self?.state.online = addresses
            sync?.onlineChanged()
        }
        hub = sync
    }

    func hubOnline(_ id: String) -> Bool {
        guard let client = hub?.client, let key = client.key,
              groupList?.setAside(id, own: groupLibrary?.writer) != true else { return false }
        return client.online.contains(key.address(id))
    }

    private func updateGroupHub(wake: Bool = false) {
        guard let hub, let own = groupLibrary?.writer else { return }
        let list = groupList
        let paired = list?.records[own]?.live == true && list?.wire.contains { $0.live && $0.id != own } == true
        let key = list?.hub.flatMap { HubKey($0) }
        let wasActive = hub.client.connected
        hub.client.update(active: active && !setAside && (paired || cloudEnabled), key: key, wake: wake)
        if wasActive { hub.membershipChanged() }
        updatePolling()
        keyWake?.cancel()
        keyWake = nil
        guard active, let due = list?.keyDue() else { return }
        keyWake = Task { [weak self] in
            do { try await Task.sleep(for: .milliseconds(due)) }
            catch { return }
            try? await self?.replaceHubKey()
        }
    }

    private func updateHub(_ engine: CloudEngine) async {
        guard let hub else { return }
        let key = await engine.hubKey
        let publications = await engine.takePublications()
        guard self.engine === engine, cloudEnabled, !Task.isCancelled else { return }
        hub.publish(publications)
        if let key, hub.client.key != key {
            await hub.flushPublications()
            guard self.engine === engine, cloudEnabled, !Task.isCancelled else { return }
            try? groupStore?.change { $0.keep(key.groupKey) }
        }
        updateGroupHub()
    }

    func signIn(library: () throws -> LibraryStore) async {
        guard !state.signingIn, !signingOut else { return }
        state.signingIn = true
        defer { state.signingIn = false; updatePolling() }
        do {
            guard !client.isEmpty else { throw CloudError.configuration }
            let authorization = try GoogleAuthorization.create(client: client)
            let code = try await GoogleSignIn().authorize(authorization)
            // A removal may have signed out while Google's sheet was open. This sign-in comes after it.
            await signOutTask?.value
            committing = true
            defer { committing = false }
            state.signingIn = true
            let newDrive = DriveStore(client: client, account: nil)
            let signedIn = try await newDrive.completeSignIn(authorization, code: code, persist: false)
            let groupConflict = groupList?.groupAccount.map { $0 != DeviceAccount.digest(signedIn.id) } ?? false
            let switching = groupConflict || AccountMemory.isSwitch(last: SharedConfig.lastCloudAccount, to: signedIn.id)
            if switching {
                // The warning comes first; cancelling or terminating before confirmation leaves Keychain untouched.
                guard let accountSwitch, await accountSwitch.confirm(signedIn.email, groupConflict) else {
                    await newDrive.invalidate()
                    state.status = state.needsSignIn ? "Sign in again" : ""
                    return
                }
            }
            let priorWork = work, priorFiles = files
            stop(disconnectHub: false)
            await priorWork?.value
            await priorFiles?.value
            if switching {
                // Leave the old group in its Drive while access remains, then clear its credential before wiping.
                if let engine, !state.needsSignIn, let key = try? await engine.leaveDevices(), let hub {
                    hub.publish([key])
                    await hub.flushPublications()
                }
                if let identity = try? PhoneIdentity.load(), var leaving = groupList {
                    try? leaving.remove(identity.id, identity: identity)
                    await sendLeaving(leaving)
                }
                try? await engine?.clearHubKey()
                hub?.client.update(active: false, key: nil)
                hub = nil
                groupLibrary = nil
                root = nil
                engine = nil
                if let drive { await drive.invalidate() }
                drive = nil
                account = nil
                try? CloudKeychain.remove(DriveStore.credential)
                state = ViewState(signingIn: true)
                await accountSwitch?.wipe()
            } else if account?.id != signedIn.id {
                try? await engine?.clearHubKey()
            }
            try await newDrive.persistAccount()
            if let drive { await drive.invalidate() }
            engine = nil
            drive = newDrive
            account = signedIn
            state = ViewState(email: signedIn.email, signingIn: true)
            SharedConfig.lastCloudAccount = AccountMemory.digest(signedIn.id)
            try attach(library())
            if let list = try await engine?.signIn(name: SharedConfig.deviceName) {
                if let store = groupStore, let own = groupLibrary?.writer {
                    let updated = try store.change { $0.setAccount(DeviceAccount.digest(signedIn.id), own: own) }
                    devicesChanged?(updated)
                } else { devicesChanged?(list) }
                updateGroupHub()
            }
            fastPollingUntil = Date().addingTimeInterval(180)
            updatePolling()
            run()
        } catch CloudError.cancelled {
            // An earlier failure says nothing any more; what the user has to allow in Google stays.
            if state.status != CloudError.permission.localizedDescription { state.status = state.needsSignIn ? "Sign in again" : "" }
        } catch { state.status = error.localizedDescription }
    }

    /// The library revision whose changes are all in Drive, when the last pass left nothing waiting.
    func backedUpRevision() async -> Int64? {
        guard let engine, !state.needsSignIn else { return nil }
        return await engine.backedUpRevision()
    }

    func signOut(withdraw: Bool = true, deleteBackup: Bool = false, onError: ((String) -> Void)? = nil) {
        // The removal is older than the sign-in being completed.
        guard !signingOut, !committing else { return }
        state.signingIn = true
        signingOut = true
        let priorWork = work, priorFiles = files, previousEngine = engine, previousDrive = drive
        stop(disconnectHub: false)
        if !deleteBackup {
            drive = nil
            engine = nil
        }
        signOutTask = Task {
            defer { state.signingIn = false; signingOut = false; updatePolling() }
            await priorWork?.value
            await priorFiles?.value
            if deleteBackup {
                do {
                    guard let previousEngine else { throw LANError(status: 0, code: "offline") }
                    try await previousEngine.deleteAllFromDrive()
                } catch {
                    let message = "Couldn't delete backup from Google Drive"
                    state.status = message
                    onError?(message)
                    return
                }
                drive = nil
                engine = nil
            } else {
                if withdraw { try? await previousEngine?.withdrawIntroduction() }
                try? await previousEngine?.clearHubKey()
            }
            if let previousDrive { await previousDrive.invalidate() }
            do { try CloudKeychain.remove(DriveStore.credential) }
            catch { state.status = error.localizedDescription; state.needsSignIn = true; return }
            account = nil
            root = nil
            if let store = groupStore, let own = groupLibrary?.writer,
               let updated = try? store.change({ $0.setAccount(nil, own: own) }) {
                devicesChanged?(updated)
            }
            // Nothing would correct it any more, also when the user sets the clock.
            SharedConfig.clockOffset = 0
            state = ViewState(signingIn: true)
            updateGroupHub()
        }
    }

    func leave() async throws {
        guard let engine, !signingOut else { throw CloudError.unavailable }
        signingOut = true
        let priorWork = work, priorFiles = files
        stop(disconnectHub: false)
        await priorWork?.value
        await priorFiles?.value
        do {
            if let key = try await engine.leaveDevices(), let hub {
                hub.publish([key])
                await hub.flushPublications()
            }
        }
        catch {
            signingOut = false
            updatePolling()
            throw error
        }
        await hub?.sendMembers()
        signingOut = false
        signOut(withdraw: false)
    }

    private func stop(disconnectHub: Bool = true) {
        generation += 1
        work?.cancel()
        files?.cancel()
        wake?.cancel()
        relayWake?.cancel()
        poll.stop()
        if disconnectHub { hub?.client.update(active: false, key: nil) }
        work = nil
        files = nil
        wake = nil
        relayWake = nil
        pending = false
        firstEdit = nil
        retryDelay = 0
        fastPollingUntil = nil
        endBackground()
    }

    func onForeground() {
        active = true
        updateGroupHub(wake: true)
        updatePolling()
        retryDelay = 0
        if hub?.client.connected != true { run() }
    }

    func onBackground() {
        active = false
        keyWake?.cancel()
        if let client = hub?.client { client.update(active: false, key: client.key) }
        updatePolling()
        wake?.cancel()
        wake = nil
        relayWake?.cancel()
        relayWake = nil
        guard engine != nil, !state.needsSignIn else { return }
        if firstEdit != nil || work != nil || files != nil {
            if background == .invalid {
                background = UIApplication.shared.beginBackgroundTask(withName: "Cloud backup") { [weak self] in
                    Task { @MainActor in
                        guard let self else { return }
                        self.work?.cancel()
                        self.files?.cancel()
                        self.endBackground()
                    }
                }
            }
            guard background != .invalid else { return }
            if firstEdit != nil { run() }
        }
    }

    func networkChanged() {
        guard active else { return }
        updateGroupHub(wake: true)
        guard let engine, cloudEnabled else { return }
        retryDelay = 0
        let epoch = generation
        Task { [weak self] in
            await engine.networkChanged()
            guard let self, self.generation == epoch, self.active else { return }
            run()
        }
    }

    private func updatePolling() {
        let fast = fastPollingUntil.map { $0 > Date() } ?? false
        // Without the new key the hub does not carry changes, so Drive is looked at as often as without it.
        let live = hub?.client.connected == true && groupList?.awaitsKey != true
        let interval: Duration = live ? .seconds(900) : (fast ? .seconds(5) : .seconds(60))
        poll.update(active: active, signedIn: cloudEnabled && !state.signingIn,
                    allComputersConnected: false, every: interval) { [weak self] in
            guard let self else { return }
            updatePolling()
            guard work == nil, retryDelay == 0 else { return }
            run()
        }
    }

    private func endBackground() {
        if background != .invalid {
            UIApplication.shared.endBackgroundTask(background)
            background = .invalid
        }
    }

    func localChange(after revision: Int64? = nil) {
        guard active, engine != nil, !state.needsSignIn else { return }
        if let revision { hub?.localChange(after: revision) }
        let now = Date()
        if firstEdit == nil { firstEdit = now }
        files?.cancel()
        schedule(at: min(now.addingTimeInterval(10), (firstEdit ?? now).addingTimeInterval(60)))
    }

    private func schedule(at date: Date) {
        guard active else { return }
        wake?.cancel()
        wake = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(max(0, date.timeIntervalSinceNow))) }
            catch { return }
            guard let self, active else { return }
            wake = nil
            run()
        }
    }

    private func scheduleRelay() {
        guard active, relayWake == nil else { return }
        relayWake = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(300)) }
            catch { return }
            guard let self, !Task.isCancelled else { return }
            relayWake = nil
            run()
        }
    }

    func syncNow() {
        retryDelay = 0
        updateGroupHub(wake: true)
        run()
    }

    func sendLeaving(_ list: DeviceList) async { await hub?.sendMembers(list) }

    func forgetGroupHub() {
        hub?.client.update(active: false, key: nil)
        try? groupStore?.change { $0.hub = nil; $0.retired = nil; $0.accounts = nil }
    }

    func membershipChanged() {
        if setAside { work?.cancel(); files?.cancel() }
        updateGroupHub()
        run()
    }

    /// After a removal: makes a key that the removed device does not know. If this fails, `updateGroupHub` tries
    /// again the next time something changes.
    func replaceHubKey() async throws {
        guard let store = groupStore, hubURL != nil || groupList?.hub != nil else { return membershipChanged() }
        await hub?.sendMembers()
        do {
            guard !setAside else { throw CloudError.unavailable }
            try store.change { try $0.renewKey() }
        } catch { throw LANError(status: 0, code: "key_kept") }
        membershipChanged()
    }

    private func run() {
        guard let engine, cloudEnabled, active || background != .invalid else { return }
        if work != nil { pending = true; return }
        wake?.cancel()
        wake = nil
        firstEdit = nil
        let previousTransfers = files
        previousTransfers?.cancel()
        files = nil
        state.status = "Syncing…"
        let epoch = generation
        work = Task { [weak self] in
            guard let self else { return }
            defer {
                if generation == epoch {
                    work = nil
                    // Also after a cancelled pass, or "Syncing…" stays until the next poll.
                    if pending { pending = false; run() }
                    else if !active, files == nil { endBackground() }
                }
            }
            do {
                await previousTransfers?.value
                try Task.checkCancellation()
                let result = try await engine.sync()
                guard generation == epoch, !Task.isCancelled else { return }
                if let membership = await engine.deviceResult {
                    guard generation == epoch, !Task.isCancelled else { return }
                    if membership.removed {
                        signOut(withdraw: !membership.leaving)
                        removed?()
                        return
                    }
                    devicesChanged?(membership.list)
                }
                await updateHub(engine)
                guard generation == epoch, !Task.isCancelled else { return }
                retryDelay = 0
                merged?()
                show(result)
                if firstEdit == nil, let relay = result.wake { schedule(at: relay) }
                startFiles()
            } catch {
                guard generation == epoch, !Task.isCancelled else { return }
                await updateHub(engine)
                guard generation == epoch, !Task.isCancelled else { return }
                fail(error, retry: true)
            }
        }
    }

    private func startFiles() {
        guard let engine, files == nil, downloads == 0, firstEdit == nil, cloudEnabled,
              active || background != .invalid else { return }
        let epoch = generation
        let wifi = self.wifi
        files = Task { [weak self] in
            guard let self else { return }
            defer {
                if generation == epoch {
                    files = nil
                    if Task.isCancelled, active, work == nil { startFiles() }
                    if !active, work == nil { endBackground() }
                }
            }
            do {
                let result = try await engine.backupFiles(wifi: wifi)
                guard generation == epoch, !Task.isCancelled else { return }
                await updateHub(engine)
                guard generation == epoch, !Task.isCancelled else { return }
                show(result)
                if firstEdit == nil, let next = result.wake { schedule(at: next) }
            } catch {
                guard generation == epoch, !Task.isCancelled else { return }
                await updateHub(engine)
                guard generation == epoch, !Task.isCancelled else { return }
                fail(error, retry: true)
            }
        }
    }

    private func show(_ result: CloudEngine.Result) {
        guard !state.needsSignIn else { return }
        var update = state
        update.blobs = result.blobs
        update.thumbnails = result.thumbnails
        if result.unreadable { update.status = "Some backup data couldn’t be read." }
        else if result.overLimit > 0 { update.status = "\(result.overLimit) over the backup limit" }
        else if result.waiting > 0 { update.status = "\(result.waiting) waiting for backup" }
        else { update.status = "Up to date" }
        state = update
    }

    private func fail(_ error: Error, retry: Bool) {
        guard !state.needsSignIn else { return }
        if (error as? CloudError) == .signInAgain || (error as? CloudError) == .permission {
            state.needsSignIn = true
            state.status = "Sign in again"
            updateGroupHub()
            wake?.cancel()
            wake = nil
        } else {
            state.status = error.localizedDescription
            if retry, firstEdit == nil {
                retryDelay = min(900, max(5, retryDelay * 2))
                schedule(at: Date().addingTimeInterval(retryDelay))
            }
        }
    }

    func fetch(_ media: CloudEngine.Media, hash: String, size: Int64, target: URL) async throws -> URL {
        guard let engine, cloudEnabled else { throw CloudError.unavailable }
        let epoch = generation
        downloads += 1
        files?.cancel()
        defer {
            downloads -= 1
            if active, work == nil { startFiles() }
        }
        do {
            let url = try await engine.fetch(media, hash: hash, size: size, target: target)
            guard epoch == generation else { throw CancellationError() }
            return url
        } catch CloudError.signInAgain {
            if epoch == generation { fail(CloudError.signInAgain, retry: false) }
            throw CloudError.signInAgain
        }
    }
}
