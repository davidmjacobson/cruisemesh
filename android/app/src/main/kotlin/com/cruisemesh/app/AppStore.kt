package com.cruisemesh.app

import android.content.Context
import android.util.Log
import com.cruisemesh.app.identity.AccountNotices
import com.cruisemesh.app.identity.OnboardingStore
import java.io.File
import uniffi.cruisemesh_core.MessageStore
import uniffi.cruisemesh_core.storeOpenFailureIsTemporary

private const val TAG = "AppStore"

/** Lazily opens the single on-device [MessageStore] (messages + contacts). */
object AppStore {
    @Volatile
    private var instance: MessageStore? = null

    /**
     * Throws when the store cannot be opened right now (storage full, file
     * locked). [com.cruisemesh.app.identity.AccountAccess] opens it before any
     * screen or the mesh may ask, so callers past that point can rely on it.
     */
    fun get(context: Context): MessageStore =
        instance ?: synchronized(this) {
            instance ?: run {
                OnboardingStore.recordBeforeStoreIsCreated(context)
                openMessageStore(
                    file = context.applicationContext.filesDir.resolve("cruisemesh.sqlite"),
                    onReset = { AccountNotices.markHistoryReset(context) },
                )
            }.also { instance = it }
        }
}

/**
 * Opens the database at [file]. Only a damaged one is moved aside, with its
 * bytes kept, so the app can start instead of crashing at every launch. When
 * the phone's condition is what is in the way, the file is left alone and the
 * error is the caller's to retry.
 */
internal fun openMessageStore(file: File, onReset: () -> Unit): MessageStore =
    try {
        MessageStore.open(file.absolutePath)
    } catch (error: Exception) {
        if (storeOpenFailureIsTemporary(error.toString())) throw error
        Log.e(TAG, "Message database is damaged; moving it aside", error)
        val suffix = ".corrupt-${System.currentTimeMillis()}"
        for (sibling in listOf("", "-journal", "-wal", "-shm")) {
            File(file.path + sibling).renameTo(File(file.path + suffix + sibling))
        }
        MessageStore.open(file.absolutePath).also { onReset() }
    }
