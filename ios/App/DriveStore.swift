import Foundation

struct DriveObject: Codable, Equatable {
    var id: String
    var appProperties: [String: String]?
    var trashed: Bool?
    var ownedByMe: Bool?
    var mimeType, size, modifiedTime, sha256Checksum: String?
    var key: String? { appProperties?["s"] == "slipstream-v1" ? appProperties?["k"] : nil }
    var bytes: Int64? { size.flatMap(Int64.init) }
    var live: Bool { trashed != true }
    var backup: Bool {
        mimeType != "application/vnd.google-apps.folder" &&
            (key == "@readme" || key?.hasPrefix("slipstream/v1/") == true)
    }
}

private final class DriveRedirects: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

actor DriveStore {
    struct SessionStorage {
        var read: (String) throws -> String?
        var save: (String, String) throws -> Void
        var remove: (String) throws -> Void

        static let keychain = Self(
            read: { try CloudKeychain.read("upload-" + $0).flatMap { String(data: $0, encoding: .utf8) } },
            save: { try CloudKeychain.save(Data($1.utf8), as: "upload-" + $0) },
            remove: { try CloudKeychain.remove("upload-" + $0) }
        )
    }

    struct Account: Codable, CustomReflectable {
        let id, email, refresh: String
        var customMirror: Mirror { Mirror(self, unlabeledChildren: [String]()) }
    }

    private struct Tokens: Decodable {
        let access_token: String
        let refresh_token, scope: String?
        let expires_in: Double
    }

    private struct About: Decodable {
        struct User: Decodable { let emailAddress, permissionId: String }
        struct Quota: Decodable { let usage: String; let limit: String? }
        let user: User?
        let storageQuota: Quota?
    }

    private struct Page: Decodable {
        struct Change: Decodable { let fileId: String; let removed: Bool?; let file: DriveObject? }
        let files: [DriveObject]?
        let changes: [Change]?
        let nextPageToken, newStartPageToken, startPageToken: String?
        let incompleteSearch: Bool?
    }

    private struct Upload: Codable {
        let id, sha: String
        var started = false
    }

    static let credential = "account"
    static let smallUpload: Int64 = 5 * 1024 * 1024
    static let uploadChunk: Int64 = 4 * 1024 * 1024
    static let downloadRange: Int64 = 16 * 1024 * 1024
    static let fields = "id,appProperties,trashed,mimeType,size,modifiedTime,sha256Checksum"
    private static let api = "https://www.googleapis.com/drive/v3/"
    private static let uploadAPI = "https://www.googleapis.com/upload/drive/v3/files"
    private static let folderType = "application/vnd.google-apps.folder"

    private let client: String
    private let session: URLSession
    private let saveCredentials: (Account) throws -> Void
    private let uploadSessions: SessionStorage
    private let retryScale: Double
    private var account: Account?
    private var access: (value: String, expiry: Date)?
    private var refresh: (id: UUID, task: Task<String, Error>)?
    private var cachedFolder: String?
    private var openingFolder: Task<String, Error>?
    private var ids: [String] = []
    private var reservingIDs: (id: UUID, task: Task<[String], Error>)?
    private var generation = 0

    init(client: String, account: Account?, configuration: URLSessionConfiguration = .ephemeral,
         uploadSessions: SessionStorage = .keychain,
         saveCredentials: @escaping (Account) throws -> Void = {
             try CloudKeychain.save(JSONEncoder().encode($0), as: DriveStore.credential)
         },
         retryScale: Double = 1) {
        self.client = client
        self.account = account
        self.saveCredentials = saveCredentials
        self.uploadSessions = uploadSessions
        self.retryScale = retryScale
        configuration.timeoutIntervalForRequest = 20
        configuration.urlCache = nil
        session = URLSession(configuration: configuration, delegate: DriveRedirects(), delegateQueue: nil)
    }

    deinit { session.invalidateAndCancel() }

    static func savedAccount() throws -> Account? {
        try CloudKeychain.read(credential).map { try JSONDecoder().decode(Account.self, from: $0) }
    }

    /// Drop resumable sessions and the indexes that referred to them when replacing a library.
    static func discardLocalBackup(in library: URL, sessions: SessionStorage = .keychain) throws {
        let files = FileManager.default
        let folders = try files.contentsOfDirectory(at: library, includingPropertiesForKeys: [.isDirectoryKey])
        for folder in folders where folder.lastPathComponent.hasPrefix("drive-") {
            guard try folder.resourceValues(forKeys: [.isDirectoryKey]).isDirectory == true else { continue }
            let entries = try files.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)
            for entry in entries where entry.lastPathComponent.hasPrefix("upload-") {
                let data = try Data(contentsOf: entry)
                if let upload = try? JSONDecoder().decode(Upload.self, from: data) {
                    try sessions.remove(upload.id)
                }
            }
            try files.removeItem(at: folder)
        }
    }

    func completeSignIn(_ authorization: GoogleAuthorization, code: String, persist: Bool = true) async throws -> Account {
        let signedInGeneration = generation
        let tokens = try await exchange([
            "grant_type": "authorization_code", "code": code, "code_verifier": authorization.verifier,
            "redirect_uri": authorization.redirect,
        ])
        guard GoogleAuthorization.hasScope(tokens.scope) else { throw CloudError.permission }
        guard let refreshToken = tokens.refresh_token, !refreshToken.isEmpty else { throw CloudError.signInAgain }
        var request = URLRequest(url: Self.url(Self.api + "about", ["fields": "user(emailAddress,permissionId)"]))
        request.setValue("Bearer \(tokens.access_token)", forHTTPHeaderField: "Authorization")
        let data = try await signInAbout(request, epoch: signedInGeneration)
        let user = try JSONDecoder().decode(About.self, from: data).user
        guard generation == signedInGeneration, let user, !user.permissionId.isEmpty, !user.emailAddress.isEmpty
        else { throw CloudError.invalid }
        try Task.checkCancellation()
        let signedIn = Account(id: user.permissionId, email: user.emailAddress, refresh: refreshToken)
        if persist { try saveCredentials(signedIn) }
        account = signedIn
        access = (tokens.access_token, Date().addingTimeInterval(tokens.expires_in))
        cachedFolder = nil
        return signedIn
    }

    func persistAccount() throws {
        guard let account else { throw CloudError.signInAgain }
        try saveCredentials(account)
    }

    func invalidate() {
        generation += 1
        refresh?.task.cancel()
        refresh = nil
        openingFolder?.cancel()
        openingFolder = nil
        reservingIDs?.task.cancel()
        reservingIDs = nil
        ids.removeAll()
        account = nil
        access = nil
        cachedFolder = nil
        session.invalidateAndCancel()
    }

    private func exchange(_ parameters: [String: String]) async throws -> Tokens {
        var request = URLRequest(url: URL(string: "https://oauth2.googleapis.com/token")!)
        request.httpMethod = "POST"
        request.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        let allowed = CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~")
        request.httpBody = Data(parameters.merging(["client_id": client]) { current, _ in current }
            .map { key, value in "\(key)=\(value.addingPercentEncoding(withAllowedCharacters: allowed) ?? "")" }
            .joined(separator: "&").utf8)
        let (data, response) = try await session.data(for: request)
        if (response as? HTTPURLResponse)?.statusCode == 400,
           let error = try? JSONDecoder().decode([String: String].self, from: data),
           ["invalid_grant", "invalid_token"].contains(error["error"] ?? "") { throw CloudError.signInAgain }
        return try JSONDecoder().decode(Tokens.self, from: Self.check(data, response))
    }

    private func token(rejected: String? = nil) async throws -> String {
        guard let account else { throw CloudError.signInAgain }
        if let access, access.value != rejected, access.expiry.timeIntervalSinceNow > 60 { return access.value }
        let epoch = generation
        let request: (id: UUID, task: Task<String, Error>)
        if let refresh { request = refresh }
        else {
            request = (UUID(), Task {
                let tokens = try await exchange(["grant_type": "refresh_token", "refresh_token": account.refresh])
                guard generation == epoch else { throw CancellationError() }
                if let scope = tokens.scope, !GoogleAuthorization.hasScope(scope) { throw CloudError.signInAgain }
                if let replacement = tokens.refresh_token, replacement != account.refresh {
                    let updated = Account(id: account.id, email: account.email, refresh: replacement)
                    try saveCredentials(updated)
                    self.account = updated
                }
                access = (tokens.access_token, Date().addingTimeInterval(tokens.expires_in))
                return tokens.access_token
            })
            refresh = request
        }
        defer { if refresh?.id == request.id { refresh = nil } }
        let value = try await request.task.value
        guard generation == epoch else { throw CancellationError() }
        return value
    }

    private static func url(_ path: String, _ query: [String: String] = [:]) -> URL {
        var url = URLComponents(string: path)!
        if !query.isEmpty {
            url.queryItems = query.sorted(by: { $0.key < $1.key }).map { URLQueryItem(name: $0.key, value: $0.value) }
            url.percentEncodedQuery = url.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B")
        }
        return url.url!
    }

    private static func check(_ data: Data, _ response: URLResponse, extra: [Int] = []) throws -> Data {
        guard let response = response as? HTTPURLResponse else { throw CloudError.invalid }
        switch response.statusCode {
        case 200..<300: return data
        case let status where extra.contains(status): return data
        case 401: throw CloudError.signInAgain
        case 404: throw CloudError.missing
        case 429: throw CloudError.rateLimited
        case 403:
            struct Envelope: Decodable {
                struct ErrorInfo: Decodable {
                    struct Reason: Decodable { let reason: String }
                    let errors: [Reason]?
                }
                let error: ErrorInfo
            }
            let reasons = (try? JSONDecoder().decode(Envelope.self, from: data))?.error.errors?.map(\.reason) ?? []
            if reasons.contains("storageQuotaExceeded") { throw CloudError.quota }
            if reasons.contains("insufficientPermissions") ||
                response.value(forHTTPHeaderField: "WWW-Authenticate")?.contains("insufficient_scope") == true {
                throw CloudError.signInAgain
            }
            if reasons.contains("userRateLimitExceeded") || reasons.contains("rateLimitExceeded") {
                throw CloudError.rateLimited
            }
            throw CloudError.http(403)
        default: throw CloudError.http(response.statusCode)
        }
    }

    private static func isTransient(_ error: Error) -> Bool {
        switch error as? CloudError {
        case .rateLimited: return true
        case .http(let status): return status == 403 || status == 429 || status >= 500
        default: return false
        }
    }

    private static func exhausted(_ error: Error) -> Error {
        if let cloud = error as? CloudError {
            switch cloud {
            case .rateLimited: return CloudError.rateLimited
            case .http(let status) where status >= 500: return CloudError.unavailable
            default: return cloud
            }
        }
        return error
    }

    private func backoffDelay(attempt: Int, response: HTTPURLResponse?, maxSeconds: Double = 30) -> Double {
        let raw = response?.value(forHTTPHeaderField: "Retry-After").flatMap(Double.init) ?? pow(2, Double(attempt))
        return min(maxSeconds, max(0.25, raw)) * retryScale
    }

    private func signInAbout(_ request: URLRequest, epoch: Int) async throws -> Data {
        let maxAttempts = 6
        for attempt in 0..<maxAttempts {
            try Task.checkCancellation()
            guard generation == epoch else { throw CancellationError() }
            let (data, raw) = try await session.data(for: request)
            guard generation == epoch, let http = raw as? HTTPURLResponse else { throw CancellationError() }
            do { return try Self.check(data, http) }
            catch let error where Self.isTransient(error) {
                if attempt + 1 < maxAttempts {
                    try await Task.sleep(for: .seconds(backoffDelay(attempt: attempt, response: http, maxSeconds: 15)))
                } else {
                    throw Self.exhausted(error)
                }
            }
        }
        throw CloudError.unavailable
    }

    private func response(_ original: URLRequest, extra: [Int] = [], retry: Bool = true) async throws -> (Data, HTTPURLResponse) {
        var request = original
        let epoch = generation
        var bearer = try await token()
        var refreshed = false
        let maxAttempts = 4
        for attempt in 0..<maxAttempts {
            try Task.checkCancellation()
            guard generation == epoch else { throw CancellationError() }
            request.setValue("Bearer \(bearer)", forHTTPHeaderField: "Authorization")
            let (data, raw) = try await session.data(for: request)
            guard generation == epoch, let http = raw as? HTTPURLResponse else { throw CancellationError() }
            if http.statusCode == 401 && !refreshed {
                bearer = try await token(rejected: bearer)
                refreshed = true
                continue
            }
            do { return (try Self.check(data, http, extra: extra), http) }
            catch let error where retry && Self.isTransient(error) {
                if attempt + 1 < maxAttempts {
                    try await Task.sleep(for: .seconds(backoffDelay(attempt: attempt, response: http)))
                } else {
                    throw Self.exhausted(error)
                }
            }
        }
        throw CloudError.unavailable
    }

    private func get<T: Decodable>(_ path: String, _ query: [String: String] = [:]) async throws -> T {
        let (data, _) = try await response(URLRequest(url: Self.url(Self.api + path, query)))
        return try JSONDecoder().decode(T.self, from: data)
    }

    private func fileURL(_ id: String, _ query: [String: String] = [:]) throws -> URL {
        guard !id.isEmpty, id.utf8.count <= 256, id.utf8.allSatisfy({
            (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || $0 == 45 || $0 == 95
        }) else { throw CloudError.invalid }
        return Self.url(Self.api + "files/" + id, query.merging(["supportsAllDrives": "true"]) { value, _ in value })
    }

    func metadata(_ id: String) async throws -> DriveObject {
        let (data, _) = try await response(URLRequest(url: fileURL(id, ["fields": Self.fields])))
        return try JSONDecoder().decode(DriveObject.self, from: data)
    }

    func list(key: String? = nil, deleting: Bool = false) async throws -> [DriveObject] {
        var filter = (deleting ? "" : "trashed = false and ") + "appProperties has { key='s' and value='slipstream-v1' }"
        if let key {
            let escaped = key.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "'", with: "\\'")
            filter += " and appProperties has { key='k' and value='\(escaped)' }"
        }
        var results: [DriveObject] = []
        var token: String?
        repeat {
            let fields = deleting ? Self.fields + ",ownedByMe" : Self.fields
            var query = ["q": filter, "spaces": "drive", "pageSize": "200", "supportsAllDrives": "true",
                         "includeItemsFromAllDrives": "true", "fields": "nextPageToken,incompleteSearch,files(\(fields))"]
            query["pageToken"] = token
            let page: Page = try await get("files", query)
            guard page.incompleteSearch != true, page.nextPageToken == nil || page.nextPageToken != token
            else { throw CloudError.invalid }
            results += (page.files ?? []).filter { $0.key != nil && (deleting ? $0.ownedByMe == true : $0.live) }
            token = page.nextPageToken
        } while token != nil
        return results
    }

    struct Inventory {
        let token: String
        let objects: [String: DriveObject]
    }

    func inventory(since token: String?, known: [String: DriveObject]) async throws -> Inventory {
        if let token {
            do { return try await changes(token, known: known) }
            catch CloudError.http(410) {}
            catch CloudError.http(400) {}
            catch CloudError.missing {}
        }
        let start: Page = try await get("changes/startPageToken", ["supportsAllDrives": "true"])
        guard let checkpoint = start.startPageToken else { throw CloudError.invalid }
        var objects: [String: DriveObject] = [:]
        for file in try await list() { objects[file.id] = file }
        // Freshly verified writes can be ahead of an eventually consistent full listing.
        for (id, file) in known where objects[id] == nil && file.key.flatMap(CloudStateKey.init) != nil {
            do {
                let current = try await metadata(id)
                if current.live, current.key == file.key { objects[id] = current }
            } catch CloudError.missing {}
        }
        return try await changes(checkpoint, known: objects)
    }

    private func changes(_ start: String, known: [String: DriveObject]) async throws -> Inventory {
        var objects = known
        var token = start
        while true {
            let page: Page = try await get("changes", [
                "pageToken": token, "pageSize": "200", "spaces": "drive",
                "includeRemoved": "true", "includeItemsFromAllDrives": "true", "supportsAllDrives": "true",
                "fields": "nextPageToken,newStartPageToken,changes(fileId,removed,file(\(Self.fields)))",
            ])
            for entry in page.changes ?? [] {
                if entry.removed == true { objects[entry.fileId] = nil }
                else if let file = entry.file {
                    objects[entry.fileId] = file.live && file.key != nil ? file : nil
                }
            }
            if let next = page.nextPageToken {
                guard next != token else { throw CloudError.invalid }
                token = next
            } else {
                guard let tip = page.newStartPageToken else { throw CloudError.invalid }
                return Inventory(token: tip, objects: objects)
            }
        }
    }

    func available() async throws -> Int64 {
        let about: About = try await get("about", ["fields": "storageQuota(limit,usage)"])
        guard let quota = about.storageQuota, let usage = Int64(quota.usage) else { throw CloudError.invalid }
        guard let limit = quota.limit else { return .max }
        guard let capacity = Int64(limit), usage >= 0, capacity >= 0 else { throw CloudError.invalid }
        return max(0, capacity - usage)
    }

    func delete(_ id: String) async throws {
        var request = URLRequest(url: try fileURL(id))
        request.httpMethod = "DELETE"
        _ = try await response(request, extra: [404])
    }

    func deleteBackupObject(_ id: String, listed: Bool) async throws {
        if listed {
            try await delete(id)
        } else {
            let url = try fileURL(id, ["fields": Self.fields + ",ownedByMe"])
            let (data, reply) = try await response(URLRequest(url: url), extra: [404])
            if reply.statusCode != 404 {
                let object = try JSONDecoder().decode(DriveObject.self, from: data)
                if object.ownedByMe == true && object.backup { try await delete(id) }
            }
        }
        try uploadSessions.remove(id)
    }

    private func properties(_ key: String) -> [String: String] { ["s": "slipstream-v1", "k": key] }

    private func folder(in directory: URL) async throws -> String {
        if let cachedFolder { return cachedFolder }
        if let openingFolder { return try await openingFolder.value }
        let epoch = generation
        let task = Task { try await self.openFolder(in: directory) }
        openingFolder = task
        defer { if generation == epoch { openingFolder = nil } }
        let id = try await task.value
        guard generation == epoch else { throw CancellationError() }
        cachedFolder = id
        return id
    }

    private func openFolder(in directory: URL) async throws -> String {
        let folderID: String
        if let existing = try await list(key: "@folder").filter({ $0.mimeType == Self.folderType }).min(by: { $0.id < $1.id }) {
            folderID = existing.id
        } else {
            let journal = directory.appendingPathComponent("folder.json")
            struct ID: Codable { let id: String }
            let id: String
            if let data = try? Data(contentsOf: journal) { id = try JSONDecoder().decode(ID.self, from: data).id }
            else {
                id = try await newID()
                try JSONEncoder().encode(ID(id: id)).write(to: journal, options: .atomic)
            }
            let fields = ["supportsAllDrives": "true", "fields": Self.fields]
            var request = URLRequest(url: Self.url(Self.api + "files", fields))
            request.httpMethod = "POST"
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONSerialization.data(withJSONObject: [
                "id": id, "name": "Slipstream", "mimeType": Self.folderType, "appProperties": properties("@folder"),
            ])
            let (data, http) = try await response(request, extra: [409])
            let created = http.statusCode == 409 ? try await metadata(id) : try JSONDecoder().decode(DriveObject.self, from: data)
            guard created.live, created.key == "@folder", created.mimeType == Self.folderType else {
                try? FileManager.default.removeItem(at: journal)
                throw CloudError.invalid
            }
            folderID = created.id
            try? FileManager.default.removeItem(at: journal)
        }

        if try await list(key: "@readme").isEmpty {
            let readme = directory.appendingPathComponent("readme.txt")
            try Data("Slipstream stores cloud backups and sync data here. Please do not edit these files.\n".utf8).write(to: readme)
            defer { try? FileManager.default.removeItem(at: readme) }
            let digest = try fileDigest(readme)
            let result = try await create("@readme", name: "Read me.txt", mime: "text/plain", parent: folderID,
                                          file: readme, size: digest.size, sha: digest.sha, directory: directory, wifiOnly: false)
            finish("@readme", id: result.id, directory: directory)
        }
        return folderID
    }

    private func newID() async throws -> String {
        struct IDs: Decodable { let ids: [String] }
        let epoch = generation
        while ids.isEmpty {
            try Task.checkCancellation()
            guard generation == epoch else { throw CancellationError() }
            let request: (id: UUID, task: Task<[String], Error>)
            if let reservingIDs { request = reservingIDs }
            else {
                request = (UUID(), Task {
                    let batch: IDs = try await get("files/generateIds", ["count": "20", "space": "drive"])
                    guard !batch.ids.isEmpty, Set(batch.ids).count == batch.ids.count else { throw CloudError.invalid }
                    return batch.ids
                })
                reservingIDs = request
            }
            do {
                let batch = try await request.task.value
                guard generation == epoch else { throw CancellationError() }
                if reservingIDs?.id == request.id {
                    ids = batch
                    reservingIDs = nil
                }
            } catch {
                if reservingIDs?.id == request.id { reservingIDs = nil }
                throw error
            }
        }
        try Task.checkCancellation()
        return ids.removeLast()
    }

    func put(_ key: String, file: URL, size: Int64, sha: String, directory: URL, wifiOnly: Bool = false) async throws -> DriveObject {
        let epoch = generation
        guard size >= 0, key.utf8.count < 124, let name = key.split(separator: "/").last else { throw CloudError.invalid }
        let parent = try await folder(in: directory)
        try Task.checkCancellation()
        guard generation == epoch else { throw CancellationError() }
        do {
            let object = try await create(key, name: String(name), mime: "application/octet-stream", parent: parent,
                                          file: file, size: size, sha: sha, directory: directory, wifiOnly: wifiOnly)
            try Task.checkCancellation()
            guard generation == epoch else { throw CancellationError() }
            return object
        } catch CloudError.missing {
            if cachedFolder == parent { cachedFolder = nil }
            throw CloudError.missing
        }
    }

    private func create(_ key: String, name: String, mime: String, parent: String, file: URL,
                        size: Int64, sha: String, directory: URL, wifiOnly: Bool) async throws -> DriveObject {
        let journal = directory.appendingPathComponent("upload-" + CloudWire.hash(key))
        var upload: Upload
        if let saved = try? Data(contentsOf: journal),
           let decoded = try? JSONDecoder().decode(Upload.self, from: saved) {
            if decoded.sha != sha {
                try? uploadSessions.remove(decoded.id)
                upload = Upload(id: try await newID(), sha: sha)
                try JSONEncoder().encode(upload).write(to: journal, options: .atomic)
            } else {
                upload = decoded
                if upload.started {
                    do {
                        let existing = try await metadata(upload.id)
                        if existing.live, existing.sha256Checksum == sha || CloudStateKey(key) != nil
                            || Self.isSmallControlObject(key) {
                            try verify(existing, key: key, size: size, sha: sha)
                            return existing
                        }
                        try uploadSessions.remove(upload.id)
                        upload = Upload(id: try await newID(), sha: sha)
                        try JSONEncoder().encode(upload).write(to: journal, options: .atomic)
                    } catch CloudError.missing {}
                }
            }
        } else {
            upload = Upload(id: try await newID(), sha: sha)
            try JSONEncoder().encode(upload).write(to: journal, options: .atomic)
        }
        let metadata = try JSONSerialization.data(withJSONObject: [
            "id": upload.id, "appProperties": properties(key), "name": name, "mimeType": mime, "parents": [parent],
        ])
        if !upload.started {
            upload.started = true
            try JSONEncoder().encode(upload).write(to: journal, options: .atomic)
        }
        let result: DriveObject
        if size <= Self.smallUpload {
            let boundary = "slipstream-\(UUID().uuidString)"
            var body = Data(capacity: Int(size) + metadata.count + 512)
            body.append(Data("--\(boundary)\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n".utf8))
            body.append(metadata)
            body.append(Data("\r\n--\(boundary)\r\nContent-Type: \(mime)\r\n\r\n".utf8))
            let input = try FileHandle(forReadingFrom: file)
            defer { try? input.close() }
            try Self.copy(input, count: size, append: { body.append($0) })
            guard try input.read(upToCount: 1)?.isEmpty != false else { throw CloudError.invalid }
            body.append(Data("\r\n--\(boundary)--\r\n".utf8))
            var request = uploadRequest("multipart")
            request.setValue("multipart/related; boundary=\(boundary)", forHTTPHeaderField: "Content-Type")
            request.httpBody = body
            let (data, http) = try await response(request, extra: [409])
            result = http.statusCode == 409 ? try await self.metadata(upload.id) : try JSONDecoder().decode(DriveObject.self, from: data)
        } else {
            result = try await resumable(upload.id, metadata: metadata, mime: mime, file: file, size: size, wifiOnly: wifiOnly)
        }
        try verify(result, key: key, size: size, sha: sha)
        // The caller persists a verified state publication before removing the reservation.
        return result
    }

    func finish(_ key: String, id: String, directory: URL) {
        let journal = directory.appendingPathComponent("upload-" + CloudWire.hash(key))
        let saved = (try? Data(contentsOf: journal)).flatMap { try? JSONDecoder().decode(Upload.self, from: $0) }
        finishUpload(saved?.id ?? id, journal: journal)
    }

    func abandon(_ key: String, directory: URL) {
        let journal = directory.appendingPathComponent("upload-" + CloudWire.hash(key))
        guard let data = try? Data(contentsOf: journal), let upload = try? JSONDecoder().decode(Upload.self, from: data) else { return }
        finishUpload(upload.id, journal: journal)
    }

    private func finishUpload(_ id: String, journal: URL) {
        try? uploadSessions.remove(id)
        try? FileManager.default.removeItem(at: journal)
    }

    private func verify(_ object: DriveObject, key: String, size: Int64, sha: String) throws {
        guard object.live, object.key == key, object.bytes == size,
              object.sha256Checksum == sha || (object.sha256Checksum == nil && Self.isSmallControlObject(key))
        else { throw CloudError.invalid }
    }

    private static func isSmallControlObject(_ key: String) -> Bool {
        key.hasPrefix(CloudIntroduction.prefix) || key.hasPrefix("slipstream/v1/hub/")
    }

    private func uploadRequest(_ kind: String) -> URLRequest {
        var request = URLRequest(url: Self.url(Self.uploadAPI, [
            "uploadType": kind, "supportsAllDrives": "true", "fields": Self.fields,
        ]))
        request.httpMethod = "POST"
        return request
    }

    private func resumable(_ id: String, metadata: Data, mime: String, file: URL,
                           size: Int64, wifiOnly: Bool) async throws -> DriveObject {
        let epoch = generation
        let input = try FileHandle(forReadingFrom: file)
        defer { try? input.close() }
        for _ in 0..<2 {
            let saved = try uploadSessions.read(id)
            let location: URL
            var probe = saved != nil
            if let saved { location = try uploadLocation(saved) }
            else {
                var start = uploadRequest("resumable")
                start.allowsCellularAccess = !wifiOnly
                start.setValue(mime, forHTTPHeaderField: "X-Upload-Content-Type")
                start.setValue(String(size), forHTTPHeaderField: "X-Upload-Content-Length")
                start.setValue("application/json", forHTTPHeaderField: "Content-Type")
                start.httpBody = metadata
                let (_, http) = try await response(start, extra: [409], retry: false)
                try Task.checkCancellation()
                guard generation == epoch else { throw CancellationError() }
                if http.statusCode == 409 { return try await self.metadata(id) }
                guard let url = http.value(forHTTPHeaderField: "Location") else { throw CloudError.invalid }
                location = try uploadLocation(url)
                try uploadSessions.save(id, url)
            }
            var offset: Int64 = 0
            var retries = 0
            while offset < size {
                var request = URLRequest(url: location)
                request.httpMethod = "PUT"
                request.allowsCellularAccess = !wifiOnly
                let count = min(Self.uploadChunk, size - offset)
                if probe {
                    request.setValue("bytes */\(size)", forHTTPHeaderField: "Content-Range")
                    request.httpBody = Data()
                } else {
                    try input.seek(toOffset: UInt64(offset))
                    guard let bytes = try input.read(upToCount: Int(count)), bytes.count == Int(count)
                    else { throw CloudError.invalid }
                    request.httpBody = bytes
                    request.setValue("bytes \(offset)-\(offset + count - 1)/\(size)", forHTTPHeaderField: "Content-Range")
                }
                let data: Data, http: HTTPURLResponse
                do { (data, http) = try await response(request, extra: [308, 404, 410], retry: probe) }
                catch let error where !probe && Self.isTransient(error) {
                    retries += 1
                    guard retries < 4 else { throw Self.exhausted(error) }
                    probe = true
                    try await Task.sleep(for: .seconds(backoffDelay(attempt: retries - 1, response: nil)))
                    continue
                }
                try Task.checkCancellation()
                guard generation == epoch else { throw CancellationError() }
                if http.statusCode == 404 || http.statusCode == 410 {
                    try uploadSessions.remove(id)
                    break
                }
                if http.statusCode != 308 { return try JSONDecoder().decode(DriveObject.self, from: data) }
                var next: Int64 = 0
                if let range = http.value(forHTTPHeaderField: "Range") {
                    guard range.hasPrefix("bytes=0-"), let end = Int64(range.dropFirst(8)), end >= 0, end < size - 1
                    else { throw CloudError.invalid }
                    next = end + 1
                }
                guard next >= offset, probe || next <= offset + count else { throw CloudError.invalid }
                if !probe && next == offset {
                    retries += 1
                    guard retries < 4 else { throw CloudError.unavailable }
                    try await Task.sleep(for: .seconds(Double(retries)))
                } else if next > offset { retries = 0 }
                offset = next
                probe = false
            }
        }
        throw CloudError.unavailable
    }

    private func uploadLocation(_ raw: String) throws -> URL {
        guard let parts = URLComponents(string: raw), parts.scheme == "https", parts.host == "www.googleapis.com",
              parts.port == nil || parts.port == 443, parts.user == nil, parts.password == nil, parts.fragment == nil,
              let url = parts.url else { throw CloudError.invalid }
        return url
    }

    private static func copy(_ input: FileHandle, count: Int64, append: (Data) throws -> Void) throws {
        var remaining = count
        while remaining > 0 {
            try Task.checkCancellation()
            guard let data = try input.read(upToCount: Int(min(remaining, 64 * 1024))), !data.isEmpty
            else { throw CloudError.invalid }
            try append(data)
            remaining -= Int64(data.count)
        }
    }

    func download(_ object: DriveObject, to target: URL, maximum: Int64) async throws {
        guard let size = object.bytes, size >= 0, size <= maximum else { throw CloudError.invalid }
        let files = FileManager.default
        try files.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
        if !files.fileExists(atPath: target.path) { _ = files.createFile(atPath: target.path, contents: nil) }
        let output = try FileHandle(forWritingTo: target)
        defer { try? output.close() }
        var offset = Int64(try output.seekToEnd())
        if offset > size {
            try output.truncate(atOffset: 0)
            try output.seek(toOffset: 0)
            offset = 0
        }
        while offset < size {
            let end = offset + min(size - offset, Self.downloadRange) - 1
            let ranged = offset != 0 || end + 1 != size
            var request = URLRequest(url: try fileURL(object.id, ["alt": "media"]))
            request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
            if ranged { request.setValue("bytes=\(offset)-\(end)", forHTTPHeaderField: "Range") }
            let epoch = generation
            var bearer = try await token()
            var refreshed = false
            var accepted = false
            let maxAttempts = 4
            for attempt in 0..<maxAttempts {
                try Task.checkCancellation()
                guard generation == epoch else { throw CancellationError() }
                request.setValue("Bearer \(bearer)", forHTTPHeaderField: "Authorization")
                let (temporary, response) = try await session.download(for: request)
                defer { try? files.removeItem(at: temporary) }
                guard generation == epoch, let http = response as? HTTPURLResponse else { throw CancellationError() }
                if http.statusCode == 401 && !refreshed {
                    bearer = try await token(rejected: bearer)
                    refreshed = true
                    continue
                }
                let errorBody: Data
                if http.statusCode == 403 {
                    let errorFile = try FileHandle(forReadingFrom: temporary)
                    defer { try? errorFile.close() }
                    errorBody = try errorFile.read(upToCount: 16 * 1024) ?? Data()
                } else {
                    errorBody = Data()
                }
                do { _ = try Self.check(errorBody, http) }
                catch let error where Self.isTransient(error) {
                    if attempt + 1 < maxAttempts {
                        try await Task.sleep(for: .seconds(backoffDelay(attempt: attempt, response: http)))
                        continue
                    }
                    throw Self.exhausted(error)
                }
                guard fileSize(temporary) == end - offset + 1,
                      ranged ? http.statusCode == 206 && http.value(forHTTPHeaderField: "Content-Range") == "bytes \(offset)-\(end)/\(size)"
                             : http.statusCode == 200 else { throw CloudError.invalid }
                let input = try FileHandle(forReadingFrom: temporary)
                defer { try? input.close() }
                try Self.copy(input, count: end - offset + 1) { try output.write(contentsOf: $0) }
                offset = end + 1
                accepted = true
                break
            }
            guard accepted else { throw CloudError.unavailable }
        }
    }
}
