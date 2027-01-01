import Foundation
import zlib

/// "Save a copy first" and "Restore from a copy" (ACCOUNT_AND_ALL.md section 3).
///
/// One zip file. `manifest.json` comes first, then every file this device has, at `files/<sha256>`, stored without
/// compression. The manifest holds the library records in their library v1 form (COLLECTION_SYNC.md), private
/// collections and their items included:
///
///     {"format":"slipstream-copy","v":1,"created":<unix ms>,"device":"<name>",
///      "collections":[…],"items":[…],"private":["<collection uid>",…],
///      "files":[{"sha256":"…","path":"files/<sha256>","size":N},…]}
///
/// `private` lists the collections kept on this device only, with `all` when All does not sync with your devices.
/// "keys" brings back the keys of locked collections, only on the phone that made the copy.
/// A copy holds only what is on the device: an item whose file was never downloaded has no entry in `files`.
enum CopyArchive {
    static let format = "slipstream-copy"
    static let manifestName = "manifest.json"
    private static let manifestLimit = 256 * 1024 * 1024

    struct Manifest: Codable {
        struct File: Codable, Equatable {
            var sha256, path: String
            var size: Int64
        }

        var format = CopyArchive.format
        var v = 1
        var created: Int64
        var device: String
        var collections: [LibraryCollection]
        var items: [LibraryItem]
        var privateCollections: [String]
        var files: [File]
        /// The keys of locked collections, sealed for the phone that made the copy.
        var keys: Data? = nil

        private enum CodingKeys: String, CodingKey {
            case format, v, created, device, collections, items, files, keys
            case privateCollections = "private"
        }
    }

    private struct Header: Decodable {
        var format: String
        var v: Int
        var app: String?
    }

    enum Failure: LocalizedError, Equatable {
        case unreadable, unsupported, differentDevice

        var errorDescription: String? {
            switch self {
            case .unreadable: return "This copy can't be read."
            case .unsupported: return "This copy was made by a newer version of Slipstream."
            case .differentDevice: return "This copy was made on another kind of device and can’t be restored on this iPhone."
            }
        }
    }

    static func fileName(_ date: Date) -> String {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.dateFormat = "yyyy-MM-dd HH.mm"
        return "Slipstream copy \(formatter.string(from: date)).zip"
    }

    /// Writes a copy of the library into a new folder inside `directory` and returns the zip file.
    static func write(_ store: LibraryStore, device: String,
                      in directory: URL = FileManager.default.temporaryDirectory, now: Date = Date()) throws -> URL {
        let contents = try store.copyContents()
        var files: [Manifest.File] = []
        var sources: [URL] = []
        for hash in Set(contents.items.compactMap { $0.content?.v.hash }).sorted() {
            guard let file = store.localFile(hash) else { continue }
            files.append(Manifest.File(sha256: hash, path: "files/" + hash, size: fileSize(file)))
            sources.append(file)
        }
        let manifest = Manifest(created: Int64(now.timeIntervalSince1970 * 1_000), device: device,
                                collections: contents.collections, items: contents.items,
                                privateCollections: contents.privateCollections, files: files, keys: contents.keys)
        let folder = directory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let target = folder.appendingPathComponent(fileName(now))
        do {
            let archive = try ZipWriter(target)
            try archive.add(manifestName, data: JSONEncoder().encode(manifest))
            for (entry, source) in zip(files, sources) { try archive.add(entry.path, file: source) }
            try archive.finish()
        } catch {
            try? FileManager.default.removeItem(at: folder)
            throw error
        }
        return target
    }

    static func manifest(_ url: URL) throws -> Manifest {
        do {
            let archive = try ZipReader(url)
            guard let data = try archive.data(manifestName, limit: manifestLimit) else { throw Failure.unreadable }
            let header = try JSONDecoder().decode(Header.self, from: data)
            guard header.format == format else { throw Failure.unreadable }
            guard header.app == nil else { throw Failure.differentDevice }
            guard header.v == 1 else { throw Failure.unsupported }
            return try JSONDecoder().decode(Manifest.self, from: data)
        } catch let failure as Failure {
            throw failure
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            throw Failure.unreadable
        }
    }

    /// Replaces the library with the copy. Files are checked against their hash before they are kept.
    static func restore(_ url: URL, into store: LibraryStore) throws {
        let manifest = try Self.manifest(url)
        let archive: ZipReader
        do { archive = try ZipReader(url) } catch { throw Failure.unreadable }
        var paths: [String: String] = [:]
        for file in manifest.files where matches(file.sha256, #"^[0-9a-f]{64}$"#) { paths[file.sha256] = file.path }
        let contents = LibraryStore.CopyContents(collections: manifest.collections, items: manifest.items,
                                                 privateCollections: manifest.privateCollections, keys: manifest.keys)
        try store.restore(contents) { hash, target in
            guard let path = paths[hash] else { return false }
            do {
                guard try archive.extract(path, to: target) else { return false }
                return try fileDigest(target).sha == hash
            } catch is ZipError {
                // A damaged file is left out; its item stays and the file can come from your devices later.
                return false
            }
        }
    }
}

enum ZipError: Error {
    case invalid, unsupported, changed
}

struct ZipCRC {
    private(set) var raw: UInt = 0

    var value: UInt32 { UInt32(truncatingIfNeeded: raw) }

    mutating func update(_ data: Data) {
        let previous = raw
        raw = data.withUnsafeBytes { bytes -> UInt in
            guard let base = bytes.bindMemory(to: UInt8.self).baseAddress else { return previous }
            return UInt(crc32(uLong(previous), base, uInt(bytes.count)))
        }
    }

    static func of(_ data: Data) -> UInt32 {
        var crc = ZipCRC()
        crc.update(data)
        return crc.value
    }
}

/// Writes a zip file of stored (uncompressed) entries, streaming each file from disk. Zip64 fields are written only
/// for entries or offsets past 4 GiB.
final class ZipWriter {
    private let handle: FileHandle
    private var offset: UInt64 = 0
    private var directory = Data()
    private var count: UInt64 = 0

    init(_ url: URL) throws {
        guard FileManager.default.createFile(atPath: url.path, contents: nil) else { throw ZipError.invalid }
        handle = try FileHandle(forWritingTo: url)
    }

    deinit { try? handle.close() }

    func add(_ name: String, data: Data) throws {
        try add(name, size: UInt64(data.count), crc: ZipCRC.of(data)) { write in try write(data) }
    }

    func add(_ name: String, file: URL) throws {
        var crc = ZipCRC()
        var size: UInt64 = 0
        try Self.read(file) { chunk in
            crc.update(chunk)
            size += UInt64(chunk.count)
        }
        try add(name, size: size, crc: crc.value) { write in
            var written: UInt64 = 0
            try Self.read(file) { chunk in
                written += UInt64(chunk.count)
                guard written <= size else { throw ZipError.changed }
                try write(chunk)
            }
            guard written == size else { throw ZipError.changed }
        }
    }

    private func add(_ name: String, size: UInt64, crc: UInt32,
                     body: (_ write: (Data) throws -> Void) throws -> Void) throws {
        let nameBytes = Data(name.utf8)
        let large = size >= 0xFFFF_FFFF
        let start = offset
        let far = start >= 0xFFFF_FFFF
        let short = large ? 0xFFFF_FFFF : UInt32(size)

        var local = Data()
        local.le32(0x0403_4b50)
        local.le16(large ? 45 : 20)
        local.le16(0x0800) // UTF-8 names
        local.le16(0) // stored
        local.le16(0) // 00:00
        local.le16(0x21) // 1980-01-01
        local.le32(crc)
        local.le32(short)
        local.le32(short)
        local.le16(UInt16(nameBytes.count))
        local.le16(large ? 20 : 0)
        local.append(nameBytes)
        if large {
            local.le16(1)
            local.le16(16)
            local.le64(size)
            local.le64(size)
        }
        try write(local)
        try body { try self.write($0) }

        var extra = Data()
        if large {
            extra.le64(size)
            extra.le64(size)
        }
        if far { extra.le64(start) }
        var entry = Data()
        entry.le32(0x0201_4b50)
        entry.le16(45)
        entry.le16(large || far ? 45 : 20)
        entry.le16(0x0800)
        entry.le16(0)
        entry.le16(0)
        entry.le16(0x21)
        entry.le32(crc)
        entry.le32(short)
        entry.le32(short)
        entry.le16(UInt16(nameBytes.count))
        entry.le16(extra.isEmpty ? 0 : UInt16(4 + extra.count))
        entry.le16(0) // comment
        entry.le16(0) // disk
        entry.le16(0) // internal attributes
        entry.le32(0) // external attributes
        entry.le32(far ? 0xFFFF_FFFF : UInt32(start))
        entry.append(nameBytes)
        if !extra.isEmpty {
            entry.le16(1)
            entry.le16(UInt16(extra.count))
            entry.append(extra)
        }
        directory.append(entry)
        count += 1
    }

    private func write(_ data: Data) throws {
        try handle.write(contentsOf: data)
        offset += UInt64(data.count)
    }

    func finish() throws {
        let start = offset
        let size = UInt64(directory.count)
        try write(directory)
        directory = Data()
        let zip64 = count >= 0xFFFF || start >= 0xFFFF_FFFF || size >= 0xFFFF_FFFF
        var end = Data()
        if zip64 {
            let record = offset
            end.le32(0x0606_4b50)
            end.le64(44)
            end.le16(45)
            end.le16(45)
            end.le32(0)
            end.le32(0)
            end.le64(count)
            end.le64(count)
            end.le64(size)
            end.le64(start)
            end.le32(0x0706_4b50)
            end.le32(0)
            end.le64(record)
            end.le32(1)
        }
        end.le32(0x0605_4b50)
        end.le16(0)
        end.le16(0)
        end.le16(zip64 ? 0xFFFF : UInt16(count))
        end.le16(zip64 ? 0xFFFF : UInt16(count))
        end.le32(zip64 ? 0xFFFF_FFFF : UInt32(size))
        end.le32(zip64 ? 0xFFFF_FFFF : UInt32(start))
        end.le16(0)
        try write(end)
        try handle.synchronize()
        try handle.close()
    }

    static func read(_ file: URL, _ chunk: (Data) throws -> Void) throws {
        let input = try FileHandle(forReadingFrom: file)
        defer { try? input.close() }
        while let data = try input.read(upToCount: 1024 * 1024), !data.isEmpty {
            try Task.checkCancellation()
            try chunk(data)
        }
    }
}

/// Reads stored and deflated entries of a zip file, Zip64 included, without loading whole entries into memory.
struct ZipReader {
    struct Entry {
        var method: UInt16
        var crc: UInt32
        var compressed, size, offset: UInt64
    }

    let url: URL
    private(set) var entries: [String: Entry] = [:]

    init(_ url: URL) throws {
        self.url = url
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        let length = try handle.seekToEnd()
        let tail = min(length, 22 + 65_535)
        let tailStart = length - tail
        try handle.seek(toOffset: tailStart)
        let end = try handle.read(upToCount: Int(tail)) ?? Data()
        guard end.count >= 22,
              let eocd = stride(from: end.count - 22, through: 0, by: -1).first(where: { end.le32(at: $0) == 0x0605_4b50 })
        else { throw ZipError.invalid }
        var count = UInt64(end.le16(at: eocd + 10))
        var size = UInt64(end.le32(at: eocd + 12))
        var start = UInt64(end.le32(at: eocd + 16))
        if count == 0xFFFF || size == 0xFFFF_FFFF || start == 0xFFFF_FFFF {
            guard tailStart + UInt64(eocd) >= 20 else { throw ZipError.invalid }
            try handle.seek(toOffset: tailStart + UInt64(eocd) - 20)
            guard let locator = try handle.read(upToCount: 20), locator.count == 20,
                  locator.le32(at: 0) == 0x0706_4b50 else { throw ZipError.invalid }
            let recordAt = locator.le64(at: 8)
            guard recordAt + 56 <= length else { throw ZipError.invalid }
            try handle.seek(toOffset: recordAt)
            guard let record = try handle.read(upToCount: 56), record.count == 56,
                  record.le32(at: 0) == 0x0606_4b50 else { throw ZipError.invalid }
            count = record.le64(at: 32)
            size = record.le64(at: 40)
            start = record.le64(at: 48)
        }
        guard count <= 1_000_000, size <= 256 * 1024 * 1024, start <= length, size <= length - start
        else { throw ZipError.invalid }
        try handle.seek(toOffset: start)
        let directory = try handle.read(upToCount: Int(size)) ?? Data()
        guard directory.count == Int(size) else { throw ZipError.invalid }
        var at = 0
        var index: UInt64 = 0
        while index < count {
            index += 1
            guard at + 46 <= directory.count, directory.le32(at: at) == 0x0201_4b50 else { throw ZipError.invalid }
            let method = directory.le16(at: at + 10)
            let crc = directory.le32(at: at + 16)
            var compressed = UInt64(directory.le32(at: at + 20))
            var entrySize = UInt64(directory.le32(at: at + 24))
            let nameLength = Int(directory.le16(at: at + 28))
            let extraLength = Int(directory.le16(at: at + 30))
            let commentLength = Int(directory.le16(at: at + 32))
            var offset = UInt64(directory.le32(at: at + 42))
            let nameStart = at + 46
            let extraEnd = nameStart + nameLength + extraLength
            guard extraEnd + commentLength <= directory.count else { throw ZipError.invalid }
            let first = directory.startIndex + nameStart
            let name = String(decoding: directory[first..<(first + nameLength)], as: UTF8.self)
            var field = nameStart + nameLength
            while field + 4 <= extraEnd {
                let id = directory.le16(at: field)
                let fieldLength = Int(directory.le16(at: field + 2))
                var value = field + 4
                let fieldEnd = min(extraEnd, value + fieldLength)
                if id == 1 {
                    if entrySize == 0xFFFF_FFFF, value + 8 <= fieldEnd {
                        entrySize = directory.le64(at: value)
                        value += 8
                    }
                    if compressed == 0xFFFF_FFFF, value + 8 <= fieldEnd {
                        compressed = directory.le64(at: value)
                        value += 8
                    }
                    if offset == 0xFFFF_FFFF, value + 8 <= fieldEnd { offset = directory.le64(at: value) }
                }
                field += 4 + fieldLength
            }
            guard offset < length else { throw ZipError.invalid }
            entries[name] = Entry(method: method, crc: crc, compressed: compressed, size: entrySize, offset: offset)
            at = extraEnd + commentLength
        }
    }

    func data(_ name: String, limit: Int) throws -> Data? {
        guard let entry = entries[name] else { return nil }
        guard entry.size <= UInt64(limit) else { throw ZipError.invalid }
        var result = Data()
        try read(entry) { result.append($0) }
        return result
    }

    /// Writes an entry to `target`. False when the copy has no such entry.
    func extract(_ name: String, to target: URL) throws -> Bool {
        guard let entry = entries[name] else { return false }
        guard FileManager.default.createFile(atPath: target.path, contents: nil) else { throw ZipError.invalid }
        let output = try FileHandle(forWritingTo: target)
        defer { try? output.close() }
        try read(entry) { try output.write(contentsOf: $0) }
        return true
    }

    private func read(_ entry: Entry, _ chunk: @escaping (Data) throws -> Void) throws {
        let input = try FileHandle(forReadingFrom: url)
        defer { try? input.close() }
        try input.seek(toOffset: entry.offset)
        guard let header = try input.read(upToCount: 30), header.count == 30, header.le32(at: 0) == 0x0403_4b50
        else { throw ZipError.invalid }
        try input.seek(toOffset: entry.offset + 30 + UInt64(header.le16(at: 26)) + UInt64(header.le16(at: 28)))
        var crc = ZipCRC()
        var produced: UInt64 = 0
        func emit(_ data: Data) throws {
            produced += UInt64(data.count)
            guard produced <= entry.size else { throw ZipError.invalid }
            crc.update(data)
            try chunk(data)
        }
        switch entry.method {
        case 0:
            var left = entry.compressed
            while left > 0 {
                try Task.checkCancellation()
                guard let data = try input.read(upToCount: Int(min(left, 1024 * 1024))), !data.isEmpty
                else { throw ZipError.invalid }
                left -= UInt64(data.count)
                try emit(data)
            }
        case 8:
            try Self.inflateEntry(input, compressed: entry.compressed, emit)
        default:
            throw ZipError.unsupported
        }
        guard produced == entry.size, crc.value == entry.crc else { throw ZipError.invalid }
    }

    private static func inflateEntry(_ input: FileHandle, compressed: UInt64, _ emit: (Data) throws -> Void) throws {
        var stream = z_stream()
        guard inflateInit2_(&stream, -MAX_WBITS, ZLIB_VERSION, Int32(MemoryLayout<z_stream>.size)) == Z_OK
        else { throw ZipError.invalid }
        defer { inflateEnd(&stream) }
        var left = compressed
        var output = [UInt8](repeating: 0, count: 256 * 1024)
        var done = false
        while !done {
            try Task.checkCancellation()
            guard left > 0, let data = try input.read(upToCount: Int(min(left, 256 * 1024))), !data.isEmpty
            else { throw ZipError.invalid }
            left -= UInt64(data.count)
            try data.withUnsafeBytes { bytes in
                stream.next_in = UnsafeMutablePointer(mutating: bytes.bindMemory(to: UInt8.self).baseAddress!)
                stream.avail_in = UInt32(data.count)
                repeat {
                    let capacity = output.count
                    let block = output.withUnsafeMutableBufferPointer { out -> (Int32, Int) in
                        stream.next_out = out.baseAddress
                        stream.avail_out = UInt32(capacity)
                        let status = inflate(&stream, Z_NO_FLUSH)
                        return (status, capacity - Int(stream.avail_out))
                    }
                    guard block.0 == Z_OK || block.0 == Z_STREAM_END || (block.0 == Z_BUF_ERROR && block.1 == 0)
                    else { throw ZipError.invalid }
                    if block.1 > 0 { try emit(Data(output[0..<block.1])) }
                    if block.0 == Z_STREAM_END {
                        done = true
                        break
                    }
                    if block.0 == Z_BUF_ERROR { break }
                } while stream.avail_in > 0 || stream.avail_out == 0
            }
        }
    }
}

private extension Data {
    mutating func le16(_ value: UInt16) {
        append(UInt8(truncatingIfNeeded: value))
        append(UInt8(truncatingIfNeeded: value >> 8))
    }

    mutating func le32(_ value: UInt32) {
        for shift in stride(from: 0, to: 32, by: 8) { append(UInt8(truncatingIfNeeded: value >> shift)) }
    }

    mutating func le64(_ value: UInt64) {
        for shift in stride(from: 0, to: 64, by: 8) { append(UInt8(truncatingIfNeeded: value >> shift)) }
    }

    func le16(at index: Int) -> UInt16 {
        UInt16(self[startIndex + index]) | UInt16(self[startIndex + index + 1]) << 8
    }

    func le32(at index: Int) -> UInt32 {
        UInt32(le16(at: index)) | UInt32(le16(at: index + 2)) << 16
    }

    func le64(at index: Int) -> UInt64 {
        UInt64(le32(at: index)) | UInt64(le32(at: index + 4)) << 32
    }
}
