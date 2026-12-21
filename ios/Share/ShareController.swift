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

private struct ShareScreen: View {
    var providers: [NSItemProvider]
    var done: () -> Void
    @State private var pairing = PairingStore.load()
    @State private var categories: [Category] = []
    @State private var computers: [DeviceMember] = []
    @State private var choosingComputer = false
    @State private var busy = false
    @State private var newCategory = false
    @State private var name = ""
    @State private var tooLarge = false
    @State private var error: String?
    @State private var result: String?
    @State private var task: Task<Void, Never>?

    private var localPairing: Pairing? {
        if let pairing { return pairing }
        return SharedConfig.retainedLibrary.map { Pairing(fingerprint: "", port: 0, addresses: [], storageID: $0, group: true) }
    }

    private var orderedComputers: [DeviceMember] {
        let last = SharedConfig.lastComputer
        return computers.sorted {
            ($0.id == last ? 0 : 1, $0.name.v.lowercased(), $0.id) <
                ($1.id == last ? 0 : 1, $1.name.v.lowercased(), $1.id)
        }
    }

    var body: some View {
        NavigationStack {
            List {
                if let result {
                    Label(result, systemImage: "checkmark.circle")
                    Button("Done", action: done)
                } else if busy {
                    ProgressView("Preparing share…")
                } else if localPairing == nil {
                    Text("Open Slipstream to join your devices.").foregroundStyle(.secondary)
                } else {
                    if pairing != nil {
                        Section {
                            Button {
                                if orderedComputers.count > 1 {
                                    choosingComputer = true
                                } else {
                                    send(computer: orderedComputers.first?.id)
                                }
                            } label: { Label("Quick Send", systemImage: "paperplane") }
                        }
                    }
                    Section("Add to a Category") {
                        ForEach(categories) { category in
                            Button { send(category: category.id) } label: { Label(category.name, systemImage: "folder") }
                        }
                        Button { newCategory = true } label: { Label("New Category", systemImage: "plus") }
                    }
                }
            }
            .navigationTitle("Slipstream")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(result == nil ? "Cancel" : "Close") { task?.cancel(); done() }
                }
            }
            .onAppear {
                if let local = localPairing, let disk = try? Disk(pairing: local) {
                    if local.group == true, let identity = try? PhoneIdentity.load() {
                        let store = LibraryStore(disk: disk, writer: identity.id)
                        categories = (try? store.shelf().ordered) ?? []
                        computers = (try? GroupStore(disk: disk).load().computers) ?? []
                    } else {
                        categories = disk.load(Shelf.self, "shelf.json", fallback: Shelf()).ordered
                    }
                }
            }
            .onDisappear { task?.cancel() }
            .alert("New Category", isPresented: $newCategory) {
                TextField("Name", text: $name)
                Button("Create and Add") {
                    let clean = name.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !clean.isEmpty { send(newName: clean) }
                }
                Button("Cancel", role: .cancel) {}
            }
            .alert("Item Too Large", isPresented: $tooLarge) {
                if pairing != nil {
                    Button("Quick Send Instead") {
                        if orderedComputers.count > 1 { choosingComputer = true }
                        else { send(computer: orderedComputers.first?.id) }
                    }
                }
                Button("Cancel", role: .cancel) {}
            } message: { Text("Category uploads are limited to 50 MB per file.") }
            .confirmationDialog("Quick Send", isPresented: $choosingComputer, titleVisibility: .visible) {
                ForEach(orderedComputers) { computer in
                    Button(computer.name.v) { send(computer: computer.id) }
                }
                Button("Cancel", role: .cancel) {}
            }
            .alert("Slipstream", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
                Button("OK") { error = nil }
            } message: { Text(error ?? "") }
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
                let current = PairingStore.load()
                guard (current?.storageID ?? SharedConfig.retainedLibrary) == local.storageID else { throw CancellationError() }
                var mutation: Mutation?
                if let newName {
                    let data = try JSONSerialization.data(withJSONObject: ["client_id": UUID().uuidString, "name": newName])
                    mutation = Mutation(path: "shelf/categories", body: data)
                }
                _ = try disk.enqueue(input, category: category ?? (newName == nil ? nil : ""), mutation: mutation,
                                     computer: computer, created: now)
                result = "Queued. Open Slipstream to finish sending."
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
