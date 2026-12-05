import Foundation
import os.log

/// Hybrid post-quantum sealing, send side on this shell: put the ML-KEM key
/// notices core authored on a wire.
///
/// The twin of `RosterGossipSender`. Core decides who is owed this identity's
/// ML-KEM public key and seals one notice per contact
/// (`MessageStore.announceOwnKemKey`); once a contact holds the key, core seals
/// every 1:1 envelope to them as a hybrid X25519 + ML-KEM-1024 envelope. This
/// file only picks a socket. The call is idempotent, so it is fired at mesh
/// start, on every relay pass, and when a contact asks for the key; a missed
/// trigger is repaired by the next one.
///
/// Mirrors Android's `KemKeySender.kt`.
enum KemKeySender {
    private static let log = Logger(subsystem: "com.cruisemesh", category: "KemKey")

    /// Tell every contact who is owed this identity's ML-KEM key. Returns how
    /// many notices were queued.
    @discardableResult
    static func announceIfOwed(
        store: MessageStore,
        identity: Identity,
        nowMs: Int64 = Int64(Date().timeIntervalSince1970 * 1_000),
        sendToUser: (Data, Data) -> Bool = { userId, frame in
            MeshRouter.sendToUserId(userId: userId, frame: frame)
        },
        requestSync: () -> Void = { RelaySyncEvents.requestSync() },
        recordSeen: (Data) -> Void = { GossipState.seenIds.record(msgId: $0) }
    ) -> Int {
        let announcement: KemKeyAnnouncement
        do {
            announcement = try store.announceOwnKemKey(identity: identity, nowMs: nowMs)
        } catch {
            log.warning("Could not work out who is owed the post-quantum key: \(String(describing: error), privacy: .public)")
            return 0
        }
        guard !announcement.envelopes.isEmpty else { return 0 }

        requestSync()
        for authored in announcement.envelopes {
            recordSeen(authored.envelope.msgId)
            // A pairwise authored message is filed under its recipient's chat.
            let recipient = authored.message.chatId
            if !sendToUser(recipient, authored.frame) {
                log.info("Queued key notice for \(UserIdHex.encode(recipient), privacy: .public); peer not currently connected")
            }
        }
        log.info(
            "Told \(announcement.envelopes.count, privacy: .public) contact(s) the post-quantum key (\(announcement.alreadyCurrent, privacy: .public) already had it, \(announcement.skippedBlocked, privacy: .public) blocked)"
        )
        return announcement.envelopes.count
    }
}
