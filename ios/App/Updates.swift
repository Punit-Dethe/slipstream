import CryptoKit
import Foundation
import UIKit

/// What a release says about itself (docs/UPDATES.md). Only `read` makes one, after the signature was checked.
struct UpdateManifest: Decodable, Equatable {
    struct Note: Decodable, Equatable { let title, text: String }

    /// The public half of the key that signs the releases, as a point on P-256.
    static let key = "BDMHMRuDTU7eezBup0I//5vqztvjTCTHa4jOYdA4NCMs86NTszQrIV/sLnM0X32Vvjkf8cxNmMD05hx5RY+NJeM="

    let format: Int
    let version: String
    let notes: [Note]

    /// Nil unless the signature fits these exact bytes and everything the iPhone uses of them is as agreed.
    static func read(_ body: Data, signature: String, key: String = key) -> UpdateManifest? {
        guard let point = Data(base64Encoded: key.trimmingCharacters(in: .whitespacesAndNewlines)),
              let publicKey = try? P256.Signing.PublicKey(x963Representation: point),
              let der = Data(base64Encoded: signature.trimmingCharacters(in: .whitespacesAndNewlines)),
              let signed = try? P256.Signing.ECDSASignature(derRepresentation: der),
              publicKey.isValidSignature(signed, for: body),
              let update = try? JSONDecoder().decode(UpdateManifest.self, from: body),
              update.format == 1, parts(update.version) != nil, (1...6).contains(update.notes.count),
              update.notes.allSatisfy({ (1...40).contains(letters($0.title)) && (1...140).contains(letters($0.text)) })
        else { return nil }
        return update
    }

    /// An app only goes up.
    static func isNewer(_ version: String, than old: String) -> Bool {
        guard let new = parts(version), let old = parts(old) else { return false }
        return old.lexicographicallyPrecedes(new)
    }

    private static func parts(_ version: String) -> [Int]? {
        let parts = version.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 3, parts.allSatisfy({ part in
            (1...6).contains(part.utf8.count) && part.utf8.allSatisfy { (48...57).contains($0) } && (part == "0" || !part.hasPrefix("0"))
        }) else { return nil }
        return parts.compactMap { Int($0) }
    }

    private static func letters(_ text: String) -> Int {
        text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? 0 : text.unicodeScalars.count
    }
}

/// Looks for a new version while the app is open. A sideloaded app cannot install one, so it only leads to the download.
@MainActor
final class Updates: ObservableObject {
    static let site = "https://github.com/Punit-Dethe/slipstream/releases"
    static let own = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0.0.0"

    /// The newer version, if there is one.
    @Published private(set) var newer: UpdateManifest?
    /// The last look found nothing newer, and that was not long ago.
    @Published private(set) var upToDate = false
    @Published private(set) var looking = false
    @Published var automatic: Bool { didSet { defaults.set(automatic, forKey: "updateAutomatic") } }
    /// The card is on screen.
    @Published var open = false

    private let defaults: UserDefaults
    private let own: String
    private let key: String
    private let clock: () -> Date
    private let fetch: (URL) async throws -> Data

    private static let hour: TimeInterval = 3600
    private static let day: TimeInterval = 24 * hour

    init(defaults: UserDefaults = .standard, own: String = Updates.own, key: String = UpdateManifest.key,
         clock: @escaping () -> Date = Date.init, fetch: @escaping (URL) async throws -> Data = Updates.load) {
        self.defaults = defaults
        self.own = own
        self.key = key
        self.clock = clock
        self.fetch = fetch
        automatic = defaults.object(forKey: "updateAutomatic") as? Bool ?? true
        // What the last look found. It is checked again like a new one.
        if let body = defaults.data(forKey: "updateManifest"),
           let found = UpdateManifest.read(body, signature: defaults.string(forKey: "updateSignature") ?? "", key: key),
           UpdateManifest.isNewer(found.version, than: own) { newer = found }
        let since = clock().timeIntervalSince1970 - defaults.double(forKey: "updateLooked")
        upToDate = newer == nil && since >= 0 && since < 7 * Self.day
    }

    func pretendForPictures() {
        #if DEBUG
        newer = UpdateManifest(format: 1, version: "0.2.5", notes: [
            .init(title: "Updates by themselves", text: "Perch tells you when something new is out and puts it in place."),
            .init(title: "A calmer shelf", text: "Cards open a little faster and stay where you left them."),
            .init(title: "A nicer goodbye", text: "Signing in with Google ends on a page of our own.")
        ])
        #endif
    }

    /// Asked every minute while the app is on screen; looks once a day.
    func lookIfDue() async {
        let wait = defaults.double(forKey: "updateDue") - clock().timeIntervalSince1970
        if automatic, wait <= 0 || wait > Self.day { _ = await look() }
    }

    /// Returns whether it could look.
    func look() async -> Bool {
        guard !looking else { return true }
        looking = true
        defer { looking = false }
        do {
            let body = try await fetch(URL(string: Self.site + "/latest/download/update.json")!)
            let signature = String(decoding: try await fetch(URL(string: Self.site + "/latest/download/update.json.sig")!), as: UTF8.self)
            defaults.set(clock().timeIntervalSince1970 + Self.day, forKey: "updateDue")
            guard let found = UpdateManifest.read(body, signature: signature, key: key) else { return false }
            newer = UpdateManifest.isNewer(found.version, than: own) ? found : nil
            upToDate = newer == nil
            defaults.set(clock().timeIntervalSince1970, forKey: "updateLooked")
            defaults.set(newer == nil ? nil : body, forKey: "updateManifest")
            defaults.set(newer == nil ? nil : signature, forKey: "updateSignature")
            return true
        } catch {
            // Not a whole day without a look because the iPhone was offline for a moment.
            defaults.set(clock().timeIntervalSince1970 + Self.hour, forKey: "updateDue")
            return false
        }
    }

    /// There is a version the user has not been told about.
    var isNews: Bool {
        guard automatic, !open, let newer else { return false }
        return newer.version != defaults.string(forKey: "updateAnnounced")
    }

    func show() {
        guard let newer else { return }
        defaults.set(newer.version, forKey: "updateAnnounced")
        open = true
    }

    /// Shows the card by itself once the user is just looking at the page: nothing is open over it and nothing scrolls.
    func announce() async {
        while !Task.isCancelled, isNews {
            try? await Task.sleep(for: .milliseconds(1500))
            let scene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first { $0.activationState == .foregroundActive }
            guard !Task.isCancelled, isNews, let root = scene?.keyWindow?.rootViewController,
                  root.presentedViewController == nil, RunLoop.main.currentMode != .tracking else { continue }
            show()
        }
    }

    nonisolated static func load(_ url: URL) async throws -> Data {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.timeoutIntervalForRequest = 15
        // The usual one names the app and the version of the system.
        configuration.httpAdditionalHeaders = ["User-Agent": "Perch"]
        let session = URLSession(configuration: configuration)
        defer { session.finishTasksAndInvalidate() }
        let (bytes, response) = try await session.bytes(from: url)
        guard (response as? HTTPURLResponse)?.statusCode == 200 else { throw URLError(.badServerResponse) }
        var body = Data()
        for try await byte in bytes {
            guard body.count < 64 << 10 else { throw URLError(.dataLengthExceedsMaximum) }
            body.append(byte)
        }
        return body
    }
}
