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

    init() {
        #if DEBUG
        let demo = ProcessInfo.processInfo.arguments.dropFirst().first { $0.hasPrefix("--screenshot-") }
        #else
        let demo: String? = nil
        #endif
        _model = StateObject(wrappedValue: ShelfModel(demo: demo))
        _showSplash = State(initialValue: demo == nil || demo == "--screenshot-splash" || demo == "--screenshot-splash-mid")
    }

    private var frozenSplashProgress: CGFloat? {
        switch model.demo {
        case "--screenshot-splash": return 0
        case "--screenshot-splash-mid": return 0.5
        default: return nil
        }
    }

    var body: some Scene {
        WindowGroup {
            ZStack {
                ShelfHome(model: model)
                if showSplash {
                    BrandSplashOverlay(frozenProgress: frozenSplashProgress) {
                        showSplash = false
                    }
                }
            }
            .preferredColorScheme(.dark)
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

private enum Route: Hashable {
    case settings, inbox, all, favorites, category(String)
}

struct ShelfHome: View {
    @ObservedObject var model: ShelfModel
    @State private var path: [Route] = []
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

    var body: some View {
        NavigationStack(path: $path) {
            List {
                if model.pairing == nil {
                    Section {
                        if model.pairingInProgress {
                            ProgressView("Connecting…")
                        } else {
                            Button { scanning = true } label: {
                                Label("Join Your Devices", systemImage: "qrcode.viewfinder")
                                    .foregroundStyle(Color.blue)
                            }
                        }
                    } footer: {
                        Text("Open Add a device in Slipstream on your computer, then scan the QR code.")
                    }
                    if model.cloudState.email == nil {
                        CloudBackupSection(model: model, onboarding: true)
                    }
                }
                if model.pairing != nil || model.hasLocalLibrary {
                    if model.pairing != nil {
                        Section {
                            Button {
                                path.append(.settings)
                            } label: {
                                HStack {
                                    Label(model.usesGroup ? "Your Devices" : model.pairing?.pcName ?? "Computer",
                                          systemImage: "desktopcomputer")
                                        .lineLimit(1)
                                    Spacer()
                                    Text(model.connected ? "Online" : model.connectionState.label)
                                        .font(.subheadline)
                                        .foregroundStyle(model.connected ? BrandColor.green : Color.secondary)
                                }
                            }
                            if model.queued > 0 {
                                Label("Waiting to send", systemImage: "clock").foregroundStyle(.secondary)
                            }
                        }
                    }
                    let counts = model.shelf.counts()
                    let inboxCount = model.inbox.pending.count + model.inbox.received.count
                    Section {
                        NavigationLink(value: Route.all) {
                            HStack {
                                Label {
                                    Text("All")
                                } icon: {
                                    Image(systemName: "square.grid.2x2")
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                if model.hasLocalLibrary {
                                    SyncBadge(shared: model.shelf.isAllShared, backedUp: model.shelf.isAllCloudBackedUp)
                                }
                                if counts.all > 0 {
                                    Text("\(counts.all)")
                                        .font(.subheadline)
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                        .contextMenu {
                            if model.hasLocalLibrary {
                                Button {
                                    editingSync = SyncSheetTarget(id: LibraryState.allUID)
                                } label: {
                                    Label("Sync & Backup", systemImage: "arrow.triangle.2.circlepath")
                                }
                            }
                        }
                        NavigationLink(value: Route.favorites) {
                            HStack {
                                Label {
                                    Text("Favorites")
                                } icon: {
                                    Image(systemName: "star")
                                        .foregroundStyle(BrandColor.amber)
                                }
                                Spacer()
                                if counts.favorites > 0 {
                                    Text("\(counts.favorites)")
                                        .font(.subheadline)
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                        if model.pairing != nil {
                            NavigationLink(value: Route.inbox) {
                                HStack {
                                    Label {
                                        Text(model.usesGroup ? "From Your Devices" : model.pairing?.pcName.map { "From \($0)" } ?? "From Computer")
                                            .lineLimit(1)
                                    } icon: {
                                        Image(systemName: "tray.and.arrow.down")
                                            .foregroundStyle(BrandColor.blue)
                                    }
                                    Spacer()
                                    if inboxCount > 0 {
                                        Text("\(inboxCount)")
                                            .font(.subheadline)
                                            .foregroundStyle(.secondary)
                                    }
                                }
                            }
                        }
                    }
                    Section("Collections") {
                        ForEach(model.shelf.ordered) { category in
                            let count = counts.byCategory[category.id] ?? 0
                            NavigationLink(value: Route.category(category.id)) {
                                HStack {
                                    Label {
                                        Text(category.name)
                                    } icon: {
                                        Image(systemName: category.isExcludedFromAll ? "mic.fill" : "folder.fill")
                                            .foregroundStyle(collectionDisplayColor(category.color) ?? BrandColor.blue)
                                    }
                                    Spacer()
                                    SyncBadge(shared: category.isShared, backedUp: category.isCloudBackedUp)
                                    if category.isLocked {
                                        LockBadge(open: model.opened != nil)
                                    } else if count > 0 {
                                        Text("\(count)")
                                            .font(.subheadline)
                                            .foregroundStyle(.secondary)
                                    }
                                }
                            }
                            .contextMenu {
                                if category.isLocked && model.opened != nil {
                                    Button { model.lockNow() } label: { Label("Lock now", systemImage: "lock") }
                                }
                                if model.hasLocalLibrary {
                                    Button {
                                        editingSync = SyncSheetTarget(id: category.id)
                                    } label: {
                                        Label("Sync & Backup", systemImage: "arrow.triangle.2.circlepath")
                                    }
                                }
                            }
                        }
                        Button { newCategory = true } label: {
                            Label("New Collection", systemImage: "plus")
                                .foregroundStyle(BrandColor.blue)
                        }
                    }
                }
            }
            .navigationTitle("Slipstream")
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button { path.append(.settings) } label: { Image(systemName: "gearshape").accessibilityLabel("Settings") }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    if model.pairing != nil { sendMenu(category: nil) }
                }
            }
            .refreshable { model.syncNow() }
            .navigationDestination(for: Route.self) { route in
                switch route {
                case .settings:
                    SettingsView(model: model, scan: { scanning = true })
                case .inbox:
                    List {
                        if model.inbox.pending.isEmpty && model.inbox.received.isEmpty {
                            Text("Things you send from your computer appear here.").foregroundStyle(.secondary)
                        }
                        ForEach(model.inbox.pending) { pendingRow($0) }
                        ForEach(model.inbox.received) { receivedRow($0) }
                    }
                    .navigationTitle(model.usesGroup ? "From Your Devices" : model.pairing?.pcName.map { "From \($0)" } ?? "From Computer")
                case .all:
                    ClipGrid(model: model, mode: .all)
                case .favorites:
                    ClipGrid(model: model, mode: .favorites)
                case .category(let id):
                    ClipGrid(model: model, mode: .category(id))
                        .toolbar { ToolbarItem(placement: .topBarTrailing) { sendMenu(category: id) } }
                }
            }
            .safeAreaInset(edge: .bottom) {
                if let progress = model.progress {
                    VStack(alignment: .leading, spacing: 7) {
                        Text(progress.title).font(.subheadline)
                        if let fraction = progress.fraction { ProgressView(value: fraction) }
                        else { ProgressView() }
                    }
                    .padding(.horizontal, 20)
                    .padding(.vertical, 12)
                    .background(.regularMaterial)
                    .id(progress.id)
                }
            }
        }
        .onAppear {
            switch model.demo {
            case "--screenshot-category": path = [.category("ideas")]
            case "--screenshot-settings": path = [.settings]
            case "--screenshot-protected", "--screenshot-protected-item": path = [.category("ideas")]
            case "--screenshot-locked-closed", "--screenshot-locked-open": path = [.category("private")]
            default: break
            }
        }
        .sheet(isPresented: $scanning) {
            ScannerScreen { code in
                scanning = false
                Task { await model.pair(code) }
            }
        }
        .sheet(isPresented: $composing) {
            NavigationStack {
                TextEditor(text: $note)
                    .padding(.horizontal, 14)
                    .navigationTitle(destination == nil ? "Quick Send" : "Add Note")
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
            Button("Quick Send Instead") {
                if let pending = sendInput { chooseDestination(pending, category: nil) }
            }
            Button("Cancel", role: .cancel) {
                sendInput?.release()
                sendInput = nil
            }
        } message: { Text("Collections take files up to 50 MB. Quick Send takes larger files straight to your computer.") }
        .confirmationDialog("Quick Send", isPresented: $choosingComputer, titleVisibility: .visible) {
            ForEach(model.computersForSending) { computer in
                Button(computer.name.v) {
                    if let pending = sendInput { deliver(pending, category: nil, computer: computer.id) }
                }
            }
            Button("Cancel", role: .cancel) { sendInput?.release(); sendInput = nil }
        }
        .alert("Slipstream", isPresented: Binding(get: { model.message != nil }, set: { if !$0 { model.message = nil } })) {
            Button("OK") { model.message = nil }
        } message: { Text(model.message ?? "") }
        .overlay(alignment: .top) {
            if let pending = model.pendingDeletion {
                HStack(spacing: 8) {
                    Image(systemName: "checkmark.circle.fill")
                        .font(.subheadline)
                        .foregroundStyle(Color.green)
                    Text(pending.message)
                        .font(.subheadline.weight(.medium))
                        .lineLimit(1)
                    Button("Undo") { model.undoPendingDelete() }
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(Color.blue)
                }
                .padding(.horizontal, 15)
                .padding(.vertical, 9)
                .background(.ultraThickMaterial, in: Capsule())
                .shadow(color: .black.opacity(0.35), radius: 10, y: 4)
                .padding(.top, 12)
                .padding(.horizontal, 20)
                .transition(.move(edge: .top).combined(with: .opacity))
            }
        }
        .animation(.spring(response: 0.28, dampingFraction: 0.8), value: model.pendingDeletion?.id)
    }

    private func sendMenu(category: String?) -> some View {
        Menu {
            Button { destination = category; photos = true } label: { Label("Photos and Videos", systemImage: "photo.on.rectangle") }
            Button { destination = category; importer = true } label: { Label("Files", systemImage: "folder") }
            Button { destination = category; composing = true } label: { Label("Note or Link", systemImage: "text.alignleft") }
        } label: {
            Image(systemName: category == nil ? "paperplane" : "plus")
                .accessibilityLabel(category == nil ? "Quick Send" : "Add to Collection")
        }
    }

    private func pendingRow(_ item: OutboxItem) -> some View {
        Button { model.approve(item) } label: {
            VStack(alignment: .leading, spacing: 4) {
                Label(item.name ?? "File", systemImage: "arrow.down.circle")
                    .lineLimit(1)
                Text("Download · \(ByteCountFormatter.string(fromByteCount: item.size, countStyle: .file))")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    private func receivedRow(_ entry: Received) -> some View {
        Button { received = entry } label: {
            Label(entry.label, systemImage: clipIcon(entry.item.kind, entry.item.mime))
                .lineLimit(2)
        }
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

/// A phone when a place stays on this device, a crossed-out cloud when it is not backed up to Google Drive.
struct SyncBadge: View {
    var shared: Bool
    var backedUp: Bool

    var body: some View {
        if !shared {
            Image(systemName: "iphone")
                .font(.caption)
                .foregroundStyle(.secondary)
                .accessibilityLabel("Only on this device")
        } else if !backedUp {
            Image(systemName: "icloud.slash")
                .font(.caption)
                .foregroundStyle(.secondary)
                .accessibilityLabel("Not backed up to Google Drive")
        }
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
                Section {
                    Text("Everything on this iPhone will be removed: All, every collection, including the ones kept only on this device, and their files. Then it gets what \(request.email) has.")
                    if request.groupConflict { Text("Your other devices use a different Google account.") }
                    if !request.devices.isEmpty {
                        Text("This iPhone leaves your devices: \(ListFormatter.localizedString(byJoining: request.devices)).")
                    }
                    if request.unsynced > 0 {
                        Text(request.unsynced == 1 ? "1 change hasn't reached another device yet."
                             : "\(request.unsynced) changes haven't reached another device yet.")
                            .foregroundStyle(Color.orange)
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
                                    .foregroundStyle(online ? Color.green : Color.secondary)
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
                                .foregroundStyle(model.connected ? Color.green : Color.secondary)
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
                        Text("Sync Now").foregroundStyle(Color.blue)
                    }
                    if model.usesGroup {
                        Button { scan() } label: {
                            Text("Scan a Computer's Code").foregroundStyle(Color.blue)
                        }
                    }
                    Button("Leave", role: .destructive) { removing = true }
                } else {
                    Button { scan() } label: {
                        Text("Scan a Computer's Code").foregroundStyle(Color.blue)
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
                            .foregroundStyle(model.canRestoreCopy ? Color.blue : Color.secondary)
                    }
                }
                .disabled(!model.canRestoreCopy || restoring)
            } footer: {
                Text(model.canRestoreCopy
                     ? "Replaces everything on this iPhone with a copy you saved."
                     : "Replaces everything on this iPhone with a copy you saved. Sign out and leave your devices first.")
            }
            Section("About") {
                LabeledContent("Slipstream", value: Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "1.0")
            }
        }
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

private func relativeSyncTime(_ date: Date, now: Date) -> String {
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
    var onboarding = false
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
                                .foregroundStyle(isCloudWarning(info) ? Color.orange : Color.secondary)
                        }
                    }
                } icon: {
                    Image(systemName: "icloud")
                        .foregroundStyle(Color.blue)
                }
                if info.needsSignIn {
                    signInButton("Sign In Again", withIcon: false)
                } else {
                    let busy = info.signingIn || info.status == "Syncing…"
                    Button {
                        model.syncCloudNow()
                    } label: {
                        Text("Sync Now")
                            .foregroundStyle(busy ? Color.blue.opacity(0.45) : Color.blue)
                    }
                    .disabled(busy)
                }
                Button("Sign Out", role: .destructive) { signingOut = true }
                    .disabled(info.signingIn)
            } else {
                signInButton("Sign in with Google", withIcon: true)
                if !info.status.isEmpty {
                    Text(info.status)
                        .font(.footnote)
                        .foregroundStyle(Color.orange)
                }
            }
        } header: {
            if !onboarding { Text("Cloud Backup") }
        } footer: {
            if model.cloudState.email == nil {
                if onboarding {
                    Text("Gets the collections you back up. Your files are stored in your Google Drive without additional encryption from Slipstream.")
                } else if hasOtherDevices {
                    Text("Sign in with the same Google account as your other devices to keep your collections in sync away from home. Each device signs in on its own. Your files are stored in your Google Drive without additional encryption from Slipstream.")
                } else {
                    Text("Back up your collections and keep them in sync away from home. Your files are stored in your Google Drive without additional encryption from Slipstream.")
                }
            } else {
                Text("Your files are stored in your Google Drive without additional encryption from Slipstream.")
            }
        }
        .confirmationDialog("Sign out of Google Drive?", isPresented: $signingOut, titleVisibility: .visible) {
            Button("Sign Out and Keep Backup") { model.signOutOfCloud(deleteBackup: false) }
            Button("Delete Backup from Drive and Sign Out", role: .destructive) { model.signOutOfCloud(deleteBackup: true) }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text(model.cloudState.email ?? "")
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
                Label {
                    Text(title).foregroundStyle(Color.blue)
                } icon: {
                    Image(systemName: "icloud").foregroundStyle(Color.blue)
                }
            } else {
                Text(title).foregroundStyle(Color.blue)
            }
        }
        .disabled(model.cloudState.signingIn)
    }
}
