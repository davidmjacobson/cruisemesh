package com.cruisemesh.app.chat

import androidx.compose.runtime.Composable
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import java.util.concurrent.ConcurrentHashMap

/**
 * Photos picked but not sent yet, by chat. Turning the phone rebuilds the
 * screen, and the photo is too big for saved instance state.
 */
private val stagedPhotos = ConcurrentHashMap<String, ByteArray>()

@Composable
internal fun rememberStagedPhoto(chatId: ByteArray): MutableState<ByteArray?> {
    val key = UserIdHex.encode(chatId)
    return remember(key) { StagedPhotoState(key, mutableStateOf(stagedPhotos[key])) }
}

private class StagedPhotoState(
    private val key: String,
    private val state: MutableState<ByteArray?>,
) : MutableState<ByteArray?> {
    override var value: ByteArray?
        get() = state.value
        set(photo) {
            state.value = photo
            if (photo == null) stagedPhotos.remove(key) else stagedPhotos[key] = photo
        }

    override fun component1(): ByteArray? = value
    override fun component2(): (ByteArray?) -> Unit = { value = it }
}
