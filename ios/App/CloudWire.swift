import CryptoKit
import Foundation
import zlib

struct CloudStateKey {
    static let prefix = "slipstream/v1/state/"
    static let collections = 64
    let writer: String
    let bucket: Int
    let write: String

    init(writer: String, bucket: Int, write: String = CloudWire.id()) {
        self.writer = writer
        self.bucket = bucket
        self.write = write
    }

    init?(_ path: String) {
        guard path.hasPrefix(Self.prefix) else { return nil }
        let parts = path.dropFirst(Self.prefix.count).split(separator: "/", omittingEmptySubsequences: false)
        guard parts.count == 3, CloudWire.isHex(parts[0], 32), parts[2].hasSuffix(".json.gz"),
              CloudWire.isHex(parts[2].dropLast(8), 32) else { return nil }
        if parts[1] == "collections" { bucket = Self.collections }
        else {
            let shard = parts[1].dropFirst(6)
            guard parts[1].hasPrefix("items-"), CloudWire.isHex(shard, 2), let value = Int(shard, radix: 16),
                  value < Self.collections else { return nil }
            bucket = value
        }
        writer = String(parts[0])
        write = String(parts[2].dropLast(8))
    }

    var path: String {
        let name = bucket == Self.collections ? "collections" : String(format: "items-%02x", bucket)
        return "\(Self.prefix)\(writer)/\(name)/\(write).json.gz"
    }
}

enum CloudRecord: Codable {
    case collection(LibraryCollection)
    case item(LibraryItem)

    private enum Key: String, CodingKey { case collection, item }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: Key.self)
        switch fields.allKeys {
        case [.collection]: self = .collection(try fields.decode(LibraryCollection.self, forKey: .collection))
        case [.item]: self = .item(try fields.decode(LibraryItem.self, forKey: .item))
        default: throw CloudError.invalid
        }
    }

    func encode(to encoder: Encoder) throws {
        var fields = encoder.container(keyedBy: Key.self)
        switch self {
        case .collection(let record): try fields.encode(record, forKey: .collection)
        case .item(let record): try fields.encode(record, forKey: .item)
        }
    }

    var uid: String {
        switch self {
        case .collection(let row): return row.uid
        case .item(let row): return row.uid
        }
    }

    var bucket: Int {
        switch self {
        case .collection: return CloudStateKey.collections
        case .item(let row): return CloudWire.bucket(row.uid)
        }
    }

    var aliases: [String] {
        switch self {
        case .collection(let row): return row.aliases ?? []
        case .item(let row): return row.aliases ?? []
        }
    }

    var stamps: [String] {
        switch self {
        case .collection(let row): return row.stamps
        case .item(let row): return row.stamps
        }
    }

    func normalized() -> Self {
        switch self {
        case .collection(var row):
            if row.aliases?.isEmpty == true { row.aliases = nil }
            if row.keys?.isEmpty == true { row.keys = nil }
            if row.sources?.isEmpty == true { row.sources = nil }
            if row.vault?.isEmpty == true { row.vault = nil }
            return .collection(row)
        case .item(var row):
            if row.aliases?.isEmpty == true { row.aliases = nil }
            if row.keys?.isEmpty == true { row.keys = nil }
            if row.membership?.isEmpty == true { row.membership = nil }
            if case .object(let formats) = row.content?.v.formats, formats.isEmpty { row.content?.v.formats = nil }
            return .item(row)
        }
    }

    func fingerprint() throws -> String {
        let object: Self
        switch normalized() {
        case .collection(var row):
            row.keys = nil
            row.sources = nil
            // Which keys there are counts. The keys themselves are never compared or written down for it.
            object = .collection(row.withoutKeys)
        case .item(var row):
            row.keys = nil
            object = .item(row)
        }
        let value = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(object))
        var bytes = Data()
        try CloudWire.encode(value, to: &bytes)
        return hex(SHA256.hash(data: bytes))
    }

    func validate() throws {
        func collectionID(_ id: String) -> Bool { CloudWire.isHex(id, 32) }
        // All is a collection with a fixed uid.
        func place(_ id: String) -> Bool { collectionID(id) || id == LibraryState.allUID }
        func itemID(_ id: String) -> Bool { collectionID(id) || matches(id, #"^it-[0-9]{1,20}-[0-9a-fA-F]{12}$"#) }
        guard stamps.allSatisfy({ matches($0, #"^[0-9a-f]{12}-[0-9a-f]{4}-[0-9a-f]{16}$"#) })
        else { throw CloudError.invalid }
        switch self {
        case .collection(let row):
            guard place(row.uid) || row.uid == LibraryState.vaultUID, aliases.allSatisfy(collectionID),
                  (row.sources ?? [:]).allSatisfy({ collectionID($0.key) && place($0.value) }),
                  (row.keys ?? []).allSatisfy({ $0.utf8.count <= 4096 }),
                  row.name.map({ !$0.v.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && $0.v.utf8.count <= 4096 }) ?? true,
                  row.color?.v.map({ matches($0.trimmingCharacters(in: .whitespacesAndNewlines),
                                             #"^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6})$"#) }) ?? true,
                  row.order.map({ UInt32(exactly: $0.v) != nil }) ?? true else { throw CloudError.invalid }
        case .item(let row):
            guard itemID(row.uid), aliases.allSatisfy(itemID),
                  (row.title?.v?.utf8.count ?? 0) <= 4096,
                  (row.keys ?? []).allSatisfy({ key in
                      key.utf8.count <= 128 && key.split(separator: "/", maxSplits: 1).first.map {
                          collectionID(String($0))
                      } == true && key.contains("/")
                  }),
                  (row.membership ?? [:]).keys.allSatisfy(place), (row.created ?? 0) >= 0
            else { throw CloudError.invalid }
            if let content = row.content?.v {
                guard ["text", "link", "color", "file", "image", LibraryContent.lockedKind].contains(content.kind), (content.size ?? 0) >= 0,
                      (content.name?.utf8.count ?? 0) <= 4096, (content.mime?.utf8.count ?? 0) <= 255,
                      content.text == nil || !["file", "image"].contains(content.kind),
                      content.sha256 == nil || content.hash != nil,
                      content.secret == nil || content.isLocked && content.secret!.utf8.count <= 64,
                      !content.isLocked || content.format("sealed") != nil && content.text?.isEmpty != false
                          && (content.text != nil || content.hash != nil && content.size != nil)
                else { throw CloudError.invalid }
                if let formats = content.formats {
                    guard case .object(let values) = formats else { throw CloudError.invalid }
                    var total = 0
                    for (format, value) in values {
                        guard content.isLocked ? format == "sealed" : format == "html" || format == "rtf", case .string(let encoded) = value else { throw CloudError.invalid }
                        total += encoded.utf8.count
                        guard total <= 1_398_112, Data(base64Encoded: encoded) != nil else { throw CloudError.invalid }
                    }
                }
            }
        }
    }
}

enum CloudWire {
    static let blob = "slipstream/v1/blob/"
    static let thumb = "slipstream/v1/thumb/"
    static let stateLimit = 256 * 1024 * 1024
    static let lineLimit = 8 * 1024 * 1024

    static func id() -> String { UUID().uuidString.lowercased().replacingOccurrences(of: "-", with: "") }
    static func hash(_ text: String) -> String { hex(SHA256.hash(data: Data(text.utf8))) }
    static func bucket(_ uid: String) -> Int { Int(Array(SHA256.hash(data: Data(uid.utf8)))[0] & 63) }
    static func isHex(_ text: some StringProtocol, _ count: Int) -> Bool {
        text.utf8.count == count && text.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    private struct Header: Codable {
        var v = 1
        let writer, write, device: String
        var enc: String? = nil
    }

    // serde's field order for the SHA-256 fingerprint. Map fields use bytewise key order.
    fileprivate static func encode(_ value: JSONValue, to output: inout Data, field: String = "") throws {
        guard case .object(let fields) = value else {
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.withoutEscapingSlashes]
            output.append(try encoder.encode(value))
            return
        }
        let order: [String]
        switch field {
        case "collection": order = ["uid", "name", "color", "order", "deleted", "cloud", "drive_removed", "locked", "vault", "aliases", "keys", "sources"]
        case "item": order = ["uid", "content", "title", "favorite", "in", "deleted", "withdrawn",
                              "origin", "app", "created", "meta_t", "aliases", "keys"]
        case "contentValue": order = ["kind", "text", "name", "mime", "size", "sha256", "secret", "formats"]
        default:
            if fields["t"] != nil, fields["v"] != nil { order = ["v", "t"] }
            else { order = fields.keys.sorted { $0.utf8.lexicographicallyPrecedes($1.utf8) } }
        }
        output.append(123)
        var first = true
        for key in order {
            guard let value = fields[key] else { continue }
            if !first { output.append(44) }
            first = false
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.withoutEscapingSlashes]
            output.append(try encoder.encode(key))
            output.append(58)
            try encode(value, to: &output, field: field == "content" && key == "v" ? "contentValue" : key)
        }
        output.append(125)
    }

    // Check the single gzip member, including the trailer, before accepting a state object.
    static func read(_ url: URL, key: CloudStateKey, visit: (CloudRecord) throws -> Void) throws {
        let file = try FileHandle(forReadingFrom: url)
        defer { try? file.close() }
        var stream = z_stream()
        guard inflateInit2_(&stream, 31, ZLIB_VERSION, Int32(MemoryLayout<z_stream>.size)) == Z_OK
        else { throw CloudError.invalid }
        defer { inflateEnd(&stream) }
        let decoder = JSONDecoder()
        var buffer = [UInt8](repeating: 0, count: 64 * 1024)
        var line = Data()
        var previous = ""
        var header = false
        var total = 0
        var finished = false
        while let input = try file.read(upToCount: 64 * 1024), !input.isEmpty {
            try Task.checkCancellation()
            guard !finished else { throw CloudError.invalid }
            try input.withUnsafeBytes { bytes in
                stream.next_in = UnsafeMutablePointer(mutating: bytes.bindMemory(to: UInt8.self).baseAddress!)
                stream.avail_in = UInt32(input.count)
                repeat {
                    let capacity = buffer.count
                    let block = buffer.withUnsafeMutableBufferPointer { out -> (Int32, Int) in
                        stream.next_out = out.baseAddress
                        stream.avail_out = UInt32(capacity)
                        let result = inflate(&stream, Z_NO_FLUSH)
                        return (result, capacity - Int(stream.avail_out))
                    }
                    guard block.0 == Z_OK || block.0 == Z_STREAM_END ||
                          (block.0 == Z_BUF_ERROR && stream.avail_in == 0) else { throw CloudError.invalid }
                    total += block.1
                    guard total <= stateLimit else { throw CloudError.invalid }
                    var start = 0
                    for index in 0..<block.1 where buffer[index] == 10 {
                        guard line.count + index - start < (header ? lineLimit : 4096) else { throw CloudError.invalid }
                        line.append(contentsOf: buffer[start..<index])
                        if !header {
                            let decoded = try decoder.decode(Header.self, from: line)
                            guard decoded.v == 1, decoded.enc == nil, decoded.writer == key.writer,
                                  decoded.write == key.write else { throw CloudError.invalid }
                            header = true
                        } else {
                            let row = try decoder.decode(CloudRecord.self, from: line)
                            guard row.bucket == key.bucket, row.uid > previous else { throw CloudError.invalid }
                            try row.validate()
                            try visit(row.normalized())
                            previous = row.uid
                        }
                        line.removeAll(keepingCapacity: false)
                        start = index + 1
                    }
                    guard line.count + block.1 - start < (header ? lineLimit : 4096) else { throw CloudError.invalid }
                    line.append(contentsOf: buffer[start..<block.1])
                    if block.0 == Z_STREAM_END {
                        guard stream.avail_in == 0 else { throw CloudError.invalid }
                        finished = true
                        break
                    }
                } while stream.avail_in != 0 || stream.avail_out == 0
            }
        }
        guard finished, header, line.isEmpty else { throw CloudError.invalid }
    }

    static func write(_ url: URL, key: CloudStateKey, device: String,
                      records: (_ append: (CloudRecord) throws -> Void) throws -> Void) throws {
        guard let gzip = gzopen(url.path, "wb1") else { throw CloudError.unavailable }
        var closed = false
        defer { if !closed { gzclose(gzip) } }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        var total = 0
        func append(_ line: Data, limit: Int) throws {
            guard line.count < limit else { throw CloudError.invalid }
            total += line.count + 1
            guard total <= stateLimit else { throw CloudError.invalid }
            let bytes = line.withUnsafeBytes { gzwrite(gzip, $0.baseAddress, UInt32(line.count)) }
            guard Int(bytes) == line.count, gzputc(gzip, 10) == 10 else { throw CloudError.unavailable }
        }
        var header = try JSONSerialization.jsonObject(with:
            encoder.encode(Header(writer: key.writer, write: key.write, device: device))) as? [String: Any] ?? [:]
        header["enc"] = NSNull()
        try append(JSONSerialization.data(withJSONObject: header, options: [.sortedKeys, .withoutEscapingSlashes]), limit: 4096)
        var previous = ""
        try records { record in
            try Task.checkCancellation()
            guard record.bucket == key.bucket, record.uid > previous else { throw CloudError.invalid }
            try record.validate()
            try append(encoder.encode(record.normalized()), limit: lineLimit)
            previous = record.uid
        }
        let result = gzclose(gzip)
        closed = true
        guard result == Z_OK else { throw CloudError.unavailable }
    }
}
