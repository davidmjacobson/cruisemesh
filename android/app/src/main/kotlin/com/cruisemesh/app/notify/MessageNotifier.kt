package com.cruisemesh.app.notify

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.Person
import androidx.core.app.RemoteInput
import androidx.core.content.ContextCompat
import com.cruisemesh.app.MainActivity
import com.cruisemesh.app.R
import com.cruisemesh.app.chat.UserIdHex
import uniffi.cruisemesh_core.Contact
import uniffi.cruisemesh_core.Group
import uniffi.cruisemesh_core.coreContactDisplayName

private const val TAG = "MessageNotifier"

/**
 * Distinct from [com.cruisemesh.app.mesh.MeshService]'s IMPORTANCE_LOW
 * foreground-service channel (`"cruisemesh_mesh"`): messages should heads-up
 * and make noise; the always-on "relaying nearby" notification should not.
 */
private const val MESSAGE_CHANNEL_ID = "cruisemesh_messages"

/**
 * Posts the user-facing "new message" notification for an incoming chat
 * message.
 *
 * ### Caller contract (integration point, wired from the mesh layer)
 *
 * This deliberately does NOT consult [ChatVisibility]: suppression is the
 * caller's decision, made where the incoming message is stored (see
 * `MeshService.handleIncomingText`). The expected call site is
 *
 * ```
 * if (!ChatVisibility.isVisible(contact.userId)) {
 *     MessageNotifier.notifyIncomingMessage(context, contact, text)
 * }
 * ```
 *
 * Consequence of "notify on every newly stored, non-visible message": older
 * messages arriving in a burst via reconnect catch-up each notify too. Since
 * notifications collapse to one per chat (stable tag, see below) that means
 * one notification showing the last message of the burst -- acceptable for
 * now; smarter batching/age cutoffs are a later refinement.
 */
object MessageNotifier {

    /**
     * Intent extra on [MainActivity] carrying the [UserIdHex]-encoded userId
     * (or group id) of the chat a notification tap should open.
     */
    const val EXTRA_CHAT_USER_ID_HEX = "com.cruisemesh.app.extra.CHAT_USER_ID_HEX"

    /**
     * When true, [EXTRA_CHAT_USER_ID_HEX] is a group id and the app should open
     * the group chat route rather than a 1:1 contact chat.
     */
    const val EXTRA_CHAT_IS_GROUP = "com.cruisemesh.app.extra.CHAT_IS_GROUP"
    const val ACTION_REPLY = "com.cruisemesh.app.action.REPLY"
    const val ACTION_MARK_READ = "com.cruisemesh.app.action.MARK_READ"
    const val REMOTE_INPUT_REPLY = "com.cruisemesh.app.input.REPLY"

    /**
     * Fixed notification id shared by every chat notification -- the actual
     * per-chat identity is the (tag, id) *pair* passed to
     * [NotificationManager.notify]/[NotificationManager.cancel], and the tag
     * is always [UserIdHex.encode] of the chatId (FA9). A raw `Int` id alone
     * used to double as that identity via `chatId.contentHashCode()`, which
     * two different chatIds can collide on.
     */
    private const val MESSAGE_NOTIFICATION_ID = 1

    /** FA9: collision-free PendingIntent request codes, replacing the old `chatId.contentHashCode()` scheme. */
    private val requestCodes = NotificationRequestCodes()

    /**
     * Posts (or updates -- one notification per chat, keyed by a stable id
     * derived from [Contact.userId]) a notification showing [contact]'s name
     * and [text]. Tapping it opens [MainActivity] directly on that chat.
     *
     * Safe to call with POST_NOTIFICATIONS denied on Android 13+: logs at
     * INFO and returns without posting.
     */
    fun notifyIncomingMessage(context: Context, contact: Contact, text: String) {
        postChatNotification(
            context = context,
            chatId = contact.userId,
            title = coreContactDisplayName(contact),
            text = text,
            deepLinkHex = UserIdHex.encode(contact.userId),
            isGroup = false,
        )
    }

    /** Announces that an authenticated mutual friend request imported a new friend. */
    fun notifyFriendAdded(context: Context, contact: Contact) {
        postChatNotification(
            context = context,
            chatId = contact.userId,
            title = contact.name,
            text = context.getString(R.string.notification_friend_added, contact.name),
            deepLinkHex = UserIdHex.encode(contact.userId),
            isGroup = false,
        )
    }

    /**
     * Posts (or updates) a notification for an incoming group message. Tapping
     * opens the group chat via [EXTRA_CHAT_IS_GROUP] + [EXTRA_CHAT_USER_ID_HEX]
     * (the hex is the group id).
     */
    fun notifyIncomingGroupMessage(
        context: Context,
        group: Group,
        senderName: String,
        text: String,
    ) {
        postChatNotification(
            context = context,
            chatId = group.id,
            title = group.name,
            text = text,
            deepLinkHex = UserIdHex.encode(group.id),
            isGroup = true,
            senderName = senderName,
        )
    }

    /**
     * Posts (or updates) a notification announcing that this device was just
     * added to [group]. Distinct from [notifyIncomingGroupMessage] -- this is
     * a system event, not a member's chat message, so it gets its own typed
     * entry point rather than the two being told apart by sniffing [String]
     * prefixes (FA8: a localized or genuinely message-shaped "Added you to "
     * string used to collide with this).
     */
    fun notifyGroupInvite(context: Context, group: Group) {
        postChatNotification(
            context = context,
            chatId = group.id,
            title = group.name,
            text = context.getString(R.string.ui_added_you_to_group, group.name),
            deepLinkHex = UserIdHex.encode(group.id),
            isGroup = true,
        )
    }

    /**
     * Dismisses the notification (if any) for [chatId]'s chat. Called when
     * that chat becomes visible so a notification posted while the app was
     * backgrounded clears the moment the user is looking at the chat.
     * [chatId] is the same key used to post it: the contact userId for a 1:1
     * chat, the group id for a group chat.
     */
    fun cancel(context: Context, chatId: ByteArray) {
        context.getSystemService(NotificationManager::class.java)
            ?.cancel(UserIdHex.encode(chatId), MESSAGE_NOTIFICATION_ID)
    }

    private fun postChatNotification(
        context: Context,
        chatId: ByteArray,
        title: String,
        text: String,
        deepLinkHex: String,
        isGroup: Boolean,
        senderName: String = title,
    ) {
        if (ChatMuteStore.isMuted(context, chatId)) return
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            Log.i(TAG, "POST_NOTIFICATIONS not granted; skipping notification for incoming message")
            return
        }

        val manager = context.getSystemService(NotificationManager::class.java)
        ensureChannel(context, manager)

        // FA9: the notification's identity is the (tag, id) pair, not id
        // alone -- deepLinkHex (already the routing key elsewhere) is a
        // collision-free tag, so every chat gets its own notification slot
        // under the one shared MESSAGE_NOTIFICATION_ID. PendingIntent request
        // codes are unrelated to the notification id/tag and come from
        // [requestCodes] instead of a hash, for the same collision reason.
        val notificationTag = deepLinkHex

        val contentIntent = openChatIntent(context, deepLinkHex, isGroup)

        fun actionIntent(action: String, mutable: Boolean): PendingIntent {
            val intent = Intent(context, NotificationActionReceiver::class.java).apply {
                this.action = action
                putExtra(EXTRA_CHAT_USER_ID_HEX, deepLinkHex)
                putExtra(EXTRA_CHAT_IS_GROUP, isGroup)
            }
            return PendingIntent.getBroadcast(
                context,
                requestCodes.requestCodeFor(deepLinkHex, action),
                intent,
                PendingIntent.FLAG_UPDATE_CURRENT or if (mutable) PendingIntent.FLAG_MUTABLE else PendingIntent.FLAG_IMMUTABLE,
            )
        }
        val sender = Person.Builder().setName(senderName).build()
        // Everything still unread in this chat stays readable: a burst that
        // arrives together after hours apart used to show only its last line.
        val conversation = shownConversation(manager, notificationTag)
            ?: NotificationCompat.MessagingStyle(
                Person.Builder().setName(context.getString(R.string.ui_you)).build(),
            )
        conversation
            .setConversationTitle(if (isGroup) title else null)
            .setGroupConversation(isGroup)
            .addMessage(text, System.currentTimeMillis(), sender)
        val replyInput = RemoteInput.Builder(REMOTE_INPUT_REPLY).setLabel(context.getString(R.string.ui_reply)).build()
        val replyAction = NotificationCompat.Action.Builder(
            android.R.drawable.ic_menu_send,
            context.getString(R.string.ui_reply),
            actionIntent(ACTION_REPLY, true),
        ).addRemoteInput(replyInput).build()
        val readAction = NotificationCompat.Action.Builder(
            android.R.drawable.ic_menu_view,
            context.getString(R.string.ui_mark_as_read),
            actionIntent(ACTION_MARK_READ, false),
        ).build()

        val notification = NotificationCompat.Builder(context, MESSAGE_CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_notification_message)
            .setContentTitle(title)
            .setContentText(if (isGroup) "$senderName: $text" else text)
            .setStyle(conversation)
            .setCategory(NotificationCompat.CATEGORY_MESSAGE)
            .setContentIntent(contentIntent)
            .setAutoCancel(true)
            .addAction(replyAction)
            .addAction(readAction)
            .setGroup("cruisemesh_conversations")
            .build()

        manager.notify(notificationTag, MESSAGE_NOTIFICATION_ID, notification)
    }

    /** The conversation in this chat's notification, if one is still showing. */
    private fun shownConversation(
        manager: NotificationManager,
        tag: String,
    ): NotificationCompat.MessagingStyle? =
        manager.activeNotifications
            .firstOrNull { it.tag == tag && it.id == MESSAGE_NOTIFICATION_ID }
            ?.let { NotificationCompat.MessagingStyle.extractMessagingStyleFromNotification(it.notification) }

    /**
     * Replaces the chat's notification after a reply typed into it could not be
     * sent. The text is already back in the chat's composer; tapping opens it.
     */
    fun notifyReplyNotSent(context: Context, chatId: ByteArray, isGroup: Boolean) {
        val manager = context.getSystemService(NotificationManager::class.java)
        ensureChannel(context, manager)
        val tag = UserIdHex.encode(chatId)
        val notification = NotificationCompat.Builder(context, MESSAGE_CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_notification_message)
            .setContentTitle(context.getString(R.string.notification_reply_not_sent))
            .setContentText(context.getString(R.string.notification_reply_not_sent_body))
            .setCategory(NotificationCompat.CATEGORY_ERROR)
            .setContentIntent(openChatIntent(context, tag, isGroup))
            .setAutoCancel(true)
            .build()
        manager.notify(tag, MESSAGE_NOTIFICATION_ID, notification)
    }

    private fun openChatIntent(context: Context, chatHex: String, isGroup: Boolean): PendingIntent {
        val tapIntent = Intent(context, MainActivity::class.java).apply {
            putExtra(EXTRA_CHAT_USER_ID_HEX, chatHex)
            putExtra(EXTRA_CHAT_IS_GROUP, isGroup)
            // Resume the existing task if the app is already running
            // (launchMode="singleTop" routes this through onNewIntent).
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
        }
        return PendingIntent.getActivity(
            context,
            requestCodes.requestCodeFor(chatHex, "content"),
            tapIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    /**
     * A shared-card request is waiting for a decision (specs/share-contact.md).
     *
     * Deliberately not [postChatNotification]: there is no chat and no contact
     * yet, so reply / mark-as-read would act on a stream that does not exist,
     * and the tap must land in the app rather than deep-link a chat route that
     * would find no contact. Rate limiting is the caller's
     * (`note_shared_request_prompt` — at most one prompt per requester per day).
     */
    fun notifySharedRequest(context: Context, requesterUserId: ByteArray, requesterName: String) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            Log.i(TAG, "POST_NOTIFICATIONS not granted; skipping shared-request notification")
            return
        }
        val manager = context.getSystemService(NotificationManager::class.java)
        ensureChannel(context, manager)

        val tag = UserIdHex.encode(requesterUserId)
        val tapIntent = Intent(context, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
        }
        val contentIntent = PendingIntent.getActivity(
            context,
            requestCodes.requestCodeFor(tag, "shared_request"),
            tapIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val notification = NotificationCompat.Builder(context, MESSAGE_CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_notification_message)
            .setContentTitle(requesterName)
            .setContentText(context.getString(R.string.ui_x_wants_to_connect, requesterName))
            .setCategory(NotificationCompat.CATEGORY_SOCIAL)
            .setContentIntent(contentIntent)
            .setAutoCancel(true)
            .setGroup("cruisemesh_conversations")
            .build()
        manager.notify(tag, MESSAGE_NOTIFICATION_ID, notification)
    }

    /** Idempotent: `createNotificationChannel` is a no-op for an existing id. */
    private fun ensureChannel(context: Context, manager: NotificationManager) {
        val channel = NotificationChannel(
            MESSAGE_CHANNEL_ID,
            context.getString(R.string.notification_messages_channel_name),
            NotificationManager.IMPORTANCE_HIGH,
        ).apply {
            description = context.getString(R.string.notification_messages_channel_description)
        }
        manager.createNotificationChannel(channel)
    }
}
