import CryptoKit
import Foundation

func hex(_ bytes: some Sequence<UInt8>) -> String {
    bytes.map { String(format: "%02x", $0) }.joined()
}

func matches(_ value: String, _ pattern: String) -> Bool {
    value.range(of: pattern, options: .regularExpression) != nil
}

func wireEncode(_ value: String) -> String {
    let allowed = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._*")
    return value.addingPercentEncoding(withAllowedCharacters: allowed) ?? ""
}

func safeName(_ raw: String?) -> String {
    let last = (raw ?? "").replacingOccurrences(of: "\\", with: "/").components(separatedBy: "/").last ?? ""
    // Direction controls can make an ending look like another one; same list as the PC and Android.
    let cleaned = last
        .replacingOccurrences(of: #"[\u061C\u200E\u200F\u202A-\u202E\u2066-\u2069]"#, with: "", options: .regularExpression)
        .replacingOccurrences(of: #"[\p{Cc}<>:"|?*]"#, with: "_", options: .regularExpression)
        .trimmingCharacters(in: .whitespacesAndNewlines)
        .trimmingCharacters(in: CharacterSet(charactersIn: ". "))
    guard !cleaned.isEmpty else { return "Received file" }
    // A name holds 255 bytes, and one character can take several: limit both.
    guard cleaned.count > 120 || cleaned.utf8.count > 180 else { return cleaned }
    let ending = (cleaned as NSString).pathExtension
    let ext = (1...10).contains(ending.count) && ending.utf8.count <= 40 ? "." + ending : ""
    var stem = cleaned.dropLast(ext.count)
    while !stem.isEmpty && (stem.count + ext.count > 120 || stem.utf8.count + ext.utf8.count > 180) {
        stem.removeLast()
    }
    return (stem.isEmpty ? "Received file" : String(stem)) + ext
}

func webURL(_ text: String?) -> URL? {
    guard let text = text?.trimmingCharacters(in: .whitespacesAndNewlines),
          text.rangeOfCharacter(from: .whitespacesAndNewlines) == nil,
          text.rangeOfCharacter(from: .controlCharacters) == nil,
          let url = URL(string: text), let scheme = url.scheme?.lowercased(),
          ["http", "https"].contains(scheme), let host = url.host,
          !host.hasPrefix("."), !host.hasSuffix("."), matches(host, #"[0-9a-zA-Z]"#) else { return nil }
    return url
}

private let sharedURLPattern = try? NSRegularExpression(
    pattern: #"(?i)(?<![\p{L}\p{N}])https?://[^\s\p{Cc}<>"\x60{}|^\\]+"#
)

func looksLikeCode(_ text: String) -> Bool {
    let lines = text.components(separatedBy: .newlines)
    if lines.count < 2 {
        return (text.contains("{") && text.contains("}") && text.contains(";"))
            || ["import ", "SELECT ", "curl ", "git "].contains { text.hasPrefix($0) }
    }
    let tokens = ["fun ", "function ", "def ", "const ", "class ", "struct ", "impl ", "return "]
    if tokens.contains(where: { text.contains($0) }) { return true }
    var score = 0
    if lines.contains(where: { $0.hasPrefix("  ") || $0.hasPrefix("\t") }) { score += 1 }
    if text.lazy.filter({ "{};".contains($0) }).prefix(3).count == 3 { score += 1 }
    if ["=>", "->", "::"].contains(where: { text.contains($0) }) { score += 1 }
    return score >= 2
}

private func sharedURL(_ text: String, looksLikeCode: Bool) -> String? {
    if webURL(text) != nil { return text }
    let results = sharedURLPattern?.matches(in: text, range: NSRange(text.startIndex..., in: text)) ?? []
    var candidate: (url: String, before: String, after: String)?
    for result in results {
        guard let span = Range(result.range, in: text) else { continue }
        var url = text[span]
        while let last = url.last {
            let strip = ".,;:!?'\">}…”’»›".contains(last)
                || (last == ")" && url.filter { $0 == ")" }.count > url.filter { $0 == "(" }.count)
                || (last == "]" && url.filter { $0 == "]" }.count > url.filter { $0 == "[" }.count)
            guard strip else { break }
            url.removeLast()
        }
        guard webURL(String(url)) != nil else { continue }
        if candidate != nil { return nil }
        candidate = (String(url),
            String(text[..<span.lowerBound]).trimmingCharacters(in: .whitespacesAndNewlines),
            String(text[url.endIndex...]).trimmingCharacters(in: .whitespacesAndNewlines))
    }
    guard let candidate else { return nil }
    let wrappers = ["": "", "<": ">", "(": ")", "[": "]", "\"": "\"", "'": "'", "“": "”"]
    if wrappers[candidate.before] == candidate.after { return candidate.url }
    let surrounding = [candidate.before, candidate.after]
    let lines = surrounding.flatMap { $0.split(whereSeparator: \.isNewline) }
        .filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    guard !looksLikeCode, lines.count <= 3, surrounding.reduce(0, { $0 + $1.utf16.count }) <= 300 else { return nil }
    return candidate.url
}

func normalizedShare(_ raw: String) -> (kind: String, text: String) {
    let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    if matches(text, #"^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$"#) { return ("color", text) }
    let code = looksLikeCode(text)
    if let url = sharedURL(text, looksLikeCode: code) { return ("link", url) }
    return (code ? "code" : "text", raw)
}

struct Pairing: Codable, Equatable {
    // The PC encodes this scheme in existing pairing QR codes.
    static let qrPrefix = "cloudwind://pair/"

    var key: Data?
    var fingerprint: String
    var port: Int
    var offer: String?
    var deviceID: String?
    var token: String?
    var pcName: String?
    var addresses: [String]
    var storageID = UUID()
    var group: Bool? = nil
    var authorizationID: UUID? = nil
    var meeting: String? = nil

    func matchesConnection(_ other: Pairing?) -> Bool {
        guard let other else { return false }
        return storageID == other.storageID && group == other.group && authorizationID == other.authorizationID
    }

    var bearer: String? {
        if let token, !token.isEmpty { return token }
        return key.map {
            // The existing LAN protocol derives legacy bearer tokens with this exact label.
            hex(HMAC<SHA256>.authenticationCode(for: Data("cloudwind/lan-auth/v1".utf8), using: SymmetricKey(data: $0)))
        }
    }

    private struct Payload: Decodable {
        var v: Int?
        var f, t, n, a, k, m, key, fp, pair_token, pc_name: String?
        var p, port: Int?
        var addrs: [String]?
    }

    static func base64url(_ string: String) -> Data? {
        guard matches(string, #"^[A-Za-z0-9_-]*={0,2}$"#), string.count % 4 != 1 else { return nil }
        let normalized = string.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        let padding = (4 - normalized.count % 4) % 4
        guard padding == 0 || !normalized.contains("=") else { return nil }
        return Data(base64Encoded: normalized + String(repeating: "=", count: padding))
    }

    static func normalizeAddCode(_ raw: String) -> String? {
        let alphabet = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"
        var out = ""
        out.reserveCapacity(8)
        for scalar in raw.unicodeScalars {
            let v = scalar.value
            if v == 0x2d || v == 0x20 || v == 0x09 || v == 0x0a || v == 0x0b || v == 0x0c || v == 0x0d {
                continue
            }
            guard v < 128, let ascii = UnicodeScalar(v) else { return nil }
            let upper = Character(ascii).uppercased()
            let mapped: Character
            switch upper {
            case "O": mapped = "0"
            case "I", "L": mapped = "1"
            default:
                guard upper.count == 1, let ch = upper.first else { return nil }
                mapped = ch
            }
            guard alphabet.contains(mapped) else { return nil }
            out.append(mapped)
        }
        return out.count == 8 ? out : nil
    }

    static func parse(_ raw: String) -> Pairing? {
        let code = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard code.hasPrefix(qrPrefix), let data = base64url(String(code.dropFirst(qrPrefix.count))),
              let payload = try? JSONDecoder().decode(Payload.self, from: data) else { return nil }
        func name(_ value: String?) -> String? {
            let clean = String((value ?? "").trimmingCharacters(in: .whitespacesAndNewlines).prefix(64))
            return clean.isEmpty ? nil : clean
        }
        switch payload.v ?? 1 {
        case 1:
            guard let key = payload.key.flatMap(base64url), key.count == 32,
                  let fp = payload.fp?.lowercased(), matches(fp, #"^[0-9a-f]{64}$"#),
                  let port = payload.port, (1...65535).contains(port) else { return nil }
            let offer = payload.pair_token?.trimmingCharacters(in: .whitespacesAndNewlines)
            return Pairing(key: key, fingerprint: fp, port: port, offer: offer?.isEmpty == false ? offer : nil,
                           pcName: name(payload.pc_name), addresses: unique((payload.addrs ?? []).map {
                               $0.trimmingCharacters(in: .whitespacesAndNewlines)
                           }.filter { !$0.isEmpty }))
        case 2, 3:
            let port = payload.p ?? 47615
            let current = payload.v == 3
            guard let fp = payload.f.flatMap(base64url), fp.count == 32,
                  let offer = payload.t,
                  current ? (!offer.isEmpty && offer.rangeOfCharacter(from: .whitespacesAndNewlines) == nil &&
                      (base64url(offer)?.count ?? 0) >= 16 &&
                      payload.m.map { matches($0, #"^[0-9ABCDEFGHJKMNPQRSTVWXYZ]{4}$"#) } == true)
                    : base64url(offer)?.count == 16,
                  let packed = base64url(payload.a ?? ""), packed.count % 4 == 0,
                  (1...65535).contains(port) else { return nil }
            let key = payload.k.flatMap(base64url)
            if payload.k != nil && key == nil { return nil }
            let addresses = stride(from: 0, to: packed.count, by: 4).map {
                packed[$0..<($0 + 4)].map(String.init).joined(separator: ".")
            }
            return Pairing(key: key, fingerprint: hex(fp), port: port, offer: offer,
                           pcName: name(payload.n), addresses: unique(addresses), meeting: current ? payload.m : nil)
        default:
            return nil
        }
    }
}

func unique<T: Hashable>(_ values: [T]) -> [T] {
    var seen = Set<T>()
    return values.filter { seen.insert($0).inserted }
}

struct Batch: Codable, Equatable {
    var id: String
    var total_items: Int
    var total_bytes: Int64

    var fields: [String: String] {
        ["batch_id": id, "batch_total": String(total_items), "batch_bytes": String(total_bytes)]
    }

    var json: [String: Any] {
        ["batch_id": id, "batch_total": total_items, "batch_bytes": total_bytes]
    }
}

struct OutboxItem: Codable, Identifiable {
    var id, kind: String
    var name, mime, text, sha256, batch_id: String?
    var size, created: Int64
    var batch_total: Int?
    var batch_bytes: Int64?
    var computer: String? = nil

    var valid: Bool {
        matches(id, #"^[0-9a-fA-F]{32}$"#) && size >= 0 &&
            (kind == "file" || (["text", "link"].contains(kind) && text != nil))
    }

    var batch: Batch? {
        guard let id = batch_id, matches(id, #"^[0-9a-f]{32}$"#),
              let count = batch_total, count > 1 else { return nil }
        return Batch(id: id, total_items: count, total_bytes: max(0, batch_bytes ?? 0))
    }

    var isLarge: Bool { kind == "file" && size > 100 * 1024 * 1024 }
    var digest: String? {
        guard var value = sha256?.trimmingCharacters(in: .whitespacesAndNewlines) else { return nil }
        if value.hasPrefix("W/") { value.removeFirst(2) }
        let clean = value.trimmingCharacters(in: .whitespacesAndNewlines)
            .trimmingCharacters(in: CharacterSet(charactersIn: "\""))
        return matches(clean, #"^[0-9A-Fa-f]{64}$"#) ? clean.lowercased() : nil
    }

    private enum CodingKeys: String, CodingKey {
        case id, kind, name, mime, text, sha256, batch_id, size, created, batch_total, batch_bytes, computer
    }
}

extension OutboxItem {
    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        id = try values.decode(String.self, forKey: .id).lowercased()
        kind = try values.decode(String.self, forKey: .kind)
        name = try values.decodeIfPresent(String.self, forKey: .name)
        mime = try values.decodeIfPresent(String.self, forKey: .mime)
        text = try values.decodeIfPresent(String.self, forKey: .text)
        sha256 = try values.decodeIfPresent(String.self, forKey: .sha256)
        batch_id = try values.decodeIfPresent(String.self, forKey: .batch_id)
        size = values.contains(.size) ? try values.decode(Int64.self, forKey: .size) : 0
        created = values.contains(.created) ? try values.decode(Int64.self, forKey: .created) : 0
        batch_total = try values.decodeIfPresent(Int.self, forKey: .batch_total)
        batch_bytes = try values.decodeIfPresent(Int64.self, forKey: .batch_bytes)
        computer = try values.decodeIfPresent(String.self, forKey: .computer)
    }
}

struct Lossy<Value: Decodable>: Decodable {
    let value: Value?
    init(from decoder: Decoder) throws { value = try? Value(from: decoder) }
}

struct OutboxListing: Decodable {
    private enum CodingKeys: String, CodingKey { case items }
    private let items: [Lossy<OutboxItem>]

    init(from decoder: Decoder) throws {
        let root = try decoder.container(keyedBy: CodingKeys.self)
        items = (try? root.decode([Lossy<OutboxItem>].self, forKey: .items)) ?? []
    }

    var validItems: [OutboxItem] { items.compactMap(\.value).filter(\.valid).sorted { $0.created < $1.created } }
}
