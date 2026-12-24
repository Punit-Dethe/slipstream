import Foundation

/// Files the user opened or saved, kept where the Files app shows them: On My iPhone › Slipstream.
/// Nothing in Slipstream deletes them, also when the item leaves the library.
struct SavedFiles {
    var folder = URL.documentsDirectory
    var defaults = UserDefaults.standard
    private static let names = "savedFiles"

    /// `id` is the file's checksum, or the received entry it came with.
    func find(_ id: String) -> URL? {
        guard let name = (defaults.dictionary(forKey: Self.names) as? [String: String])?[id] else { return nil }
        let file = folder.appendingPathComponent(name)
        return FileManager.default.fileExists(atPath: file.path) ? file : nil
    }

    /// Copies `file` into the folder, unless it is there already. A copy on the same disk takes no extra space.
    @discardableResult
    func save(_ file: URL, id: String, name: String) throws -> URL {
        if let saved = find(id) { return saved }
        let files = FileManager.default
        try files.createDirectory(at: folder, withIntermediateDirectories: true)
        let staging = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? files.removeItem(at: staging) }
        try files.copyItem(at: file, to: staging)
        let safe = safeName(name) as NSString
        var target = folder.appendingPathComponent(safe as String)
        var number = 2
        while files.fileExists(atPath: target.path) {
            let next = "\(safe.deletingPathExtension) \(number)"
            target = folder.appendingPathComponent(safe.pathExtension.isEmpty ? next : "\(next).\(safe.pathExtension)")
            number += 1
        }
        try files.moveItem(at: staging, to: target)
        var names = defaults.dictionary(forKey: Self.names) as? [String: String] ?? [:]
        names[id] = target.lastPathComponent
        defaults.set(names, forKey: Self.names)
        return target
    }

    /// Forgets which files were saved. The files themselves stay.
    func forgetAll() { defaults.removeObject(forKey: Self.names) }
}
