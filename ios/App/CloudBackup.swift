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

@MainActor
final class CloudBackup {
    struct ViewState: Equatable {
        var email: String?
        var status = ""
        var signingIn = false
        var needsSignIn = false
        var blobs: Set<String> = []
        var thumbnails: Set<String> = []
    }

    var changed: ((ViewState) -> Void)?
    var merged: (() -> Void)?
    var devicesChanged: ((DeviceList) -> Void)?
    var removed: (() -> Void)?
    var state = ViewState() { didSet { if state != oldValue { changed?(state) } } }
    var wifi = false

    private var account: DriveStore.Account?
    private var drive: DriveStore?
    private var engine: CloudEngine?
    private var root: URL?
    private var active = false
    private var allComputersConnected = false
    private let poll = CloudPoll()
    private var work: Task<Void, Never>?
    private var files: Task<Void, Never>?
    private var wake: Task<Void, Never>?
    private var firstEdit: Date?
    private var pending = false
    private var retryDelay: Double = 0
    private var background: UIBackgroundTaskIdentifier = .invalid
    private var generation = 0
    private var lastCheck: Date?
    private var downloads = 0
    private var signingOut = false
    private var fastPollingUntil: Date?
    private let client = Bundle.main.object(forInfoDictionaryKey: "SlipstreamGoogleClientID") as? String ?? ""

    var signedIn: Bool { account != nil }

    init() {
        do {
            account = try DriveStore.savedAccount()
            state.email = account?.email
        } catch {
            state.status = error.localizedDescription
        }
    }

    func attach(_ library: LibraryStore) throws {
        guard let account, root != library.disk.root || engine == nil else { return }
        let drive = drive ?? DriveStore(client: client, account: account)
        engine = try CloudEngine(store: library, drive: drive, account: account.id, identity: PhoneIdentity.load())
        self.drive = drive
        root = library.disk.root
    }

    func signIn(library: () throws -> LibraryStore) async {
        guard !state.signingIn else { return }
        state.signingIn = true
        defer { state.signingIn = false }
        do {
            guard !client.isEmpty else { throw CloudError.configuration }
            let authorization = try GoogleAuthorization.create(client: client)
            let code = try await GoogleSignIn().authorize(authorization)
            stop()
            if let drive { await drive.invalidate() }
            engine = nil
            let newDrive = DriveStore(client: client, account: nil)
            let signedIn = try await newDrive.completeSignIn(authorization, code: code)
            drive = newDrive
            account = signedIn
            state = ViewState(email: signedIn.email, signingIn: true)
            try attach(library())
            if let list = try await engine?.signIn(name: SharedConfig.deviceName) { devicesChanged?(list) }
            fastPollingUntil = Date().addingTimeInterval(180)
            updatePolling()
            run(force: true)
        } catch CloudError.cancelled {}
        catch { state.status = error.localizedDescription }
    }

    func signOut(withdraw: Bool = true) {
        guard !signingOut else { return }
        state.signingIn = true
        signingOut = true
        let priorWork = work, priorFiles = files, previousEngine = engine
        stop()
        let previous = drive
        drive = nil
        engine = nil
        Task {
            defer { state.signingIn = false; signingOut = false }
            await priorWork?.value
            await priorFiles?.value
            if withdraw { try? await previousEngine?.withdrawIntroduction() }
            if let previous { await previous.invalidate() }
            do { try CloudKeychain.remove(DriveStore.credential) }
            catch { state.status = error.localizedDescription; state.needsSignIn = true; return }
            account = nil
            root = nil
            state = ViewState(signingIn: true)
        }
    }

    func leave() async throws {
        guard let engine, !signingOut else { throw CloudError.unavailable }
        signingOut = true
        let priorWork = work, priorFiles = files
        stop()
        await priorWork?.value
        await priorFiles?.value
        do { _ = try await engine.leaveDevices() }
        catch {
            signingOut = false
            updatePolling()
            throw error
        }
        signingOut = false
        signOut(withdraw: false)
    }

    private func stop() {
        generation += 1
        work?.cancel()
        files?.cancel()
        wake?.cancel()
        poll.stop()
        work = nil
        files = nil
        wake = nil
        pending = false
        firstEdit = nil
        lastCheck = nil
        retryDelay = 0
        fastPollingUntil = nil
        endBackground()
    }

    func onForeground(allComputersConnected: Bool) {
        active = true
        setComputersConnected(allComputersConnected)
        retryDelay = 0
        run(force: false)
    }

    func onBackground() {
        active = false
        updatePolling()
        wake?.cancel()
        wake = nil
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
            if firstEdit != nil { run(force: true) }
        }
    }

    func setComputersConnected(_ connected: Bool) {
        allComputersConnected = connected
        updatePolling()
    }

    private func updatePolling() {
        let fast = fastPollingUntil.map { $0 > Date() } ?? false
        poll.update(active: active, signedIn: engine != nil && !state.needsSignIn && !signingOut,
                    allComputersConnected: false, every: fast ? .seconds(5) : .seconds(60)) { [weak self] in
            guard let self else { return }
            updatePolling()
            guard work == nil, retryDelay == 0 else { return }
            run(force: false)
        }
    }

    private func endBackground() {
        if background != .invalid {
            UIApplication.shared.endBackgroundTask(background)
            background = .invalid
        }
    }

    func localChange() {
        guard active, engine != nil, !state.needsSignIn else { return }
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
            run(force: false)
        }
    }

    func syncNow() {
        retryDelay = 0
        run(force: true)
    }

    func membershipChanged() { run(force: false) }

    private func run(force: Bool, deferFetch: Bool = false) {
        guard let engine, !state.needsSignIn, !signingOut, active || background != .invalid else { return }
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
                    if pending, !Task.isCancelled { pending = false; run(force: true) }
                    else if !active, files == nil { endBackground() }
                }
            }
            do {
                await previousTransfers?.value
                try Task.checkCancellation()
                let result = try await engine.sync(deferFetch: deferFetch)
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
                if !deferFetch { lastCheck = Date() }
                retryDelay = 0
                merged?()
                show(result)
                if firstEdit == nil, let relay = result.wake { schedule(at: relay) }
                startFiles()
            } catch {
                guard generation == epoch, !Task.isCancelled else { return }
                fail(error, retry: true)
            }
        }
    }

    private func startFiles() {
        guard let engine, files == nil, downloads == 0, firstEdit == nil, !state.needsSignIn,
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
                show(result)
                if firstEdit == nil, let next = result.wake { schedule(at: next) }
            } catch {
                guard generation == epoch, !Task.isCancelled else { return }
                fail(error, retry: true)
            }
        }
    }

    private func show(_ result: CloudEngine.Result) {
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
        if (error as? CloudError) == .signInAgain || (error as? CloudError) == .permission {
            state.needsSignIn = true
            state.status = "Sign in again"
            updatePolling()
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
        guard let engine, !state.needsSignIn else { throw CloudError.unavailable }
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
