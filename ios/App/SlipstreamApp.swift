import CoreTransferable
import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

@main
@MainActor
struct SlipstreamApp: App {
    @Environment(\.scenePhase) private var scenePhase
    @StateObject private var model: ShelfModel

    init() {
        #if DEBUG
        let demo = ProcessInfo.processInfo.arguments.dropFirst().first { $0.hasPrefix("--screenshot-") }
        #else
        let demo: String? = nil
        #endif
        _model = StateObject(wrappedValue: ShelfModel(demo: demo))
    }

    var body: some Scene {
        WindowGroup {
            ShelfHome(model: model)
                .preferredColorScheme(.dark)
                .tint(.primary)
                .onChange(of: scenePhase, initial: true) { _, phase in
                    model.setActive(phase != .background)
                    if phase == .active { model.onForegroundActive() }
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

    var body: some View {
        NavigationStack(path: $path) {
            List {
                if model.pairing == nil {
                    Section {
                        if model.pairingInProgress {
                            ProgressView("Connecting…")
                        } else {
                            Button { scanning = true } label: { Label("Join Your Devices", systemImage: "qrcode.viewfinder") }
                        }
                    } footer: {
                        Text("Scan the pairing code on one of your computers.")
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
                                    Label(model.usesGroup ? "Your devices" : model.pairing?.pcName ?? "Computer",
                                          systemImage: "desktopcomputer")
                                    Spacer()
                                    Text(model.connectionState.label).font(.subheadline).foregroundStyle(.secondary)
                                }
                            }
                            if model.queued > 0 {
                                Label("Transfers queued", systemImage: "clock").foregroundStyle(.secondary)
                            }
                        }
                        Section(model.usesGroup ? "From Your Devices" : "From Computer") {
                            if model.inbox.pending.isEmpty && model.inbox.received.isEmpty {
                                Text("Received items appear here.").foregroundStyle(.secondary)
                            }
                            ForEach(model.inbox.pending.prefix(2)) { pending in
                                pendingRow(pending)
                            }
                            ForEach(model.inbox.received.prefix(3)) { entry in
                                receivedRow(entry)
                            }
                            if model.inbox.received.count > 3 || model.inbox.pending.count > 2 {
                                NavigationLink("See all", value: Route.inbox)
                            }
                        }
                    }
                    Section("Shelf") {
                        let counts = model.shelf.counts()
                        NavigationLink(value: Route.all) {
                            HStack {
                                Label("All Clips", systemImage: "square.grid.2x2")
                                Spacer()
                                Text("\(counts.all)")
                                    .font(.subheadline)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        NavigationLink(value: Route.favorites) {
                            HStack {
                                Label("Favorites", systemImage: "star")
                                Spacer()
                                Text("\(counts.favorites)")
                                    .font(.subheadline)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        ForEach(model.shelf.ordered) { category in
                            NavigationLink(value: Route.category(category.id)) {
                                HStack {
                                    Label {
                                        Text(category.name)
                                    } icon: {
                                        Image(systemName: category.isExcludedFromAll ? "mic.fill" : "folder.fill")
                                            .foregroundStyle(swatch(category.color) ?? .secondary)
                                    }
                                    Spacer()
                                    Text("\(counts.byCategory[category.id] ?? 0)")
                                        .font(.subheadline)
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                        Button { newCategory = true } label: { Label("New Category", systemImage: "plus") }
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
                        ForEach(model.inbox.pending) { pendingRow($0) }
                        ForEach(model.inbox.received) { receivedRow($0) }
                    }
                    .navigationTitle(model.usesGroup ? "From Your Devices" : "From PC")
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
        .alert("New Category", isPresented: $newCategory) {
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
        } message: { Text("Category uploads are limited to 50 MB per file.") }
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
    }

    private func sendMenu(category: String?) -> some View {
        Menu {
            Button { destination = category; photos = true } label: { Label("Photos and Videos", systemImage: "photo.on.rectangle") }
            Button { destination = category; importer = true } label: { Label("Files", systemImage: "folder") }
            Button { destination = category; composing = true } label: { Label("Note or Link", systemImage: "text.alignleft") }
        } label: {
            Image(systemName: category == nil ? "paperplane" : "plus")
                .accessibilityLabel(category == nil ? "Quick Send" : "Add to Category")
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

struct SettingsView: View {
    @Environment(\.openURL) private var openURL
    @ObservedObject var model: ShelfModel
    var scan: () -> Void
    @State private var editing = false
    @State private var name = ""
    @State private var removing = false
    @State private var selectedDevice: DeviceMember?

    var body: some View {
        Form {
            Section("This iPhone") {
                Button {
                    name = model.phoneName
                    editing = true
                } label: {
                    LabeledContent("Device Name", value: model.phoneName)
                }
            }
            Section("Your devices") {
                LabeledContent(model.phoneName, value: "this iPhone")
                if let pairing = model.pairing {
                    if model.usesGroup {
                        ForEach(model.devices.wire.filter { $0.live && $0.id != pairing.deviceID }) { device in
                            LabeledContent(device.name.v, value: model.deviceOnline(device.id) ? "Online" : "Offline")
                                .swipeActions {
                                    Button("Remove", role: .destructive) { selectedDevice = device }
                                }
                                .contextMenu {
                                    Button("Remove", role: .destructive) { selectedDevice = device }
                                }
                        }
                    } else {
                        LabeledContent(pairing.pcName ?? "Computer", value: model.connectionState.label)
                    }
                    if let lastSync = model.lastSync {
                        LabeledContent("Last Sync") { Text(lastSync, style: .relative).foregroundStyle(.secondary) }
                    }
                    Button("Sync Now") { model.syncNow() }
                    Button("Leave", role: .destructive) { removing = true }
                } else if model.cloudState.email == nil {
                    Button("Scan Pairing Code", action: scan)
                }
            }
            CloudBackupSection(model: model)
            Section("About") {
                LabeledContent("Slipstream", value: Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "1.0")
            }
        }
        .navigationTitle("Settings")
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

private struct CloudBackupSection: View {
    @ObservedObject var model: ShelfModel
    var onboarding = false

    var body: some View {
        Section {
            let info = model.cloudState
            if let email = info.email {
                LabeledContent("Account", value: email)
                if !info.status.isEmpty { Text(info.status).foregroundStyle(.secondary) }
                if info.needsSignIn { signIn("Sign in again") }
                else { Button("Sync now") { model.syncCloudNow() } }
                Button("Sign out", role: .destructive) { model.signOutOfCloud() }
                    .disabled(info.signingIn)
            } else {
                if !onboarding { Text("Back up your collections and keep them in sync away from home.") }
                signIn("Sign in with Google")
                if !info.status.isEmpty { Text(info.status).foregroundStyle(.secondary) }
            }
        } header: {
            if !onboarding { Text("Cloud backup") }
        } footer: {
            if model.cloudState.email == nil {
                Text("Your files are stored in your Google Drive without additional encryption from Slipstream.")
            } else {
                Text("Your backup stays in Google Drive when you sign out.")
            }
        }
    }

    private func signIn(_ title: String) -> some View {
        Button {
            Task { await model.signInToCloud() }
        } label: {
            if model.cloudState.signingIn { ProgressView() }
            else { Label(title, systemImage: "icloud") }
        }
        .disabled(model.cloudState.signingIn)
    }
}
