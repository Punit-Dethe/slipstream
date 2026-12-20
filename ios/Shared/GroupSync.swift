import Darwin
import Foundation

extension DeviceMember {
    func endpoint(for group: Pairing) -> Pairing {
        Pairing(fingerprint: id, port: (1...65535).contains(port) ? port : 47615, deviceID: group.deviceID,
                pcName: name.v, addresses: addrs.filter { Subnet.parse($0).map(Subnet.local) == true },
                storageID: group.storageID, group: true, authorizationID: group.authorizationID)
    }
}

extension LAN {
    @discardableResult
    func exchangeDevices(_ store: GroupStore, force: Bool = false) async throws -> DeviceList {
        let credentials = try await sessionCredentials()
        let list = try store.load()
        guard force || list.digest != credentials.members else { return list }
        return try await sendDevices(list, store: store)
    }

    func sendDevices(_ proposed: DeviceList, store: GroupStore, leaving: Bool = false) async throws -> DeviceList {
        let data = try await payload("mesh/members", method: "POST", body: JSONEncoder().encode(DeviceExchange(members: proposed.wire)))
        let response = try JSONDecoder().decode(DeviceExchange.self, from: data)
        try Task.checkCancellation()
        let list = try store.change { current in
            guard pairing.matchesConnection(PairingStore.load()) else { throw CancellationError() }
            current.merge(response.members, sender: pairing.fingerprint)
        }
        if !leaving, let own = pairing.deviceID, list.records[own]?.live != true {
            throw LANError(status: 401, code: "removed")
        }
        return list
    }

    private struct DeviceExchange: Codable { var members: [DeviceMember] }
}

enum GroupSync {
    private struct Ack: Decodable { var cursor: String; var want: [String] }
    private struct Resume: Decodable { var have: Int64 }

    static func firstComputer(_ pairing: Pairing, preferred: String? = nil) async throws -> LAN {
        if pairing.group != true { return try await Discovery().connect(pairing, name: SharedConfig.deviceName).0 }
        let list = try GroupStore(disk: Disk(pairing: pairing)).load()
        let computers = list.computers.filter { preferred == nil || $0.id == preferred }
        let name = SharedConfig.deviceName
        return try await withThrowingTaskGroup(of: LAN?.self) { group in
            for device in computers {
                group.addTask {
                    do { return try await Discovery().connect(device.endpoint(for: pairing), name: name).0 }
                    catch let error as LANError where error.code == "removed" { throw error }
                    catch { return nil }
                }
            }
            while let result = try await group.next() {
                if let result {
                    group.cancelAll()
                    return result
                }
            }
            throw LANError(status: 0, code: "offline")
        }
    }

    static func sync(_ store: LibraryStore, with lan: LAN) async throws -> Bool {
        // The app and extension may run simultaneously. A computer's pull and push streams have one writer.
        let id = lan.pairing.fingerprint
        let fd = open(store.disk.root.appendingPathComponent("sync-\(id).lock").path, O_CREAT | O_RDWR, 0o600)
        guard fd >= 0 else { throw LANError(status: 0, code: "storage") }
        defer { close(fd) }
        guard flock(fd, LOCK_EX | LOCK_NB) == 0 else { return false }
        try store.migrate()
        var changed = false
        var more = true
        while more {
            let since = try store.progress(id).pull
            let data = try await lan.data("peer/library", query: since.map { ["since": $0] } ?? [:])
            let page = try JSONDecoder().decode(LibraryPage.self, from: data)
            try current(lan)
            guard !page.more || page.cursor != since else { throw LANError(status: 0, code: "invalid_cursor") }
            if try store.apply(page, from: id, since: since) { changed = true }
            more = page.more
        }
        let sent = try store.progress(id).pushed
        let (revision, collections, items) = try store.outgoing(after: sent)
        var collectionOffset = 0
        var itemOffset = 0
        while collectionOffset < collections.count || itemOffset < items.count {
            let collectionEnd = min(collectionOffset + 500, collections.count)
            let count = 500 - (collectionEnd - collectionOffset)
            var itemEnd = itemOffset
            var bytes = 0
            while itemEnd < min(itemOffset + count, items.count) {
                let size = try JSONEncoder().encode(items[itemEnd]).count
                if itemEnd > itemOffset, bytes + size > 4 * 1024 * 1024 { break }
                bytes += size
                itemEnd += 1
            }
            let cursor = "\(store.replica).\(revision).\(collectionEnd + itemEnd)"
            let page = LibraryPage(cursor: cursor, full: sent == 0 && collectionOffset == 0 && itemOffset == 0,
                more: collectionEnd < collections.count || itemEnd < items.count,
                collections: Array(collections[collectionOffset..<collectionEnd]), items: Array(items[itemOffset..<itemEnd]))
            let data = try await lan.payload("peer/library", method: "POST", body: JSONEncoder().encode(page))
            let ack = try JSONDecoder().decode(Ack.self, from: data)
            try current(lan)
            let wants = Set(ack.want.filter { matches($0, #"^[0-9a-f]{64}$"#) })
            try store.changeProgress(id) { $0.wants.formUnion(wants) }
            let advertised = Set(page.items.compactMap { $0.content?.v.hash })
            for hash in advertised.subtracting(wants) { try store.confirm(hash) }
            collectionOffset = collectionEnd
            itemOffset = itemEnd
        }
        try store.changeProgress(id) { $0.pushed = revision }
        for hash in try store.progress(id).wants.sorted() {
            let pending = store.awaiting(hash)
            let file = FileManager.default.fileExists(atPath: pending.path) ? pending : store.blob(hash)
            guard FileManager.default.fileExists(atPath: file.path) else { continue }
            do {
                try await upload(hash, file: file, via: lan)
                try current(lan)
                try store.confirm(hash)
                try store.changeProgress(id) { $0.wants.remove(hash) }
            } catch let error as LANError where [403, 404, 413, 422].contains(error.status) {
                // Another computer may accept this file, or a later edit may make it available again.
                continue
            }
        }
        return changed
    }

    private static func current(_ lan: LAN) throws {
        try Task.checkCancellation()
        guard lan.pairing.matchesConnection(PairingStore.load()) else {
            throw CancellationError()
        }
    }

    private static func upload(_ hash: String, file: URL, via lan: LAN) async throws {
        let size = fileSize(file)
        let fragment = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: fragment) }
        var offset: Int64 = 0
        for _ in 0..<8 {
            try Task.checkCancellation()
            if offset > 0 { try Transfers.copyTail(file, to: fragment, offset: offset) }
            let response = try await lan.uploadResponse("peer/blob/\(hash)", method: "PUT",
                query: ["size": String(size), "offset": String(offset)], file: offset == 0 ? file : fragment,
                size: size - offset, mime: "application/octet-stream", allowConflict: true)
            if response.status == 200 || response.status == 204 { return }
            guard let next = try? JSONDecoder().decode(Resume.self, from: response.data).have,
                  next != offset, (0...size).contains(next) else { break }
            offset = next
        }
        throw LANError(status: 0, code: "incomplete_upload")
    }

    static func download(_ clip: Clip, hash: String, store: LibraryStore, computers: [LAN]) async throws -> URL {
        let target = store.blob(hash)
        let pending = store.awaiting(hash)
        let files = FileManager.default
        if files.fileExists(atPath: target.path) { return target }
        if files.fileExists(atPath: pending.path) { return pending }
        let partial = store.disk.root.appendingPathComponent("partials").appendingPathComponent("blob-\(hash)")
        try files.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
        func verified() -> Bool {
            guard let digest = try? fileDigest(partial) else { return false }
            return digest.size == clip.size && digest.sha == hash
        }
        for lan in computers {
            do {
                if !verified() {
                    var offset = fileSize(partial)
                    if offset >= clip.size {
                        try? files.removeItem(at: partial)
                        offset = 0
                    }
                    try await lan.download("peer/blob/\(hash)", query: ["item": clip.syncUID ?? clip.id],
                                           to: partial, offset: offset, etag: hash, expectedSize: clip.size)
                }
                guard verified() else {
                    try? files.removeItem(at: partial)
                    throw LANError(status: 0, code: "integrity")
                }
                do { try files.moveItem(at: partial, to: target) }
                catch { if !files.fileExists(atPath: target.path) { throw error } }
                return target
            } catch let error as LANError where error.code == "removed" { throw error }
            catch { try Task.checkCancellation() }
        }
        throw LANError(status: 0, code: "offline")
    }
}
