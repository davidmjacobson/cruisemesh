package com.cruisemesh.app.notify

import com.cruisemesh.app.mesh.ChatViewEvents
import com.cruisemesh.app.mesh.HostCoreLibrary
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test
import uniffi.cruisemesh_core.Contact
import uniffi.cruisemesh_core.MessageStore
import uniffi.cruisemesh_core.generateIdentity

class ReadMarkerTest {
    companion object {
        init {
            HostCoreLibrary.load()
        }
    }

    @After
    fun tearDown() = ChatViewEvents.unregister()

    @Test
    fun `marking a chat read records it as read and tells the sender`() {
        val me = generateIdentity()
        val friend = generateIdentity()
        val store = MessageStore.open(":memory:")
        val asFriendSeesIt = Contact(me.userId, "Me", me.signPk, me.agreePk, null, null)
        // Any row from the friend will do; authored with their keys and refiled
        // under the chat id this phone uses for them.
        val authored = MessageStore.open(":memory:")
            .authorPairwiseMessage(friend, asFriendSeesIt, 1u, "hi".toByteArray(), null, 1_000L)
        store.insertMessage(authored.message.copy(chatId = friend.userId))
        val viewed = mutableListOf<ByteArray>()
        ChatViewEvents.register { viewed += it }

        ReadMarker.markRead(store, me.userId, friend.userId, isGroup = false)

        assertEquals(1uL, store.outgoingReceiptThrough(friend.userId, friend.userId, 2u))
        assertArrayEquals(friend.userId, viewed.single())
    }
}
