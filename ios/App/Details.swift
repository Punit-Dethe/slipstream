import Photos
import QuickLook
import SwiftUI

func swatch(_ value: String?) -> Color? {
    guard let value, matches(value, #"^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$"#),
          let rgb = UInt32(value.dropFirst().prefix(6), radix: 16) else { return nil }
    return Color(red: Double((rgb >> 16) & 255) / 255, green: Double((rgb >> 8) & 255) / 255,
                 blue: Double(rgb & 255) / 255)
}

func clipIcon(_ kind: String, _ mime: String?) -> String {
    if mime?.hasPrefix("video/") == true { return "play.rectangle" }
    if mime?.hasPrefix("image/") == true { return "photo" }
    switch kind {
    case "image": return "photo"
    case "link": return "link"
    case "color": return "paintpalette"
    case "text", "code": return "text.alignleft"
    default: return "doc"
    }
}

struct ClipGrid: View {
    @ObservedObject var model: ShelfModel
    var category: Category?
    var favorites: Bool
    @State private var selection: Clip?
    @State private var search = ""
    @State private var renaming = false
    @State private var deleting = false
    @State private var name = ""

    private var clips: [Clip] {
        model.shelf.items.values.filter { clip in
            (favorites ? clip.favorite : category != nil && clip.category == category?.id)
                && (search.isEmpty || [clip.label, clip.text, clip.url, clip.source].compactMap { $0 }
                    .contains { $0.localizedCaseInsensitiveContains(search) })
        }.sorted { ($0.created, $0.id) > ($1.created, $1.id) }
    }

    var body: some View {
        ScrollView {
            if clips.isEmpty {
                ContentUnavailableView(search.isEmpty ? "No Items" : "No Results",
                                       systemImage: search.isEmpty ? (favorites ? "star" : "folder") : "magnifyingglass")
                    .padding(.top, 70)
            } else {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 150), spacing: 12)], spacing: 12) {
                    ForEach(clips) { clip in
                        Button { selection = clip } label: { ClipTile(model: model, clip: clip) }
                            .buttonStyle(.plain)
                    }
                }
                .padding(16)
            }
        }
        .background(Color(uiColor: .systemGroupedBackground))
        .navigationTitle(favorites ? "Favorites" : category?.name ?? "Category")
        .searchable(text: $search, prompt: "Search items")
        .toolbar {
            if let category {
                ToolbarItem(placement: .topBarTrailing) {
                    Menu {
                        Button("Rename") { name = category.name; renaming = true }
                        Menu("Color") {
                            ForEach(["#91A5B9", "#8A9E90", "#A297AF", "#BF938A", "#B1A186"], id: \.self) { color in
                                Button { model.edit(path(category, "update"), ["color": color]) } label: {
                                    Label(color, systemImage: "circle.fill")
                                }
                            }
                            Button("Clear Color") { model.edit(path(category, "update"), ["color": NSNull()]) }
                        }
                        Button("Delete Category", role: .destructive) { deleting = true }
                    } label: { Image(systemName: "ellipsis.circle").accessibilityLabel("Category Options") }
                }
            }
        }
        .sheet(item: $selection) { ItemDetail(model: model, clip: $0) }
        .alert("Rename Category", isPresented: $renaming) {
            TextField("Name", text: $name)
            Button("Save") {
                let clean = name.trimmingCharacters(in: .whitespacesAndNewlines)
                if let category, !clean.isEmpty { model.edit(path(category, "update"), ["name": clean]) }
            }
            Button("Cancel", role: .cancel) {}
        }
        .confirmationDialog("Delete this category?", isPresented: $deleting, titleVisibility: .visible) {
            if let category {
                Button("Delete Category", role: .destructive) { model.edit(path(category, "delete")) }
            }
        } message: { Text("Its items remain on the PC.") }
    }

    private func path(_ category: Category, _ operation: String) -> String {
        "shelf/categories/\(wireEncode(category.id))/\(operation)"
    }
}

private struct ClipTile: View {
    @ObservedObject var model: ShelfModel
    var clip: Clip
    @State private var thumbnail: UIImage?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let thumbnail {
                GeometryReader { geometry in
                    Image(uiImage: thumbnail).resizable().scaledToFill()
                        .frame(width: geometry.size.width, height: geometry.size.height).clipped()
                }
                .frame(height: 90)
                .clipShape(.rect(cornerRadius: 8))
            } else {
                HStack {
                    Image(systemName: clipIcon(clip.kind, clip.mime))
                        .foregroundStyle(swatch(clip.color) ?? .secondary)
                    Spacer()
                    if clip.favorite { Image(systemName: "star.fill").font(.caption).foregroundStyle(.secondary) }
                }
            }
            Text(clip.label).font(.subheadline.weight(.medium)).lineLimit(3)
            Spacer(minLength: 0)
            if let subtitle = clip.subtitle {
                Text(subtitle).font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
        }
        .padding(14)
        .frame(minHeight: 121, alignment: .topLeading)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(uiColor: .secondarySystemGroupedBackground), in: .rect(cornerRadius: 14))
        .task(id: "\(clip.updated)-\(model.connected)") {
            guard clip.has_thumb,
                  let url = try? await model.clipFile(clip, thumbnail: true) else { return }
            thumbnail = UIImage(contentsOfFile: url.path)
        }
    }
}

struct ItemDetail: View {
    @ObservedObject var model: ShelfModel
    var clip: Clip?
    var received: Received?
    @Environment(\.dismiss) private var dismiss
    @Environment(\.openURL) private var openURL
    @State private var loadedURL: URL?
    @State private var preview: URL?
    @State private var text: String?
    @State private var loading = false
    @State private var error: String?
    @State private var saving = false
    @State private var exporter: URL?
    @State private var deleting = false

    private var current: Clip? { clip.flatMap { model.shelf.items[$0.id] ?? $0 } }
    private var bodyText: String? { text ?? current?.text ?? received?.item.text }
    private var link: URL? { current?.link ?? webURL(received?.item.kind == "link" ? bodyText : nil) }
    private var file: URL? { loadedURL ?? received.flatMap { model.receivedFile($0) } }
    private var mime: String? { current?.mime ?? received?.item.mime }
    private var isMedia: Bool {
        mime?.hasPrefix("image/") == true || mime?.hasPrefix("video/") == true || current?.kind == "image"
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    if let color = swatch(current?.color) {
                        RoundedRectangle(cornerRadius: 14).fill(color).frame(height: 100)
                    }
                    if let bodyText {
                        Text(bodyText).font(.body).textSelection(.enabled)
                    } else {
                        Label(current?.label ?? received?.label ?? "Item", systemImage: clipIcon(current?.kind ?? "file", mime))
                            .font(.title3.weight(.semibold))
                    }
                    if let source = current?.source { Text(source).font(.subheadline).foregroundStyle(.secondary) }
                    if let size = current?.size ?? received?.item.size, bodyText == nil {
                        Text(ByteCountFormatter.string(fromByteCount: size, countStyle: .file))
                            .font(.subheadline).foregroundStyle(.secondary)
                    }
                    if loading { ProgressView("Loading…") }
                    actions
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(20)
            }
            .navigationTitle(received == nil ? "Item" : "From PC")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
                if let current {
                    ToolbarItem(placement: .topBarLeading) {
                        Menu {
                            Button(current.favorite ? "Remove Favorite" : "Add Favorite",
                                   systemImage: current.favorite ? "star.slash" : "star") {
                                model.edit(path(current, "update"), ["favorite": !current.favorite])
                            }
                            Menu("Move to Category") {
                                ForEach(model.shelf.ordered.filter { $0.id != current.category }) { category in
                                    Button(category.name) { model.edit(path(current, "update"), ["category": category.id]); dismiss() }
                                }
                            }
                            Button("Delete", systemImage: "trash", role: .destructive) { deleting = true }
                        } label: { Image(systemName: "ellipsis.circle").accessibilityLabel("Item Options") }
                    }
                }
            }
            .confirmationDialog("Delete this item?", isPresented: $deleting, titleVisibility: .visible) {
                if let current {
                    Button("Delete", role: .destructive) { model.edit(path(current, "delete")); dismiss() }
                }
            }
            .quickLookPreview($preview)
            .sheet(item: Binding(get: { exporter.map(ExportFile.init) }, set: { exporter = $0?.url })) { file in
                FilesExport(url: file.url)
            }
            .alert("Slipstream", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
                Button("OK") { error = nil }
            } message: { Text(error ?? "") }
        }
    }

    private var actions: some View {
        VStack(alignment: .leading, spacing: 15) {
            if bodyText != nil {
                Button("Copy", systemImage: "doc.on.doc") {
                    if let current, current.has_file, text == nil {
                        load { url in
                            let full = try String(contentsOf: url, encoding: .utf8)
                            text = full
                            UIPasteboard.general.string = full
                        }
                    } else {
                        UIPasteboard.general.string = bodyText
                    }
                }
            }
            if let link { Button("Open", systemImage: "arrow.up.right") { openURL(link) } }
            if let file {
                if bodyText == nil { Button("Open", systemImage: "eye") { preview = file } }
                ShareLink(item: file)
                Button("Save to Files", systemImage: "folder") { exporter = file }
                if isMedia {
                    Button("Save to Photos", systemImage: "square.and.arrow.down") { savePhotos(file) }.disabled(saving)
                }
            } else if let current, current.has_file {
                Button(bodyText == nil ? "Open File" : "Load Full Text", systemImage: "arrow.down.circle") {
                    load { url in
                        if bodyText == nil { preview = url }
                        else { text = try String(contentsOf: url, encoding: .utf8) }
                    }
                }
            } else if let bodyText {
                if let link { ShareLink(item: link) } else { ShareLink(item: bodyText) }
            }
        }
        .buttonStyle(.bordered)
        .disabled(loading)
    }

    private func path(_ clip: Clip, _ operation: String) -> String {
        "shelf/items/\(wireEncode(clip.id))/\(operation)"
    }

    private func load(_ completion: @escaping (URL) throws -> Void) {
        guard let current else { return }
        loading = true
        Task {
            defer { loading = false }
            do {
                let url = try await model.clipFile(current)
                loadedURL = url
                try completion(url)
            } catch { self.error = error.localizedDescription }
        }
    }

    private func savePhotos(_ file: URL) {
        saving = true
        Task {
            defer { saving = false }
            let permission = await PHPhotoLibrary.requestAuthorization(for: .addOnly)
            guard permission == .authorized || permission == .limited else {
                error = "Allow access to add items to Photos in Settings."
                return
            }
            let isVideo = mime?.hasPrefix("video/") == true
            do {
                try await PHPhotoLibrary.shared().performChanges {
                    if isVideo { PHAssetChangeRequest.creationRequestForAssetFromVideo(atFileURL: file) }
                    else { PHAssetChangeRequest.creationRequestForAssetFromImage(atFileURL: file) }
                }
            } catch { self.error = error.localizedDescription }
        }
    }
}

private struct ExportFile: Identifiable {
    var url: URL
    var id: URL { url }
}

private struct FilesExport: UIViewControllerRepresentable {
    var url: URL

    func makeUIViewController(context: Context) -> UIDocumentPickerViewController {
        UIDocumentPickerViewController(forExporting: [url], asCopy: true)
    }

    func updateUIViewController(_ controller: UIDocumentPickerViewController, context: Context) {}
}
