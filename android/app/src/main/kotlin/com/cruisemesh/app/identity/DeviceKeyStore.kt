package com.cruisemesh.app.identity

import android.content.Context
import android.util.Log
import uniffi.cruisemesh_core.DeviceKeypair
import uniffi.cruisemesh_core.coreDecodeDeviceKeypair
import uniffi.cruisemesh_core.coreEncodeDeviceKeypair
import uniffi.cruisemesh_core.generateDeviceKeypair

private const val TAG = "DeviceKeyStore"

/**
 * This install's own device keys (`specs/multi-device-v1.md` §3), stored the
 * way [IdentityStore] stores the person's: AES-256-GCM under a key that lives
 * in the Android Keystore and never leaves it.
 *
 * Two keys, one purpose. §3 splits the deployed Ed25519 identity into a *person
 * root* -- whose secret, after migration, exists only inside the passphrase-
 * encrypted `.cmbak` (§14.2) -- and a *device* signing key that this phone
 * holds and uses for roster signatures, the §9.3 device offer, and the §9.4
 * activation acknowledgement. The person root is not here, deliberately: a
 * thief holding this phone must not be able to revoke the person's real
 * devices.
 *
 * The blob layout is the core's ([coreEncodeDeviceKeypair]) so that iOS and the
 * desktop store the identical bytes rather than each inventing a layout.
 */
object DeviceKeyStore {
    private val blob = KeystoreBlob(
        prefsName = "cruisemesh_device_key",
        ciphertextKey = "device_key_ciphertext",
        ivKey = "device_key_iv",
        keyAlias = "cruisemesh_device_key",
    )

    /**
     * The keys this device signs with, minted on first use.
     *
     * Minting is idempotent per install and never per ceremony: a device that
     * re-keyed itself between the offer and the acknowledgement would hold a
     * certificate for a key it had already thrown away (DL-4 -- re-linking the
     * same hardware is what mints a fresh key, and that is a deliberate act).
     *
     * Throws when keys exist but cannot be read right now. Minting then would
     * be exactly the re-keying the paragraph above rules out.
     */
    fun loadOrCreate(context: Context): DeviceKeypair =
        when (val outcome = blob.read(context, ::coreDecodeDeviceKeypair)) {
            is StoredSecret.Found -> outcome.value
            is StoredSecret.Unavailable ->
                throw IllegalStateException("device keys are not readable right now", outcome.cause)
            is StoredSecret.Missing -> create(context)
            is StoredSecret.Unreadable -> {
                // A device that loses its keys has to be linked again, which
                // mints fresh ones (DL-4).
                Log.w(TAG, "Setting undecryptable device keys aside", outcome.cause)
                blob.setAsideUnreadable(context)
                create(context)
            }
        }

    /**
     * The stored keys, or null on an install that has never needed any or
     * cannot read them right now.
     */
    fun load(context: Context): DeviceKeypair? =
        when (val outcome = blob.read(context, ::coreDecodeDeviceKeypair)) {
            is StoredSecret.Found -> outcome.value
            is StoredSecret.Missing -> null
            is StoredSecret.Unavailable -> null.also {
                Log.w(TAG, "Device keys are not readable right now", outcome.cause)
            }
            is StoredSecret.Unreadable -> null.also {
                Log.w(TAG, "Stored device keys can no longer be opened", outcome.cause)
            }
        }

    private fun create(context: Context): DeviceKeypair =
        generateDeviceKeypair().also { blob.write(context, coreEncodeDeviceKeypair(it), durable = true) }
}
