import Darwin
import Foundation

extension DeviceMember {
    func endpoint(for group: Pairing, extraAddresses: [String] = []) -> Pairing {
        let localAddrs = addrs.filter { Subnet.parse($0).map(Subnet.local) == true }
        let fallback = id == group.fingerprint ? group.addresses : []
        let combined = unique(extraAddresses + localAddrs + fallback)
        return Pairing(fingerprint: id, port: (1...65535).contains(port) ? port : 47615, deviceID: group.deviceID,
                       pcName: name.v, addresses: combined,
                       storageID: group.storageID, group: true, authorizationID: group.authorizationID)
    }
}

extension LAN {
    @discardableResult
    func exchangeDevices(_ store: GroupStore, force: Bool = false,
                         isCurrent: (() -> Bool)? = nil) async throws -> DeviceList {
        let credentials = try await sessionCredentials()
        let list = try store.load()
        guard force || list.digest != credentials.members || list.accountDigest != credentials.accounts || list.hub?.name != credentials.hub else { return list }
        return try await sendDevices(list, store: store, isCurrent: isCurrent)
    }

    func sendDevices(_ proposed: DeviceList, store: GroupStore, leaving: Bool = false,
                     isCurrent: (() -> Bool)? = nil) async throws -> DeviceList {
        let check = isCurrent ?? { self.pairing.matchesConnection(PairingStore.load()) }
        let own = try PhoneIdentity.load().id
        let allowed = proposed.records[pairing.fingerprint]?.live == true && proposed.records[own]?.live == true &&
            !proposed.setAside(pairing.fingerprint, own: own) && !proposed.awaitsKey
        let exchange = DeviceExchange(members: proposed.wire, accounts: proposed.accounts, hub: allowed ? proposed.hub : nil)
        let data = try await payload("mesh/members", method: "POST", body: JSONEncoder().encode(exchange))
        let response = try JSONDecoder().decode(DeviceExchange.self, from: data)
        try Task.checkCancellation()
        let list = try store.change { current in
            guard check() else { throw CancellationError() }
            current.merge(response.members, sender: pairing.fingerprint)
            current.mergeMetadata(accounts: response.accounts, hub: response.hub, sender: pairing.fingerprint, own: own)
        }
        if !leaving, let own = pairing.deviceID, list.records[own]?.live != true {
            throw LANError(status: 401, code: "removed")
        }
        return list
    }

    private struct DeviceExchange: Codable {
        var members: [DeviceMember]
        var accounts: [String: DeviceAccount]?
        var hub: GroupHubKey?
    }
}

enum GroupSync {
    private struct Ack: Decodable { var cursor: String; var want: [String] }
    private struct Resume: Decodable { var have: Int64 }

    static func firstComputer(_ pairing: Pairing, preferred: String? = nil) async throws -> LAN {
        if pairing.group != true { return try await Discovery().connect(pairing, name: SharedConfig.deviceName).0 }
        let list = try GroupStore(disk: Disk(pairing: pairing)).load()
        let computers = list.dialableComputers.filter { preferred == nil || $0.id == preferred }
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

    static func sync(_ store: LibraryStore, with lan: LAN, isCurrent: (() -> Bool)? = nil) async throws -> Bool {
        let check = isCurrent ?? { lan.pairing.matchesConnection(PairingStore.load()) }
        // The app and extension may run simultaneously. A computer's pull and push streams have one writer.
        let id = lan.pairing.fingerprint
        let fd = open(store.disk.root.appendingPathComponent("sync-\(id).lock").path, O_CREAT | O_RDWR, 0o600)
        guard fd >= 0 else { throw LANError(status: 0, code: "storage") }
        defer { close(fd) }
        guard flock(fd, LOCK_EX | LOCK_NB) == 0 else { return false }
        try store.migrate()
        try store.askAgainForKeys(id)
        var changed = false
        var more = true
        while more {
            let since = try store.progress(id).pull
            let data = try await lan.data("peer/library", query: since.map { ["since": $0] } ?? [:])
            let page = try JSONDecoder().decode(LibraryPage.self, from: data)
            try ensureCurrent(check)
            guard !page.more || page.cursor != since else { throw LANError(status: 0, code: "invalid_cursor") }
            if try store.apply(page, from: id, since: since) { changed = true }
            more = page.more
        }
        let sent = try store.progress(id).pushed
        var rest = try store.outgoing(after: sent)
        let revision = rest.revision
        var told = 0
        let encoder = JSONEncoder()
        while !rest.isEmpty {
            let first = told == 0
            let (collections, items) = try store.nextPage(&rest)
            if collections.isEmpty, items.isEmpty { continue }
            told += collections.count + items.count
            let page = LibraryPage(cursor: "\(store.replica).\(revision).\(told)", full: sent == 0 && first,
                more: !rest.isEmpty, collections: collections, items: items)
            let data = try await lan.payload("peer/library", method: "POST", body: encoder.encode(page))
            let ack = try JSONDecoder().decode(Ack.self, from: data)
            try ensureCurrent(check)
            let wants = Set(ack.want.filter { matches($0, #"^[0-9a-f]{64}$"#) })
            try store.changeProgress(id) { $0.wants.formUnion(wants) }
        }
        if !rest.withoutKeys { try store.changeProgress(id) { $0.pushed = revision } }
        for hash in try store.progress(id).wants.sorted() {
            let pending = store.awaiting(hash)
            let file = FileManager.default.fileExists(atPath: pending.path) ? pending : store.blob(hash)
            guard FileManager.default.fileExists(atPath: file.path) else { continue }
            do {
                try await upload(hash, file: file, via: lan)
                try ensureCurrent(check)
                try store.confirm(hash)
                try store.changeProgress(id) { $0.wants.remove(hash) }
            } catch let error as LANError where [403, 404, 405, 413, 422].contains(error.status) {
                // Another computer may accept this file, or a later edit may make it available again.
                continue
            }
        }
        // A file added here stays until a computer has shown that it has all of it. Not asking for it is no proof:
        // it can be over that computer's limit, or the collection private there.
        for item in try store.unsent() {
            guard let content = item.content?.v, let hash = content.hash else { continue }
            let file = store.awaiting(hash)
            let page = LibraryPage(cursor: "\(store.replica).\(revision).0", full: false, more: false,
                                   collections: [], items: [item])
            do {
                let data = try await lan.payload("peer/library", method: "POST", body: encoder.encode(page))
                if try JSONDecoder().decode(Ack.self, from: data).want.contains(hash) {
                    try await upload(hash, file: file, via: lan)
                } else {
                    let last = max(0, (content.size ?? fileSize(file)) - 1)
                    try await lan.data("peer/blob/\(hash)", query: ["item": item.uid, "offset": String(last)])
                }
                try ensureCurrent(check)
                try store.confirm(hash)
            } catch let error as LANError where [400, 403, 404, 405, 413, 416, 422].contains(error.status) {
                continue
            }
        }
        return changed
    }

    private static func ensureCurrent(_ check: () -> Bool) throws {
        try Task.checkCancellation()
        guard check() else { throw CancellationError() }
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
        try await download(clip.syncUID ?? clip.id, hash: hash, size: clip.size, store: store, computers: computers)
    }

    static func download(_ uid: String, hash: String, size: Int64, store: LibraryStore, computers: [LAN]) async throws -> URL {
        let target = store.blob(hash)
        let pending = store.awaiting(hash)
        let files = FileManager.default
        if files.fileExists(atPath: target.path) { return target }
        if files.fileExists(atPath: pending.path) { return pending }
        let partial = store.disk.root.appendingPathComponent("partials").appendingPathComponent("blob-\(hash)")
        try files.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
        func verified() -> Bool {
            guard let digest = try? fileDigest(partial) else { return false }
            return digest.size == size && digest.sha == hash
        }
        for lan in computers {
            do {
                if !verified() {
                    var offset = fileSize(partial)
                    if offset >= size {
                        try? files.removeItem(at: partial)
                        offset = 0
                    }
                    let query = ["item": uid]
                    do {
                        try await lan.download("peer/blob/\(hash)", query: query,
                                               to: partial, offset: offset, etag: hash, expectedSize: size)
                    } catch let error as LANError where error.status == 416 && offset > 0 {
                        try? files.removeItem(at: partial)
                        try await lan.download("peer/blob/\(hash)", query: query,
                                               to: partial, offset: 0, etag: hash, expectedSize: size)
                    }
                }
                guard verified() else {
                    try? files.removeItem(at: partial)
                    throw LANError(status: 0, code: "integrity")
                }
                do { try files.moveItem(at: partial, to: target) }
                catch { if !files.fileExists(atPath: target.path) { throw error } }
                return target
            } catch let error as LANError where error.code == "removed" || error.code == "storage" { throw error }
            catch { try Task.checkCancellation() }
        }
        throw LANError(status: 0, code: "offline")
    }
}
