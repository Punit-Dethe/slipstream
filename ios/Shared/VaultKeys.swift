import CryptoKit
import Foundation
import Security

/// Where this phone keeps the private keys of locked collections. The library only knows their public halves.
protocol VaultKeys: AnyObject {
    /// The share extension seals with the public key and never gets a private one.
    var holdsPrivateKeys: Bool { get }
    /// `nil` when the key is not on this phone. An error means that it can't be read now.
    func read(_ id: String) throws -> VaultKey?
    func save(_ key: VaultKey) throws
    func forgetAll() throws
    /// Seals the keys in a saved copy so that only this phone can read them.
    func copySecret() throws -> SymmetricKey
}

/// Only on this device: not in iCloud, not in device backups, and not in the group that the share extension reads.
final class KeychainVaultKeys: VaultKeys {
    static let shared = KeychainVaultKeys()
    private static let service = "app.slipstream.ios.locked"
    private static let copyService = "app.slipstream.ios.copy"

    let holdsPrivateKeys = Bundle.main.bundleURL.pathExtension != "appex"
    private let lock = NSLock()
    private var known: [String: VaultKey] = [:]

    private static func query(_ service: String, _ account: String?) -> [String: Any] {
        var result: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service,
                                     kSecAttrSynchronizable as String: false]
        if let account { result[kSecAttrAccount as String] = account }
        return result
    }

    func read(_ id: String) throws -> VaultKey? {
        guard holdsPrivateKeys else { return nil }
        lock.lock()
        defer { lock.unlock() }
        if let key = known[id] { return key }
        guard let raw = try Self.load(Self.service, id), let key = VaultKey(raw: raw), key.id == id else { return nil }
        known[id] = key
        return key
    }

    func save(_ key: VaultKey) throws {
        guard holdsPrivateKeys else { throw LockedError.storage }
        lock.lock()
        defer { lock.unlock() }
        try Self.store(key.raw, Self.service, key.id)
        known[key.id] = key
    }

    func forgetAll() throws {
        guard holdsPrivateKeys else { return }
        lock.lock()
        defer { lock.unlock() }
        known = [:]
        let status = SecItemDelete(Self.query(Self.service, nil) as CFDictionary)
        #if targetEnvironment(simulator)
        if status == errSecMissingEntitlement { return Self.unsigned.removeAll(Self.service) }
        #endif
        guard status == errSecSuccess || status == errSecItemNotFound else { throw LockedError.storage }
    }

    func copySecret() throws -> SymmetricKey {
        guard holdsPrivateKeys else { throw LockedError.storage }
        lock.lock()
        defer { lock.unlock() }
        if let raw = try Self.load(Self.copyService, "secret") { return SymmetricKey(data: raw) }
        let key = SymmetricKey(size: .bits256)
        try Self.store(key.withUnsafeBytes { Data($0) }, Self.copyService, "secret")
        return key
    }

    private static func load(_ service: String, _ account: String) throws -> Data? {
        var query = query(service, account)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        #if targetEnvironment(simulator)
        if status == errSecMissingEntitlement { return unsigned.read(service, account) }
        #endif
        guard status == errSecSuccess, let data = result as? Data else { throw LockedError.storage }
        return data
    }

    private static func store(_ data: Data, _ service: String, _ account: String) throws {
        let query = query(service, account)
        let value: [String: Any] = [kSecValueData as String: data,
                                    kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly]
        var status = SecItemUpdate(query as CFDictionary, value as CFDictionary)
        if status == errSecItemNotFound { status = SecItemAdd(query.merging(value) { $1 } as CFDictionary, nil) }
        #if targetEnvironment(simulator)
        if status == errSecMissingEntitlement { return unsigned.write(service, account, data) }
        #endif
        guard status == errSecSuccess else { throw LockedError.storage }
    }

    #if targetEnvironment(simulator)
    /// An unsigned build in the simulator has no Keychain. Its keys last as long as the process.
    private static let unsigned = Unsigned()
    private final class Unsigned {
        private var values: [String: Data] = [:]
        func read(_ service: String, _ account: String) -> Data? { values["\(service)/\(account)"] }
        func write(_ service: String, _ account: String, _ data: Data) { values["\(service)/\(account)"] = data }
        func removeAll(_ service: String) { values = values.filter { !$0.key.hasPrefix(service + "/") } }
    }
    #endif
}
