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
    let cleaned = last.replacingOccurrences(of: #"[\p{Cc}<>:"|?*]"#, with: "_", options: .regularExpression)
        .trimmingCharacters(in: .whitespacesAndNewlines)
        .trimmingCharacters(in: CharacterSet(charactersIn: ". "))
    guard !cleaned.isEmpty else { return "From PC" }
    guard cleaned.count > 120 else { return cleaned }
    let ext = (cleaned as NSString).pathExtension
    if (1...10).contains(ext.count) {
        return String(cleaned.prefix(119 - ext.count)) + "." + ext
    }
    return String(cleaned.prefix(120))
}

func webURL(_ text: String?) -> URL? {
    guard let text = text?.trimmingCharacters(in: .whitespacesAndNewlines),
          text.rangeOfCharacter(from: .whitespacesAndNewlines) == nil,
          let url = URL(string: text), let scheme = url.scheme?.lowercased(),
          ["http", "https"].contains(scheme), let host = url.host, !host.isEmpty else { return nil }
    return url
}

func normalizedShare(_ raw: String) -> (kind: String, text: String) {
    let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    if webURL(text) != nil { return ("link", text) }
    let lines = text.split(whereSeparator: \.isNewline)
    let links = lines.compactMap { webURL(String($0)) }
    if lines.count <= 3, links.count == 1, let url = links.first {
        return ("link", url.absoluteString)
    }
    if matches(text, #"^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$"#) { return ("color", text) }
    return ("text", text)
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

    var bearer: String? {
        if let token, !token.isEmpty { return token }
        return key.map {
            // The existing LAN protocol derives legacy bearer tokens with this exact label.
            hex(HMAC<SHA256>.authenticationCode(for: Data("cloudwind/lan-auth/v1".utf8), using: SymmetricKey(data: $0)))
        }
    }

    private struct Payload: Decodable {
        var v: Int?
        var f, t, n, a, k, key, fp, pair_token, pc_name: String?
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
        case 2:
            let port = payload.p ?? 47615
            guard let fp = payload.f.flatMap(base64url), fp.count == 32,
                  let offer = payload.t, base64url(offer)?.count == 16,
                  let packed = base64url(payload.a ?? ""), packed.count % 4 == 0,
                  (1...65535).contains(port) else { return nil }
            let key = payload.k.flatMap(base64url)
            if payload.k != nil && key == nil { return nil }
            let addresses = stride(from: 0, to: packed.count, by: 4).map {
                packed[$0..<($0 + 4)].map(String.init).joined(separator: ".")
            }
            return Pairing(key: key, fingerprint: hex(fp), port: port, offer: offer,
                           pcName: name(payload.n), addresses: unique(addresses))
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

    var valid: Bool {
        matches(id, #"^[0-9a-f]{32}$"#) && size >= 0 &&
            (kind == "file" || (["text", "link"].contains(kind) && text != nil))
    }

    var batch: Batch? {
        guard let id = batch_id, matches(id, #"^[0-9a-f]{32}$"#),
              let count = batch_total, count > 1 else { return nil }
        return Batch(id: id, total_items: count, total_bytes: max(0, batch_bytes ?? 0))
    }

    var isLarge: Bool { kind == "file" && size > 100 * 1024 * 1024 }
    var digest: String? {
        guard let sha256, matches(sha256, #"^[0-9A-Fa-f]{64}$"#) else { return nil }
        return sha256.lowercased()
    }
}

struct Lossy<Value: Decodable>: Decodable {
    let value: Value?
    init(from decoder: Decoder) throws { value = try? Value(from: decoder) }
}

struct OutboxListing: Decodable {
    private var items: [Lossy<OutboxItem>]
    var validItems: [OutboxItem] { items.compactMap(\.value).filter(\.valid).sorted { $0.created < $1.created } }
}
