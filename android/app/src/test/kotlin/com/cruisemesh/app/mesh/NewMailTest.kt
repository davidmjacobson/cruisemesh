package com.cruisemesh.app.mesh

import com.cruisemesh.app.chat.RealMeshSender
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.cruisemesh_core.Contact
import uniffi.cruisemesh_core.Identity
import uniffi.cruisemesh_core.MessageStore
import uniffi.cruisemesh_core.generateIdentity

class NewMailTest {
    companion object {
        init {
            HostCoreLibrary.load()
        }
    }

    private val me = generateIdentity()
    private val friend = generateIdentity()
    private val store = MessageStore.open(":memory:")
    private val sent = mutableListOf<String>()

    private fun contact(identity: Identity) =
        Contact(identity.userId, "Friend", identity.signPk, identity.agreePk, null, null)

    private fun connect(identity: Identity, address: String) {
        MeshRouter.registerCentral { to, _ -> sent += to }
        MeshRouter.onConnected(address, MeshRouterState.Transport.CENTRAL)
        MeshRouter.onHello(address, identity.userId)
    }

    private fun handOver() = NewMail.handOver(store, me.userId, friend.userId, "LINK")

    @After
    fun tearDown() {
        MeshRouter.reset()
        MeshRouter.unregisterCentral()
        SprayPolicy.reset()
    }

    @Test
    fun `messages written while apart cross once on the next connection`() {
        val sender = RealMeshSender(store, me, Runnable::run)
        sender.sendText(contact(friend), "one")
        sender.sendText(contact(friend), "two")
        connect(friend, "LINK")

        handOver()
        assertEquals(listOf("LINK", "LINK"), sent)

        handOver()
        assertEquals("a flapping link must not replay them", 2, sent.size)
    }

    @Test
    fun `messages the friend already confirmed are not sent again`() {
        RealMeshSender(store, me, Runnable::run).sendText(contact(friend), "one")
        store.recordReceipt(friend.userId, me.userId, RECEIPT_TYPE_DELIVERED, 1uL, null, 0L)
        connect(friend, "LINK")
        handOver()
        assertTrue(sent.isEmpty())
    }

    @Test
    fun `mail that cannot be sent is kept for the next connection`() {
        RealMeshSender(store, me, Runnable::run).sendText(contact(friend), "one")
        handOver()
        connect(friend, "LINK")
        handOver()
        assertEquals(1, sent.size)
    }

    @Test
    fun `a group message is owed only to members out of reach`() {
        val near = generateIdentity()
        connect(near, "NEAR")
        NewMail.noteGroup(ByteArray(16) { 9 }, listOf(me, near, friend).map { it.userId }, me.userId, 5uL)

        assertTrue(SprayPolicy.takeNewMail(near.userId, "NEAR").isEmpty())
        assertTrue(SprayPolicy.takeNewMail(me.userId, "LINK").isEmpty())
        assertEquals(4uL, SprayPolicy.takeNewMail(friend.userId, "LINK").single().afterLamport)
    }
}
