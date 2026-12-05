package com.cruisemesh.app.identity

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import android.util.Log
import com.cruisemesh.app.persist
import java.security.GeneralSecurityException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import uniffi.cruisemesh_core.Identity
import uniffi.cruisemesh_core.CoreBackupException
import uniffi.cruisemesh_core.coreIdentityEnsureKem
import uniffi.cruisemesh_core.decodeIdentityBytes
import uniffi.cruisemesh_core.encodeIdentityBytes

private const val PREFS_NAME = "cruisemesh_identity"
private const val PREF_CIPHERTEXT = "identity_ciphertext"
private const val PREF_IV = "identity_iv"
private const val KEYSTORE_ALIAS = "cruisemesh_identity_key"
private const val ANDROID_KEYSTORE = "AndroidKeyStore"
private const val TRANSFORMATION = "AES/GCM/NoPadding"
private const val GCM_TAG_LENGTH_BITS = 128

/**
 * Persists the on-device [Identity] (Ed25519 + X25519 secret key material, and
 * the ML-KEM-1024 seed for hybrid post-quantum sealing)
 * across app restarts, encrypted with an AES-256-GCM key that lives in the
 * Android Keystore and never leaves it. `core/src/identity.rs` deliberately
 * doesn't persist anything itself -- its doc comment calls out Android
 * Keystore-backed storage as the app's responsibility (DESIGN.md §6.2).
 * Field sizes are all fixed, so [encodeIdentity]/[decodeIdentity] use plain
 * concatenation rather than a length-prefixed format.
 */
object IdentityStore {

    /**
     * Load the stored identity, upgrading it with an ML-KEM-1024 seed (hybrid
     * post-quantum sealing) the first time a build that knows about the seed
     * loads an identity saved without one. Synchronized so two callers racing
     * at start mint one seed between them, not two: the key announced to
     * contacts must be the key that stays on disk.
     */
    @Synchronized
    fun load(context: Context): Identity? {
        val stored = loadStored(context) ?: return null
        if (stored.kemSeed != null) return stored
        val upgraded = coreIdentityEnsureKem(stored)
        save(context, upgraded, durable = true)
        return upgraded
    }

    private fun loadStored(context: Context): Identity? {
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val ciphertext = prefs.getString(PREF_CIPHERTEXT, null)?.let { decodeBase64(it) } ?: return null
        val iv = prefs.getString(PREF_IV, null)?.let { decodeBase64(it) } ?: return null

        return try {
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, getOrCreateKey(), GCMParameterSpec(GCM_TAG_LENGTH_BITS, iv))
            decodeIdentity(cipher.doFinal(ciphertext))
        } catch (e: GeneralSecurityException) {
            // The stored blob can't be decrypted with the current Keystore key
            // (e.g. AEADBadTagException / KeyPermanentlyInvalidatedException after
            // the key was regenerated or invalidated). Nothing can recover the old
            // identity, so drop the stale blob and let the caller mint a fresh one
            // instead of crash-looping on every launch.
            Log.w("IdentityStore", "Discarding undecryptable stored identity; regenerating", e)
            prefs.edit().remove(PREF_CIPHERTEXT).remove(PREF_IV).apply()
            null
        }
    }

    /**
     * @param durable when the caller is about to exit the process (restore),
     *   write synchronously so the identity cannot be lost in flight.
     */
    @Synchronized
    fun save(context: Context, identity: Identity, durable: Boolean = false) {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, getOrCreateKey())
        val ciphertext = cipher.doFinal(encodeIdentity(identity))

        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE).edit()
            .putString(PREF_CIPHERTEXT, encodeBase64(ciphertext))
            .putString(PREF_IV, encodeBase64(cipher.iv))
            .persist(durable)
    }

    private fun getOrCreateKey(): SecretKey {
        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        (keyStore.getKey(KEYSTORE_ALIAS, null) as? SecretKey)?.let { return it }

        val keyGenerator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        keyGenerator.init(
            KeyGenParameterSpec.Builder(
                KEYSTORE_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return keyGenerator.generateKey()
    }

    private fun decodeBase64(value: String): ByteArray = Base64.decode(value, Base64.NO_WRAP)
    private fun encodeBase64(value: ByteArray): String = Base64.encodeToString(value, Base64.NO_WRAP)
}

internal fun encodeIdentity(identity: Identity): ByteArray =
    encodeIdentityBytes(identity)

internal fun decodeIdentity(bytes: ByteArray): Identity {
    return try {
        decodeIdentityBytes(bytes)
    } catch (error: CoreBackupException) {
        throw IllegalArgumentException("corrupt stored identity", error)
    }
}
