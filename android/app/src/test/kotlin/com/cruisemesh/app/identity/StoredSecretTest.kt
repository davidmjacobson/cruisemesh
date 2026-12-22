package com.cruisemesh.app.identity

import java.security.InvalidKeyException
import java.security.KeyStoreException
import java.security.ProviderException
import java.security.UnrecoverableKeyException
import javax.crypto.AEADBadTagException
import javax.crypto.IllegalBlockSizeException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.cruisemesh_core.Identity

class StoredSecretTest {
    private fun read(stored: Boolean = true, open: () -> ByteArray?) =
        readStoredSecret(hasStoredBytes = stored, openStored = open, decode = { it.decodeToString() })

    @Test
    fun `nothing stored is missing and never touches the keystore`() {
        assertEquals(StoredSecret.Missing, read(stored = false) { error("asked the keystore") })
    }

    @Test
    fun `readable bytes are found`() {
        assertEquals(StoredSecret.Found("me"), read { "me".toByteArray() })
    }

    @Test
    fun `a keystore that is not answering is temporary`() {
        val busy = listOf(
            UnrecoverableKeyException("Failed to obtain information about key"),
            InvalidKeyException("Keystore operation failed", KeyStoreException("System error")),
            IllegalBlockSizeException().apply { initCause(KeyStoreException("Too many operations")) },
            KeyStoreException("AndroidKeyStore not found"),
        )
        for (error in busy) assertTrue("$error", read { throw error } is StoredSecret.Unavailable)
        assertTrue(read { throw ProviderException("Keystore binder died") } is StoredSecret.Unavailable)
        assertTrue(read { error("not initialised") } is StoredSecret.Unavailable)
    }

    @Test
    fun `bytes the key does not match are unreadable, however deeply that is wrapped`() {
        assertTrue(read { throw AEADBadTagException() } is StoredSecret.Unreadable)
        assertTrue(
            read { throw IllegalBlockSizeException().apply { initCause(AEADBadTagException()) } }
                is StoredSecret.Unreadable,
        )
    }

    @Test
    fun `a missing key and damaged bytes are unreadable`() {
        assertTrue(read { null } is StoredSecret.Unreadable)
        assertTrue(read { throw IllegalArgumentException("bad base-64") } is StoredSecret.Unreadable)
        val undecodable = readStoredSecret<String>(true, { ByteArray(3) }, { error("too short") })
        assertTrue(undecodable is StoredSecret.Unreadable)
    }

    private val stored = Identity(ByteArray(16) { 1 }, ByteArray(32), ByteArray(32), ByteArray(32), ByteArray(32))
    private val fresh = Identity(ByteArray(16) { 2 }, ByteArray(32), ByteArray(32), ByteArray(32), ByteArray(32))
    private var setAside = false
    private var created = false

    private fun resolve(outcome: StoredSecret<Identity>, create: () -> Identity = { fresh }) =
        resolveIdentity(outcome, setAside = { setAside = true }, create = { created = true; create() })

    @Test
    fun `an account that cannot be read right now is never replaced`() {
        val opening = resolve(StoredSecret.Unavailable(KeyStoreException()))
        assertTrue(opening is IdentityOpening.Unavailable)
        assertFalse(created)
        assertFalse(setAside)
    }

    @Test
    fun `an existing account is used as it is`() {
        assertEquals(IdentityOpening.Ready(stored, false), resolve(StoredSecret.Found(stored)))
        assertFalse(created)
    }

    @Test
    fun `a new phone gets an account without a notice`() {
        assertEquals(IdentityOpening.Ready(fresh, false), resolve(StoredSecret.Missing))
        assertFalse(setAside)
    }

    @Test
    fun `an account nothing can open is kept aside and its replacement announced`() {
        assertEquals(IdentityOpening.Ready(fresh, true), resolve(StoredSecret.Unreadable(null)))
        assertTrue(setAside)
    }

    @Test
    fun `an account that could not be saved is not handed out`() {
        val opening = resolve(StoredSecret.Missing) { throw java.io.IOException("disk full") }
        assertTrue(opening is IdentityOpening.Unavailable)
    }
}
