import Foundation
import Security

/// Persists the UniFFI `Identity` in the iOS Keychain (AES-GCM not needed —
/// Keychain is the platform secret store, DESIGN.md §6.2).
enum IdentityStore {
    private static let service = "com.cruisemesh.app.identity"
    private static var account: String {
        "device-identity" + (UITestConfiguration.identityAccountSuffix ?? "")
    }

    private static let lock = NSLock()

    /// Load the stored identity, upgrading it with an ML-KEM-1024 seed (hybrid
    /// post-quantum sealing) the first time a build that knows about the seed
    /// loads an identity saved without one. Locked so two callers racing at
    /// start mint one seed between them: the key announced to contacts must be
    /// the key that stays in the Keychain. Mirrors Android's `IdentityStore`.
    static func load() -> Identity? {
        lock.lock()
        defer { lock.unlock() }
        guard let stored = loadStored() else { return nil }
        if stored.kemSeed != nil { return stored }
        let upgraded = coreIdentityEnsureKem(identity: stored)
        saveUnlocked(upgraded)
        return upgraded
    }

    private static func loadStored() -> Identity? {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        guard status == errSecSuccess, let data = item as? Data else { return nil }
        return decodeIdentity(data)
    }

    static func save(_ identity: Identity) {
        lock.lock()
        defer { lock.unlock() }
        saveUnlocked(identity)
    }

    private static func saveUnlocked(_ identity: Identity) {
        let data = encodeIdentity(identity)
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        SecItemDelete(query as CFDictionary)
        var add = query
        add[kSecValueData as String] = data
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        SecItemAdd(add as CFDictionary, nil)
    }

    static func loadOrCreate() -> Identity {
        if let existing = load() { return existing }
        lock.lock()
        defer { lock.unlock() }
        if let existing = loadStored() { return existing }
        let identity = generateIdentity()
        saveUnlocked(identity)
        return identity
    }

    static func encodeIdentity(_ identity: Identity) -> Data {
        Data(encodeIdentityBytes(identity: identity))
    }

    static func decodeIdentity(_ data: Data) -> Identity? {
        try? decodeIdentityBytes(bytes: data)
    }
}
