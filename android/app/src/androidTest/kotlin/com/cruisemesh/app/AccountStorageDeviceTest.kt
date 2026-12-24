package com.cruisemesh.app

import android.content.Context
import androidx.test.core.app.ApplicationProvider
import androidx.test.ext.junit.runners.AndroidJUnit4
import com.cruisemesh.app.identity.DeviceKeyStore
import com.cruisemesh.app.identity.KeystoreBlob
import com.cruisemesh.app.identity.StoredSecret
import java.security.KeyStore
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

/** The real Keystore's own errors, which no JVM test can produce. */
@RunWith(AndroidJUnit4::class)
class AccountStorageDeviceTest {
    private val context: Context = ApplicationProvider.getApplicationContext()
    private val name = "account_storage_test"
    private val prefs = context.getSharedPreferences(name, Context.MODE_PRIVATE)
    private val blob = KeystoreBlob(name, "ciphertext", "iv", name)

    private fun read() = blob.read(context) { it.decodeToString() }
    private fun deleteKey() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }.deleteEntry(name)

    @After
    fun tearDown() {
        prefs.edit().clear().commit()
        deleteKey()
    }

    @Test
    fun whatIsWrittenIsReadBack() {
        assertEquals(StoredSecret.Missing, read())
        blob.write(context, "me".toByteArray(), durable = true)
        assertEquals(StoredSecret.Found("me"), read())
    }

    @Test
    fun bytesFromAnotherKeyAreUnreadableAndKept() {
        blob.write(context, "me".toByteArray(), durable = true)
        val ciphertext = prefs.getString("ciphertext", null)
        deleteKey()
        // Reading must not make a key, which would only hide what happened.
        assertTrue(read() is StoredSecret.Unreadable)
        assertTrue(!KeyStore.getInstance("AndroidKeyStore").apply { load(null) }.containsAlias(name))

        KeystoreBlob(name, "other", "otherIv", name).write(context, "x".toByteArray(), durable = true)
        assertTrue(read() is StoredSecret.Unreadable)

        blob.setAsideUnreadable(context)
        assertEquals(StoredSecret.Missing, read())
        assertEquals(ciphertext, prefs.getString("ciphertext_unreadable", null))
    }

    @Test
    fun deviceKeysStayTheSameBetweenReads() {
        context.getSharedPreferences("cruisemesh_device_key", Context.MODE_PRIVATE).edit().clear().commit()
        assertNull(DeviceKeyStore.load(context))
        val made = DeviceKeyStore.loadOrCreate(context)
        assertArrayEquals(made.deviceId, DeviceKeyStore.loadOrCreate(context).deviceId)
        assertArrayEquals(made.deviceId, DeviceKeyStore.load(context)?.deviceId)
    }
}
