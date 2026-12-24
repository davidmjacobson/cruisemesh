package com.cruisemesh.app.mesh

import android.util.Log
import uniffi.cruisemesh_core.MessageStore

private const val TAG = "NewMail"

/**
 * Messages somebody wrote while the person they are for was out of reach. Core
 * holds a reconnect's full exchange back for up to a minute; these go across at
 * once. When to is core's call (`note_new_mail` in `spray_policy.rs`); this
 * only turns the answer into frames.
 */
internal object NewMail {
    /** @param acknowledgedThrough the last message of ours the contact confirmed. */
    fun noteDirect(contactUserId: ByteArray, acknowledgedThrough: ULong) =
        SprayPolicy.noteNewMail(contactUserId, contactUserId, acknowledgedThrough)

    /** Members in reach just received the message itself, so only the others are owed it. */
    fun noteGroup(groupId: ByteArray, memberUserIds: List<ByteArray>, ownUserId: ByteArray, lamport: ULong) {
        for (member in memberUserIds) {
            if (member.contentEquals(ownUserId) || MeshRouter.routeFor(member) != null) continue
            SprayPolicy.noteNewMail(member, groupId, lamport - 1uL)
        }
    }

    /** Sends [peerUserId] what is waiting for them on [address]. */
    fun handOver(store: MessageStore, ownUserId: ByteArray, peerUserId: ByteArray, address: String) {
        for (mail in SprayPolicy.takeNewMail(peerUserId, address)) {
            var bytes = 0L
            try {
                val confirmed = if (mail.chatId.contentEquals(peerUserId)) {
                    store.receiptThrough(peerUserId, ownUserId, RECEIPT_TYPE_DELIVERED)
                } else {
                    store.groupReceiptThrough(mail.chatId, ownUserId, peerUserId, RECEIPT_TYPE_DELIVERED)
                }
                val waiting = store.outboundEnvelopesAfter(mail.chatId, ownUserId, maxOf(mail.afterLamport, confirmed))
                for (envelope in waiting) {
                    val frame = encodeOutboundEnvelopeFrame(envelope)
                    if (!MeshRouter.sendToUserId(peerUserId, frame)) {
                        SprayPolicy.noteNewMail(peerUserId, mail.chatId, envelope.lamport - 1uL)
                        break
                    }
                    bytes += frame.size
                }
                if (bytes > 0L) Log.i(TAG, "Handed over $bytes bytes written while $address was away")
            } catch (e: Exception) {
                // Still queued; the exchange core is holding back will offer it.
                Log.w(TAG, "Could not hand over waiting messages", e)
            }
            SprayPolicy.noteBytesQueued(address, bytes)
        }
    }
}
