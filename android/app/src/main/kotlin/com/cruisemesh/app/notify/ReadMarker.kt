package com.cruisemesh.app.notify

import com.cruisemesh.app.chat.ChatEvents
import com.cruisemesh.app.mesh.ChatViewEvents
import uniffi.cruisemesh_core.MessageStore

private const val RECEIPT_TYPE_READ: UByte = 2u

/**
 * Marks a chat read without opening it, for the notification's button and the
 * chat list's menu: this phone's own read state, then the same read receipts
 * opening the chat would have sent.
 */
internal object ReadMarker {
    fun markRead(store: MessageStore, ownUserId: ByteArray, chatId: ByteArray, isGroup: Boolean) {
        val senderIds = if (isGroup) {
            store.getGroup(chatId)?.memberUserIds.orEmpty().filterNot { it.contentEquals(ownUserId) }
        } else {
            listOf(chatId)
        }
        for (senderId in senderIds) {
            val through = store.highestLamport(chatId, senderId)
            if (through > 0uL) store.recordOutgoingReceipt(chatId, senderId, RECEIPT_TYPE_READ, through)
        }
        // Durable already, so a stopped mesh costs nothing: the receipts go out
        // with the next sync.
        ChatViewEvents.onChatViewed(chatId)
        ChatEvents.notifyChatChanged(chatId)
    }
}
