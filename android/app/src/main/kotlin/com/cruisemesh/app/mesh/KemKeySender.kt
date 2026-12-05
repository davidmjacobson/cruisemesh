package com.cruisemesh.app.mesh

import android.util.Log
import com.cruisemesh.app.chat.UserIdHex
import uniffi.cruisemesh_core.Identity
import uniffi.cruisemesh_core.MessageStore

private const val TAG = "KemKeySender"

/**
 * Hybrid post-quantum sealing, send side on this shell: put the ML-KEM key
 * notices core authored on a wire.
 *
 * The twin of [com.cruisemesh.app.devicelink.RosterGossipSender]. Core decides
 * who is owed this identity's ML-KEM public key and seals one notice per
 * contact ([MessageStore.announceOwnKemKey]); once a contact holds the key,
 * core seals every 1:1 envelope to them as a hybrid X25519 + ML-KEM-1024
 * envelope. This file only picks a socket. The call is idempotent, so it is
 * fired at mesh start, on every relay pass, and when a contact asks for the
 * key; a missed trigger is repaired by the next one.
 */
object KemKeySender {

    /** Tell every contact who is owed this identity's ML-KEM key. Returns how many notices were queued. */
    fun announceIfOwed(
        store: MessageStore,
        identity: Identity,
        nowMs: Long = System.currentTimeMillis(),
        sendToUser: (ByteArray, ByteArray) -> Boolean = MeshRouter::sendToUserId,
        requestSync: () -> Unit = RelaySyncEvents::requestSync,
        recordSeen: (ByteArray) -> Unit = { GossipState.seenIds.record(it) },
    ): Int {
        val announcement = try {
            store.announceOwnKemKey(identity, nowMs)
        } catch (e: Exception) {
            Log.w(TAG, "could not work out who is owed the post-quantum key", e)
            return 0
        }
        if (announcement.envelopes.isEmpty()) return 0

        requestSync()
        for (authored in announcement.envelopes) {
            recordSeen(authored.envelope.msgId)
            // A pairwise authored message is filed under its recipient's chat.
            val recipient = authored.message.chatId
            if (!sendToUser(recipient, authored.frame)) {
                Log.i(TAG, "Queued key notice for ${UserIdHex.encode(recipient)}; peer not currently connected")
            }
        }
        Log.i(
            TAG,
            "Told ${announcement.envelopes.size} contact(s) the post-quantum key " +
                "(${announcement.alreadyCurrent} already had it, ${announcement.skippedBlocked} blocked)",
        )
        return announcement.envelopes.size
    }
}
