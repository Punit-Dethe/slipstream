import Photos
import QuickLook
import SwiftUI
import UIKit

private func menuSwatchImage(_ hex: String) -> UIImage {
    let color = collectionSwatchUIColor(hex) ?? UIColor(BrandColor.blue)
    let size = CGSize(width: 14, height: 14)
    return UIGraphicsImageRenderer(size: size).image { ctx in
        color.setFill()
        ctx.cgContext.fillEllipse(in: CGRect(origin: .zero, size: size))
    }.withRenderingMode(.alwaysOriginal)
}

func swatch(_ value: String?) -> Color? {
    guard let value, matches(value, #"^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$"#),
          let rgb = UInt32(value.dropFirst().prefix(6), radix: 16) else { return nil }
    return Color(red: Double((rgb >> 16) & 255) / 255, green: Double((rgb >> 8) & 255) / 255,
                 blue: Double(rgb & 255) / 255)
}

private func hexRGBReadout(_ value: String?) -> String? {
    guard let value, matches(value, #"^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$"#),
          let rgb = UInt32(value.dropFirst().prefix(6), radix: 16) else { return nil }
    let r = (rgb >> 16) & 255
    let g = (rgb >> 8) & 255
    let b = rgb & 255
    return "rgb(\(r), \(g), \(b))"
}

func clipIcon(_ kind: String, _ mime: String?) -> String {
    if mime?.hasPrefix("video/") == true { return "play.rectangle" }
    if mime?.hasPrefix("image/") == true { return "photo" }
    switch kind {
    case "image": return "photo"
    case "link": return "link"
    case "color": return "paintpalette"
    case "code": return "chevron.left.forwardslash.chevron.right"
    case "text": return "text.alignleft"
    default: return "doc"
    }
}

private func isCodeClip(_ clip: Clip) -> Bool {
    if clip.kind == "code" { return true }
    guard clip.kind == "text", clip.has_rich != true, (clip.rich_html ?? "").isEmpty,
          let text = clip.text, !text.isEmpty else { return false }
    return looksLikeCode(text)
}

private func isRichTextClip(_ clip: Clip) -> Bool {
    guard clip.kind == "text" else { return false }
    return clip.has_rich == true || !(clip.rich_html ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
}

// MARK: - Desktop-Matched Card Styling (Figma Dark Tokens)

private enum CardPalette {
    static let fileTop = Color(red: 0x19 / 255, green: 0x1A / 255, blue: 0x1D / 255)
    static let fileMid = Color(red: 0x16 / 255, green: 0x17 / 255, blue: 0x1A / 255)
    static let fileBottom = Color(red: 0x14 / 255, green: 0x15 / 255, blue: 0x18 / 255)

    static let codeTop = Color(red: 0x14 / 255, green: 0x16 / 255, blue: 0x1A / 255)
    static let codeBottom = Color(red: 0x11 / 255, green: 0x13 / 255, blue: 0x17 / 255)

    static let border = Color.white.opacity(0.07)
    static let subtleFill = Color.white.opacity(0.05)

    static let metallicStops: [Color] = [
        Color(red: 0xD8 / 255, green: 0xDD / 255, blue: 0xE4 / 255),
        Color(red: 0xA0 / 255, green: 0xA8 / 255, blue: 0xB4 / 255),
        Color(red: 0xC7 / 255, green: 0xCE / 255, blue: 0xD8 / 255),
        Color(red: 0x90 / 255, green: 0x99 / 255, blue: 0xA7 / 255)
    ]

    static let codeDefault = Color(red: 0xD0 / 255, green: 0xD5 / 255, blue: 0xDE / 255)
    static let codeKeyword = Color(red: 0xC5 / 255, green: 0xA4 / 255, blue: 0xED / 255)
    static let codeFunction = Color(red: 0x92 / 255, green: 0xBD / 255, blue: 0xF5 / 255)
    static let codeType = Color(red: 0xE1 / 255, green: 0xC2 / 255, blue: 0x93 / 255)
    static let codeLiteral = Color(red: 0xE3 / 255, green: 0xA7 / 255, blue: 0x8B / 255)
    static let codeComment = Color(red: 0x7D / 255, green: 0x85 / 255, blue: 0x94 / 255)
    static let richLink = Color(red: 0x6C / 255, green: 0xB4 / 255, blue: 0xFF / 255)
}

private enum FileFamily {
    case document, code, audio, archive, spreadsheet, presentation, app, generic

    static func classify(name: String?, mime: String?) -> FileFamily {
        let ext = ((name ?? "") as NSString).pathExtension.lowercased()
        let m = (mime ?? "").lowercased()
        if ["pdf", "doc", "docx", "rtf", "txt", "md", "pages", "odt", "epub"].contains(ext)
            || m.contains("pdf") || m.contains("word") || m.hasPrefix("text/plain") {
            return .document
        }
        if ["swift", "kt", "kts", "rs", "ts", "tsx", "js", "jsx", "py", "go", "c", "h", "cpp", "hpp",
            "java", "rb", "php", "sh", "zsh", "ps1", "json", "toml", "yaml", "yml", "xml", "html", "css", "sql"].contains(ext) {
            return .code
        }
        if ["mp3", "wav", "m4a", "flac", "aac", "ogg", "opus", "aiff"].contains(ext) || m.hasPrefix("audio/") {
            return .audio
        }
        if ["zip", "tar", "gz", "tgz", "7z", "rar", "bz2", "xz"].contains(ext)
            || m.contains("zip") || m.contains("archive") || m.contains("compressed") {
            return .archive
        }
        if ["xls", "xlsx", "csv", "tsv", "numbers", "ods"].contains(ext)
            || m.contains("spreadsheet") || m.contains("excel") || m.contains("csv") {
            return .spreadsheet
        }
        if ["ppt", "pptx", "key", "odp"].contains(ext) || m.contains("presentation") || m.contains("powerpoint") {
            return .presentation
        }
        if ["apk", "ipa", "dmg", "exe", "msi", "pkg", "deb", "appimage", "wasm"].contains(ext)
            || m.contains("android.package") || m.contains("x-msdownload") {
            return .app
        }
        return .generic
    }

    var symbol: String {
        switch self {
        case .document: return "doc.text"
        case .code: return "chevron.left.forwardslash.chevron.right"
        case .audio: return "waveform"
        case .archive: return "archivebox"
        case .spreadsheet: return "tablecells"
        case .presentation: return "play.rectangle.on.rectangle"
        case .app: return "shippingbox"
        case .generic: return "doc"
        }
    }
}

private struct MetallicFileGlyph: View {
    var name: String?
    var mime: String?
    var symbol: String? = nil
    var size: CGFloat = 34

    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: size * 0.34, style: .continuous)
                .fill(
                    LinearGradient(
                        colors: [Color.white.opacity(0.08), Color.white.opacity(0.02)],
                        startPoint: .top,
                        endPoint: .bottom
                    )
                )
                .overlay(
                    RoundedRectangle(cornerRadius: size * 0.34, style: .continuous)
                        .strokeBorder(Color.white.opacity(0.10), lineWidth: 0.8)
                )
            Image(systemName: symbol ?? FileFamily.classify(name: name, mime: mime).symbol)
                .font(.system(size: size * 0.56, weight: .light))
                .foregroundStyle(
                    LinearGradient(
                        colors: CardPalette.metallicStops,
                        startPoint: .topLeading,
                        endPoint: .bottomTrailing
                    )
                )
        }
        .frame(width: size * 1.45, height: size * 1.45)
    }
}

private func fileExtensionBadge(name: String?, mime: String?) -> String? {
    let ext = ((name ?? "") as NSString).pathExtension.trimmingCharacters(in: .whitespacesAndNewlines)
    if (1...6).contains(ext.count) { return ext.uppercased() }
    if let slash = mime?.split(separator: "/").last {
        let cleaned = slash.split(separator: "+").first ?? slash
        let str = String(cleaned)
        if (1...6).contains(str.count) && str != "octet-stream" { return str.uppercased() }
    }
    return nil
}

private func fileFooter(name: String?, mime: String?, size: Int64) -> String {
    let ext = fileExtensionBadge(name: name, mime: mime)
    let bytes = size > 0 ? ByteCountFormatter.string(fromByteCount: size, countStyle: .file) : nil
    return [ext, bytes].compactMap { $0 }.joined(separator: " · ")
}

private func detectCodeLanguage(_ raw: String) -> String {
    let sample = String(raw.prefix(1200))
    let trimmed = sample.trimmingCharacters(in: .whitespacesAndNewlines)
    if (trimmed.hasPrefix("{") && trimmed.hasSuffix("}")) || (trimmed.hasPrefix("[") && trimmed.hasSuffix("]")) {
        if sample.contains("\":") { return "JSON" }
    }
    if sample.contains("fn ") && (sample.contains("let ") || sample.contains("impl ") || sample.contains("pub ")) { return "Rust" }
    if sample.contains("func ") && (sample.contains("var ") || sample.contains("let ") || sample.contains("struct ")) { return "Swift" }
    if sample.contains("fun ") && (sample.contains("val ") || sample.contains("var ")) { return "Kotlin" }
    if sample.contains("interface ") || sample.contains(": string") || sample.contains(": number") { return "TypeScript" }
    if sample.contains("function ") || sample.contains("const ") || sample.contains("=>") { return "JavaScript" }
    if sample.contains("def ") || (sample.contains("import ") && sample.contains(":\n")) { return "Python" }
    if sample.range(of: #"(?i)\b(SELECT|INSERT|UPDATE|DELETE|CREATE TABLE)\b"#, options: .regularExpression) != nil { return "SQL" }
    if sample.contains("package ") && sample.contains("func ") { return "Go" }
    if trimmed.hasPrefix("#!/") || trimmed.hasPrefix("curl ") || trimmed.hasPrefix("git ") || trimmed.hasPrefix("npm ") { return "Shell" }
    if sample.contains("</") && sample.contains(">") { return "HTML" }
    return "Code"
}

private let codeKeywords: Set<String> = [
    "func", "fun", "fn", "def", "function", "class", "struct", "enum", "protocol", "interface", "trait",
    "impl", "let", "var", "val", "const", "mut", "pub", "private", "public", "internal", "static", "async",
    "await", "return", "if", "else", "for", "while", "switch", "case", "match", "guard", "try", "catch",
    "throw", "throws", "import", "from", "export", "default", "package", "use", "mod", "where", "in", "as",
    "true", "false", "nil", "null", "None", "self", "Self", "this", "super", "new", "select", "SELECT",
    "FROM", "WHERE", "INSERT", "UPDATE", "DELETE", "JOIN", "ORDER", "GROUP", "BY", "LIMIT"
]

private func dedentLines(_ raw: String, maxLines: Int) -> [String] {
    let capped = String(raw.prefix(6144))
    var lines = capped.components(separatedBy: .newlines)
    while lines.first?.trimmingCharacters(in: .whitespaces).isEmpty == true { lines.removeFirst() }
    while lines.last?.trimmingCharacters(in: .whitespaces).isEmpty == true { lines.removeLast() }
    let slice = Array(lines.prefix(maxLines))
    let minIndent = slice
        .filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }
        .map { line -> Int in
            line.prefix { $0 == " " || $0 == "\t" }.count
        }
        .min() ?? 0
    return slice.map { line in
        if line.count >= minIndent { return String(line.dropFirst(minIndent)) }
        return line
    }
}

private func highlightCode(_ raw: String, maxLines: Int) -> AttributedString {
    let lines = dedentLines(raw, maxLines: maxLines)
    var output = AttributedString()
    for (idx, line) in lines.enumerated() {
        if idx > 0 { output.append(AttributedString("\n")) }
        let trimmed = line.trimmingCharacters(in: .whitespaces)
        if trimmed.hasPrefix("//") || trimmed.hasPrefix("#") || trimmed.hasPrefix("--") {
            var comment = AttributedString(line)
            comment.foregroundColor = CardPalette.codeComment
            output.append(comment)
            continue
        }
        let chars = Array(line)
        var i = 0
        while i < chars.count {
            let ch = chars[i]
            if ch == "/" && i + 1 < chars.count && chars[i + 1] == "/" {
                var rest = AttributedString(String(chars[i...]))
                rest.foregroundColor = CardPalette.codeComment
                output.append(rest)
                break
            }
            if ch == "\"" || ch == "'" || ch == "`" {
                let quote = ch
                var j = i + 1
                while j < chars.count {
                    if chars[j] == "\\" && j + 1 < chars.count { j += 2; continue }
                    if chars[j] == quote { j += 1; break }
                    j += 1
                }
                var lit = AttributedString(String(chars[i..<j]))
                lit.foregroundColor = CardPalette.codeLiteral
                output.append(lit)
                i = j
                continue
            }
            if ch.isNumber {
                var j = i + 1
                while j < chars.count && (chars[j].isNumber || chars[j] == "." || chars[j] == "_" || chars[j] == "x") {
                    j += 1
                }
                var num = AttributedString(String(chars[i..<j]))
                num.foregroundColor = CardPalette.codeLiteral
                output.append(num)
                i = j
                continue
            }
            if ch.isLetter || ch == "_" {
                var j = i + 1
                while j < chars.count && (chars[j].isLetter || chars[j].isNumber || chars[j] == "_") {
                    j += 1
                }
                let word = String(chars[i..<j])
                var token = AttributedString(word)
                if codeKeywords.contains(word) {
                    token.foregroundColor = CardPalette.codeKeyword
                } else if j < chars.count && chars[j] == "(" {
                    token.foregroundColor = CardPalette.codeFunction
                } else if word.first?.isUppercase == true {
                    token.foregroundColor = CardPalette.codeType
                } else {
                    token.foregroundColor = CardPalette.codeDefault
                }
                output.append(token)
                i = j
                continue
            }
            var plain = AttributedString(String(ch))
            plain.foregroundColor = CardPalette.codeDefault
            output.append(plain)
            i += 1
        }
    }
    return output
}

private func decodeHTMLEntities(_ text: String) -> String {
    text.replacingOccurrences(of: "&nbsp;", with: " ")
        .replacingOccurrences(of: "&amp;", with: "&")
        .replacingOccurrences(of: "&lt;", with: "<")
        .replacingOccurrences(of: "&gt;", with: ">")
        .replacingOccurrences(of: "&quot;", with: "\"")
        .replacingOccurrences(of: "&#39;", with: "'")
        .replacingOccurrences(of: "&apos;", with: "'")
}

private func parseRichHTML(_ html: String, fallback: String, baseSize: CGFloat = 14) -> AttributedString {
    let bounded = String(html.prefix(4096))
    var result = AttributedString()
    var boldDepth = 0
    var italicDepth = 0
    var underlineDepth = 0
    var headingDepth = 0
    var codeDepth = 0
    var linkDepth = 0

    func appendText(_ raw: String) {
        let decoded = decodeHTMLEntities(raw)
        guard !decoded.isEmpty else { return }
        var piece = AttributedString(decoded)
        let size: CGFloat = headingDepth > 0 ? baseSize + 2 : baseSize
        if codeDepth > 0 {
            piece.font = .system(size: max(12, baseSize - 1), design: .monospaced)
        } else if (boldDepth > 0 || headingDepth > 0) && italicDepth > 0 {
            piece.font = .system(size: size, weight: .semibold).italic()
        } else if boldDepth > 0 || headingDepth > 0 {
            piece.font = .system(size: size, weight: .semibold)
        } else if italicDepth > 0 {
            piece.font = .system(size: size).italic()
        } else {
            piece.font = .system(size: size)
        }
        if underlineDepth > 0 {
            piece.underlineStyle = .single
        }
        if linkDepth > 0 {
            piece.foregroundColor = CardPalette.richLink
            piece.underlineStyle = .single
        }
        result.append(piece)
    }

    var cursor = bounded.startIndex
    while cursor < bounded.endIndex {
        guard let lt = bounded[cursor...].firstIndex(of: "<") else {
            appendText(String(bounded[cursor...]))
            break
        }
        if lt > cursor {
            appendText(String(bounded[cursor..<lt]))
        }
        guard let gt = bounded[lt...].firstIndex(of: ">") else {
            appendText(String(bounded[lt...]))
            break
        }
        let rawTag = bounded[bounded.index(after: lt)..<gt].trimmingCharacters(in: .whitespacesAndNewlines)
        let closing = rawTag.hasPrefix("/")
        let name = (closing ? String(rawTag.dropFirst()) : rawTag)
            .split(whereSeparator: { $0.isWhitespace || $0 == "/" })
            .first.map { String($0).lowercased() } ?? ""

        switch name {
        case "b", "strong":
            boldDepth = max(0, boldDepth + (closing ? -1 : 1))
        case "i", "em":
            italicDepth = max(0, italicDepth + (closing ? -1 : 1))
        case "u":
            underlineDepth = max(0, underlineDepth + (closing ? -1 : 1))
        case "h1", "h2", "h3", "h4":
            headingDepth = max(0, headingDepth + (closing ? -1 : 1))
            if closing && !result.characters.isEmpty { appendText("\n") }
        case "code", "pre":
            codeDepth = max(0, codeDepth + (closing ? -1 : 1))
        case "a":
            linkDepth = max(0, linkDepth + (closing ? -1 : 1))
        case "br":
            appendText("\n")
        case "p", "div":
            if closing && !result.characters.isEmpty { appendText("\n") }
        case "li":
            if !closing {
                if !result.characters.isEmpty { appendText("\n") }
                appendText("• ")
            }
        default:
            break
        }
        cursor = bounded.index(after: gt)
    }

    let plainCheck = String(result.characters).trimmingCharacters(in: .whitespacesAndNewlines)
    if plainCheck.isEmpty {
        return AttributedString(fallback)
    }
    return result
}

// MARK: - Clip Grid

enum ClipGridMode: Hashable {
    case all
    case favorites
    case category(String)
}

struct ClipGrid: View {
    @ObservedObject var model: ShelfModel
    var mode: ClipGridMode
    @Environment(\.dismiss) private var dismiss
    @State private var selection: Clip?
    @State private var search = ""
    @State private var renaming = false
    @State private var syncSettings = false
    @State private var name = ""
    @State private var locking = false
    @State private var deletingLocked = false

    private var category: Category? {
        guard case .category(let id) = mode else { return nil }
        return model.shelf.categories[id]
    }

    private var excludedCategoryIDs: Set<String> {
        Set(model.shelf.categories.values.filter(\.isExcludedFromAll).map(\.id))
    }

    private var navigationTitle: String {
        switch mode {
        case .all: return "All"
        case .favorites: return "Favorites"
        case .category: return category?.name ?? "Collection"
        }
    }

    private var emptyIcon: String {
        if !search.isEmpty { return "magnifyingglass" }
        switch mode {
        case .all: return "square.grid.2x2"
        case .favorites: return "star"
        case .category: return category?.isExcludedFromAll == true ? "mic" : "folder"
        }
    }

    /// A locked collection that is not open shows nothing of what is in it.
    private var closed: Category? {
        guard let category, category.isLocked, model.opened == nil else { return nil }
        return category
    }

    private var clips: [Clip] {
        let excluded = excludedCategoryIDs
        let query = search.trimmingCharacters(in: .whitespacesAndNewlines)
        let items = category?.isLocked == true ? model.openedShelf.items : model.shelf.items
        return items.values.filter { clip in
            let scopeMatch: Bool
            switch mode {
            case .all:
                // A computer's shelf without the All field still searches everything, as before.
                scopeMatch = (!query.isEmpty && clip.inAll == nil) || model.shelf.isInAll(clip, excluded: excluded)
            case .favorites:
                scopeMatch = clip.favorite
            case .category(let id):
                scopeMatch = clip.isInCategory(id)
            }
            guard scopeMatch else { return false }
            if query.isEmpty { return true }
            return [clip.label, clip.text, clip.url, clip.source, clip.name].compactMap { $0 }
                .contains { $0.localizedCaseInsensitiveContains(query) }
        }.sorted { ($0.created, $0.id) > ($1.created, $1.id) }
    }

    var body: some View {
        Group {
            if let closed {
                ClosedCollection(model: model, category: closed)
            } else {
                grid
                    .refreshable { model.syncNow() }
                    .searchable(text: $search, prompt: "Search items")
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(uiColor: .systemGroupedBackground))
        .navigationTitle(navigationTitle)
        .onAppear {
            if closed != nil { model.attempt { try await model.openLocked() } }
            if model.demo == "--screenshot-protected-item" { selection = model.shelf.items["protected-0"] }
        }
        .onChange(of: closed == nil) { search = "" }
        .toolbar {
            if let category {
                ToolbarItem(placement: .topBarTrailing) {
                    options(category)
                }
            } else if mode == .all && model.hasLocalLibrary {
                ToolbarItem(placement: .topBarTrailing) {
                    Menu {
                        Button("Sync & Backup") { syncSettings = true }
                    } label: { Image(systemName: "ellipsis.circle").accessibilityLabel("All Options") }
                }
            }
        }
        .sheet(item: $selection, onDismiss: { model.closeItem() }) { ItemDetail(model: model, clip: $0, place: mode) }
        .sheet(isPresented: $syncSettings) {
            if mode == .all { CategorySyncSheet(model: model, categoryID: LibraryState.allUID) }
            else if let category { CategorySyncSheet(model: model, categoryID: category.id) }
        }
        .confirmationDialog("Lock “\(category?.name ?? "")”?", isPresented: $locking, titleVisibility: .visible,
                            presenting: category) { category in
            Button("Lock") { model.attempt { try await model.lock(category) } }
        } message: { _ in
            Text("Its items are encrypted and leave All and search. Open them with \(model.phoneUnlock.method).")
        }
        .confirmationDialog("Delete “\(category?.name ?? "")”?", isPresented: $deletingLocked, titleVisibility: .visible,
                            presenting: category) { category in
            Button("Delete Collection", role: .destructive) {
                model.attempt {
                    try await model.deleteLocked(category)
                    dismiss()
                }
            }
        } message: { _ in
            Text("Everything in it is deleted on all your devices.")
        }
        .alert("Rename Collection", isPresented: $renaming) {
            TextField("Name", text: $name)
            Button("Save") {
                let clean = name.trimmingCharacters(in: .whitespacesAndNewlines)
                if let category, !clean.isEmpty { model.edit(path(category, "update"), ["name": clean]) }
            }
            Button("Cancel", role: .cancel) {}
        }
    }

    private func options(_ category: Category) -> some View {
        Menu {
            if category.isLocked {
                if model.opened != nil {
                    Button { model.lockNow() } label: { Label("Lock now", systemImage: "lock") }
                }
                Button { model.attempt { try await model.removeLock(category) } } label: {
                    Label("Remove lock", systemImage: "lock.open")
                }
            } else if model.hasLocalLibrary {
                Button { locking = true } label: { Label("Lock…", systemImage: "lock") }
            }
            Button("Rename") { name = category.name; renaming = true }
            Menu("Color") {
                ForEach([
                    ("Navy", "#1A2B45"), ("Wine", "#3E1D24"), ("Pine", "#1B3328"),
                    ("Teal", "#18353B"), ("Slate", "#262F3D"),
                    ("Indigo", "#282442"), ("Rose", "#3D2433"), ("Terracotta", "#40271E"),
                    ("Ochre", "#3A2E1B"), ("Olive", "#2B3321"),
                ], id: \.1) { name, hex in
                    Button { model.edit(path(category, "update"), ["color": hex]) } label: {
                        Label {
                            Text(name)
                        } icon: {
                            Image(uiImage: menuSwatchImage(hex))
                        }
                    }
                }
                Button("Clear Color") { model.edit(path(category, "update"), ["color": NSNull()]) }
            }
            if model.hasLocalLibrary {
                Button("Sync & Backup") { syncSettings = true }
            }
            Button("Delete Collection", role: .destructive) {
                if category.isLocked {
                    deletingLocked = true
                } else {
                    model.scheduleDeleteCategory(category)
                    dismiss()
                }
            }
        } label: { Image(systemName: "ellipsis.circle").accessibilityLabel("Collection Options") }
    }

    private var grid: some View {
        ScrollView {
            if let category, model.opened?.unreadable.contains(category.id) == true {
                Text("Some items can't be opened yet. Their key is still on the way from your other devices.")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding([.horizontal, .top], 16)
            }
            if clips.isEmpty {
                ContentUnavailableView(search.isEmpty ? "No Items" : "No Results", systemImage: emptyIcon)
                    .padding(.top, 70)
            } else {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 155), spacing: 12)], spacing: 12) {
                    ForEach(clips) { clip in
                        Button { selection = clip } label: { ClipTile(model: model, clip: clip) }
                            .buttonStyle(.plain)
                    }
                }
                .padding(16)
            }
        }
    }

    private func path(_ category: Category, _ operation: String) -> String {
        "shelf/categories/\(wireEncode(category.id))/\(operation)"
    }
}

struct CategorySyncSheet: View {
    @ObservedObject var model: ShelfModel
    var categoryID: String
    @Environment(\.dismiss) private var dismiss
    @State private var turningBackupOff = false

    private var isAll: Bool { categoryID == LibraryState.allUID }
    private var category: Category? { model.shelf.categories[categoryID] }
    private var exists: Bool { isAll || category != nil }
    private var title: String { isAll ? "All" : category?.name ?? "" }
    private var shared: Bool { isAll ? model.shelf.isAllShared : category?.isShared ?? true }
    private var backedUp: Bool { isAll ? model.shelf.isAllCloudBackedUp : category?.isCloudBackedUp ?? true }

    var body: some View {
        NavigationStack {
            if exists {
                Form {
                    Section {
                        Toggle("Sync with your devices", isOn: Binding(
                            get: { shared },
                            set: { model.setCategoryShared(categoryID, $0) }
                        ))
                        .disabled(category?.isLocked == true)
                    } footer: {
                        if category?.isLocked == true {
                            Text("A locked collection always syncs with your devices.")
                        } else if !shared {
                            Text("Only on this device. Your other devices keep what they already have.")
                        }
                    }
                    Section {
                        Toggle("Back up to Google Drive", isOn: Binding(
                            get: { backedUp },
                            set: { on in
                                if on || !model.anyDeviceSignedIn { model.setCategoryCloud(categoryID, on) }
                                else { turningBackupOff = true }
                            }
                        ))
                        .disabled(!shared)
                    } footer: {
                        if shared && !backedUp {
                            Text("Syncs only over your Wi-Fi.")
                        }
                    }
                }
                .navigationTitle(title)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Done") { dismiss() }
                    }
                }
                .confirmationDialog("Stop backing up \(title)?", isPresented: $turningBackupOff, titleVisibility: .visible) {
                    Button("Keep what's in Drive") { model.setCategoryCloud(categoryID, false) }
                    Button("Remove it from Drive", role: .destructive) {
                        model.setCategoryCloud(categoryID, false, removeFromDrive: true)
                    }
                    Button("Cancel", role: .cancel) {}
                } message: {
                    Text("New changes stop going to Google Drive. You can keep what's already there or remove it.")
                }
            }
        }
        .onChange(of: exists) { _, still in
            if !still { dismiss() }
        }
        .presentationDetents([.medium])
    }
}

// MARK: - Clip Tile (File, Code, Rich Text Polished to Desktop Figma)

private struct ClipTile: View {
    @ObservedObject var model: ShelfModel
    var clip: Clip
    @State private var thumbnail: UIImage?

    private var isVideoOrImage: Bool {
        clip.kind == "image" || clip.mime?.hasPrefix("image/") == true || clip.mime?.hasPrefix("video/") == true
    }

    private var showsTopLeadingCloudBadge: Bool {
        thumbnail != nil || isVideoOrImage || clip.kind == "file"
    }

    var body: some View {
        Group {
            if clip.isProtected && !clip.isOpened {
                protectedTile
            } else if thumbnail != nil || isVideoOrImage {
                standardTile
            } else if clip.kind == "file" {
                fileTile
            } else if isCodeClip(clip) {
                codeTile
            } else if isRichTextClip(clip) {
                richTextTile
            } else {
                standardTile
            }
        }
        .overlay(alignment: .topLeading) {
            if model.cloudFileIsRemote(clip) && showsTopLeadingCloudBadge {
                Image(systemName: "icloud")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.white.opacity(0.9))
                    .frame(width: 22, height: 22)
                    .background(Color.black.opacity(0.45), in: Circle())
                    .padding(9)
                    .accessibilityLabel("In Google Drive")
            }
        }
        .overlay(alignment: .bottomTrailing) {
            if model.cloudFileIsRemote(clip) && !showsTopLeadingCloudBadge {
                Image(systemName: "icloud")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .padding(10)
                    .accessibilityLabel("In Google Drive")
            }
        }
        .task(id: "\(clip.updated)-\(model.connected)-\(model.hasThumbnail(clip))") {
            if let picture = clip.picture { thumbnail = UIImage(data: picture) }
            guard model.hasThumbnail(clip),
                  let url = try? await model.clipFile(clip, thumbnail: true) else { return }
            thumbnail = UIImage(contentsOfFile: url.path)
        }
    }

    /// A protected item: its title and its kind, and nothing of what is in it.
    private var protectedTile: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Spacer()
                if clip.favorite {
                    Image(systemName: "star.fill")
                        .font(.caption2)
                        .foregroundStyle(.yellow)
                }
            }
            .frame(height: 14)

            HStack {
                Spacer()
                MetallicFileGlyph(symbol: "lock", size: 32)
                Spacer()
            }
            .padding(.vertical, 10)

            Spacer(minLength: 6)

            Text(clip.label)
                .font(.subheadline.weight(.medium))
                .foregroundStyle(.primary)
                .lineLimit(2)

            if let detail = clip.custom_title == nil ? clip.source : clip.title {
                Text(detail)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .padding(.top, 3)
            }
        }
        .padding(14)
        .frame(minHeight: 152, alignment: .topLeading)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            LinearGradient(
                colors: [CardPalette.fileTop, CardPalette.fileMid, CardPalette.fileBottom],
                startPoint: .top,
                endPoint: .bottom
            ),
            in: .rect(cornerRadius: 14)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(CardPalette.border, lineWidth: 0.8)
        )
        .accessibilityElement(children: .combine)
        .accessibilityHint("Protected")
    }

    private var fileTile: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Spacer()
                if clip.favorite {
                    Image(systemName: "star.fill")
                        .font(.caption2)
                        .foregroundStyle(.yellow)
                }
            }
            .frame(height: 14)

            HStack {
                Spacer()
                MetallicFileGlyph(name: clip.name ?? clip.label, mime: clip.mime, size: 32)
                Spacer()
            }
            .padding(.vertical, 10)

            Spacer(minLength: 6)

            Text(clip.custom_title ?? clip.name ?? clip.label)
                .font(.subheadline.weight(.medium))
                .foregroundStyle(.primary)
                .lineLimit(2)
                .truncationMode(.middle)

            let meta = fileFooter(name: clip.name ?? clip.label, mime: clip.mime, size: clip.size)
            if !meta.isEmpty {
                Text(meta)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .padding(.top, 3)
            }
        }
        .padding(14)
        .frame(minHeight: 152, alignment: .topLeading)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            LinearGradient(
                colors: [CardPalette.fileTop, CardPalette.fileMid, CardPalette.fileBottom],
                startPoint: .top,
                endPoint: .bottom
            ),
            in: .rect(cornerRadius: 14)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(CardPalette.border, lineWidth: 0.8)
        )
    }

    private var codeTile: some View {
        let codeText = clip.text ?? clip.label
        let lang = detectCodeLanguage(codeText)
        return VStack(alignment: .leading, spacing: 8) {
            Text(highlightCode(codeText, maxLines: 6))
                .font(.system(size: 11.5, design: .monospaced))
                .lineSpacing(3)
                .lineLimit(6)
                .multilineTextAlignment(.leading)

            Spacer(minLength: 4)

            HStack(spacing: 5) {
                Image(systemName: "chevron.left.forwardslash.chevron.right")
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(CardPalette.codeFunction.opacity(0.85))
                Text(lang)
                    .font(.caption2.weight(.medium))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                Spacer()
                if clip.favorite {
                    Image(systemName: "star.fill")
                        .font(.caption2)
                        .foregroundStyle(.yellow)
                }
            }
        }
        .padding(13)
        .frame(minHeight: 152, alignment: .topLeading)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            LinearGradient(
                colors: [CardPalette.codeTop, CardPalette.codeBottom],
                startPoint: .top,
                endPoint: .bottom
            ),
            in: .rect(cornerRadius: 14)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(CardPalette.border, lineWidth: 0.8)
        )
    }

    private var richTextTile: some View {
        let rendered = parseRichHTML(clip.rich_html ?? "", fallback: clip.text ?? clip.label, baseSize: 13.5)
        return VStack(alignment: .leading, spacing: 8) {
            Text(rendered)
                .lineLimit(5)
                .multilineTextAlignment(.leading)

            Spacer(minLength: 4)

            HStack(spacing: 5) {
                Text("Aa")
                    .font(.system(size: 10, weight: .semibold, design: .serif))
                    .foregroundStyle(.secondary)
                Text("Rich Text")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                Spacer()
                if clip.favorite {
                    Image(systemName: "star.fill")
                        .font(.caption2)
                        .foregroundStyle(.yellow)
                }
            }
        }
        .padding(14)
        .frame(minHeight: 152, alignment: .topLeading)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            LinearGradient(
                colors: [CardPalette.fileTop, CardPalette.fileMid, CardPalette.fileBottom],
                startPoint: .top,
                endPoint: .bottom
            ),
            in: .rect(cornerRadius: 14)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(CardPalette.border, lineWidth: 0.8)
        )
    }

    private var standardTile: some View {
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
                    if clip.favorite { Image(systemName: "star.fill").font(.caption).foregroundStyle(.yellow) }
                }
            }
            Text(clip.label).font(.subheadline.weight(.medium)).lineLimit(3)
            Spacer(minLength: 0)
            if let subtitle = clip.subtitle {
                Text(subtitle).font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
        }
        .padding(14)
        .frame(minHeight: 152, alignment: .topLeading)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(uiColor: .secondarySystemGroupedBackground), in: .rect(cornerRadius: 14))
    }
}

// MARK: - Refined Item Detail ("Open Menu")

struct ItemDetail: View {
    @ObservedObject var model: ShelfModel
    var clip: Clip?
    var received: Received?
    /// The place the item was opened from; Delete removes it from there only (ACCOUNT_AND_ALL.md section 0).
    var place: ClipGridMode? = nil
    @Environment(\.dismiss) private var dismiss
    @Environment(\.openURL) private var openURL
    @State private var loadedURL: URL?
    @State private var thumbnail: UIImage?
    @State private var preview: URL?
    @State private var text: String?
    @State private var loading = false
    /// Waits for the unlock.
    @State private var asking = false
    @State private var error: String?
    @State private var saving = false
    @State private var saved = false
    @State private var expandedReading = false
    @State private var copiedFeedback = false

    @State private var editingTitle = false
    @State private var draftTitle = ""

    private var current: Clip? {
        clip.flatMap { original in
            model.visible(original.id) ?? (model.hasLocalLibrary ? nil : original)
        }
    }
    /// A protected item before its unlock.
    private var isSealed: Bool { current?.isProtected == true && !isOpened }
    /// What is shown came out of a locked place. It goes nowhere by itself: not to Files, not to other clipboards.
    private var isOpened: Bool { current?.isOpened == true }
    private var inLocked: Bool { current.map(model.isInLocked) == true }
    private var bodyText: String? { text ?? current?.text ?? received?.item.text }
    private var link: URL? {
        if let current, current.kind == "link" { return current.link }
        if let received, received.item.kind == "link" { return webURL(bodyText) }
        return nil
    }
    private var file: URL? { loadedURL ?? received.flatMap { model.receivedFile($0) } }
    private var mime: String? { current?.mime ?? received?.item.mime }
    private var fileName: String? { current?.custom_title ?? current?.name ?? received?.filename ?? current?.label }
    /// What the copy in the Files app is known by.
    private var savedID: String? { current.map { $0.blobHash ?? $0.id } ?? received.map { "received:" + $0.id } }
    private var fileSize: Int64 { current?.size ?? received?.item.size ?? 0 }
    private var isImage: Bool { mime?.hasPrefix("image/") == true || current?.kind == "image" }
    private var isVideo: Bool { mime?.hasPrefix("video/") == true }
    private var isMedia: Bool { isImage || isVideo }
    private var isCode: Bool {
        if let current { return isCodeClip(current) }
        return bodyText.map(looksLikeCode) == true
    }
    private var isRichText: Bool { current.map(isRichTextClip) == true }
    private var isColor: Bool { current?.kind == "color" && swatch(current?.color) != nil }
    private var hasUnloadedText: Bool {
        guard let current else { return false }
        return current.has_file && bodyText == nil && ["text", "code", "link", "color"].contains(current.kind)
    }
    private var isFileHero: Bool {
        !hasUnloadedText && !isMedia && !isColor && link == nil
            && (current?.kind == "file" || (bodyText == nil && (file != nil || current?.has_file == true)))
    }
    private var isLongText: Bool {
        guard let bodyText else { return false }
        return bodyText.count > 240 || bodyText.components(separatedBy: .newlines).count > 7
    }
    private var currentCategories: [Category] {
        guard let current else { return [] }
        return model.shelf.ordered.filter { current.isInCategory($0.id) }
    }
    private var currentCategory: Category? {
        currentCategories.first ?? current?.category.flatMap { model.shelf.categories[$0] }
    }
    /// Every place the item is in: "all" first, then its categories.
    private var places: [String] {
        guard let current, model.hasLocalLibrary else { return [] }
        return model.shelf.places(of: current)
    }
    /// The place Delete removes the item from. From Favorites that is its only place; with several places only
    /// Delete Everywhere is offered there.
    private var deletePlace: String? {
        let places = self.places
        switch place {
        case .all: return places.contains(LibraryState.allUID) ? LibraryState.allUID : nil
        case .category(let id): return places.contains(id) ? id : nil
        case .favorites, nil: return places.count == 1 ? places[0] : nil
        }
    }
    private func placeName(_ id: String) -> String {
        id == LibraryState.allUID ? "All" : model.shelf.categories[id]?.name ?? "Collection"
    }
    private var currentCategoriesLabel: String {
        if currentCategories.isEmpty {
            return currentCategory?.name ?? (places.contains(LibraryState.allUID) ? "All" : "Unsorted")
        }
        return currentCategories.map(\.name).joined(separator: ", ")
    }
    private var metadataLine: String {
        var parts: [String] = []
        if let source = current?.source, !source.isEmpty {
            parts.append(source)
        } else if received != nil {
            parts.append(model.usesGroup ? "From Your Devices" : "From Computer")
        }
        let epoch = current?.created ?? received?.item.created ?? 0
        if epoch > 0 {
            let seconds = epoch > 10_000_000_000 ? TimeInterval(epoch) / 1000 : TimeInterval(epoch)
            let formatter = RelativeDateTimeFormatter()
            formatter.unitsStyle = .short
            parts.append(formatter.localizedString(for: Date(timeIntervalSince1970: seconds), relativeTo: Date()))
        }
        if fileSize > 0 && (isFileHero || isMedia) {
            parts.append(ByteCountFormatter.string(fromByteCount: fileSize, countStyle: .file))
        } else if let bodyText, !isColor && link == nil {
            let words = bodyText.split(whereSeparator: \.isWhitespace).count
            if words > 1 { parts.append("\(words) words") }
        }
        if saved {
            parts.append("On this \(UIDevice.current.model)")
        } else if let current, model.cloudFileIsRemote(current) {
            parts.append("In Google Drive")
        }
        return parts.joined(separator: " · ")
    }

    private var loadingText: String {
        if let current, model.cloudFileIsRemote(current) { return "Downloading from Google Drive…" }
        if isFileHero || isMedia { return "Downloading…" }
        return "Loading…"
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    heroPreview

                    if !metadataLine.isEmpty {
                        Text(metadataLine)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }

                    if loading {
                        HStack(spacing: 10) {
                            ProgressView()
                            Text(loadingText)
                                .font(.subheadline)
                                .foregroundStyle(.secondary)
                        }
                        .padding(.top, 4)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 20)
                .padding(.top, 12)
                .padding(.bottom, 24)
            }
            .background(Color(uiColor: .systemGroupedBackground))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                if let current {
                    ToolbarItem(placement: .topBarLeading) {
                        Menu {
                            if model.hasLocalLibrary {
                                let inAll = places.contains(LibraryState.allUID)
                                Button {
                                    if inLocked { run { try await model.takeOut(current, to: LibraryState.allUID) } }
                                    else { model.toggleAll(for: current) }
                                } label: {
                                    Label("All", systemImage: inAll ? "checkmark" : "square.grid.2x2")
                                }
                                .disabled(inAll && places.count <= 1)
                            }
                            ForEach(model.shelf.ordered) { category in
                                let isIn = current.isInCategory(category.id)
                                Button {
                                    if inLocked && !category.isLocked { run { try await model.takeOut(current, to: category.id) } }
                                    else if category.isLocked && !model.hasLockKey { error = LockedError.noKey.message }
                                    else { model.toggleCategory(category.id, for: current) }
                                } label: {
                                    Label(
                                        category.name,
                                        systemImage: isIn ? "checkmark" : category.isLocked ? "lock.fill"
                                            : (category.isExcludedFromAll ? "mic.fill" : "folder.fill")
                                    )
                                }
                                .disabled(isIn && (model.hasLocalLibrary ? places.count <= 1 : current.effectiveCategories.count <= 1))
                            }
                        } label: {
                            HStack(spacing: 6) {
                                Circle()
                                    .fill(currentCategory != nil
                                          ? (collectionDisplayColor(currentCategory?.color) ?? BrandColor.blue)
                                          : Color.secondary)
                                    .frame(width: 8, height: 8)
                                Text(currentCategoriesLabel)
                                    .font(.subheadline.weight(.medium))
                                    .lineLimit(1)
                                Image(systemName: "chevron.down")
                                    .font(.system(size: 10, weight: .semibold))
                                    .foregroundStyle(.secondary)
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 5)
                            .background(Color(uiColor: .secondarySystemGroupedBackground), in: Capsule())
                        }
                    }
                    ToolbarItemGroup(placement: .topBarTrailing) {
                        Button {
                            model.edit(path(current, "update"), ["favorite": !current.favorite])
                        } label: {
                            Image(systemName: current.favorite ? "star.fill" : "star")
                                .foregroundStyle(current.favorite ? BrandColor.amber : Color.primary)
                                .accessibilityLabel(current.favorite ? "Unstar" : "Star")
                        }
                        Menu {
                            if isLongText || hasUnloadedText || (current.has_file && bodyText != nil && text == nil) {
                                Button(expandedReading ? "Collapse Reader" : "Read Full", systemImage: "doc.plaintext") {
                                    toggleReadMode()
                                }
                            }
                            if model.hasLocalLibrary {
                                Button("Edit Title", systemImage: "pencil") {
                                    draftTitle = current.custom_title ?? ""
                                    editingTitle = true
                                }
                                if current.isProtected && !inLocked {
                                    Button("Unprotect", systemImage: "lock.open") { run { try await model.unprotect(current) } }
                                } else if !inLocked {
                                    Button("Protect", systemImage: "lock") { run { try await model.protect(current) } }
                                }
                            }
                            if current.favorite {
                                // A starred item is protected from deleting, as on the other devices.
                                Button("Unstar to Delete", systemImage: "trash") {}.disabled(true)
                            } else {
                                if !model.hasLocalLibrary || deletePlace != nil {
                                    Button("Delete", systemImage: "trash", role: .destructive) {
                                        delete(current, from: deletePlace)
                                    }
                                }
                                if model.hasLocalLibrary && (places.count > 1 || deletePlace == nil) {
                                    Button("Delete Everywhere", systemImage: "trash.slash", role: .destructive) {
                                        delete(current, from: nil)
                                    }
                                }
                            }
                        } label: {
                            Image(systemName: "ellipsis.circle")
                                .accessibilityLabel("More Options")
                        }
                    }
                } else {
                    ToolbarItem(placement: .principal) {
                        Text(model.usesGroup ? "From Your Devices" : "From Computer").font(.headline)
                    }
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Done") { dismiss() }
                    }
                }
            }
            .safeAreaInset(edge: .bottom) {
                actionDock
            }
            .onAppear {
                if loadedURL == nil, let current, let cached = model.cachedClipFile(current) {
                    loadedURL = cached
                }
                saved = !isSealed && !isOpened && savedID.flatMap { SavedFiles().find($0) } != nil
            }
            .onChange(of: isSealed ? 2 : isOpened ? 1 : 0) {
                // Locked, unlocked or changed over: nothing of the form before stays.
                text = nil
                loadedURL = nil
                preview = nil
                thumbnail = current?.picture.flatMap(UIImage.init)
                expandedReading = false
                saved = false
            }
            .task(id: current.map { "\($0.updated)-\(model.hasThumbnail($0))" }) {
                if let picture = current?.picture { thumbnail = UIImage(data: picture) }
                guard let current, model.hasThumbnail(current), isMedia,
                      let url = try? await model.clipFile(current, thumbnail: true) else { return }
                thumbnail = UIImage(contentsOfFile: url.path)
            }
            .onChange(of: current?.id) { _, id in
                if clip != nil, id == nil { dismiss() }
            }
            .alert("Edit Title", isPresented: $editingTitle) {
                TextField("Title", text: $draftTitle)
                Button("Save") {
                    guard let current else { return }
                    let title = draftTitle
                    run { try model.rename(current, to: title) }
                }
                Button("Cancel", role: .cancel) {}
            }
            .quickLookPreview($preview)
            .alert("Slipstream", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
                Button("OK") { error = nil }
            } message: { Text(error ?? "") }
        }
        .presentationDragIndicator(.visible)
    }

    // MARK: - Hero Previews

    @ViewBuilder
    private var heroPreview: some View {
        if isSealed, let current {
            VStack(spacing: 16) {
                MetallicFileGlyph(symbol: "lock", size: 46)
                    .padding(.top, 12)
                VStack(spacing: 5) {
                    Text(current.label)
                        .font(.headline)
                        .multilineTextAlignment(.center)
                        .lineLimit(3)
                    Text(current.custom_title == nil ? "Protected" : current.title ?? "Protected")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                }
                .padding(.bottom, 8)
            }
            .padding(20)
            .frame(maxWidth: .infinity)
            .background(
                LinearGradient(
                    colors: [CardPalette.fileTop, CardPalette.fileMid, CardPalette.fileBottom],
                    startPoint: .top,
                    endPoint: .bottom
                ),
                in: .rect(cornerRadius: 18)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .strokeBorder(CardPalette.border, lineWidth: 1)
            )
        } else if isColor, let color = swatch(current?.color), let hexCode = current?.color {
            VStack(alignment: .leading, spacing: 14) {
                RoundedRectangle(cornerRadius: 16, style: .continuous)
                    .fill(color)
                    .frame(height: 140)
                    .overlay(
                        RoundedRectangle(cornerRadius: 16, style: .continuous)
                            .strokeBorder(Color.white.opacity(0.14), lineWidth: 1)
                    )
                VStack(alignment: .leading, spacing: 4) {
                    Text(hexCode.uppercased())
                        .font(.title3.weight(.semibold).monospaced())
                        .selectable(!isOpened)
                    if let rgb = hexRGBReadout(hexCode) {
                        Text(rgb)
                            .font(.subheadline.monospaced())
                            .foregroundStyle(.secondary)
                            .selectable(!isOpened)
                    }
                }
            }
            .padding(16)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(uiColor: .secondarySystemGroupedBackground), in: .rect(cornerRadius: 18))
        } else if isMedia {
            VStack(alignment: .leading, spacing: 12) {
                if let file, isImage, let uiImage = UIImage(contentsOfFile: file.path) {
                    Image(uiImage: uiImage)
                        .resizable()
                        .scaledToFit()
                        .frame(maxWidth: .infinity, maxHeight: 320)
                        .clipShape(.rect(cornerRadius: 14))
                } else if let thumbnail {
                    ZStack {
                        Image(uiImage: thumbnail)
                            .resizable()
                            .scaledToFit()
                            .frame(maxWidth: .infinity, maxHeight: 300)
                            .clipShape(.rect(cornerRadius: 14))
                        if isVideo {
                            Image(systemName: "play.circle.fill")
                                .font(.system(size: 48))
                                .foregroundStyle(.white.opacity(0.92))
                                .shadow(radius: 8)
                        }
                    }
                } else {
                    HStack {
                        Spacer()
                        Image(systemName: clipIcon(current?.kind ?? "file", mime))
                            .font(.system(size: 42, weight: .light))
                            .foregroundStyle(.secondary)
                        Spacer()
                    }
                    .frame(height: 150)
                    .background(Color.white.opacity(0.04), in: .rect(cornerRadius: 14))
                }
                if let fileName {
                    Text(fileName)
                        .font(.headline)
                        .lineLimit(2)
                        .truncationMode(.middle)
                }
            }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(uiColor: .secondarySystemGroupedBackground), in: .rect(cornerRadius: 18))
        } else if isFileHero {
            VStack(spacing: 16) {
                MetallicFileGlyph(name: fileName, mime: mime, size: 46)
                    .padding(.top, 12)
                VStack(spacing: 5) {
                    Text(fileName ?? "File")
                        .font(.headline)
                        .multilineTextAlignment(.center)
                        .lineLimit(3)
                        .truncationMode(.middle)
                    let meta = fileFooter(name: fileName, mime: mime, size: fileSize)
                    if !meta.isEmpty {
                        Text(meta)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }
                }
                .padding(.bottom, 8)
            }
            .padding(20)
            .frame(maxWidth: .infinity)
            .background(
                LinearGradient(
                    colors: [CardPalette.fileTop, CardPalette.fileMid, CardPalette.fileBottom],
                    startPoint: .top,
                    endPoint: .bottom
                ),
                in: .rect(cornerRadius: 18)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .strokeBorder(CardPalette.border, lineWidth: 1)
            )
        } else if let link {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    Image(systemName: "globe")
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(CardPalette.richLink)
                    Text(link.host ?? "Link")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(CardPalette.richLink)
                        .lineLimit(1)
                }
                if let title = current?.custom_title ?? current?.title, !title.isEmpty, title != link.absoluteString {
                    Text(title)
                        .font(.headline)
                        .lineLimit(3)
                }
                Text(link.absoluteString)
                    .font(.footnote.monospaced())
                    .foregroundStyle(.secondary)
                    .selectable(!isOpened)
                    .lineLimit(expandedReading ? nil : 4)
            }
            .padding(18)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(uiColor: .secondarySystemGroupedBackground), in: .rect(cornerRadius: 18))
        } else if isCode, let bodyText {
            let lang = detectCodeLanguage(bodyText)
            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    HStack(spacing: 6) {
                        Image(systemName: "chevron.left.forwardslash.chevron.right")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(CardPalette.codeFunction)
                        Text(lang)
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    if isLongText || (current?.has_file == true && text == nil) {
                        Button(expandedReading ? "Collapse" : "Read") {
                            toggleReadMode()
                        }
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(CardPalette.codeFunction)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 6)
                        .contentShape(Rectangle())
                    }
                }
                ScrollView(.horizontal, showsIndicators: false) {
                    Text(highlightCode(bodyText, maxLines: expandedReading ? 400 : 16))
                        .font(.system(size: 13, design: .monospaced))
                        .lineSpacing(4)
                        .selectable(!isOpened)
                }
            }
            .padding(16)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                LinearGradient(
                    colors: [CardPalette.codeTop, CardPalette.codeBottom],
                    startPoint: .top,
                    endPoint: .bottom
                ),
                in: .rect(cornerRadius: 18)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .strokeBorder(CardPalette.border, lineWidth: 1)
            )
        } else if let bodyText {
            VStack(alignment: .leading, spacing: 12) {
                if let custom = current?.custom_title, !custom.isEmpty {
                    Text(custom)
                        .font(.headline)
                }
                if isRichText, let html = current?.rich_html, !html.isEmpty {
                    Text(parseRichHTML(html, fallback: bodyText, baseSize: 16))
                        .lineSpacing(4)
                        .lineLimit(expandedReading ? nil : 12)
                        .selectable(!isOpened)
                } else {
                    Text(bodyText)
                        .font(.body)
                        .lineSpacing(4)
                        .lineLimit(expandedReading ? nil : 12)
                        .selectable(!isOpened)
                }
                if isLongText || (current?.has_file == true && text == nil) {
                    Button {
                        toggleReadMode()
                    } label: {
                        Label(expandedReading ? "Show Less" : "Read Full", systemImage: expandedReading ? "chevron.up" : "doc.plaintext")
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(CardPalette.richLink)
                    }
                    .padding(.top, 2)
                }
            }
            .padding(18)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                LinearGradient(
                    colors: [CardPalette.fileTop, CardPalette.fileMid, CardPalette.fileBottom],
                    startPoint: .top,
                    endPoint: .bottom
                ),
                in: .rect(cornerRadius: 18)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .strokeBorder(CardPalette.border, lineWidth: 1)
            )
        }
    }

    // MARK: - Context-Smart Thumb-Zone Action Dock

    private var actionDock: some View {
        VStack(spacing: 10) {
            primaryActionButton
            secondaryActionRow
        }
        .padding(.horizontal, 20)
        .padding(.top, 12)
        .padding(.bottom, 14)
        .background(.ultraThinMaterial)
        .overlay(alignment: .top) {
            Divider().opacity(0.4)
        }
        .disabled(loading || asking)
    }

    @ViewBuilder
    private var primaryActionButton: some View {
        if isSealed, let current {
            Button { run { try await model.show(current) } } label: {
                Label("Unlock", systemImage: "lock.open")
                    .font(.headline)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 6)
            }
            .buttonStyle(.borderedProminent)
            .tint(.white)
            .foregroundStyle(.black)
        } else if let link {
            Button { openURL(link) } label: {
                Label("Open Link", systemImage: "arrow.up.right")
                    .font(.headline)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 6)
            }
            .buttonStyle(.borderedProminent)
            .tint(.white)
            .foregroundStyle(.black)
        } else if hasUnloadedText {
            Button { toggleReadMode() } label: {
                Label("Read Full", systemImage: "doc.plaintext")
                    .font(.headline)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 6)
            }
            .buttonStyle(.borderedProminent)
            .tint(.white)
            .foregroundStyle(.black)
        } else if isFileHero || isMedia {
            if file != nil || current?.has_file == true {
                Button {
                    keep { url, _ in preview = url }
                } label: {
                    Label("Open", systemImage: "eye")
                        .font(.headline)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 6)
                }
                .buttonStyle(.borderedProminent)
                .tint(.white)
                .foregroundStyle(.black)
            }
        } else if bodyText != nil || isColor {
            Button {
                copyPrimaryText()
            } label: {
                let title: String = {
                    if copiedFeedback { return "Copied" }
                    if isColor { return "Copy Hex" }
                    if isCode { return "Copy Code" }
                    return "Copy"
                }()
                Label(title, systemImage: copiedFeedback ? "checkmark" : "doc.on.doc")
                    .font(.headline)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 6)
            }
            .buttonStyle(.borderedProminent)
            .tint(.white)
            .foregroundStyle(.black)
        }
    }

    @ViewBuilder
    private var secondaryActionRow: some View {
        HStack(spacing: 10) {
            if isSealed, let current {
                if current.secret != SecretKind.file {
                    Button {
                        run {
                            if try await model.copyProtected(current) { triggerCopied() }
                        }
                    } label: {
                        Label(copiedFeedback ? "Copied" : "Copy", systemImage: copiedFeedback ? "checkmark" : "doc.on.doc")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                }
            } else if let link {
                Button {
                    copyText(link.absoluteString, secret: isOpened)
                    triggerCopied()
                } label: {
                    Label(copiedFeedback ? "Copied" : "Copy URL", systemImage: copiedFeedback ? "checkmark" : "doc.on.doc")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)

                ShareLink(item: link) {
                    Label("Share", systemImage: "square.and.arrow.up")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
            } else if isFileHero || isMedia {
                if !saved, !isOpened, file != nil || current?.has_file == true {
                    Button {
                        keep { _, failure in if let failure { throw failure } }
                    } label: {
                        Label("Save to \(UIDevice.current.model)", systemImage: "arrow.down.circle")
                            .lineLimit(1)
                            .minimumScaleFactor(0.75)
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                }
                if let file {
                    ShareLink(item: file) {
                        Label("Share", systemImage: "square.and.arrow.up")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)

                    if isMedia {
                        Button { savePhotos(file) } label: {
                            Label("Photos", systemImage: "square.and.arrow.down")
                                .frame(maxWidth: .infinity)
                        }
                        .buttonStyle(.bordered)
                        .disabled(saving)
                    }
                }
            } else if let bodyText {
                if isLongText || (current?.has_file == true && text == nil) {
                    Button {
                        toggleReadMode()
                    } label: {
                        Label(expandedReading ? "Collapse" : "Read", systemImage: "doc.plaintext")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                }
                ShareLink(item: bodyText) {
                    Label("Share", systemImage: "square.and.arrow.up")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
            }
        }
        .font(.subheadline.weight(.medium))
    }

    // MARK: - Actions

    private func toggleReadMode() {
        if let current, current.has_file, text == nil {
            load { url in
                text = try String(contentsOf: url, encoding: .utf8)
                expandedReading = true
            }
        } else {
            withAnimation(.easeInOut(duration: 0.2)) {
                expandedReading.toggle()
            }
        }
    }

    private func copyPrimaryText() {
        if isColor, let hex = current?.color {
            copyText(hex, secret: isOpened)
            triggerCopied()
            return
        }
        if let current, current.has_file, text == nil {
            load { url in
                let full = try String(contentsOf: url, encoding: .utf8)
                text = full
                copyText(full, secret: isOpened)
                triggerCopied()
            }
        } else if let bodyText {
            copyText(bodyText, secret: isOpened)
            triggerCopied()
        }
    }

    private func triggerCopied() {
        copiedFeedback = true
        Task {
            try? await Task.sleep(for: .seconds(1.5))
            copiedFeedback = false
        }
    }

    private func path(_ clip: Clip, _ operation: String) -> String {
        "shelf/items/\(wireEncode(clip.id))/\(operation)"
    }

    private func run(_ work: @escaping @MainActor () async throws -> Void) {
        guard !asking else { return }
        asking = true
        Task {
            defer { asking = false }
            do { try await work() }
            catch is CancellationError {}
            catch { self.error = error.localizedDescription }
        }
    }

    private func delete(_ clip: Clip, from place: String?) {
        run {
            try await model.deleteAsking(clip, from: place)
            dismiss()
        }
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
            } catch is CancellationError {
            } catch { self.error = error.localizedDescription }
        }
    }

    /// Loads the file if needed and keeps a copy in the Files app. Opening still works when that copy fails.
    private func keep(_ completion: @escaping (URL, Error?) throws -> Void) {
        let save = { (url: URL) throws in
            var failure: Error?
            if let savedID, !isOpened {
                do {
                    try SavedFiles().save(url, id: savedID, name: url.lastPathComponent)
                    saved = true
                } catch { failure = error }
            }
            try completion(url, failure)
        }
        guard let file else { return load(save) }
        do { try save(file) } catch { self.error = error.localizedDescription }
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
