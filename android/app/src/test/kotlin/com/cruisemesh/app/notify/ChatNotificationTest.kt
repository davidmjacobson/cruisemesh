package com.cruisemesh.app.notify

import android.Manifest
import android.app.Application
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.os.Bundle
import androidx.core.app.NotificationCompat
import androidx.core.app.RemoteInput
import androidx.test.core.app.ApplicationProvider
import com.cruisemesh.app.R
import com.cruisemesh.app.chat.DraftStore
import com.cruisemesh.app.chat.UserIdHex
import com.cruisemesh.app.identity.TermsAcceptanceStore
import com.cruisemesh.app.mesh.HostCoreLibrary
import org.junit.Assert.assertEquals
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import uniffi.cruisemesh_core.Contact
import uniffi.cruisemesh_core.Group

@RunWith(RobolectricTestRunner::class)
class ChatNotificationTest {
    companion object {
        init {
            HostCoreLibrary.load()
        }
    }

    private val context: Context = ApplicationProvider.getApplicationContext()
    private val manager = context.getSystemService(NotificationManager::class.java)
    private val chatId = ByteArray(16) { 7 }

    @Before
    fun setUp() {
        shadowOf(context as Application).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
    }

    private fun shown() = manager.activeNotifications.single().notification
    private fun lines() = NotificationCompat.MessagingStyle
        .extractMessagingStyleFromNotification(shown())!!
        .messages.map { "${it.person?.name}: ${it.text}" }

    @Test
    fun `every unread message stays in the chat's one notification`() {
        val contact = Contact(chatId, "Maya", ByteArray(32), ByteArray(32), null, null)
        MessageNotifier.notifyIncomingMessage(context, contact, "At the pool")
        MessageNotifier.notifyIncomingMessage(context, contact, "Deck 9")
        assertEquals(listOf("Maya: At the pool", "Maya: Deck 9"), lines())

        MessageNotifier.cancel(context, chatId)
        MessageNotifier.notifyIncomingMessage(context, contact, "Still there?")
        assertEquals(listOf("Maya: Still there?"), lines())
    }

    @Test
    fun `a group notification names who wrote each message`() {
        val group = Group(chatId, "Family", listOf(chatId), ByteArray(32), 0uL, chatId)
        MessageNotifier.notifyIncomingGroupMessage(context, group, "Maya", "Dinner at 7")
        MessageNotifier.notifyIncomingGroupMessage(context, group, "Theo", "OK")
        assertEquals(listOf("Maya: Dinner at 7", "Theo: OK"), lines())
    }

    @Test
    fun `a reply that cannot be sent is kept in the chat and says so`() {
        TermsAcceptanceStore.acceptCurrentVersion(context)
        DraftStore.save(context, chatId, "typed earlier")
        val intent = Intent(context, NotificationActionReceiver::class.java)
            .setAction(MessageNotifier.ACTION_REPLY)
            .putExtra(MessageNotifier.EXTRA_CHAT_USER_ID_HEX, UserIdHex.encode(chatId))
        RemoteInput.addResultsToIntent(
            arrayOf(RemoteInput.Builder(MessageNotifier.REMOTE_INPUT_REPLY).build()),
            intent,
            Bundle().apply { putCharSequence(MessageNotifier.REMOTE_INPUT_REPLY, "On my way") },
        )

        // There is no account on this phone, so nothing can be sent.
        NotificationActionReceiver().handleAction(context, intent.action, chatId, false, intent)

        assertEquals("typed earlier\nOn my way", DraftStore.load(context, chatId))
        assertEquals(
            context.getString(R.string.notification_reply_not_sent),
            shown().extras.getString(NotificationCompat.EXTRA_TITLE),
        )
    }
}
