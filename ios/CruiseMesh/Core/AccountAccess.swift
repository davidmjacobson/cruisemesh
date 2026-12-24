import Foundation

/// The one door to this phone's account: its identity, then its messages.
///
/// iOS launches the app in the background (Bluetooth, push) as soon as the
/// phone has booted, before anybody has unlocked it, and in that state neither
/// the Keychain nor the database can be read. Every entry point asks here
/// first and does nothing when the answer is no, because carrying on would
/// mean inventing a new account on top of the real one.
enum AccountAccess {
    enum Unavailable: Error, Equatable {
        /// Not unlocked since the phone restarted.
        case locked
        case identityUnreadable
        case messagesUnreadable
    }

    private static let lock = NSLock()

    static func open() -> Result<Identity, Unavailable> {
        lock.lock()
        defer { lock.unlock() }
        let identity: Identity
        switch IdentityStore.open() {
        case let .success((opened, created)):
            identity = opened
            // Accounts are tied to one phone, while the message database
            // travels in an iPhone backup. Finding the second without the
            // first means this is a new phone set up from the old one.
            if created, !UITestConfiguration.isEnabled, OnboardingStore.isCompleted() {
                ReplacedAccountNoticeStore.markPending()
            }
        case .failure(.locked):
            return .failure(.locked)
        case .failure(.failed):
            return .failure(.identityUnreadable)
        }
        // Swaps the database file, so never underneath an open connection.
        if !AppStore.isOpen {
            try? BackupService.installPendingRestoreIfNeeded()
        }
        do {
            try AppStore.open()
        } catch {
            return .failure(.messagesUnreadable)
        }
        return .success(identity)
    }
}

/// Whether to tell the person that this phone holds a new account, so their
/// friends have to add them again.
enum ReplacedAccountNoticeStore {
    private static let key = "cruisemesh.account.replaced_notice"

    static func markPending() { AppDefaults.current.set(true, forKey: key) }
    static func isPending() -> Bool { AppDefaults.current.bool(forKey: key) }
    static func dismiss() { AppDefaults.current.removeObject(forKey: key) }
}
