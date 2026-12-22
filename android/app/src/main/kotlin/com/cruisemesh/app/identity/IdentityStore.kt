package com.cruisemesh.app.identity

import android.content.Context
import android.util.Log
import uniffi.cruisemesh_core.CoreBackupException
import uniffi.cruisemesh_core.Identity
import uniffi.cruisemesh_core.decodeIdentityBytes
import uniffi.cruisemesh_core.encodeIdentityBytes
import uniffi.cruisemesh_core.generateIdentity

private const val TAG = "IdentityStore"

/**
 * Persists the on-device [Identity] (Ed25519 + X25519 secret key material)
 * across app restarts; see [KeystoreBlob] for how. `core/src/identity.rs`
 * deliberately doesn't persist anything itself -- its doc comment calls out
 * Android Keystore-backed storage as the app's responsibility (DESIGN.md §6.2).
 */
object IdentityStore {
    private val blob = KeystoreBlob(
        prefsName = "cruisemesh_identity",
        ciphertextKey = "identity_ciphertext",
        ivKey = "identity_iv",
        keyAlias = "cruisemesh_identity_key",
    )

    internal fun read(context: Context): StoredSecret<Identity> = blob.read(context, ::decodeIdentity)

    /**
     * The stored identity, or null when there is none *or it cannot be read
     * right now*. Never a reason to create one; that is [AccountAccess]'s call.
     */
    fun load(context: Context): Identity? = when (val outcome = read(context)) {
        is StoredSecret.Found -> outcome.value
        is StoredSecret.Unavailable -> {
            Log.w(TAG, "Stored identity is not readable right now", outcome.cause)
            null
        }
        is StoredSecret.Missing, is StoredSecret.Unreadable -> null
    }

    /**
     * @param durable when the caller is about to exit the process (restore),
     *   write synchronously so the identity cannot be lost in flight.
     */
    fun save(context: Context, identity: Identity, durable: Boolean = false) =
        blob.write(context, encodeIdentity(identity), durable)

    /** This phone's identity, created only when there positively is none. */
    internal fun open(context: Context): IdentityOpening = resolveIdentity(
        stored = read(context),
        setAside = { blob.setAsideUnreadable(context) },
        create = {
            // Durable: a card shown to a friend a moment from now must still
            // be this phone's after a crash.
            generateIdentity().also { save(context, it, durable = true) }
        },
    )
}

internal sealed interface IdentityOpening {
    /** [replacedUnreadable]: friends know the old account and must add this one. */
    data class Ready(val identity: Identity, val replacedUnreadable: Boolean) : IdentityOpening
    data class Unavailable(val cause: Throwable) : IdentityOpening
}

/** The one place that decides whether a new account may be made. */
internal fun resolveIdentity(
    stored: StoredSecret<Identity>,
    setAside: () -> Unit,
    create: () -> Identity,
): IdentityOpening = when (stored) {
    is StoredSecret.Found -> IdentityOpening.Ready(stored.value, replacedUnreadable = false)
    is StoredSecret.Unavailable -> IdentityOpening.Unavailable(stored.cause)
    is StoredSecret.Missing, is StoredSecret.Unreadable -> try {
        val unreadable = stored is StoredSecret.Unreadable
        if (unreadable) setAside()
        IdentityOpening.Ready(create(), replacedUnreadable = unreadable)
    } catch (error: Exception) {
        // The Keystore would not make or use a key just now.
        IdentityOpening.Unavailable(error)
    }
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
