import CryptoKit
import Foundation

// The encryption of locked collections and protected items (docs/LOCKED_COLLECTIONS.md): sealing for a public key,
// the envelope of an item and the file format. No storage and no prompts. Nothing here ever prints a key or a content.

/// A short message for the person. Never holds anything of what is locked.
struct LockedError: LocalizedError, Equatable {
    let message: String
    var errorDescription: String? { message }

    static let damaged = Self(message: "This item can't be read. It may be damaged.")
    static let damagedFile = Self(message: "This file can't be read. It may be damaged.")
    static let newer = Self(message: "This was locked by a newer version of Slipstream. Update Slipstream to open it.")
    static let noKey = Self(message: "The key of your locked collections isn't on this phone yet. It comes with the next sync.")
    static let elsewhere = Self(message: "This file is still on your other devices.")
    static let changed = Self(message: "This item just changed. Try again.")
    static let gone = Self(message: "This item is no longer here.")
    static let onlyHere = Self(message: "Turn on “Sync with your devices” for this collection before you lock it.")
    static let alwaysSyncs = Self(message: "A locked collection always syncs with your devices.")
    static let alreadyProtected = Self(message: "This item is already protected.")
    static let inLocked = Self(message: "Everything in a locked collection is protected already.")
    static let notEditable = Self(message: "This item can't be edited. Remove the lock first.")
    static let fileNotEditable = Self(message: "Protected files can be renamed but not edited.")
    static let empty = Self(message: "This can't be empty.")
    static let tooLong = Self(message: "This text is too long.")
    static let storage = Self(message: "This phone couldn't keep the key of your locked collections. Try again.")
}

/// Bytes sealed for the holder of a private key. Sealing needs only the public key.
enum VaultBox {
    static let itemPurpose = "slipstream-item/1"
    private static let publicSize = 65
    private static let nonce = try! AES.GCM.Nonce(data: Data(count: 12))

    private static func derived(_ secret: SharedSecret, sender: Data, recipient: Data) -> SymmetricKey {
        secret.hkdfDerivedSymmetricKey(using: SHA256.self, salt: sender + recipient,
                                       sharedInfo: Data("slipstream-box/1".utf8), outputByteCount: 32)
    }

    static func seal(_ bytes: Data, for recipient: Data, purpose: String,
                     once: P256.KeyAgreement.PrivateKey = P256.KeyAgreement.PrivateKey()) throws -> Data {
        guard let publicKey = try? P256.KeyAgreement.PublicKey(x963Representation: recipient) else { throw LockedError.damaged }
        let sender = once.publicKey.x963Representation
        // The key is used for this one box only, so the nonce is fixed.
        let key = derived(try once.sharedSecretFromKeyAgreement(with: publicKey), sender: sender,
                      recipient: publicKey.x963Representation)
        let sealed = try AES.GCM.seal(bytes, using: key, nonce: nonce, authenticating: Data(purpose.utf8))
        return Data([1]) + sender + sealed.ciphertext + sealed.tag
    }

    static func open(_ sealed: Data, with vault: VaultKey, purpose: String) throws -> Data {
        guard sealed.count >= 1 + publicSize + 16 else { throw LockedError.damaged }
        guard sealed.first == 1 else { throw LockedError.newer }
        let sender = Data(sealed.dropFirst().prefix(publicSize))
        let body = sealed.dropFirst(1 + publicSize)
        guard let publicKey = try? P256.KeyAgreement.PublicKey(x963Representation: sender),
              let secret = try? vault.privateKey.sharedSecretFromKeyAgreement(with: publicKey),
              let box = try? AES.GCM.SealedBox(nonce: nonce, ciphertext: Data(body.dropLast(16)), tag: Data(body.suffix(16))),
              let bytes = try? AES.GCM.open(box, using: derived(secret, sender: sender, recipient: vault.publicKey),
                                            authenticating: Data(purpose.utf8)) else { throw LockedError.damaged }
        return bytes
    }
}

/// The key pair that locked collections and protected items are sealed for.
struct VaultKey: CustomReflectable {
    let privateKey: P256.KeyAgreement.PrivateKey
    let publicKey: Data
    var id: String { Self.id(of: publicKey) }
    var raw: Data { privateKey.rawRepresentation }
    var customMirror: Mirror { Mirror(self, unlabeledChildren: [String]()) }

    init() { self.init(P256.KeyAgreement.PrivateKey()) }

    private init(_ key: P256.KeyAgreement.PrivateKey) {
        privateKey = key
        publicKey = key.publicKey.x963Representation
    }

    init?(raw: Data) {
        guard raw.count == 32, let key = try? P256.KeyAgreement.PrivateKey(rawRepresentation: raw) else { return nil }
        self.init(key)
    }

    static func id(of publicKey: Data) -> String { hex(SHA256.hash(data: publicKey).prefix(8)) }

    static let field = "key:"

    /// The key in a field `key:<id>` of the `vault` record, if it is the one the name says.
    static func received(_ name: String, _ value: String) -> Self? {
        guard name.hasPrefix(field), let raw = Data(base64Encoded: value), let key = Self(raw: raw),
              key.id == name.dropFirst(field.count) else { return nil }
        return key
    }
}

/// Everything about a sealed item that is not a star, a membership, its time or its device.
struct Envelope: Codable, Equatable, CustomReflectable {
    struct Link: Codable, Equatable {
        var title, description: String?
    }

    static let limit = 900 * 1024

    var v = 1
    var kind: String
    var text, title, app, name, mime: String?
    var size: Int64?
    var key, thumb: String?
    var formats: [String: String]?
    var link: Link?
    /// Where it was before it was sealed: `all` and collection uids.
    var places: [String]?
    /// It was protected by itself: the kind of secret.
    var secret: String?

    private enum CodingKeys: String, CodingKey {
        case v, kind, text, title, app, name, mime, size, key, thumb, formats, link, secret
        case places = "in"
    }

    init(kind: String) { self.kind = kind }

    var customMirror: Mirror { Mirror(self, unlabeledChildren: [String]()) }

    var isFile: Bool { name != nil }
    /// A long text is in the encrypted file.
    var hasTextInFile: Bool { !isFile && text == nil && key != nil }

    func encoded() throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        guard let data = try? encoder.encode(self) else { throw LockedError.damaged }
        return data
    }

    /// `sealed` as stored with an item: the vault id, then the box.
    func sealed(for publicKey: Data) throws -> Data {
        Data(SHA256.hash(data: publicKey).prefix(8))
            + (try VaultBox.seal(encoded(), for: publicKey, purpose: VaultBox.itemPurpose))
    }

    static func vault(of sealed: Data) -> String? { sealed.count > 8 ? hex(sealed.prefix(8)) : nil }

    static func open(_ sealed: Data, with vault: VaultKey) throws -> Self {
        guard Self.vault(of: sealed) == vault.id else { throw LockedError.noKey }
        let bytes = try VaultBox.open(Data(sealed.dropFirst(8)), with: vault, purpose: VaultBox.itemPurpose)
        guard let envelope = try? JSONDecoder().decode(Self.self, from: bytes), envelope.v == 1 else { throw LockedError.damaged }
        return envelope
    }

    func fileKey() throws -> FileKey {
        guard let key else { throw LockedError.elsewhere }
        guard let bytes = Data(base64Encoded: key), let fileKey = FileKey(bytes) else { throw LockedError.damaged }
        return fileKey
    }
}

/// The key of one encrypted file. Files go through memory one piece at a time.
struct FileKey: CustomReflectable {
    static let piece = 256 * 1024
    private static let tag = 16
    private let key: SymmetricKey

    init() { key = SymmetricKey(size: .bits256) }

    init?(_ bytes: Data) {
        guard bytes.count == 32 else { return nil }
        key = SymmetricKey(data: bytes)
    }

    var base64: String { key.withUnsafeBytes { Data($0).base64EncodedString() } }
    var customMirror: Mirror { Mirror(self, unlabeledChildren: [String]()) }

    private static func nonce(_ index: Int64, last: Bool) throws -> AES.GCM.Nonce {
        var bytes = Data([last ? 1 : 0, 0, 0, 0])
        withUnsafeBytes(of: index.bigEndian) { bytes.append(contentsOf: $0) }
        return try AES.GCM.Nonce(data: bytes)
    }

    struct Written: Equatable {
        var plain: Int64 = 0
        var size: Int64 = 0
        var sha = ""
    }

    /// Encrypts everything that `read` gives into a new file.
    func encrypt(to target: URL, read: @escaping (Int) throws -> Data) throws -> Written {
        let output = try Self.create(target)
        defer { try? output.close() }
        var digest = SHA256()
        var result = Written()
        var index: Int64 = 0
        func fill() throws -> Data {
            var data = Data(capacity: Self.piece)
            while data.count < Self.piece {
                let more = try read(Self.piece - data.count)
                if more.isEmpty { break }
                data.append(more)
            }
            return data
        }
        var piece = try fill()
        while true {
            try Task.checkCancellation()
            let last = try autoreleasepool { () -> Bool in
                // Only a full piece can have one after it.
                let next = piece.count == Self.piece ? try fill() : Data()
                let sealed = try AES.GCM.seal(piece, using: key, nonce: Self.nonce(index, last: next.isEmpty))
                for part in [sealed.ciphertext, sealed.tag] {
                    digest.update(data: part)
                    try output.write(contentsOf: part)
                    result.size += Int64(part.count)
                }
                result.plain += Int64(piece.count)
                piece = next
                return next.isEmpty
            }
            if last { break }
            index += 1
        }
        try output.synchronize()
        result.sha = hex(digest.finalize())
        return result
    }

    func encrypt(_ source: URL, to target: URL) throws -> Written {
        let input = try FileHandle(forReadingFrom: source)
        defer { try? input.close() }
        return try encrypt(to: target) { try input.read(upToCount: $0) ?? Data() }
    }

    func encrypt(_ bytes: Data, to target: URL) throws -> Written {
        var at = bytes.startIndex
        return try encrypt(to: target) { count in
            let end = min(bytes.endIndex, at + count)
            defer { at = end }
            return bytes[at..<end]
        }
    }

    /// Writes the readable content of an encrypted file to `write`, piece by piece.
    func decrypt(_ source: URL, write: (Data) throws -> Void) throws {
        let file = try EncryptedFile(source, key: self)
        for index in 0..<file.pieces {
            try Task.checkCancellation()
            try autoreleasepool { try write(file.piece(index)) }
        }
    }

    /// A readable copy. Returns its size and digest.
    @discardableResult
    func decrypt(_ source: URL, to target: URL,
                 protection: FileProtectionType = .completeUntilFirstUserAuthentication) throws -> Written {
        let output = try Self.create(target, protection: protection)
        defer { try? output.close() }
        var digest = SHA256()
        var result = Written()
        try decrypt(source) { part in
            digest.update(data: part)
            try output.write(contentsOf: part)
            result.plain += Int64(part.count)
        }
        result.size = result.plain
        result.sha = hex(digest.finalize())
        return result
    }

    private static func create(_ target: URL,
                               protection: FileProtectionType = .completeUntilFirstUserAuthentication) throws -> FileHandle {
        guard FileManager.default.createFile(atPath: target.path, contents: nil, attributes: [.protectionKey: protection])
        else { throw LANError(status: 0, code: "storage") }
        return try FileHandle(forWritingTo: target)
    }

    /// Any piece of an encrypted file can be read without the rest.
    final class EncryptedFile {
        let pieces: Int64
        let size: Int64
        private let key: SymmetricKey
        private let input: FileHandle

        init(_ source: URL, key: FileKey) throws {
            input = try FileHandle(forReadingFrom: source)
            self.key = key.key
            let sealed = Int64(try input.seekToEnd())
            let full = Int64(FileKey.piece + FileKey.tag)
            let count = (sealed + full - 1) / full
            let tail = sealed - max(0, count - 1) * full
            pieces = count
            size = sealed - count * Int64(FileKey.tag)
            // The last piece holds at least its tag, and only a whole file of nothing is empty.
            guard count > 0, tail >= FileKey.tag, count == 1 || tail > FileKey.tag else { throw LockedError.damagedFile }
        }

        deinit { try? input.close() }

        func piece(_ index: Int64) throws -> Data {
            let full = FileKey.piece + FileKey.tag
            try input.seek(toOffset: UInt64(index) * UInt64(full))
            var sealed = Data(capacity: full)
            while sealed.count < full, let more = try input.read(upToCount: full - sealed.count), !more.isEmpty {
                sealed.append(more)
            }
            guard sealed.count >= FileKey.tag,
                  let box = try? AES.GCM.SealedBox(nonce: FileKey.nonce(index, last: index + 1 == pieces),
                                                   ciphertext: sealed.dropLast(FileKey.tag), tag: sealed.suffix(FileKey.tag)),
                  let plain = try? AES.GCM.open(box, using: key) else { throw LockedError.damagedFile }
            return plain
        }
    }
}

/// What a protected item says about itself without the unlock.
enum SecretKind {
    static let note = "protected_note"
    static let link = "protected_link"
    static let file = "protected_file"

    static func label(_ kind: String, isFile: Bool) -> String {
        switch kind {
        case "api_key": "API key"
        case "auth_token": "Auth token"
        case "private_key": "Private key"
        case "password": "Password"
        case "credit_card": "Credit card"
        case "connection_string": "Connection string"
        case "sign_in_link": "Sign-in link"
        case "license_key": "License key"
        case link: "Protected link"
        case file: "Protected file"
        case note: "Protected note"
        default: isFile ? "Protected file" : "Protected note"
        }
    }
}
