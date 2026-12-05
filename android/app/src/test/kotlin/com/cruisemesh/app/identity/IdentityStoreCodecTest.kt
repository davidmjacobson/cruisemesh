package com.cruisemesh.app.identity

import kotlin.random.Random
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test
import com.cruisemesh.app.mesh.HostCoreLibrary
import uniffi.cruisemesh_core.Identity
import uniffi.cruisemesh_core.coreIdentityEnsureKem

class IdentityStoreCodecTest {
    companion object {
        init {
            HostCoreLibrary.load()
        }
    }

    private fun randomIdentity() = Identity(
        userId = Random.nextBytes(16),
        signPk = Random.nextBytes(32),
        signSk = Random.nextBytes(32),
        agreePk = Random.nextBytes(32),
        agreeSk = Random.nextBytes(32),
    )

    @Test
    fun `encode then decode round trips every field`() {
        val identity = randomIdentity()
        val decoded = decodeIdentity(encodeIdentity(identity))

        assertArrayEquals(identity.userId, decoded.userId)
        assertArrayEquals(identity.signPk, decoded.signPk)
        assertArrayEquals(identity.signSk, decoded.signSk)
        assertArrayEquals(identity.agreePk, decoded.agreePk)
        assertArrayEquals(identity.agreeSk, decoded.agreeSk)
    }

    @Test
    fun `encoded blob is exactly the sum of field sizes`() {
        val encoded = encodeIdentity(randomIdentity())
        assertEquals(144, encoded.size)
    }

    @Test
    fun `an upgraded identity persists its ML-KEM seed and keeps its classical keys`() {
        val legacy = randomIdentity()
        assertNull(decodeIdentity(encodeIdentity(legacy)).kemSeed)

        val upgraded = coreIdentityEnsureKem(legacy)
        assertNotNull(upgraded.kemSeed)
        val seed = upgraded.kemSeed!!
        assertEquals(64, seed.size)
        assertArrayEquals(legacy.agreeSk, upgraded.agreeSk)

        val encoded = encodeIdentity(upgraded)
        assertEquals(144 + 64, encoded.size)
        assertArrayEquals(seed, decodeIdentity(encoded).kemSeed)
        // Idempotent: an identity that has a seed keeps it.
        assertArrayEquals(seed, coreIdentityEnsureKem(upgraded).kemSeed)
    }

    @Test
    fun `decode rejects a truncated blob rather than misreading fields`() {
        val truncated = encodeIdentity(randomIdentity()).copyOfRange(0, 100)
        assertThrows(IllegalArgumentException::class.java) { decodeIdentity(truncated) }
    }
}
