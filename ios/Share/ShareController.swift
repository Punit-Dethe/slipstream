import SwiftUI
import UniformTypeIdentifiers

@objc(ShareController)
final class ShareController: UIViewController {
    override func viewDidLoad() {
        super.viewDidLoad()
        let inputs = (extensionContext?.inputItems as? [NSExtensionItem] ?? []).flatMap { $0.attachments ?? [] }
        let content = ShareScreen(providers: inputs) { [weak self] in
            self?.extensionContext?.completeRequest(returningItems: nil)
        }
        let host = UIHostingController(rootView: content.preferredColorScheme(.dark).tint(.primary))
        addChild(host)
        host.view.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(host.view)
        NSLayoutConstraint.activate([
            host.view.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            host.view.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            host.view.topAnchor.constraint(equalTo: view.topAnchor),
            host.view.bottomAnchor.constraint(equalTo: view.bottomAnchor)
        ])
        host.didMove(toParent: self)
    }
}

private func shareSwatch(_ value: String?) -> Color? {
    guard let value, matches(value, #"^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$"#),
          let rgb = UInt32(value.dropFirst().prefix(6), radix: 16) else { return nil }
    return Color(red: Double((rgb >> 16) & 255) / 255, green: Double((rgb >> 8) & 255) / 255,
                 blue: Double(rgb & 255) / 255)
}

private struct ShareScreen: View {
    var providers: [NSItemProvider]
    var done: () -> Void
    @State private var pairing = PairingStore.load()
    @State private var categories: [Category] = []
    @State private var reachable: [DeviceMember] = []
    @State private var connections: [String: LAN] = [:]
    @State private var choosingComputer = false
    @State private var busy = false
    @State private var newCategory = false
    @State private var name = ""
    @State private var tooLarge = false
    @State private var error: String?
    @State private var result: String?
    @State private var task: Task<Void, Never>?
    @State private var probeTask: Task<Void, Never>?

    private var localPairing: Pairing? {
        if let pairing { return pairing }
        return SharedConfig.retainedLibrary.map { Pairing(fingerprint: "", port: 0, addresses: [], storageID: $0, group: true) }
    }

    private var orderedReachable: [DeviceMember] {
        let last = SharedConfig.lastComputer
        return reachable.sorted {
            ($0.id == last ? 0 : 1, $0.name.v.lowercased(), $0.id) <
                ($1.id == last ? 0 : 1, $1.name.v.lowercased(), $1.id)
        }
    }

    var body: some View {
        NavigationStack {
            List {
                if let result {
                    Label(result, systemImage: "checkmark.circle")
                    Button { cleanup(); done() } label: {
                        Text("Done").foregroundStyle(Color.blue)
                    }
                } else if busy {
                    ProgressView("Preparing share…")
                } else if localPairing == nil {
                    Text("Open Slipstream to join your devices.").foregroundStyle(.secondary)
                } else {
                    if pairing != nil {
                        Section {
                            Button {
                                if orderedReachable.count > 1 {
                                    choosingComputer = true
                                } else {
                                    send(computer: orderedReachable.first?.id)
                                }
                            } label: {
                                Label("Quick Send", systemImage: "paperplane")
                                    .foregroundStyle(Color.blue)
                            }
                        }
                    }
                    Section("Add to a Collection") {
                        ForEach(categories) { category in
                            Button { send(category: category.id) } label: {
                                HStack {
                                    Label {
                                        Text(category.name).lineLimit(1)
                                    } icon: {
                                        Image(systemName: category.isExcludedFromAll ? "mic.fill" : "folder.fill")
                                            .foregroundStyle(shareSwatch(category.color) ?? .secondary)
                                    }
                                    if category.isLocked {
                                        Spacer()
                                        Image(systemName: "lock.fill")
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                            .accessibilityLabel("Locked")
                                    } else if !category.isShared {
                                        Spacer()
                                        Image(systemName: "iphone")
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                            .accessibilityLabel("Only on this device")
                                    } else if !category.isCloudBackedUp {
                                        Spacer()
                                        Image(systemName: "icloud.slash")
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                            .accessibilityLabel("Not backed up to Google Drive")
                                    }
                                }
                            }
                        }
                        Button { newCategory = true } label: {
                            Label("New Collection", systemImage: "plus")
                                .foregroundStyle(Color.blue)
                        }
                    }
                }
            }
            .navigationTitle("Slipstream")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(result == nil ? "Cancel" : "Close") { task?.cancel(); cleanup(); done() }
                }
            }
            .onAppear {
                if let local = localPairing, let disk = try? Disk(pairing: local) {
                    if local.group == true, let identity = try? PhoneIdentity.load() {
                        let store = LibraryStore(disk: disk, writer: identity.id)
                        categories = (try? store.shelf().ordered) ?? []
                    } else {
                        categories = disk.load(Shelf.self, "shelf.json", fallback: Shelf()).ordered
                    }
                }
                startReachabilityProbe()
            }
            .onDisappear { cleanup() }
            .alert("New Collection", isPresented: $newCategory) {
                TextField("Name", text: $name)
                Button("Create and Add") {
                    let clean = name.trimmingCharacters(in: .whitespacesAndNewlines)
                    name = ""
                    if !clean.isEmpty { send(newName: clean) }
                }
                Button("Cancel", role: .cancel) { name = "" }
            }
            .alert("Item Too Large", isPresented: $tooLarge) {
                Button("Quick Send Instead") {
                    if orderedReachable.count > 1 { choosingComputer = true }
                    else { send(computer: orderedReachable.first?.id) }
                }
                Button("Cancel", role: .cancel) {}
            } message: { Text("Collections take files up to 50 MB. Quick Send takes larger files straight to your computer.") }
            .confirmationDialog("Quick Send", isPresented: $choosingComputer, titleVisibility: .visible) {
                ForEach(orderedReachable) { computer in
                    Button(computer.name.v) { send(computer: computer.id) }
                }
                Button("Cancel", role: .cancel) {}
            }
            .alert("Slipstream", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
                Button("OK") { error = nil }
            } message: { Text(error ?? "") }
        }
    }

    private func cleanup() {
        probeTask?.cancel()
        probeTask = nil
        connections.values.forEach { $0.session.invalidateAndCancel() }
        connections.removeAll()
    }

    private func startReachabilityProbe() {
        guard probeTask == nil, let paired = pairing, paired.group == true,
              let disk = try? Disk(pairing: paired),
              let computers = try? GroupStore(disk: disk).load().dialableComputers,
              computers.count > 1 else { return }
        let deviceName = SharedConfig.deviceName
        probeTask = Task {
            await withTaskGroup(of: (DeviceMember, LAN)?.self) { group in
                for device in computers {
                    group.addTask {
                        do {
                            let (lan, _) = try await Discovery().connect(device.endpoint(for: paired), name: deviceName)
                            return (device, lan)
                        } catch { return nil }
                    }
                }
                for await pair in group {
                    if Task.isCancelled {
                        pair?.1.session.invalidateAndCancel()
                        continue
                    }
                    if let (device, lan) = pair {
                        if !reachable.contains(where: { $0.id == device.id }) {
                            reachable.append(device)
                        }
                        connections[device.id] = lan
                    }
                }
            }
        }
    }

    private func send(category: String? = nil, newName: String? = nil, computer: String? = nil) {
        guard let local = localPairing, !busy, pairing != nil || category != nil || newName != nil else { return }
        let now = Date()
        busy = true
        task = Task {
            defer { busy = false }
            let temporary = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            defer { try? FileManager.default.removeItem(at: temporary) }
            do {
                let disk = try Disk(pairing: local)
                try FileManager.default.createDirectory(at: temporary, withIntermediateDirectories: true)
                var input: [Incoming] = []
                for provider in providers {
                    try Task.checkCancellation()
                    input.append(try await importItem(provider, into: temporary))
                }
                let paired = PairingStore.load()
                let useGroup = local.group == true || (paired?.storageID == local.storageID && paired?.group == true)
                if useGroup, category != nil || newName != nil {
                    let library = LibraryStore(disk: disk, writer: try PhoneIdentity.load().id)
                    let items = input
                    let isPrivate = try await Task.detached(priority: .userInitiated) {
                        try library.migrate()
                        _ = try library.add(items, category: category, newName: newName, now: now)
                        return try newName == nil && category.map { try library.isPrivateCategory($0) } == true
                    }.value
                    if !isPrivate, let paired, paired.storageID == local.storageID, paired.group == true {
                        do {
                            let lan: LAN
                            if let existing = connections.values.first { lan = existing }
                            else { lan = try await GroupSync.firstComputer(paired) }
                            try await lan.exchangeDevices(GroupStore(disk: disk))
                            _ = try await GroupSync.sync(library, with: lan)
                        } catch let failure as LANError where failure.code == "removed" {
                            guard paired.matchesConnection(PairingStore.load()) else { throw CancellationError() }
                            SharedConfig.retainedLibrary = local.storageID
                            try PairingStore.clear()
                            try GroupStore(disk: disk).clear()
                            try library.resetLinks()
                            pairing = nil
                        } catch { try Task.checkCancellation() }
                    }
                    result = "Added to your shelf."
                    return
                }
                guard let paired, paired.storageID == local.storageID else { throw LANError(status: 0, code: "offline") }
                var mutation: Mutation?
                if let newName {
                    let data = try JSONSerialization.data(withJSONObject: ["client_id": UUID().uuidString, "name": newName])
                    mutation = Mutation(path: "shelf/categories", body: data)
                }
                let job = try await Task.detached(priority: .userInitiated) {
                    try disk.enqueue(input, category: category ?? (newName == nil ? nil : ""),
                                     mutation: mutation, computer: computer)
                }.value
                try Task.checkCancellation()
                do {
                    let lan: LAN
                    if let computer, let existing = connections[computer] {
                        lan = existing
                    } else if computer == nil, let existing = orderedReachable.first.flatMap({ connections[$0.id] }) {
                        lan = existing
                    } else {
                        lan = try await GroupSync.firstComputer(paired, preferred: computer)
                    }
                    if paired.group == true { SharedConfig.lastComputer = lan.pairing.fingerprint }
                    let failures = try await Transfers.drain(disk, over: lan, isCurrent: {
                        paired.matchesConnection(PairingStore.load())
                    })
                    if let failure = failures.first { error = failure }
                } catch let failure as LANError where failure.code == "removed" {
                    guard paired.matchesConnection(PairingStore.load()) else { throw CancellationError() }
                    SharedConfig.retainedLibrary = local.storageID
                    try PairingStore.clear()
                    try GroupStore(disk: disk).clear()
                    try LibraryStore(disk: disk, writer: try PhoneIdentity.load().id).resetLinks()
                    pairing = nil
                    error = failure.localizedDescription
                } catch {
                    try Task.checkCancellation()
                }
                let queued = FileManager.default.fileExists(atPath: disk.jobDirectory(job.id).path)
                if queued {
                    result = "Waiting to send. Open Slipstream to finish."
                } else if error == nil {
                    cleanup()
                    done()
                } else {
                    result = "Share finished with an error."
                }
            } catch let failure as LANError where failure.status == 413 {
                tooLarge = true
            } catch is CancellationError {
                return
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func importItem(_ provider: NSItemProvider, into directory: URL) async throws -> Incoming {
        if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier),
           !provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
            let value = try await loadValue(provider, type: .url)
            if let url = value as? URL, !url.isFileURL { return .text(url.absoluteString) }
        }
        let types = provider.registeredTypeIdentifiers.compactMap { UTType($0) }
        if let type = types.first(where: { $0.conforms(to: .image) || $0.conforms(to: .movie)
            || ($0.conforms(to: .data) && !$0.conforms(to: .text) && !$0.conforms(to: .url)) }) {
            return try await loadFile(provider, type: type, into: directory)
        }
        if provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
            let value = try await loadValue(provider, type: .fileURL)
            if let url = value as? URL, url.isFileURL {
                let access = url.startAccessingSecurityScopedResource()
                defer { if access { url.stopAccessingSecurityScopedResource() } }
                return try Self.copyFile(url, name: nil, type: nil, into: directory)
            }
        }
        if provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier) {
            let value = try await loadValue(provider, type: .plainText)
            if let text = value as? String { return .text(text) }
        }
        if let type = types.first(where: { $0.conforms(to: .item) }) {
            return try await loadFile(provider, type: type, into: directory)
        }
        throw LANError(status: 0, code: "unsupported_share")
    }

    private func loadValue(_ provider: NSItemProvider, type: UTType) async throws -> NSSecureCoding? {
        try await withCheckedThrowingContinuation { continuation in
            provider.loadItem(forTypeIdentifier: type.identifier, options: nil) { value, failure in
                if let failure { continuation.resume(throwing: failure) }
                else { continuation.resume(returning: value) }
            }
        }
    }

    private static func copyFile(_ url: URL, name: String?, type: UTType?, into directory: URL) throws -> Incoming {
        let folder = directory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        var filename = safeName(name ?? url.lastPathComponent)
        if (filename as NSString).pathExtension.isEmpty,
           let ext = type?.preferredFilenameExtension ?? (url.pathExtension.isEmpty ? nil : url.pathExtension) {
            filename += "." + ext
        }
        let target = folder.appendingPathComponent(filename)
        try FileManager.default.copyItem(at: url, to: target)
        return Incoming.file(target, type: type)
    }

    private func loadFile(_ provider: NSItemProvider, type: UTType, into directory: URL) async throws -> Incoming {
        let name = provider.suggestedName
        return try await withCheckedThrowingContinuation { continuation in
            provider.loadFileRepresentation(forTypeIdentifier: type.identifier) { url, error in
                do {
                    guard let url else { throw error ?? LANError(status: 0, code: "unsupported_share") }
                    continuation.resume(returning: try Self.copyFile(url, name: name, type: type, into: directory))
                } catch { continuation.resume(throwing: error) }
            }
        }
    }
}
