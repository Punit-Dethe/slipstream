import Photos
import QuickLook
import SwiftUI
import UIKit

private func menuSwatchImage(_ hex: String) -> UIImage {
    let color = collectionSwatchUIColor(hex) ?? UIColor.systemGray
    let size = CGSize(width: 14, height: 14)
    return UIGraphicsImageRenderer(size: size).image { ctx in
        color.setFill()
        ctx.cgContext.fillEllipse(in: CGRect(origin: .zero, size: size))
    }.withRenderingMode(.alwaysOriginal)
}

private func swatchRGBA(_ value: String?) -> (r: Double, g: Double, b: Double, a: Double)? {
    guard let raw = value?.trimmingCharacters(in: .whitespacesAndNewlines), raw.hasPrefix("#") else { return nil }
    let hex = String(raw.dropFirst())
    guard hex.allSatisfy({ $0.isHexDigit }) else { return nil }
    switch hex.count {
    case 3:
        guard let v = UInt32(hex, radix: 16) else { return nil }
        let r = Double(((v >> 8) & 0xF) * 17) / 255
        let g = Double(((v >> 4) & 0xF) * 17) / 255
        let b = Double((v & 0xF) * 17) / 255
        return (r, g, b, 1)
    case 6:
        guard let v = UInt32(hex, radix: 16) else { return nil }
        return (Double((v >> 16) & 255) / 255, Double((v >> 8) & 255) / 255, Double(v & 255) / 255, 1)
    case 8:
        guard let v = UInt32(hex, radix: 16) else { return nil }
        return (Double((v >> 24) & 255) / 255, Double((v >> 16) & 255) / 255,
                Double((v >> 8) & 255) / 255, Double(v & 255) / 255)
    default:
        return nil
    }
}

func swatch(_ value: String?) -> Color? {
    guard let c = swatchRGBA(value) else { return nil }
    return Color(red: c.r, green: c.g, blue: c.b, opacity: c.a)
}

/// Matches desktop `use_dark_text_on_card` (`crates/cloudwind-shelf-ui/src/format.rs`):
/// at relative luminance 0.19, `#111113` and white have nearly equal WCAG contrast.
func useDarkTextOnCardColor(_ value: String?, isDarkBackground: Bool) -> Bool {
    guard let c = swatchRGBA(value) else { return false }
    let bg: (Double, Double, Double) = isDarkBackground ? (0x1C / 255, 0x1C / 255, 0x1E / 255) : (1, 1, 1)
    func linearize(_ fg: Double, _ bgC: Double) -> Double {
        let v = fg * c.a + bgC * (1 - c.a)
        return v <= 0.03928 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4)
    }
    let lum = 0.2126 * linearize(c.r, bg.0) + 0.7152 * linearize(c.g, bg.1) + 0.0722 * linearize(c.b, bg.2)
    return lum > 0.19
}

func hexRGBReadout(_ value: String?) -> String? {
    guard let c = swatchRGBA(value) else { return nil }
    let r = Int((c.r * 255).rounded())
    let g = Int((c.g * 255).rounded())
    let b = Int((c.b * 255).rounded())
    if c.a >= 0.999 {
        return "rgb(\(r), \(g), \(b))"
    }
    return String(format: "rgba(%d, %d, %d, %.2f)", r, g, b, c.a)
}

func isLinkFavicon(imageKind: String?, image: UIImage) -> Bool {
    if imageKind?.lowercased() == "favicon" { return true }
    if imageKind?.lowercased() == "preview" { return false }
    let w = image.size.width * image.scale
    let h = image.size.height * image.scale
    guard w > 0, h > 0 else { return false }
    let maxDim = max(w, h)
    let minDim = min(w, h)
    return maxDim <= 128 && minDim * 4 >= maxDim * 3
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

func isCodeClip(_ clip: Clip) -> Bool {
    if clip.kind == "code" { return true }
    guard clip.kind == "text", clip.has_rich != true, (clip.rich_html ?? "").isEmpty,
          let text = clip.text, !text.isEmpty else { return false }
    return looksLikeCode(text)
}

func isRichTextClip(_ clip: Clip) -> Bool {
    guard clip.kind == "text" else { return false }
    return clip.has_rich == true || !(clip.rich_html ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
}

// MARK: - Desktop-Matched Card Styling (Figma Dark & Light Tokens)

private func rgb(_ hex: UInt32, _ alpha: Double = 1) -> Color {
    Color(red: Double((hex >> 16) & 255) / 255, green: Double((hex >> 8) & 255) / 255,
          blue: Double(hex & 255) / 255, opacity: alpha)
}

private enum CardPalette {
    static let metallicStopsDark = [rgb(0xD8DDE4), rgb(0xA0A8B4), rgb(0xC7CED8), rgb(0x9099A7)]
    static let metallicStopsLight = [rgb(0x6B7688), rgb(0x444E5E), rgb(0x667183), rgb(0x37404F)]
    static let globeStopsDark = [rgb(0xDCE1E8), rgb(0xBBC2CC), rgb(0x9AA3B0), rgb(0xC5CCD5), rgb(0x939BA8)]
    static let bronzeStrokeDark = [rgb(0xE9D1B8), rgb(0xC19A75), rgb(0xDDBF9E), rgb(0xA57F5D)]
    static let bronzeStrokeLight = [rgb(0x8E6948), rgb(0x63452A), rgb(0x825E3E), rgb(0x4F351E)]
    static let bronzeFillDark = [rgb(0xDAB08B, 0.13), rgb(0xB28862, 0.05), rgb(0x825D3E, 0.11)]
    static let bronzeFillLight = [rgb(0x7A5838, 0.11), rgb(0x63452A, 0.04), rgb(0x4F351E, 0.09)]
    static let emeraldStrokeDark = [rgb(0x74DAA9), rgb(0x2B8F63), rgb(0x4ABF8A), rgb(0x1B6344)]
    static let emeraldStrokeLight = [rgb(0x247D57), rgb(0x115236), rgb(0x1D6D4B), rgb(0x0B3824)]

    static let codeDefault = rgb(0xD0D5DE)
    static let codeKeyword = rgb(0xC5A4ED)
    static let codeFunction = rgb(0x92BDF5)
    static let codeType = rgb(0xE1C293)
    static let codeLiteral = rgb(0xE3A78B)
    static let codeComment = rgb(0x7D8594)
    static let richLink = rgb(0x6CB4FF)

    static let codeDefaultLight = rgb(0x24292F)
    static let codeKeywordLight = rgb(0x8250DF)
    static let codeFunctionLight = rgb(0x0550AE)
    static let codeTypeLight = rgb(0x953800)
    static let codeLiteralLight = rgb(0xB35920)
    static let codeCommentLight = rgb(0x69727C)
    static let richLinkLight = rgb(0x0969DA)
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

struct MetallicFileGlyph: View {
    var name: String? = nil
    var mime: String? = nil
    var symbol: String? = nil
    var size: CGFloat = 38
    @Environment(\.colorScheme) private var colorScheme

    private var isDark: Bool { colorScheme == .dark }

    var body: some View {
        if symbol == "lock" || symbol == "lock.open" || symbol == "globe" {
            Canvas { ctx, canvasSize in
                let s = min(canvasSize.width, canvasSize.height) / 36
                if symbol == "globe" {
                    let stroke = GraphicsContext.Shading.linearGradient(
                        Gradient(colors: isDark ? CardPalette.globeStopsDark : CardPalette.metallicStopsLight),
                        startPoint: .zero, endPoint: CGPoint(x: canvasSize.width, y: canvasSize.height)
                    )
                    var p = Path()
                    p.addEllipse(in: CGRect(x: 3.75 * s, y: 3.75 * s, width: 28.5 * s, height: 28.5 * s))
                    p.move(to: CGPoint(x: 18 * s, y: 3.75 * s)); p.addLine(to: CGPoint(x: 18 * s, y: 32.25 * s))
                    p.move(to: CGPoint(x: 3.75 * s, y: 18 * s)); p.addLine(to: CGPoint(x: 32.25 * s, y: 18 * s))
                    p.move(to: CGPoint(x: 18 * s, y: 3.75 * s))
                    p.addCurve(to: CGPoint(x: 18 * s, y: 32.25 * s),
                               control1: CGPoint(x: 9.9 * s, y: 8.7 * s), control2: CGPoint(x: 9.9 * s, y: 27.3 * s))
                    p.move(to: CGPoint(x: 18 * s, y: 3.75 * s))
                    p.addCurve(to: CGPoint(x: 18 * s, y: 32.25 * s),
                               control1: CGPoint(x: 26.1 * s, y: 8.7 * s), control2: CGPoint(x: 26.1 * s, y: 27.3 * s))
                    p.move(to: CGPoint(x: 6.3 * s, y: 10.2 * s))
                    p.addQuadCurve(to: CGPoint(x: 29.7 * s, y: 10.2 * s), control: CGPoint(x: 18 * s, y: 15 * s))
                    p.move(to: CGPoint(x: 6.3 * s, y: 25.8 * s))
                    p.addQuadCurve(to: CGPoint(x: 29.7 * s, y: 25.8 * s), control: CGPoint(x: 18 * s, y: 21 * s))
                    ctx.stroke(p, with: stroke, style: StrokeStyle(lineWidth: 1.65 * s, lineCap: .round, lineJoin: .round))
                    return
                }
                let unlocked = symbol == "lock.open"
                let style = StrokeStyle(lineWidth: 2.05 * s, lineCap: .round, lineJoin: .round)
                let stroke = GraphicsContext.Shading.linearGradient(
                    Gradient(colors: unlocked
                             ? (isDark ? CardPalette.emeraldStrokeDark : CardPalette.emeraldStrokeLight)
                             : (isDark ? CardPalette.bronzeStrokeDark : CardPalette.bronzeStrokeLight)),
                    startPoint: .zero, endPoint: CGPoint(x: unlocked || !isDark ? canvasSize.width : 0, y: canvasSize.height)
                )
                let bodyPath = Path(roundedRect: CGRect(x: 6 * s, y: 16 * s, width: 24 * s, height: 16.5 * s), cornerRadius: 3 * s)
                if !unlocked {
                    ctx.fill(bodyPath, with: .linearGradient(
                        Gradient(colors: isDark ? CardPalette.bronzeFillDark : CardPalette.bronzeFillLight),
                        startPoint: .zero, endPoint: CGPoint(x: canvasSize.width, y: canvasSize.height)
                    ))
                }
                ctx.stroke(bodyPath, with: stroke, style: style)
                var shackle = Path()
                shackle.move(to: CGPoint(x: 11.5 * s, y: 16 * s))
                if unlocked {
                    shackle.addLine(to: CGPoint(x: 11.5 * s, y: 9.5 * s))
                    shackle.addArc(center: CGPoint(x: 18 * s, y: 9.5 * s), radius: 6.5 * s,
                                   startAngle: .degrees(180), endAngle: .degrees(348), clockwise: false)
                } else {
                    shackle.addLine(to: CGPoint(x: 11.5 * s, y: 10 * s))
                    shackle.addArc(center: CGPoint(x: 18 * s, y: 10 * s), radius: 6.5 * s,
                                   startAngle: .degrees(180), endAngle: .degrees(0), clockwise: false)
                    shackle.addLine(to: CGPoint(x: 24.5 * s, y: 16 * s))
                }
                ctx.stroke(shackle, with: stroke, style: style)
            }
            .frame(width: size, height: size)
        } else {
            Image(systemName: symbol ?? FileFamily.classify(name: name, mime: mime).symbol)
                .font(.system(size: size * 0.80, weight: .light))
                .foregroundStyle(
                    LinearGradient(
                        colors: isDark ? CardPalette.metallicStopsDark : CardPalette.metallicStopsLight,
                        startPoint: .topLeading, endPoint: .bottomTrailing
                    )
                )
                .frame(width: size, height: size)
        }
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

func fileFooter(name: String?, mime: String?, size: Int64) -> String {
    let ext = fileExtensionBadge(name: name, mime: mime)
    let bytes = size > 0 ? ByteCountFormatter.string(fromByteCount: size, countStyle: .file) : nil
    return [ext, bytes].compactMap { $0 }.joined(separator: " · ")
}

func detectCodeLanguage(_ raw: String) -> String {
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

func highlightCode(_ raw: String, maxLines: Int, isDark: Bool) -> AttributedString {
    let cDefault = isDark ? CardPalette.codeDefault : CardPalette.codeDefaultLight
    let cKeyword = isDark ? CardPalette.codeKeyword : CardPalette.codeKeywordLight
    let cFunction = isDark ? CardPalette.codeFunction : CardPalette.codeFunctionLight
    let cType = isDark ? CardPalette.codeType : CardPalette.codeTypeLight
    let cLiteral = isDark ? CardPalette.codeLiteral : CardPalette.codeLiteralLight
    let cComment = isDark ? CardPalette.codeComment : CardPalette.codeCommentLight

    let lines = dedentLines(raw, maxLines: maxLines)
    var output = AttributedString()
    for (idx, line) in lines.enumerated() {
        if idx > 0 { output.append(AttributedString("\n")) }
        let trimmed = line.trimmingCharacters(in: .whitespaces)
        if trimmed.hasPrefix("//") || trimmed.hasPrefix("#") || trimmed.hasPrefix("--") {
            var comment = AttributedString(line)
            comment.foregroundColor = cComment
            output.append(comment)
            continue
        }
        let chars = Array(line)
        var i = 0
        while i < chars.count {
            let ch = chars[i]
            if ch == "/" && i + 1 < chars.count && chars[i + 1] == "/" {
                var rest = AttributedString(String(chars[i...]))
                rest.foregroundColor = cComment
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
                lit.foregroundColor = cLiteral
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
                num.foregroundColor = cLiteral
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
                    token.foregroundColor = cKeyword
                } else if j < chars.count && chars[j] == "(" {
                    token.foregroundColor = cFunction
                } else if word.first?.isUppercase == true {
                    token.foregroundColor = cType
                } else {
                    token.foregroundColor = cDefault
                }
                output.append(token)
                i = j
                continue
            }
            var plain = AttributedString(String(ch))
            plain.foregroundColor = cDefault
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

func parseRichHTML(_ html: String, fallback: String, baseSize: CGFloat = 14, isDark: Bool) -> AttributedString {
    let bounded = String(html.prefix(4096))
    let linkColor = isDark ? CardPalette.richLink : CardPalette.richLinkLight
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
            piece.foregroundColor = linkColor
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
    @Environment(\.dynamicTypeSize) private var typeSize
    @ScaledMetric(relativeTo: .subheadline) private var cardScale: CGFloat = 1
    @State private var selection: Clip?
    @State private var search = ""
    @State private var renaming = false
    @State private var syncSettings = false
    @State private var name = ""
    @State private var locking = false
    @State private var deletingLocked = false
    @State private var clearing = false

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
        .background(Theme.page.ignoresSafeArea())
        .titleBesideBack(navigationTitle)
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
        .confirmationDialog("Clear “\(category?.name ?? "")”?", isPresented: $clearing, titleVisibility: .visible,
                            presenting: category) { category in
            if category.isLocked {
                Button("Delete", role: .destructive) { model.scheduleClear(category, everywhere: true) }
            } else {
                Button("Only Here") { model.scheduleClear(category, everywhere: false) }
                Button("Everywhere", role: .destructive) { model.scheduleClear(category, everywhere: true) }
            }
        } message: { category in
            Text(category.isLocked ? "Everything in it is deleted. Starred items stay."
                : "Everything in it is deleted. “Only Here” keeps what is also somewhere else. Starred and protected items stay.")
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
            // Only what this phone can see is cleared, so a locked collection has to be open.
            if model.hasLocalLibrary, !category.isLocked || model.opened != nil {
                Button("Clear…") { clearing = true }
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
                    .padding(.horizontal, Theme.pageMargin)
                    .padding(.top, 12)
            }
            if clips.isEmpty {
                ContentUnavailableView(search.isEmpty ? "No Items" : "No Results", systemImage: emptyIcon)
                    .padding(.top, 70)
            } else {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: typeSize.isAccessibilitySize ? 280 : 155), spacing: 12)], spacing: 12) {
                    ForEach(clips) { clip in
                        Button { selection = clip } label: { ClipCard(clip, in: model) }
                            .buttonStyle(CardButtonStyle())
                            .frame(height: 168 * min(cardScale, 1.5))
                    }
                }
                .padding(.horizontal, Theme.pageMargin)
                .padding(.vertical, 12)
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
                    Group {
                        Toggle("Sync with your devices", isOn: Binding(
                            get: { shared },
                            set: { model.setCategoryShared(categoryID, $0) }
                        ))
                        .disabled(category?.isLocked == true)
                        Toggle("Back up to Google Drive", isOn: Binding(
                            get: { backedUp },
                            set: { on in
                                if on || !model.anyDeviceSignedIn { model.setCategoryCloud(categoryID, on) }
                                else { turningBackupOff = true }
                            }
                        ))
                        .disabled(!shared)
                    }
                    .tint(Color(uiColor: .systemGreen))
                    .listRowBackground(Theme.card)
                }
                .themedList()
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

// MARK: - Refined Item Detail ("Open Menu")

struct ItemDetail: View {
    @ObservedObject var model: ShelfModel
    var clip: Clip?
    var received: Received?
    /// The place the item was opened from; Delete removes it from there only (ACCOUNT_AND_ALL.md section 0).
    var place: ClipGridMode? = nil
    @Environment(\.dismiss) private var dismiss
    @Environment(\.openURL) private var openURL
    @Environment(\.colorScheme) private var colorScheme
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
            parts.append(droppedToYou)
        }
        let epoch = current?.created ?? received?.item.created ?? 0
        if epoch > 0 {
            let seconds = epoch > 10_000_000_000 ? TimeInterval(epoch) / 1000 : TimeInterval(epoch)
            let formatter = RelativeDateTimeFormatter()
            formatter.unitsStyle = .short
            parts.append(formatter.localizedString(for: Date(timeIntervalSince1970: seconds), relativeTo: Date()))
        }
        if fileSize > 0 && isMedia {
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
            .background(Theme.page.ignoresSafeArea())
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
                                          ? (collectionDisplayColor(currentCategory?.color) ?? Theme.ink2)
                                          : Theme.ink3)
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
                            .background(Theme.card, in: Capsule())
                        }
                    }
                    ToolbarItemGroup(placement: .topBarTrailing) {
                        Button {
                            model.edit(path(current, "update"), ["favorite": !current.favorite])
                        } label: {
                            Image(systemName: current.favorite ? "star.fill" : "star")
                                .foregroundStyle(current.favorite ? Theme.star : Theme.ink)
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
                        Text(droppedToYou).font(.headline)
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
                guard let current, isMedia || current.kind == "link",
                      let picture = await model.picture(of: current, pixels: 1200) else { return }
                thumbnail = picture.image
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
            .alert("Perch", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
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
                MetallicFileGlyph(symbol: "lock", size: 60)
                    .padding(.top, 26)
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
            .background(Theme.card, in: .rect(cornerRadius: 22, style: .continuous))
        } else if isColor, let color = swatch(current?.color), let hexCode = current?.color {
            VStack(alignment: .leading, spacing: 16) {
                RoundedRectangle(cornerRadius: 22, style: .continuous)
                    .fill(color)
                    .frame(height: 220)
                    .overlay(
                        RoundedRectangle(cornerRadius: 22, style: .continuous)
                            .strokeBorder(Theme.ink.opacity(0.07), lineWidth: 0.5)
                    )
                VStack(alignment: .leading, spacing: 4) {
                    Text(hexCode.uppercased())
                        .font(.title2.weight(.semibold))
                        .selectable(!isOpened)
                    if let rgb = hexRGBReadout(hexCode) {
                        Text(rgb)
                            .font(.subheadline)
                            .foregroundStyle(Theme.ink2)
                            .selectable(!isOpened)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        } else if isMedia {
            VStack(alignment: .leading, spacing: 12) {
                if let file, isImage, let uiImage = UIImage(contentsOfFile: file.path) {
                    Image(uiImage: uiImage)
                        .resizable()
                        .scaledToFit()
                        .clipShape(.rect(cornerRadius: 22, style: .continuous))
                        .frame(maxWidth: .infinity, maxHeight: 460)
                } else if let thumbnail {
                    Image(uiImage: thumbnail)
                        .resizable()
                        .scaledToFit()
                        .clipShape(.rect(cornerRadius: 22, style: .continuous))
                        .overlay {
                            if isVideo {
                                Image(systemName: "play.fill")
                                    .font(.system(size: 21, weight: .semibold))
                                    .foregroundStyle(.white)
                                    .offset(x: 2)
                                    .frame(width: 58, height: 58)
                                    .background(Color.black.opacity(0.62), in: Circle())
                                    .accessibilityHidden(true)
                            }
                        }
                        .frame(maxWidth: .infinity, maxHeight: 460)
                } else {
                    MetallicFileGlyph(symbol: clipIcon(current?.kind ?? "file", mime), size: 60)
                        .frame(maxWidth: .infinity)
                        .frame(height: 220)
                    .background(Theme.card, in: .rect(cornerRadius: 22, style: .continuous))
                }
                if let fileName {
                    Text(fileName)
                        .font(.headline)
                        .lineLimit(2)
                        .truncationMode(.middle)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        } else if isFileHero {
            VStack(spacing: 16) {
                MetallicFileGlyph(name: fileName, mime: mime, size: 60)
                    .padding(.top, 26)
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
            .background(Theme.card, in: .rect(cornerRadius: 22, style: .continuous))
        } else if let link {
            let title = (current?.custom_title ?? current?.title).flatMap { $0.isEmpty || $0 == link.absoluteString ? nil : $0 }
            VStack(alignment: .leading, spacing: 0) {
                if let thumbnail, !isLinkFavicon(imageKind: current?.image_kind, image: thumbnail) {
                    Color.clear
                        .frame(height: 190)
                        .overlay { Image(uiImage: thumbnail).resizable().scaledToFill() }
                        .clipped()
                        .accessibilityHidden(true)
                }
                VStack(alignment: .leading, spacing: 6) {
                    Text(title ?? link.host ?? "Link")
                        .font(.title3.weight(.semibold))
                        .lineLimit(3)
                    Text(link.absoluteString)
                        .font(.subheadline)
                        .foregroundStyle(Theme.ink2)
                        .selectable(!isOpened)
                        .lineLimit(expandedReading ? nil : 4)
                }
                .padding(18)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.card)
            .clipShape(.rect(cornerRadius: 22, style: .continuous))
        } else if isCode, let bodyText {
            let lang = detectCodeLanguage(bodyText)
            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    HStack(spacing: 6) {
                        Image(systemName: "chevron.left.forwardslash.chevron.right")
                            .font(.caption.weight(.semibold))
                        Text(lang)
                            .font(.caption.weight(.semibold))
                    }
                    .foregroundStyle(Theme.ink2)
                    Spacer()
                    if isLongText || (current?.has_file == true && text == nil) {
                        Button(expandedReading ? "Collapse" : "Read") {
                            toggleReadMode()
                        }
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(Theme.ink)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 6)
                        .contentShape(Rectangle())
                    }
                }
                ScrollView(.horizontal, showsIndicators: false) {
                    Text(highlightCode(bodyText, maxLines: expandedReading ? 400 : 16, isDark: colorScheme == .dark))
                        .font(.system(size: 13, design: .monospaced))
                        .lineSpacing(4)
                        .selectable(!isOpened)
                }
            }
            .padding(16)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.card, in: .rect(cornerRadius: 22, style: .continuous))
        } else if let bodyText {
            VStack(alignment: .leading, spacing: 12) {
                if let custom = current?.custom_title, !custom.isEmpty {
                    Text(custom)
                        .font(.headline)
                }
                if isRichText, let html = current?.rich_html, !html.isEmpty {
                    Text(parseRichHTML(html, fallback: bodyText, baseSize: 17, isDark: colorScheme == .dark))
                        .lineSpacing(4)
                        .lineLimit(expandedReading ? nil : 12)
                        .selectable(!isOpened)
                } else {
                    Text(bodyText)
                        .font(bodyText.count <= 60 ? .title2.weight(.semibold) : bodyText.count <= 200 ? .title3 : .body)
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
                            .foregroundStyle(Theme.ink)
                    }
                    .padding(.top, 2)
                }
            }
            .padding(18)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.card, in: .rect(cornerRadius: 22, style: .continuous))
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
        .background(.regularMaterial)
        .disabled(loading || asking)
    }

    @ViewBuilder
    private var primaryActionButton: some View {
        if isSealed, let current {
            Button { run { try await model.show(current) } } label: {
                Label("Unlock", systemImage: "lock.open")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(InkButtonStyle())
        } else if let link {
            Button { openURL(link) } label: {
                Label("Open Link", systemImage: "arrow.up.right")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(InkButtonStyle())
        } else if hasUnloadedText {
            Button { toggleReadMode() } label: {
                Label("Read Full", systemImage: "doc.plaintext")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(InkButtonStyle())
        } else if isFileHero || isMedia {
            if file != nil || current?.has_file == true {
                Button {
                    keep { url, _ in preview = url }
                } label: {
                    Label("Open", systemImage: "eye")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(InkButtonStyle())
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
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(InkButtonStyle())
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
                    .buttonStyle(QuietButtonStyle())
                }
            } else if let link {
                Button {
                    copyText(link.absoluteString, secret: isOpened)
                    triggerCopied()
                } label: {
                    Label(copiedFeedback ? "Copied" : "Copy URL", systemImage: copiedFeedback ? "checkmark" : "doc.on.doc")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(QuietButtonStyle())

                ShareLink(item: link) {
                    Label("Share", systemImage: "square.and.arrow.up")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(QuietButtonStyle())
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
                    .buttonStyle(QuietButtonStyle())
                }
                if let file {
                    ShareLink(item: file) {
                        Label("Share", systemImage: "square.and.arrow.up")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(QuietButtonStyle())

                    if isMedia {
                        Button { savePhotos(file) } label: {
                            Label("Photos", systemImage: "square.and.arrow.down")
                                .frame(maxWidth: .infinity)
                        }
                        .buttonStyle(QuietButtonStyle())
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
                    .buttonStyle(QuietButtonStyle())
                }
                ShareLink(item: bodyText) {
                    Label("Share", systemImage: "square.and.arrow.up")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(QuietButtonStyle())
            }
        }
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
