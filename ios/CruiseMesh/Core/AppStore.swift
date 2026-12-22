import Foundation
import os.log

/// Single on-device `MessageStore` (messages + contacts), same role as Android `AppStore`.
enum AppStore {
    private static var cached: MessageStore?
    private static let lock = NSLock()
    private static let log = Logger(subsystem: "com.cruisemesh", category: "AppStore")

    /// Set when `get()` had to recover from a corrupt/unopenable database by
    /// moving the bad file aside and starting fresh (FI9). Consumed once via
    /// `consumeRecoveryNotice()` so a caller (`ChatListView`) can surface it.
    private static var recoveryNoticePending = false

    static var databaseURL: URL {
        if let testURL = UITestConfiguration.databaseURL { return testURL }
        return FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
            .appendingPathComponent("CruiseMesh", isDirectory: true)
            .appendingPathComponent("messages.sqlite")
    }

    static var isOpen: Bool {
        lock.lock()
        defer { lock.unlock() }
        return cached != nil
    }

    static func get() -> MessageStore {
        do {
            return try open()
        } catch {
            // `AccountAccess` opens the store before anything else may ask for
            // it, so this is unreachable in practice. Stopping is still better
            // than the alternative this replaced, which was to set a healthy
            // database aside because the disk was full.
            fatalError("Message store unavailable: \(error)")
        }
    }

    /// Opens the store, or throws when the phone's condition (still locked
    /// after a restart, storage full) is in the way and trying again later is
    /// the right answer. Only a damaged database is moved aside.
    @discardableResult
    static func open() throws -> MessageStore {
        lock.lock()
        defer { lock.unlock() }
        if let cached { return cached }
        let dir = databaseURL.deletingLastPathComponent()
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let path = databaseURL.path
        let store: MessageStore
        do {
            store = try MessageStore.open(path: path)
        } catch {
            guard shouldMoveAside(after: error) else {
                log.error("MessageStore.open failed for now: \(String(describing: error), privacy: .public)")
                throw error
            }
            // A corrupt/unopenable DB used to be a crash loop at launch
            // (FI9). Move the bad file aside (with its -wal/-shm siblings)
            // and start fresh rather than crashing every time the app opens.
            log.error("MessageStore.open failed: \(String(describing: error), privacy: .public); moving database aside and starting fresh")
            moveAsideUnopenableDatabase(path: path)
            store = try MessageStore.open(path: path)
            recoveryNoticePending = true
        }
        cached = store
        return store
    }

    static func shouldMoveAside(after error: Error) -> Bool {
        !storeOpenFailureIsTemporary(errorText: String(describing: error))
    }

    /// True at most once per recovery — callers should surface it and it
    /// won't fire again until another recovery happens.
    static func consumeRecoveryNotice() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        defer { recoveryNoticePending = false }
        return recoveryNoticePending
    }

    private static func moveAsideUnopenableDatabase(path: String) {
        let fm = FileManager.default
        let suffix = "corrupt-\(Int(Date().timeIntervalSince1970))"
        for ext in ["", "-wal", "-shm"] {
            let src = path + ext
            guard fm.fileExists(atPath: src) else { continue }
            let dst = path + "." + suffix + ext
            try? fm.removeItem(atPath: dst)
            try? fm.moveItem(atPath: src, toPath: dst)
        }
    }
}
