package com.cruisemesh.app.identity

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Base64
import java.io.IOException
import java.security.GeneralSecurityException
import java.security.KeyStore
import java.security.ProviderException
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

private const val ANDROID_KEYSTORE = "AndroidKeyStore"
private const val TRANSFORMATION = "AES/GCM/NoPadding"
private const val GCM_TAG_LENGTH_BITS = 128
private const val UNREADABLE_SUFFIX = "_unreadable"

/**
 * What reading a Keystore-wrapped secret actually found.
 *
 * Only [Missing] means "this phone never had one". [Unavailable] means "not
 * readable right now": the Keystore is a separate system service that can be
 * busy, restarting or out of slots, and treating that as missing would replace
 * a real account with a new one.
 */
internal sealed interface StoredSecret<out T> {
    data class Found<T>(val value: T) : StoredSecret<T>
    data object Missing : StoredSecret<Nothing>

    /** The bytes are there and nothing will ever open them again. */
    data class Unreadable(val cause: Throwable?) : StoredSecret<Nothing>

    data class Unavailable(val cause: Throwable) : StoredSecret<Nothing>
}

/**
 * True only for failures that prove the stored bytes can never be opened: the
 * wrapping key was replaced or invalidated, or the bytes are damaged.
 * Everything else, including errors nobody has seen yet, is presumed to pass.
 *
 * The causes are searched because the Keystore reports an invalidated key
 * wrapped inside the same `UnrecoverableKeyException` it uses for a busy
 * service.
 */
internal fun isPermanentKeystoreFailure(error: Throwable): Boolean =
    generateSequence(error) { it.cause }
        .take(8)
        .any { it is AEADBadTagException || it is KeyPermanentlyInvalidatedException }

/**
 * Sorts one read attempt. Pure, so the decision that protects somebody's
 * account is tested without a Keystore.
 *
 * @param openStored returns the decrypted bytes, or null when the wrapping key
 *   no longer exists.
 */
internal fun <T> readStoredSecret(
    hasStoredBytes: Boolean,
    openStored: () -> ByteArray?,
    decode: (ByteArray) -> T,
): StoredSecret<T> {
    if (!hasStoredBytes) return StoredSecret.Missing
    val plain = try {
        openStored() ?: return StoredSecret.Unreadable(null)
    } catch (error: GeneralSecurityException) {
        return failed(error)
    } catch (error: ProviderException) {
        // Unchecked, and how the Keystore reports most trouble with its service.
        return failed(error)
    } catch (error: IllegalStateException) {
        return failed(error)
    } catch (error: IllegalArgumentException) {
        // The stored text is not Base64, or not a usable IV.
        return StoredSecret.Unreadable(error)
    }
    return try {
        StoredSecret.Found(decode(plain))
    } catch (error: Exception) {
        StoredSecret.Unreadable(error)
    }
}

private fun failed(error: Exception): StoredSecret<Nothing> =
    if (isPermanentKeystoreFailure(error)) StoredSecret.Unreadable(error) else StoredSecret.Unavailable(error)

/**
 * One secret in app-private preferences, encrypted with an AES-256-GCM key that
 * lives in the Android Keystore and never leaves it.
 */
internal class KeystoreBlob(
    private val prefsName: String,
    private val ciphertextKey: String,
    private val ivKey: String,
    private val keyAlias: String,
) {
    private fun prefs(context: Context): SharedPreferences =
        context.getSharedPreferences(prefsName, Context.MODE_PRIVATE)

    fun <T> read(context: Context, decode: (ByteArray) -> T): StoredSecret<T> {
        val prefs = prefs(context)
        val ciphertext = prefs.getString(ciphertextKey, null)
        val iv = prefs.getString(ivKey, null)
        return readStoredSecret(
            hasStoredBytes = ciphertext != null && iv != null,
            openStored = {
                // Never create a key here: a new one cannot open old bytes, and
                // making it would turn a passing error into a permanent one.
                existingKey()?.let { key ->
                    val cipher = Cipher.getInstance(TRANSFORMATION)
                    cipher.init(
                        Cipher.DECRYPT_MODE,
                        key,
                        GCMParameterSpec(GCM_TAG_LENGTH_BITS, Base64.decode(iv, Base64.NO_WRAP)),
                    )
                    cipher.doFinal(Base64.decode(ciphertext, Base64.NO_WRAP))
                }
            },
            decode = decode,
        )
    }

    fun write(context: Context, plain: ByteArray, durable: Boolean) {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, existingKey() ?: createKey())
        val ciphertext = cipher.doFinal(plain)
        val edit = prefs(context).edit()
            .putString(ciphertextKey, Base64.encodeToString(ciphertext, Base64.NO_WRAP))
            .putString(ivKey, Base64.encodeToString(cipher.iv, Base64.NO_WRAP))
        if (durable) {
            // False when the phone is out of storage. Reporting that as saved
            // would hand out an account that is gone after the next launch.
            if (!edit.commit()) throw IOException("could not save to $prefsName")
        } else {
            edit.apply()
        }
    }

    /**
     * Moves bytes nothing can open out of the way. They are kept, still
     * encrypted, because they are the only copy of whatever they were.
     */
    fun setAsideUnreadable(context: Context) {
        val prefs = prefs(context)
        val saved = prefs.edit()
            .putString(ciphertextKey + UNREADABLE_SUFFIX, prefs.getString(ciphertextKey, null))
            .putString(ivKey + UNREADABLE_SUFFIX, prefs.getString(ivKey, null))
            .remove(ciphertextKey)
            .remove(ivKey)
            .commit()
        if (!saved) throw IOException("could not save to $prefsName")
    }

    private fun existingKey(): SecretKey? =
        KeyStore.getInstance(ANDROID_KEYSTORE)
            .apply { load(null) }
            .getKey(keyAlias, null) as? SecretKey

    private fun createKey(): SecretKey {
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        generator.init(
            KeyGenParameterSpec.Builder(
                keyAlias,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return generator.generateKey()
    }
}
