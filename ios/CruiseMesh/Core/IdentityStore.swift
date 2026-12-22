import Foundation
import Security

/// Persists the UniFFI `Identity` in the iOS Keychain (AES-GCM not needed —
/// Keychain is the platform secret store, DESIGN.md §6.2).
enum IdentityStore {
    private static let service = "com.cruisemesh.app.identity"
    private static var account: String {
        "device-identity" + (UITestConfiguration.identityAccountSuffix ?? "")
    }

    /// What a Keychain read actually found. Only `missing` means this phone
    /// has no account; every other failure means "not readable right now", and
    /// treating those as missing would replace a real account with a new one.
    enum ReadOutcome: Equatable {
        case found(Identity)
        case missing
        /// The phone has restarted and has not been unlocked since. iOS can
        /// launch the app in this state (a Bluetooth or push wake).
        case locked
        /// The item exists but its bytes are not an identity.
        case unreadable(Data)
        /// This build has no Keychain access at all: an unsigned simulator or
        /// test build, never an installed one.
        case noKeychain
        case failed(OSStatus)
    }

    /// Why no identity could be handed out.
    enum OpenFailure: Error, Equatable {
        case locked
        case failed(OSStatus)
    }

    static func classify(status: OSStatus, data: Data?) -> ReadOutcome {
        switch status {
        case errSecSuccess:
            guard let data else { return .failed(errSecDecode) }
            return decodeIdentity(data).map(ReadOutcome.found) ?? .unreadable(data)
        case errSecItemNotFound:
            return .missing
        case errSecInteractionNotAllowed:
            return .locked
        case errSecMissingEntitlement:
            return .noKeychain
        default:
            return .failed(status)
        }
    }

    static func read() -> ReadOutcome {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        return classify(status: status, data: item as? Data)
    }

    static func load() -> Identity? {
        switch read() {
        case let .found(identity): return identity
        case .noKeychain: return sessionIdentity
        case .missing, .locked, .unreadable, .failed: return nil
        }
    }

    /// Replaces the stored identity in place. Updating rather than deleting
    /// and re-adding means a failure part-way leaves the old one intact.
    @discardableResult
    static func save(_ identity: Identity) -> OSStatus {
        let status = write(encodeIdentity(identity), account: account)
        if status == errSecMissingEntitlement { sessionIdentity = identity }
        return status
    }

    /// This phone's identity, created only when the Keychain positively says
    /// there is none. `created` tells the caller a new account was just made.
    static func open() -> Result<(identity: Identity, created: Bool), OpenFailure> {
        switch read() {
        case let .found(identity):
            return .success((identity, false))
        case .locked:
            return .failure(.locked)
        case let .failed(status):
            return .failure(.failed(status))
        case .noKeychain:
            if let sessionIdentity { return .success((sessionIdentity, false)) }
        case let .unreadable(data):
            // Nothing can use these bytes, but keep them: they are the only
            // copy of whatever account this was.
            write(data, account: account + ".unreadable")
        case .missing:
            break
        }
        let identity = generateIdentity()
        switch save(identity) {
        case errSecSuccess, errSecMissingEntitlement:
            return .success((identity, true))
        case errSecInteractionNotAllowed:
            return .failure(.locked)
        case let status:
            return .failure(.failed(status))
        }
    }

    /// Stand-in for the Keychain in a build that has none; see `noKeychain`.
    private static var sessionIdentity: Identity?

    @discardableResult
    private static func write(_ data: Data, account: String) -> OSStatus {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        let values: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let updated = SecItemUpdate(query as CFDictionary, values as CFDictionary)
        guard updated == errSecItemNotFound else { return updated }
        return SecItemAdd(query.merging(values) { _, new in new } as CFDictionary, nil)
    }

    static func encodeIdentity(_ identity: Identity) -> Data {
        Data(encodeIdentityBytes(identity: identity))
    }

    static func decodeIdentity(_ data: Data) -> Identity? {
        try? decodeIdentityBytes(bytes: data)
    }
}
