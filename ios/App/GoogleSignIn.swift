import AuthenticationServices
import CryptoKit
import Foundation
import Security
import UIKit

enum CloudError: LocalizedError, Equatable {
    case configuration, cancelled, signInFailed, permission, signInAgain, rateLimited, unavailable, invalid, missing, quota
    case http(Int)

    var errorDescription: String? {
        switch self {
        case .configuration: return "Google sign-in is unavailable in this build."
        case .cancelled: return "Sign-in was cancelled."
        case .signInFailed: return "Couldn’t open Google sign-in. Try again."
        case .permission: return "Allow Slipstream to access its files in Google Drive to turn on cloud backup."
        case .signInAgain: return "Sign in again"
        case .rateLimited: return "Google Drive is busy. Slipstream will try again shortly."
        case .unavailable: return "Google Drive is temporarily unavailable."
        case .invalid: return "Slipstream couldn’t verify the data in Google Drive."
        case .missing: return "This file is unavailable in Google Drive."
        case .quota: return "Google Drive is full. Free some space to resume backup."
        case .http: return "Google Drive couldn’t complete the request."
        }
    }
}

enum CloudKeychain {
    private static func query(_ account: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "app.slipstream.ios.drive", kSecAttrAccount as String: account]
    }

    static func read(_ account: String) throws -> Data? {
        var attributes = query(account)
        attributes[kSecReturnData as String] = true
        attributes[kSecMatchLimit as String] = kSecMatchLimitOne
        var value: CFTypeRef?
        let status = SecItemCopyMatching(attributes as CFDictionary, &value)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = value as? Data else { throw CloudError.unavailable }
        return data
    }

    static func save(_ data: Data, as account: String) throws {
        let key = query(account)
        let value = [kSecValueData as String: data]
        let status = SecItemUpdate(key as CFDictionary, value as CFDictionary)
        if status == errSecSuccess { return }
        guard status == errSecItemNotFound else { throw CloudError.unavailable }
        var attributes = key
        attributes[kSecValueData as String] = data
        attributes[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        guard SecItemAdd(attributes as CFDictionary, nil) == errSecSuccess else { throw CloudError.unavailable }
    }

    static func remove(_ account: String) throws {
        let status = SecItemDelete(query(account) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw CloudError.unavailable }
    }
}

struct GoogleAuthorization {
    static let scope = "https://www.googleapis.com/auth/drive.file"
    let client: String
    let verifier: String
    let state: String

    var scheme: String { client.split(separator: ".").reversed().joined(separator: ".") }
    var redirect: String { "\(scheme):/oauth2redirect" }

    static func create(client: String) throws -> Self {
        func random() throws -> String {
            var bytes = [UInt8](repeating: 0, count: 32)
            let count = bytes.count
            let status = bytes.withUnsafeMutableBytes { SecRandomCopyBytes(kSecRandomDefault, count, $0.baseAddress!) }
            guard status == errSecSuccess else { throw CloudError.unavailable }
            return base64URL(Data(bytes))
        }
        return try Self(client: client, verifier: random(), state: random())
    }

    private static func base64URL(_ bytes: Data) -> String {
        bytes.base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }

    var url: URL {
        var url = URLComponents(string: "https://accounts.google.com/o/oauth2/v2/auth")!
        let challenge = Self.base64URL(Data(SHA256.hash(data: Data(verifier.utf8))))
        url.queryItems = [
            .init(name: "client_id", value: client), .init(name: "redirect_uri", value: redirect),
            .init(name: "response_type", value: "code"), .init(name: "scope", value: Self.scope),
            .init(name: "code_challenge", value: challenge), .init(name: "code_challenge_method", value: "S256"),
            .init(name: "state", value: state), .init(name: "access_type", value: "offline"),
            .init(name: "prompt", value: "consent select_account"),
        ]
        return url.url!
    }

    static func hasScope(_ value: String?) -> Bool {
        value?.split(whereSeparator: \.isWhitespace).contains(Substring(scope)) == true
    }

    func code(_ callback: URL) throws -> String {
        guard let url = URLComponents(url: callback, resolvingAgainstBaseURL: false),
              url.scheme == scheme, url.host == nil, url.path == "/oauth2redirect",
              url.fragment == nil,
              let query = url.queryItems,
              query.filter({ $0.name == "state" }).map(\.value) == [state] else { throw CloudError.invalid }
        if query.contains(where: { $0.name == "error" && $0.value == "access_denied" }) {
            throw CloudError.permission
        }
        let codes = query.filter { $0.name == "code" }
        guard codes.count == 1, let code = codes.first?.value, !code.isEmpty else { throw CloudError.invalid }
        return code
    }
}

@MainActor
final class GoogleSignIn: NSObject, ASWebAuthenticationPresentationContextProviding {
    private var session: ASWebAuthenticationSession?
    private var window: UIWindow?
    private var completion: CheckedContinuation<URL, Error>?

    func authorize(_ request: GoogleAuthorization) async throws -> String {
        guard let window = UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene })
            .filter({ $0.activationState == .foregroundActive }).flatMap(\.windows).first(where: \.isKeyWindow)
        else { throw CloudError.signInFailed }
        self.window = window
        defer { session = nil; self.window = nil }
        let callback = try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<URL, Error>) in
                completion = continuation
                let session = ASWebAuthenticationSession(url: request.url, callbackURLScheme: request.scheme) { [weak self] url, error in
                    Task { @MainActor in
                        if let url { self?.finish(.success(url)) }
                        else { self?.finish(.failure(Self.callbackError(error))) }
                    }
                }
                session.presentationContextProvider = self
                self.session = session
                if Task.isCancelled { finish(.failure(CloudError.cancelled)) }
                else if !session.start() { finish(.failure(CloudError.signInFailed)) }
            }
        } onCancel: {
            Task { @MainActor in
                self.session?.cancel()
                self.finish(.failure(CloudError.cancelled))
            }
        }
        return try request.code(callback)
    }

    nonisolated static func callbackError(_ error: Error?) -> CloudError {
        (error as? ASWebAuthenticationSessionError)?.code == .canceledLogin ? .cancelled : .signInFailed
    }

    private func finish(_ result: Result<URL, Error>) {
        let waiting = completion
        completion = nil
        waiting?.resume(with: result)
    }

    func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
        window ?? UIWindow()
    }
}
