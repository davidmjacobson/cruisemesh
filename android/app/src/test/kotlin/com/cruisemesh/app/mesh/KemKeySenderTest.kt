package com.cruisemesh.app.mesh

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.cruisemesh_core.Contact
import uniffi.cruisemesh_core.Identity
import uniffi.cruisemesh_core.MessageStore
import uniffi.cruisemesh_core.coreIdentityKemPublicKey
import uniffi.cruisemesh_core.decodeExtendedMessageBody
import uniffi.cruisemesh_core.decodeKemKeyContent
import uniffi.cruisemesh_core.generateIdentity
import uniffi.cruisemesh_core.openMessage

/**
 * Hybrid post-quantum sealing on this shell: the key notice goes out once per
 * contact, the receiving store learns the key, and from then on core seals
 * every 1:1 envelope to that contact as a version-3 hybrid envelope.
 */
class KemKeySenderTest {
    companion object {
        private const val HYBRID_ENVELOPE_VERSION: Byte = 3

        init {
            HostCoreLibrary.load()
        }
    }

    @Test
    fun announcesOnceThenTheReceiverSealsHybrid() {
        val alice = generateIdentity()
        val bob = generateIdentity()
        val aliceStore = MessageStore.open(":memory:")
        val bobStore = MessageStore.open(":memory:")
        aliceStore.upsertContact(contactFor(bob, "Bob"))
        bobStore.upsertContact(contactFor(alice, "Alice"))

        var syncRequests = 0
        val sent = mutableListOf<ByteArray>()
        val told = KemKeySender.announceIfOwed(
            store = aliceStore,
            identity = alice,
            sendToUser = { recipient, _ -> sent += recipient; false },
            requestSync = { syncRequests += 1 },
            recordSeen = {},
        )
        assertEquals(1, told)
        assertEquals(1, syncRequests)
        assertArrayEquals(bob.userId, sent.single())

        // Idempotent: a second pass tells nobody.
        assertEquals(
            0,
            KemKeySender.announceIfOwed(aliceStore, alice, sendToUser = { _, _ -> false }, requestSync = {}, recordSeen = {}),
        )

        val notice = aliceStore
            .outboundEnvelopesAfter(bob.userId, alice.userId, 0uL)
            .map { decodeExtendedMessageBody(openMessage(bob, it.sealed).payload) }
            .single { it.kind == KIND_KEM_KEY }
        val content = decodeKemKeyContent(notice.content)
        assertArrayEquals(coreIdentityKemPublicKey(alice), content.kemPk)
        assertTrue("Alice does not hold Bob's key yet, so she asks", content.wantsYours)

        assertTrue(bobStore.applyContactKemKey(alice.userId, content, notice.timestamp, notice.timestamp))
        assertNotNull(bobStore.contactKemPublicKey(alice.userId))

        val authored = bobStore.authorPairwiseMessage(
            bob,
            contactFor(alice, "Alice"),
            KIND_TEXT,
            "hello".toByteArray(),
            null,
            System.currentTimeMillis(),
        )
        assertEquals(HYBRID_ENVELOPE_VERSION, authored.envelope.sealed[0])
        assertEquals("hello", String(openMessage(alice, authored.envelope.sealed).payload.let {
            decodeExtendedMessageBody(it).content
        }))
    }

    @Test
    fun anIdentityWithoutAKemSeedAnnouncesNothing() {
        val legacy = generateIdentity().copy(kemSeed = null)
        val store = MessageStore.open(":memory:")
        store.upsertContact(contactFor(generateIdentity(), "Bob"))
        assertEquals(
            0,
            KemKeySender.announceIfOwed(store, legacy, sendToUser = { _, _ -> false }, requestSync = {}, recordSeen = {}),
        )
        assertFalse(store.listContacts().any { store.contactKemPublicKey(it.userId) != null })
    }

    private fun contactFor(identity: Identity, name: String) = Contact(
        userId = identity.userId,
        name = name,
        signPk = identity.signPk,
        agreePk = identity.agreePk,
        relayUrl = null,
        relayToken = null,
    )
}
