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
    @State private var busy = false
    @State private var newCategory = false
    @State private var name = ""
    @State private var tooLarge = false
    @State private var error: String?
    @State private var result: String?
    @State private var task: Task<Void, Never>?

    var body: some View {
        NavigationStack {
            List {
                if let result {
                    Label(result, systemImage: "checkmark.circle")
                    Button("Done", action: done)
                } else if busy {
                    ProgressView("Preparing share…")
                } else if pairing == nil {
                    Text("Open Slipstream to pair this iPhone with a PC.").foregroundStyle(.secondary)
                } else {
                    Section {
                        Button { send() } label: { Label("Quick Send", systemImage: "paperplane") }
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
                if let pairing, let disk = try? Disk(pairing: pairing) {
                    categories = disk.load(Shelf.self, "shelf.json", fallback: Shelf()).ordered
                }
            }
            .alert("New Category", isPresented: $newCategory) {
                TextField("Name", text: $name)
                Button("Create and Add") {
                    let clean = name.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !clean.isEmpty { send(newName: clean) }
                }
                Button("Cancel", role: .cancel) {}
            }
            .alert("Item Too Large", isPresented: $tooLarge) {
                Button("Quick Send Instead") { send() }
                Button("Cancel", role: .cancel) {}
            } message: { Text("Category uploads are limited to 50 MB per file.") }
            .alert("Slipstream", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
                Button("OK") { error = nil }
            } message: { Text(error ?? "") }
        }
    }

    private func send(category: String? = nil, newName: String? = nil) {
        guard let pairing, !busy else { return }
        busy = true
        task = Task {
            defer { busy = false }
            let temporary = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            defer { try? FileManager.default.removeItem(at: temporary) }
            do {
                let disk = try Disk(pairing: pairing)
                try FileManager.default.createDirectory(at: temporary, withIntermediateDirectories: true)
                var input: [Incoming] = []
                for provider in providers {
                    try Task.checkCancellation()
                    input.append(try await importItem(provider, into: temporary))
                }
                var mutation: Mutation?
                if let newName {
                    let data = try JSONSerialization.data(withJSONObject: ["client_id": UUID().uuidString, "name": newName])
                    mutation = Mutation(path: "shelf/categories", body: data)
                }
                let job = try await Task.detached(priority: .userInitiated) {
                    try disk.enqueue(input, category: category ?? (newName == nil ? nil : ""), mutation: mutation)
                }.value
                try Task.checkCancellation()
                do {
                    let (lan, _) = try await Discovery().connect(pairing, name: SharedConfig.deviceName)
                    let failures = try await Transfers.drain(disk, over: lan, isCurrent: {
                        PairingStore.load()?.storageID == pairing.storageID
                    })
                    if let failure = failures.first { error = failure }
                } catch {
                    try Task.checkCancellation()
                }
                let queued = FileManager.default.fileExists(atPath: disk.jobDirectory(job.id).path)
                if queued {
                    result = "Queued. Open Slipstream to finish sending."
                } else if error == nil {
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
