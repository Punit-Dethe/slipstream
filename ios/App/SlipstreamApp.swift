import CoreTransferable
import PhotosUI
import SwiftUI
import UIKit
import UniformTypeIdentifiers

@main
@MainActor
struct SlipstreamApp: App {
    @Environment(\.scenePhase) private var scenePhase
    @StateObject private var model: ShelfModel
    @State private var showSplash: Bool
    @State private var openingLeaves = false
    @State private var appearance = SharedConfig.appearance

    init() {
        #if DEBUG
        let demo = ProcessInfo.processInfo.arguments.dropFirst().first { $0.hasPrefix("--screenshot-") }
        #else
        let demo: String? = nil
        #endif
        _model = StateObject(wrappedValue: ShelfModel(demo: demo))
        _showSplash = State(initialValue: demo == nil || demo == "--screenshot-splash")
    }

    /// The opening is light whatever the app looks like, and the clock above it dark. The page below is ready in its own
    /// colours before the opening leaves, so nothing flashes.
    private var preferredScheme: ColorScheme? {
        if showSplash && !openingLeaves { return .light }
        #if DEBUG
        if let demo = model.demo { return demo.hasSuffix("-dark") ? .dark : .light }
        #endif
        return appearance.scheme
    }

    var body: some Scene {
        WindowGroup {
            ZStack {
                ShelfHome(model: model, appearance: Binding(get: { appearance }, set: {
                    appearance = $0
                    SharedConfig.appearance = $0
                }))
                if showSplash {
                    BrandSplashOverlay(frozen: model.demo == "--screenshot-splash", onLeaving: { openingLeaves = true }) {
                        showSplash = false
                    }
                }
            }
            .preferredColorScheme(preferredScheme)
            .tint(.primary)
            .onChange(of: scenePhase, initial: true) { _, phase in
                model.coverScreen(phase)
                model.setActive(phase != .background)
                if phase == .active { model.onForegroundActive() }
            }
            .onReceive(NotificationCenter.default.publisher(for: UIApplication.willTerminateNotification)) { _ in
                model.commitPendingDelete()
            }
        }
    }
}

struct ShelfHome: View {
    @ObservedObject var model: ShelfModel
    @Binding var appearance: Appearance
    @State private var path: [Route] = []
    @State private var selection: Clip?
    @State private var scanning = false
    @State private var composing = false
    @State private var importer = false
    @State private var photos = false
    @State private var selectedPhotos: [PhotosPickerItem] = []
    @State private var newCategory = false
    @State private var categoryName = ""
    @State private var note = ""
    @State private var destination: String?
    @State private var sendInput: PendingShare?
    @State private var tooLarge = false
    @State private var received: Received?
    @State private var choosingComputer = false
    @State private var editingSync: SyncSheetTarget?
    @StateObject private var updates = Updates()

    var body: some View {
        NavigationStack(path: $path) {
            HomePage(model: model, open: { path.append($0) }, scan: { scanning = true }, show: { selection = $0 },
                     showReceived: { received = $0 }, newCollection: { newCategory = true },
                     syncSettings: { editingSync = SyncSheetTarget(id: $0) }, sendMenu: { sendChoices(category: nil) })
            .navigationDestination(for: Route.self) { route in
                switch route {
                case .settings:
                    SettingsView(model: model, updates: updates, appearance: $appearance, scan: { scanning = true })
                case .inbox:
                    InboxPage(model: model, show: { received = $0 })
                case .collections:
                    CollectionsPage(model: model, open: { path.append($0) }, newCollection: { newCategory = true },
                                    syncSettings: { editingSync = SyncSheetTarget(id: $0) })
                case .all:
                    ClipGrid(model: model, mode: .all)
                case .favorites:
                    ClipGrid(model: model, mode: .favorites)
                case .category(let id):
                    ClipGrid(model: model, mode: .category(id))
                        .toolbar {
                            ToolbarItem(placement: .topBarTrailing) {
                                Menu { sendChoices(category: id) } label: {
                                    Image(systemName: "plus").accessibilityLabel("Add to Collection")
                                }
                            }
                        }
                }
            }
        }
        .onAppear {
            switch model.demo {
            case let screen? where screen.hasPrefix("--screenshot-category"): path = [.category("ideas")]
            case "--screenshot-favorites": path = [.favorites]
            case "--screenshot-cards", "--screenshot-cards-dark": path = [.all]
            case let screen? where screen.hasPrefix("--screenshot-settings"):
                updates.pretendForPictures()
                path = [.settings]
            case "--screenshot-update", "--screenshot-update-dark":
                updates.pretendForPictures()
                updates.open = true
            case "--screenshot-inbox": path = [.inbox]
            case let screen? where screen.hasPrefix("--screenshot-collections"): path = [.collections]
            case "--screenshot-protected", "--screenshot-protected-item": path = [.category("ideas")]
            case "--screenshot-locked-closed", "--screenshot-locked-open": path = [.category("private")]
            case let screen? where screen.hasPrefix("--screenshot-item-"):
                let kind = screen.dropFirst("--screenshot-item-".count).split(separator: "-").first.map(String.init) ?? ""
                selection = model.shelf.items["demo-" + kind]
            default: break
            }
            model.reportFirstFrame()
        }
        .modifier(UpdateHost(updates: updates, atHome: path.isEmpty && model.message == nil, demo: model.demo))
        .sheet(isPresented: $scanning) {
            ScannerScreen { code in
                scanning = false
                Task { await model.pair(code) }
            }
        }
        .sheet(isPresented: $composing) {
            NavigationStack {
                TextEditor(text: $note)
                    .scrollContentBackground(.hidden)
                    .padding(.horizontal, 14)
                    .navigationTitle(destination == nil ? "Drop" : "Add Note")
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) { Button("Cancel") { composing = false } }
                        ToolbarItem(placement: .confirmationAction) {
                            Button(destination == nil ? "Send" : "Add") {
                                composing = false
                                send([.text(note)], to: destination)
                                note = ""
                            }
                            .disabled(note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        }
                    }
            }
        }
        .sheet(item: $selection, onDismiss: { model.closeItem() }) { clip in
            ItemDetail(model: model, clip: clip, place: clip.inAll == true ? .all : nil)
        }
        .sheet(item: $received) { entry in
            ItemDetail(model: model, received: entry)
        }
        .sheet(item: $editingSync) { target in
            CategorySyncSheet(model: model, categoryID: target.id)
        }
        .sheet(item: Binding(get: { model.accountSwitch },
                             set: { if $0 == nil { model.answerAccountSwitch(saveCopy: nil) } })) { request in
            AccountSwitchSheet(model: model, request: request)
        }
        .fileImporter(isPresented: $importer, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            do {
                let urls = try result.get()
                let accessed = urls.filter { $0.startAccessingSecurityScopedResource() }
                send(urls.map { Incoming.file($0) }, to: destination, scoped: accessed)
            } catch { model.message = error.localizedDescription }
        }
        .photosPicker(isPresented: $photos, selection: $selectedPhotos, matching: .any(of: [.images, .videos]))
        .onChange(of: selectedPhotos) { _, items in
            guard !items.isEmpty else { return }
            let category = destination
            selectedPhotos = []
            Task {
                var files: [URL] = []
                do {
                    for item in items {
                        guard let asset = try await item.loadTransferable(type: PickerFile.self) else {
                            throw LANError(status: 0, code: "unreadable_photo")
                        }
                        files.append(asset.url)
                    }
                    send(files.map { Incoming.file($0) }, to: category, temporary: files)
                } catch {
                    files.forEach { try? FileManager.default.removeItem(at: $0.deletingLastPathComponent()) }
                    model.message = error.localizedDescription
                }
            }
        }
        .alert("New Collection", isPresented: $newCategory) {
            TextField("Name", text: $categoryName)
            Button("Create") { model.createCategory(categoryName); categoryName = "" }
            Button("Cancel", role: .cancel) { categoryName = "" }
        }
        .alert("Item Too Large", isPresented: $tooLarge) {
            Button("Drop Instead") {
                if let pending = sendInput { chooseDestination(pending, category: nil) }
            }
            Button("Cancel", role: .cancel) {
                sendInput?.release()
                sendInput = nil
            }
        } message: { Text("Collections take files up to 50 MB. Drop takes larger files straight to your computer.") }
        .confirmationDialog("Drop", isPresented: $choosingComputer, titleVisibility: .visible) {
            ForEach(model.computersForSending) { computer in
                Button(computer.name.v) {
                    if let pending = sendInput { deliver(pending, category: nil, computer: computer.id) }
                }
            }
            Button("Cancel", role: .cancel) { sendInput?.release(); sendInput = nil }
        }
        .alert("Perch", isPresented: Binding(get: { model.message != nil }, set: { if !$0 { model.message = nil } })) {
            Button("OK") { model.message = nil }
        } message: { Text(model.message ?? "") }
        .overlay(alignment: .top) {
            if let pending = model.pendingDeletion {
                HStack(spacing: 8) {
                    Image(systemName: "checkmark.circle.fill")
                        .font(.subheadline)
                        .foregroundStyle(Theme.online)
                    Text(pending.message)
                        .font(.subheadline.weight(.medium))
                        .lineLimit(1)
                    Button("Undo") { model.undoPendingDelete() }
                        .font(.subheadline.weight(.bold))
                        .padding(.leading, 6)
                }
                .foregroundStyle(Theme.ink)
                .padding(.horizontal, 16)
                .padding(.vertical, 11)
                .background(.regularMaterial, in: Capsule())
                .shadow(color: .black.opacity(0.14), radius: 16, y: 5)
                .padding(.top, 12)
                .padding(.horizontal, 20)
                .transition(.move(edge: .top).combined(with: .opacity))
            }
        }
        .animation(.spring(response: 0.28, dampingFraction: 0.8), value: model.pendingDeletion?.id)
    }

    @ViewBuilder
    private func sendChoices(category: String?) -> some View {
        Button { destination = category; photos = true } label: { Label("Photos and Videos", systemImage: "photo.on.rectangle") }
        Button { destination = category; importer = true } label: { Label("Files", systemImage: "folder") }
        Button { destination = category; composing = true } label: { Label("Note or Link", systemImage: "text.alignleft") }
    }

    private struct PendingShare {
        var input: [Incoming]
        var scoped: [URL]
        var temporary: [URL]

        func release() {
            scoped.forEach { $0.stopAccessingSecurityScopedResource() }
            temporary.forEach { try? FileManager.default.removeItem(at: $0.deletingLastPathComponent()) }
        }
    }

    private func send(_ input: [Incoming], to category: String?, scoped: [URL] = [], temporary: [URL] = []) {
        chooseDestination(PendingShare(input: input, scoped: scoped, temporary: temporary), category: category)
    }

    private func chooseDestination(_ pending: PendingShare, category: String?) {
        if category == nil, model.computersForSending.count > 1 {
            sendInput = pending
            choosingComputer = true
        } else {
            deliver(pending, category: category, computer: nil)
        }
    }

    private func deliver(_ pending: PendingShare, category: String?, computer: String?) {
        Task {
            do {
                try await model.enqueue(pending.input, category: category, computer: computer)
                pending.release()
                sendInput = nil
            } catch let error as LANError where error.status == 413 && category != nil {
                sendInput = pending
                tooLarge = true
            } catch {
                pending.release()
                sendInput = nil
                model.message = error.localizedDescription
            }
        }
    }
}

struct PickerFile: Transferable {
    var url: URL

    static var transferRepresentation: some TransferRepresentation {
        FileRepresentation(importedContentType: .image) { try copy($0.file) }
        FileRepresentation(importedContentType: .movie) { try copy($0.file) }
    }

    private static func copy(_ file: URL) throws -> PickerFile {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let output = directory.appendingPathComponent(safeName(file.lastPathComponent))
        try FileManager.default.copyItem(at: file, to: output)
        return PickerFile(url: output)
    }
}

struct SyncSheetTarget: Identifiable {
    let id: String
}

struct LockBadge: View {
    var open: Bool

    var body: some View {
        Image(systemName: open ? "lock.open.fill" : "lock.fill")
            .font(.subheadline)
            .foregroundStyle(.secondary)
            .contentTransition(.symbolEffect(.replace))
            .accessibilityLabel(open ? "Unlocked" : "Locked")
    }
}

/// The warning before this iPhone signs in to another Google account (ACCOUNT_AND_ALL.md section 3).
struct AccountSwitchSheet: View {
    @ObservedObject var model: ShelfModel
    let request: ShelfModel.AccountSwitchRequest
    @State private var saveCopy = true
    @State private var answered = false

    var body: some View {
        NavigationStack {
            Form {
                Group {
                    Section {
                        Text("Everything on this iPhone will be removed: All, every collection, including the ones kept only on this device, and their files. Then it gets what \(request.email) has.")
                        if request.groupConflict { Text("Your other devices use a different Google account.") }
                        if !request.devices.isEmpty {
                            Text("This iPhone leaves your devices: \(ListFormatter.localizedString(byJoining: request.devices)).")
                        }
                        if request.unsynced > 0 {
                            Text(request.unsynced == 1 ? "1 change hasn't reached another device yet."
                                 : "\(request.unsynced) changes haven't reached another device yet.")
                                .foregroundStyle(Theme.warning)
                        }
                    }
                    Section {
                        Toggle("Save a copy first", isOn: $saveCopy)
                            .disabled(answered)
                    } footer: {
                        Text("Saves All, every collection and their files as one file in the Files app. Settings can restore it.")
                    }
                    Section {
                        Button(role: .destructive) {
                            answered = true
                            model.answerAccountSwitch(saveCopy: saveCopy)
                        } label: {
                            if answered {
                                HStack(spacing: 10) {
                                    ProgressView()
                                    Text(saveCopy ? "Saving a copy…" : "Switching…").foregroundStyle(.secondary)
                                }
                            } else {
                                Text("Remove Everything and Switch")
                            }
                        }
                        .disabled(answered)
                    }
                }
                .listRowBackground(Theme.card)
            }
            .themedList()
            .navigationTitle("Switch Google Account?")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { model.answerAccountSwitch(saveCopy: nil) }
                        .disabled(answered)
                }
            }
        }
        .interactiveDismissDisabled(answered)
        .sheet(item: Binding(get: { model.copyToSave.map(SavedCopy.init) }, set: { _ in })) { copy in
            CopyExporter(url: copy.url) { saved in model.finishSavingCopy(saved) }
                .interactiveDismissDisabled()
        }
    }
}

private struct SavedCopy: Identifiable {
    var url: URL
    var id: URL { url }
}

/// Lets the user put a saved copy in the Files app and says whether it was saved.
private struct CopyExporter: UIViewControllerRepresentable {
    var url: URL
    var done: (Bool) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(done: done) }

    func makeUIViewController(context: Context) -> UIDocumentPickerViewController {
        let picker = UIDocumentPickerViewController(forExporting: [url], asCopy: true)
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ controller: UIDocumentPickerViewController, context: Context) {}

    final class Coordinator: NSObject, UIDocumentPickerDelegate {
        let done: (Bool) -> Void

        init(done: @escaping (Bool) -> Void) { self.done = done }

        func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) { done(true) }

        func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) { done(false) }
    }
}

struct SettingsView: View {
    @Environment(\.openURL) private var openURL
    @ObservedObject var model: ShelfModel
    var updates: Updates
    @Binding var appearance: Appearance
    var scan: () -> Void
    @State private var editing = false
    @State private var name = ""
    @State private var removing = false
    @State private var selectedDevice: DeviceMember?
    @State private var choosingCopy = false
    @State private var chosenCopy: URL?
    @State private var restoring = false

    var body: some View {
        Form {
            Group {
                Section("This iPhone") {
                    Button {
                        name = model.phoneName
                        editing = true
                    } label: {
                        LabeledContent("Device Name") {
                            HStack(spacing: 6) {
                                Text(model.phoneName)
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                                Image(systemName: "chevron.right")
                                    .font(.footnote.weight(.semibold))
                                    .foregroundStyle(.tertiary)
                            }
                        }
                    }
                }
                Section("Appearance") {
                    Picker("Appearance", selection: $appearance) {
                        ForEach(Appearance.allCases) { Text($0.title).tag($0) }
                    }
                    .pickerStyle(.segmented)
                    .listRowInsets(EdgeInsets(top: 0, leading: 0, bottom: 0, trailing: 0))
                    .listRowBackground(Color.clear)
                }
                Section("Your Devices") {
                    LabeledContent {
                        Text(model.pairing?.deviceID.map { model.devices.setAside($0, own: $0) } == true
                             ? "Uses another Google account" : "This iPhone")
                            .foregroundStyle(.secondary)
                    } label: {
                        Label {
                            Text(model.phoneName)
                                .lineLimit(1)
                        } icon: {
                            Image(systemName: "iphone")
                                .foregroundStyle(.secondary)
                        }
                    }
                    if let pairing = model.pairing {
                        if model.usesGroup {
                            ForEach(model.devices.wire.filter { $0.live && $0.id != pairing.deviceID }) { device in
                                let conflict = model.devices.setAside(device.id, own: pairing.deviceID)
                                let online = !conflict && model.deviceOnline(device.id)
                                LabeledContent {
                                    Text(conflict ? "Uses another Google account" : (online ? "Online" : "Offline"))
                                        .foregroundStyle(online ? Theme.online : Color.secondary)
                                } label: {
                                    Label {
                                        Text(device.name.v)
                                            .lineLimit(1)
                                    } icon: {
                                        Image(systemName: device.kind == "computer" ? "desktopcomputer" : "iphone")
                                            .foregroundStyle(.secondary)
                                    }
                                }
                                .swipeActions {
                                    Button("Remove", role: .destructive) { selectedDevice = device }
                                }
                                .contextMenu {
                                    Button("Remove", role: .destructive) { selectedDevice = device }
                                }
                            }
                        } else {
                            LabeledContent {
                                Text(model.connected ? "Online" : model.connectionState.label)
                                    .foregroundStyle(model.connected ? Theme.online : Color.secondary)
                            } label: {
                                Label {
                                    Text(pairing.pcName ?? "Computer")
                                        .lineLimit(1)
                                } icon: {
                                    Image(systemName: "desktopcomputer")
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                        if let lastSync = model.lastSync {
                            LabeledContent("Last Sync") {
                                TimelineView(.periodic(from: .now, by: 30)) { context in
                                    Text(relativeSyncTime(lastSync, now: context.date))
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                        Button { model.syncNow() } label: {
                            Text("Sync Now").fontWeight(.medium)
                        }
                        if model.usesGroup {
                            Button { scan() } label: {
                                Text("Scan a Computer's Code").fontWeight(.medium)
                            }
                        }
                        Button("Leave", role: .destructive) { removing = true }
                    } else {
                        Button { scan() } label: {
                            Text("Scan a Computer's Code").fontWeight(.medium)
                        }
                    }
                }
                CloudBackupSection(model: model)
                Section {
                    Button {
                        choosingCopy = true
                    } label: {
                        if restoring {
                            HStack(spacing: 10) {
                                ProgressView()
                                Text("Restoring…").foregroundStyle(.secondary)
                            }
                        } else {
                            Text("Restore from a Copy")
                                .fontWeight(.medium)
                                .foregroundStyle(model.canRestoreCopy ? Theme.ink : Color.secondary)
                        }
                    }
                    .disabled(!model.canRestoreCopy || restoring)
                } footer: {
                    Text(model.canRestoreCopy
                         ? "Replaces everything on this iPhone with a copy you saved."
                         : "Replaces everything on this iPhone with a copy you saved. Sign out and leave your devices first.")
                }
                UpdateSection(updates: updates)
                Section("About") {
                    LabeledContent("Perch", value: Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "1.0")
                }
            }
            .listRowBackground(Theme.card)
        }
        .defaultScrollAnchor(model.demo?.contains("-end") == true ? .bottom : nil)
        .themedList()
        .navigationTitle("Settings")
        .fileImporter(isPresented: $choosingCopy, allowedContentTypes: [.zip]) { result in
            guard let url = try? result.get(), url.startAccessingSecurityScopedResource() else { return }
            chosenCopy = url
        }
        .confirmationDialog("Replace everything on this iPhone?", isPresented: Binding(
            get: { chosenCopy != nil }, set: { if !$0 { chosenCopy?.stopAccessingSecurityScopedResource(); chosenCopy = nil } }),
            titleVisibility: .visible) {
                Button("Restore", role: .destructive) {
                    guard let url = chosenCopy else { return }
                    chosenCopy = nil
                    restoring = true
                    Task {
                        await model.restoreCopy(from: url)
                        url.stopAccessingSecurityScopedResource()
                        restoring = false
                    }
                }
        } message: {
            Text("All and every collection on this iPhone are replaced with the copy.")
        }
        .alert("Device Name", isPresented: $editing) {
            TextField("Name", text: $name)
            Button("Save") { model.phoneName = name; model.rename() }
            Button("Cancel", role: .cancel) {}
        }
        .confirmationDialog("Leave your devices?", isPresented: $removing, titleVisibility: .visible) {
            Button("Leave", role: .destructive) { Task { await model.leaveDevices() } }
        } message: {
            if model.usesGroup && !model.connected && model.cloudState.email == nil {
                Text("No computer is connected. Leaving now removes your devices from this iPhone only; remove this iPhone on a computer later.")
            } else {
                Text("Your local items stay on this iPhone.")
            }
        }
        .confirmationDialog("Remove this device?", isPresented: Binding(
            get: { selectedDevice != nil }, set: { if !$0 { selectedDevice = nil } }),
            titleVisibility: .visible, presenting: selectedDevice) { device in
                Button("Remove", role: .destructive) { model.removeDevice(device.id) }
                if model.cloudState.email != nil {
                    Button("Open Google Account") {
                        if let url = URL(string: "https://myaccount.google.com/") { openURL(url) }
                    }
                }
        } message: { device in
            if model.cloudState.email != nil {
                Text("\(device.name.v) will lose access when it hears about the removal. To revoke access while it is offline, use your Google Account.")
            } else {
                Text(device.name.v)
            }
        }
    }
}

func relativeSyncTime(_ date: Date, now: Date) -> String {
    let diff = max(0, Int(now.timeIntervalSince(date)))
    if diff < 45 { return "Just now" }
    if diff < 3600 { return "\(max(1, diff / 60)) min ago" }
    if diff < 86400 { return "\(diff / 3600) hr ago" }
    if diff < 86400 * 2 { return "1 day ago" }
    return "\(diff / 86400) days ago"
}

private func isCloudWarning(_ info: CloudBackup.ViewState) -> Bool {
    info.needsSignIn || (
        !info.status.isEmpty
            && info.status != "Up to date"
            && info.status != "Syncing…"
            && !info.status.contains("waiting for")
    )
}

private struct CloudBackupSection: View {
    @ObservedObject var model: ShelfModel
    @State private var signingOut = false

    private var hasOtherDevices: Bool {
        guard let pairing = model.pairing else { return false }
        if !model.usesGroup { return true }
        return model.devices.wire.contains { $0.live && $0.id != pairing.deviceID }
    }

    var body: some View {
        Section {
            let info = model.cloudState
            if let email = info.email {
                Label {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(email)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        let shownStatus = info.status == "Sign in again" ? "" : info.status
                        if !shownStatus.isEmpty {
                            Text(shownStatus)
                                .font(.footnote)
                                .foregroundStyle(isCloudWarning(info) ? Theme.warning : Color.secondary)
                        }
                    }
                } icon: {
                    Image(systemName: "icloud")
                        .foregroundStyle(.secondary)
                }
                if info.needsSignIn {
                    signInButton("Sign In Again", withIcon: false)
                } else if info.deletionPending {
                    Button("Retry Deletion", role: .destructive) { model.deleteCloudBackup() }
                        .disabled(info.signingIn)
                } else if info.paused {
                    Button("Resume Backup") { model.resumeCloudBackup() }
                        .disabled(info.signingIn)
                } else {
                    let busy = info.signingIn || info.status == "Syncing…"
                    Button {
                        model.syncCloudNow()
                    } label: {
                        Text("Sync Now").fontWeight(.medium)
                            .foregroundStyle(busy ? Theme.ink3 : Theme.ink)
                    }
                    .disabled(busy)
                }
                if info.deletionPending {
                    Button("Sign Out Anyway", role: .destructive) { model.giveUpCloudDeletion() }
                        .disabled(info.signingIn)
                } else {
                    if !info.needsSignIn { signInButton("Switch Account", withIcon: false) }
                    Button("Sign Out or Delete Backup", role: .destructive) { signingOut = true }
                        .disabled(info.signingIn)
                }
            } else {
                signInButton("Sign in with Google", withIcon: true)
                if !info.status.isEmpty {
                    Text(info.status)
                        .font(.footnote)
                        .foregroundStyle(Theme.warning)
                }
            }
        } header: {
            Text("Cloud Backup")
        } footer: {
            if model.cloudState.email == nil {
                if hasOtherDevices {
                    Text("Sign in with the same Google account as your other devices to keep your collections in sync away from home. Each device signs in on its own. Your files are stored in your Google Drive without additional encryption from Perch.")
                } else {
                    Text("Back up your collections and keep them in sync away from home. Your files are stored in your Google Drive without additional encryption from Perch.")
                }
            } else {
                Text("Your files are stored in your Google Drive without additional encryption from Perch.")
            }
        }
        .confirmationDialog("Manage Google Drive backup", isPresented: $signingOut, titleVisibility: .visible) {
            Button("Sign Out and Keep Backup") { model.signOutOfCloud(deleteBackup: false) }
            Button("Delete Backup from Drive and Sign Out", role: .destructive) { model.signOutOfCloud(deleteBackup: true) }
            Button("Delete Backup Only", role: .destructive) { model.deleteCloudBackup() }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Items stored on this phone stay here. Your other devices can back up their items again.")
        }
    }

    private func signInButton(_ title: String, withIcon: Bool) -> some View {
        Button {
            Task { await model.signInToCloud() }
        } label: {
            if model.cloudState.signingIn {
                HStack(spacing: 10) {
                    ProgressView()
                    Text("Signing in…")
                        .foregroundStyle(.secondary)
                }
            } else if withIcon {
                Label(title, systemImage: "icloud").fontWeight(.medium)
            } else {
                Text(title).fontWeight(.medium)
            }
        }
        .disabled(model.cloudState.signingIn)
    }
}
