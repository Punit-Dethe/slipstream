import Darwin
import Foundation
import UniformTypeIdentifiers

private struct UploadPlan: Decodable {
    struct Want: Decodable {
        var id: String
        var offset: Int64
    }
    var have: [String]
    var want: [Want]
}

private struct Receipt: Decodable {
    var stored: Bool?
    var have: Int64?
}

struct TransferProgress: Identifiable {
    var id: String
    var title: String
    var fraction: Double?
}

enum Transfers {
    // The extension and app share the same FIFO and never drain it concurrently.
    static func drain(_ disk: Disk, over lan: LAN, isCurrent: () -> Bool = { true },
                      progress: (TransferProgress?) -> Void = { _ in }) async throws -> [String] {
        guard let lock = disk.drainLock() else { return [] }
        defer { close(lock); progress(nil) }
        var failures: [String] = []
        for var job in try disk.queued() {
            try Task.checkCancellation()
            guard isCurrent() else { throw CancellationError() }
            if let computer = job.computer, computer != lan.pairing.fingerprint { continue }
            if lan.pairing.group == true {
                guard job.category == nil, job.mutation == nil else { continue }
                if job.computer == nil {
                    job.computer = lan.pairing.fingerprint
                    try JSONEncoder().encode(job).write(to: disk.jobDirectory(job.id).appendingPathComponent("job.json"), options: .atomic)
                }
            }
            var destination = job.category
            if let mutation = job.mutation {
                let body = try mutation.body.flatMap { try JSONSerialization.jsonObject(with: $0) as? [String: Any] }
                do {
                    let response = try await lan.data(mutation.path, method: "POST", json: body)
                    if !job.items.isEmpty {
                        destination = try JSONDecoder().decode(Category.self, from: response).id
                    }
                } catch let error as LANError where error.permanent {
                    failures.append(error.localizedDescription)
                    try FileManager.default.removeItem(at: disk.jobDirectory(job.id))
                    continue
                }
            }
            if !job.items.isEmpty {
                var files: [JobItem] = []
                var done: Int64 = 0
                let total = job.items.reduce(Int64(0)) { $0 + max(1, $1.size) }
                func report(_ item: JobItem? = nil) {
                    if let item { done += max(1, item.size) }
                    progress(TransferProgress(id: job.id, title: job.category == nil ? "Sending to computer" : "Adding to collection",
                                              fraction: Double(done) / Double(max(1, total))))
                }
                report()
                for item in job.items {
                    do {
                        if let category = destination {
                            try await add(item, category: category, disk: disk, job: job, lan: lan)
                        } else if let text = item.text, lan.quickText {
                            var payload: [String: Any] = ["client_id": item.id, "text": text, "kind": normalizedShare(text).kind]
                            payload.merge(job.batch?.json ?? [:]) { _, new in new }
                            do {
                                let response = try await lan.data("quick", method: "POST", json: payload)
                                guard try JSONDecoder().decode(Receipt.self, from: response).stored == true else {
                                    throw LANError(status: 0, code: "invalid_receipt")
                                }
                            } catch let error as LANError where [400, 404, 413].contains(error.status) {
                                files.append(item)
                                continue
                            }
                        } else {
                            files.append(item)
                            continue
                        }
                    } catch let error as LANError where error.permanent {
                        failures.append(error.localizedDescription)
                    }
                    report(item)
                }
                if !files.isEmpty {
                    let plan = try await plan(files, job: job, lan: lan)
                    for item in files {
                        if !plan.have.contains(item.id) {
                            guard let want = plan.want.first(where: { $0.id == item.id }) else {
                                throw LANError(status: 0, code: "invalid_plan")
                            }
                            do {
                                try await sendFile(item, offset: want.offset, disk: disk, job: job, lan: lan)
                            } catch let error as LANError where error.permanent {
                                failures.append(error.localizedDescription)
                            }
                        }
                        report(item)
                    }
                }
            }
            try FileManager.default.removeItem(at: disk.jobDirectory(job.id))
        }
        return failures
    }

    private static func plan(_ items: [JobItem], job: Job, lan: LAN) async throws -> UploadPlan {
        var body: [String: Any] = ["items": items.map { item -> [String: Any] in
            ["id": item.id, "sha256": item.sha256, "size": item.size, "delivery": "quick", "client_id": item.id]
        }]
        if let batch = job.batch {
            body["batch"] = ["id": batch.id, "total_items": batch.total_items, "total_bytes": batch.total_bytes]
        }
        return try JSONDecoder().decode(UploadPlan.self, from: await lan.data("plan", method: "POST", json: body))
    }

    private static func add(_ item: JobItem, category: String, disk: Disk, job: Job, lan: LAN) async throws {
        if let text = item.text {
            try await lan.data("shelf/items", method: "POST", json: [
                "client_id": item.id, "category": category, "kind": normalizedShare(text).kind, "text": text
            ])
        } else {
            let query = [
                "client_id": item.id, "category": category, "kind": item.mime.hasPrefix("image/") ? "image" : "file",
                "name": item.name
            ]
            _ = try await lan.upload("shelf/items", method: "POST", query: query,
                                     file: disk.jobDirectory(job.id).appendingPathComponent(item.id),
                                     size: item.size, mime: item.mime)
        }
    }

    private static func sendFile(_ item: JobItem, offset initial: Int64, disk: Disk, job: Job, lan: LAN) async throws {
        let source = disk.jobDirectory(job.id).appendingPathComponent(item.id)
        var offset = initial
        for _ in 0..<4 {
            guard (0...item.size).contains(offset) else { throw LANError(status: 0, code: "invalid_offset") }
            let slice = source.appendingPathExtension("resume")
            defer { try? FileManager.default.removeItem(at: slice) }
            if offset > 0 { try copyTail(source, to: slice, offset: offset) }
            var query = [
                "delivery": "quick", "client_id": item.id, "size": String(item.size), "offset": String(offset), "name": item.name
            ]
            query.merge(job.batch?.fields ?? [:]) { _, new in new }
            do {
                let response = try await lan.upload("file/\(item.sha256)", method: "PUT", query: query,
                                                   file: offset == 0 ? source : slice, size: item.size - offset,
                                                   mime: "application/octet-stream")
                let receipt = try JSONDecoder().decode(Receipt.self, from: response)
                if receipt.stored != nil { return }
                guard let have = receipt.have, have != offset else { break }
                offset = have
            } catch let error as LANError where error.status == 409 {
                let fresh = try await plan([item], job: job, lan: lan)
                if fresh.have.contains(item.id) { return }
                guard let next = fresh.want.first?.offset, next != offset else { throw error }
                offset = next
            }
        }
        throw LANError(status: 0, code: "incomplete_upload")
    }

    static func copyTail(_ source: URL, to target: URL, offset: Int64) throws {
        try Data().write(to: target, options: .atomic)
        let input = try FileHandle(forReadingFrom: source)
        defer { try? input.close() }
        let output = try FileHandle(forWritingTo: target)
        defer { try? output.close() }
        try input.seek(toOffset: UInt64(offset))
        while let data = try input.read(upToCount: 64 * 1024), !data.isEmpty {
            try Task.checkCancellation()
            try output.write(contentsOf: data)
        }
    }
}

struct BatchProgress {
    private var entries: [String: [String: Int64]] = [:]

    mutating func before(_ item: OutboxItem, legacy: Batch?) -> TransferProgress {
        let batch = item.batch ?? legacy
        let id = batch?.id ?? item.id
        let done = entries[id] ?? [:]
        let expectedBytes = batch?.total_bytes ?? item.size
        let expectedItems = batch?.total_items ?? 1
        let fraction = expectedBytes > 0
            ? Double(done.values.reduce(0, +)) / Double(expectedBytes)
            : Double(done.count) / Double(expectedItems)
        return TransferProgress(id: id, title: batch == nil ? "Receiving from computer" : "Receiving files from computer",
                                fraction: min(1, fraction))
    }

    mutating func finish(_ item: OutboxItem, legacy: Batch?) {
        let batch = item.batch ?? legacy
        let id = batch?.id ?? item.id
        entries[id, default: [:]][item.id] = item.size
        if entries[id]?.count == (batch?.total_items ?? 1) { entries[id] = nil }
    }
}

enum Receiver {
    // The durable receipt is written before ACK, so a lost response only repeats the ACK.
    static func receive(_ item: OutboxItem, disk: Disk, lan: LAN) async throws -> Received {
        guard item.kind == "file" else { return Received(item: item) }
        var name = safeName(item.name)
        if (name as NSString).pathExtension.isEmpty,
           let mime = item.mime, let ext = UTType(mimeType: mime)?.preferredFilenameExtension { name += "." + ext }
        let entry = Received(item: item, filename: name)
        guard let final = disk.receivedFile(entry) else { throw LANError(status: 0, code: "storage") }
        let partial = disk.root.appendingPathComponent("partials").appendingPathComponent(item.id)
        let path = "outbox/\(item.id)"
        func valid(_ file: URL) throws -> Bool {
            guard FileManager.default.fileExists(atPath: file.path), fileSize(file) == item.size else { return false }
            guard let digest = item.digest else { return true }
            return try fileDigest(file).sha == digest
        }
        if try valid(final) { return entry }
        var offset = fileSize(partial)
        if offset >= item.size, try !valid(partial) {
            try? FileManager.default.removeItem(at: partial)
            offset = 0
        }
        if try !valid(partial) {
            let free = try disk.root.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey])
                .volumeAvailableCapacityForImportantUsage
            if let free, free - 128 * 1024 * 1024 < item.size - offset { throw LANError(status: 0, code: "storage") }
            do {
                try await lan.download(path, to: partial, offset: offset, etag: item.digest, expectedSize: item.size)
            } catch let error as LANError where error.status == 416 && offset > 0 {
                try await lan.download(path, to: partial, expectedSize: item.size)
            }
        }
        guard try valid(partial) else {
            try? FileManager.default.removeItem(at: partial)
            throw LANError(status: 0, code: "integrity")
        }
        try FileManager.default.createDirectory(at: final.deletingLastPathComponent(), withIntermediateDirectories: true)
        if FileManager.default.fileExists(atPath: final.path) {
            _ = try FileManager.default.replaceItemAt(final, withItemAt: partial)
        } else {
            try FileManager.default.moveItem(at: partial, to: final)
        }
        return entry
    }
}
