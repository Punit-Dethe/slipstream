import LocalAuthentication
import SwiftUI
import UniformTypeIdentifiers

// The unlock and what is open after it (docs/LOCKED_COLLECTIONS.md). One unlock opens all locked collections until the
// app leaves the screen. A protected item asks for its own. Encrypting never asks.

/// Face ID, Touch ID or the passcode of this phone. Nothing else opens something.
@MainActor
final class PhoneUnlock {
    private var context: LAContext?

    /// How this phone unlocks, for a sentence.
    var method: String {
        let context = LAContext()
        guard context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: nil) else { return "your passcode" }
        switch context.biometryType {
        case .faceID: return "Face ID"
        case .touchID: return "Touch ID"
        default: return "your passcode"
        }
    }

    /// Without a passcode there is nothing to unlock with.
    func check() throws {
        var error: NSError?
        guard !LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: &error) else { return }
        guard error?.code == LAError.passcodeNotSet.rawValue else { return }
        throw LockedError(message: "Set a passcode for this \(UIDevice.current.model) in Settings first. It opens locked collections and protected items.")
    }

    func ask(_ reason: String) async throws {
        try check()
        let context = LAContext()
        self.context = context
        defer { self.context = nil }
        do {
            guard try await context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason) else { throw CancellationError() }
        } catch let error as LAError {
            switch error.code {
            case .userCancel, .systemCancel, .appCancel, .invalidContext: throw CancellationError()
            default: throw LockedError(message: "That didn't unlock. Try again.")
            }
        }
    }

    func cancel() { context?.invalidate() }
}

extension ShelfModel {
    /// Readable copies of locked files, for as long as they are open.
    private static let readableFolder = FileManager.default.temporaryDirectory.appendingPathComponent("opened", isDirectory: true)

    static func wipeReadableFiles() { try? FileManager.default.removeItem(at: readableFolder) }

    /// The locked collections as they are shown while they are open.
    var openedShelf: Shelf {
        var view = Shelf()
        view.categories = shelf.categories
        view.items = opened?.items ?? [:]
        return view.applying(pendingDeletion)
    }

    /// An item as it may be shown now.
    func visible(_ id: String) -> Clip? {
        guard let clip = shelf.items[id] else { return openedShelf.items[id] }
        return clip.isProtected && shown?.id == id ? shown : clip
    }

    func isInLocked(_ clip: Clip) -> Bool { clip.effectiveCategories.contains { shelf.categories[$0]?.isLocked == true } }

    /// Runs what a person asked for and shows why it did not work.
    func attempt(_ work: @escaping @MainActor () async throws -> Void) {
        Task {
            do { try await work() }
            catch is CancellationError {}
            catch { message = error.localizedDescription }
        }
    }

    private func unlock(_ reason: String) async throws {
        guard !unlocking else { throw CancellationError() }
        unlocking = true
        defer { unlocking = false }
        let session = lockSession
        try await phoneUnlock.ask(reason)
        guard active, session == lockSession else { throw CancellationError() }
    }

    // MARK: - Locked collections

    func openLocked() async throws {
        guard opened == nil, let library, try library.hasKey() else { return }
        try await unlock("Open your locked collections.")
        let session = lockSession
        let items = try await Task.detached(priority: .userInitiated) { try library.openLocked() }.value
        guard session == lockSession else { return }
        withAnimation(.easeInOut(duration: 0.22)) { opened = items }
    }

    /// Follows a change while something is open.
    func readOpenedAgain() {
        guard let library else { return }
        if let id = shown?.id {
            shown = shelf.items[id]?.isProtected == true ? try? library.open(id) : nil
        }
        guard opened != nil else { return }
        let session = lockSession
        reading?.cancel()
        reading = Task {
            let items = try? await Task.detached(priority: .userInitiated) { try library.openLocked() }.value
            guard let items, !Task.isCancelled, session == lockSession else { return }
            opened = items
        }
    }

    /// Closes everything that was opened and removes the readable files.
    func lockNow() {
        lockSession += 1
        phoneUnlock.cancel()
        reading?.cancel()
        if opened != nil || shown != nil {
            withAnimation(.easeInOut(duration: 0.22)) {
                opened = nil
                shown = nil
            }
        }
        readableFiles = [:]
        Self.wipeReadableFiles()
    }

    /// Locks a collection. Everything in it is hidden at once and encrypted right after.
    func lock(_ category: Category) async throws {
        try phoneUnlock.check()
        try await setLocked(category, true)
    }

    func removeLock(_ category: Category) async throws {
        if opened == nil { try await unlock("Remove the lock of “\(category.name)”.") }
        try await setLocked(category, false)
    }

    private func setLocked(_ category: Category, _ locked: Bool) async throws {
        guard let library else { return }
        commitPendingDelete()
        let revision = try library.revision()
        try library.setLocked(category.id, locked)
        refreshLocalLibrary()
        let left = try await Task.detached(priority: .userInitiated) { try library.settle(category: category.id) }.value
        settleFirst.formUnion(left)
        changed(after: revision)
    }

    func deleteLocked(_ category: Category) async throws {
        if opened == nil { try await unlock("Delete “\(category.name)” and everything in it.") }
        scheduleDeleteCategory(category)
    }

    /// Moves an item out of its locked collections. They are open, or it would not be on the screen.
    func takeOut(_ clip: Clip, to place: String) async throws {
        guard opened != nil, let library else { throw CancellationError() }
        let revision = try library.revision()
        try await fetchSealedFile(clip, in: library)
        try await Task.detached(priority: .userInitiated) { try library.takeOut(clip.id, to: place) }.value
        changed(after: revision)
    }

    func rename(_ clip: Clip, to title: String) throws {
        let clean = title.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let library, try library.hidesTitle(clip.id) else {
            return edit("shelf/items/\(wireEncode(clip.id))/update", ["title": clean.isEmpty ? NSNull() as Any : clean])
        }
        let revision = try library.revision()
        try library.renameLocked(clip.id, to: clean)
        changed(after: revision)
    }

    private func changed(after revision: Int64) {
        refreshLocalLibrary()
        nudgeWork(after: revision)
        settleSoon()
    }

    // MARK: - Protected items

    func show(_ clip: Clip) async throws {
        guard let library, clip.isProtected, shown?.id != clip.id else { return }
        guard try library.hasKey() else { throw LockedError.noKey }
        try await unlock("Show this protected item.")
        let item = try library.open(clip.id)
        withAnimation(.easeInOut(duration: 0.22)) { shown = item }
    }

    /// Copies a protected item without showing it. `false` when there is no text to copy, so that it opens instead.
    func copyProtected(_ clip: Clip) async throws -> Bool {
        guard let library else { return false }
        guard try library.hasKey() else { throw LockedError.noKey }
        try await unlock("Copy this protected item.")
        let item = try library.open(clip.id)
        guard let text = item.text else {
            withAnimation(.easeInOut(duration: 0.22)) { shown = item }
            return false
        }
        copyText(text, secret: true)
        return true
    }

    func protect(_ clip: Clip) async throws {
        guard let library else { return }
        try phoneUnlock.check()
        let revision = try library.revision()
        if clip.has_file, let hash = clip.blobHash {
            _ = try await blob(hash, of: clip.syncUID ?? clip.id, size: clip.size, in: library)
        }
        try await Task.detached(priority: .userInitiated) { try library.protect(clip.id) }.value
        changed(after: revision)
    }

    func unprotect(_ clip: Clip) async throws {
        guard let library else { return }
        guard try library.hasKey() else { throw LockedError.noKey }
        if shown?.id != clip.id { try await unlock("Remove the protection of this item.") }
        let revision = try library.revision()
        try await fetchSealedFile(clip, in: library)
        try await Task.detached(priority: .userInitiated) { try library.unprotect(clip.id) }.value
        changed(after: revision)
    }

    /// Deletes an item. A protected one asks for the unlock first, unless it is shown.
    func deleteAsking(_ clip: Clip, from place: String?) async throws {
        if clip.isProtected, !clip.isOpened { try await unlock("Delete this protected item.") }
        delete(clip, from: place)
    }

    // MARK: - Files

    private func fetchSealedFile(_ clip: Clip, in library: LibraryStore) async throws {
        guard let sealed = try library.sealedFile(clip.id) else { return }
        _ = try await blob(sealed.hash, of: sealed.uid, size: sealed.size, in: library)
    }

    /// A readable copy of an opened item's file. `nil` when the item is not encrypted yet.
    func readableFile(_ clip: Clip) async throws -> URL? {
        guard let library, let sealed = try library.sealedFile(clip.id) else { return nil }
        if let file = readableFiles[sealed.hash] { return file }
        let session = lockSession
        _ = try await blob(sealed.hash, of: sealed.uid, size: sealed.size, in: library)
        let folder = Self.readableFolder
        let file = try await Task.detached(priority: .userInitiated) { try library.readableCopy(clip.id, in: folder) }.value
        guard session == lockSession, visible(clip.id)?.isOpened == true else {
            try? FileManager.default.removeItem(at: file.deletingLastPathComponent())
            throw CancellationError()
        }
        readableFiles[sealed.hash] = file
        return file
    }

    /// The item was closed. A protected one needs the unlock again.
    func closeItem() {
        shown = nil
        for file in readableFiles.values { try? FileManager.default.removeItem(at: file.deletingLastPathComponent()) }
        readableFiles = [:]
    }

    // MARK: - Finishing for other devices

    /// Encrypts what other devices left readable in a locked collection, and the reverse, once it is due.
    func settleSoon() {
        guard active, demo == nil, let library else { return }
        settleDue = true
        settlePause?.cancel()
        guard settling == nil else { return }
        settling = Task {
            await settle(library)
            if !Task.isCancelled { settling = nil }
        }
    }

    private func settle(_ library: LibraryStore) async {
        while !Task.isCancelled {
            settleDue = false
            var seen = waitingItems
            for uid in settleFirst { seen[uid] = .distantPast }
            settleFirst = []
            let revision = try? library.revision()
            let work = Task.detached(priority: .utility) { [seen] in
                var seen = seen
                let left = try library.settleStragglers(&seen)
                return (left, seen)
            }
            let result = await withTaskCancellationHandler { try? await work.value } onCancel: { work.cancel() }
            guard let (left, waiting) = result, !Task.isCancelled else { return }
            waitingItems = waiting
            if let revision, revision != (try? library.revision()) {
                refreshLocalLibrary()
                nudgeWork(after: revision)
            }
            for file in left.files {
                guard !Task.isCancelled else { return }
                if (try? await blob(file.hash, of: file.uid, size: file.size, in: library)) != nil { settleDue = true }
            }
            if settleDue { continue }
            guard left.waiting > 0 else { return }
            let pause = Task<Void, Never> { try? await Task.sleep(for: .seconds(15)) }
            settlePause = pause
            await withTaskCancellationHandler { await pause.value } onCancel: { pause.cancel() }
        }
    }

    // MARK: - Screen

    /// Covers what is open, above every sheet, before the system takes the picture for the app switcher.
    func coverScreen(_ phase: ScenePhase) {
        // The unlock itself also makes the app inactive.
        if phase == .background || (phase == .inactive && !unlocking) {
            guard cover == nil, opened != nil || shown != nil,
                  let scene = UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene }).first else { return }
            let window = UIWindow(windowScene: scene)
            window.windowLevel = .alert + 1
            window.overrideUserInterfaceStyle = .dark
            window.rootViewController = UIHostingController(rootView: ScreenCover())
            window.isHidden = false
            cover = window
        } else if phase == .active, let window = cover {
            cover = nil
            UIView.animate(withDuration: 0.2) { window.alpha = 0 } completion: { _ in window.isHidden = true }
        }
    }

    // MARK: - Screenshots

    var demoLocks: Bool { demo?.hasPrefix("--screenshot-lock") == true || demo?.hasPrefix("--screenshot-protect") == true }
}

private struct ScreenCover: View {
    var body: some View {
        Image(systemName: "lock.fill")
            .font(.system(size: 34, weight: .light))
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color(uiColor: .systemGroupedBackground))
            .ignoresSafeArea()
            .accessibilityHidden(true)
    }
}

/// Copies text. What was locked stays on this phone and leaves the clipboard after a minute.
@MainActor
func copyText(_ text: String, secret: Bool) {
    guard secret else {
        UIPasteboard.general.string = text
        return
    }
    UIPasteboard.general.setItems([[UTType.utf8PlainText.identifier: text]],
                                  options: [.localOnly: true, .expirationDate: Date().addingTimeInterval(60)])
}

extension View {
    /// The system's own Copy would put a secret on every device, so locked text is only copied with our button.
    @ViewBuilder
    func selectable(_ on: Bool) -> some View {
        if on { textSelection(.enabled) } else { self }
    }
}

/// A locked collection before the unlock.
struct ClosedCollection: View {
    @ObservedObject var model: ShelfModel
    var category: Category

    var body: some View {
        ContentUnavailableView {
            Label("\(category.name) is locked", systemImage: "lock.fill")
        } description: {
            Text(model.hasLockKey
                 ? "Open it with \(model.phoneUnlock.method). It locks again when you leave Slipstream."
                 : "Its key is still on the way from your other devices. It comes with the next sync.")
        } actions: {
            if model.hasLockKey {
                Button("Unlock") { model.attempt { try await model.openLocked() } }
                    .buttonStyle(.borderedProminent)
                    .tint(.white)
                    .foregroundStyle(.black)
            }
        }
        .transition(.opacity)
    }
}
