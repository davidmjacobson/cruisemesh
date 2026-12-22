package com.cruisemesh.app.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.scaleOut
import android.content.res.Configuration
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material3.Button
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.cruisemesh.app.chat.UserIdHex
import com.cruisemesh.app.chat.tickStatusFor
import com.cruisemesh.app.mesh.ReachabilityLevel
import com.cruisemesh.app.friending.AirplaneDemoHint
import com.cruisemesh.app.friending.AirplaneDemoHintStore
import com.cruisemesh.app.mesh.WifiTipStore
import uniffi.cruisemesh_core.Contact
import uniffi.cruisemesh_core.Group
import uniffi.cruisemesh_core.StoredMessage
import uniffi.cruisemesh_core.coreLegacyDeviceId
import uniffi.cruisemesh_core.formatUserId
import androidx.compose.ui.res.stringResource
import com.cruisemesh.app.R

/**
 * One row on the home conversation list — either a 1:1 contact chat or a
 * group (DESIGN.md §14.2 / §14.6).
 */
data class ChatSummary(
    val chatId: ByteArray,
    val title: String,
    val isGroup: Boolean,
    val contact: Contact? = null,
    val group: Group? = null,
    val lastMessage: StoredMessage?,
    val unreadCount: Int,
    val ownDeliveredThrough: ULong,
    val ownReadThrough: ULong,
    val reachability: ReachabilityLevel = ReachabilityLevel.OFFLINE,
    val avatarBytes: ByteArray? = null,
    val draft: String = "",
    val isMuted: Boolean = false,
) {
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is ChatSummary) return false
        return chatId.contentEquals(other.chatId) &&
            title == other.title &&
            isGroup == other.isGroup &&
            lastMessage == other.lastMessage &&
            unreadCount == other.unreadCount &&
            ownDeliveredThrough == other.ownDeliveredThrough &&
            ownReadThrough == other.ownReadThrough &&
            reachability == other.reachability &&
            draft == other.draft &&
            isMuted == other.isMuted &&
            ((avatarBytes == null && other.avatarBytes == null) ||
                (avatarBytes != null && other.avatarBytes != null && avatarBytes.contentEquals(other.avatarBytes)))
    }

    override fun hashCode(): Int = chatId.contentHashCode()
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ChatListScreen(
    ownUserId: ByteArray,
    ownDisplayName: String,
    ownAvatarPath: String?,
    onChatClick: (ChatSummary) -> Unit,
    onDeleteSummary: (ChatSummary) -> Unit,
    onMarkRead: (ChatSummary) -> Unit,
    onNewChatClick: () -> Unit,
    onAddFriendClick: () -> Unit,
    onNewGroupClick: () -> Unit,
    onProfileClick: () -> Unit,
    onFriendsClick: () -> Unit,
    onConnectionDetailsClick: () -> Unit,
    onSettingsClick: () -> Unit,
    onHelpClick: () -> Unit,
    onMeshStatusClick: () -> Unit,
    meshStatusText: String,
    meshStatusDotColor: androidx.compose.ui.graphics.Color? = null,
    connectivityWarning: ConnectivityWarning? = null,
    onConnectivityWarningClick: () -> Unit = {},
    onConnectivityWarningSecondaryClick: (() -> Unit)? = null,
    historyResetNotice: Boolean = false,
    onDismissHistoryReset: () -> Unit = {},
    accountReplacedNotice: Boolean = false,
    onDismissAccountReplaced: () -> Unit = {},
    ownCloneWarning: Boolean = false,
    onDismissOwnCloneWarning: () -> Unit = {},
    // Null once the checklist is finished or the card has been dismissed;
    // whether it has earned a place is the caller's call, not this screen's.
    sailChecklistProgress: SailChecklistProgress? = null,
    onSailChecklistClick: () -> Unit = {},
    onDismissSailChecklist: () -> Unit = {},
    summaries: List<ChatSummary>
) {
    var showHomeMenu by remember { mutableStateOf(false) }
    var showComposeMenu by remember { mutableStateOf(false) }
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(stringResource(R.string.app_name)) },
                navigationIcon = {
                    IconButton(onClick = onProfileClick) {
                        AvatarBadge(
                            userId = ownUserId,
                            name = ownDisplayName,
                            displayId = formatUserId(ownUserId),
                            size = 32.dp,
                            photoPath = ownAvatarPath,
                        )
                    }
                },
                actions = {
                    Box {
                        IconButton(onClick = { showHomeMenu = true }) {
                            Icon(
                                Icons.Default.MoreVert,
                                contentDescription = stringResource(R.string.ui_more_options),
                            )
                        }
                        DropdownMenu(
                            expanded = showHomeMenu,
                            onDismissRequest = { showHomeMenu = false },
                        ) {
                            DropdownMenuItem(
                                text = { Text(stringResource(R.string.ui_friends)) },
                                onClick = {
                                    showHomeMenu = false
                                    onFriendsClick()
                                },
                            )
                            DropdownMenuItem(
                                text = { Text(stringResource(R.string.ui_connection_details)) },
                                onClick = {
                                    showHomeMenu = false
                                    onConnectionDetailsClick()
                                },
                            )
                            DropdownMenuItem(
                                text = { Text(stringResource(R.string.ui_settings)) },
                                onClick = {
                                    showHomeMenu = false
                                    onSettingsClick()
                                },
                            )
                            DropdownMenuItem(
                                text = { Text(stringResource(R.string.ui_help_support)) },
                                onClick = {
                                    showHomeMenu = false
                                    onHelpClick()
                                },
                            )
                        }
                    }
                },
            )
        },
        floatingActionButton = {
            // Scaffold lifts this clear of the bottom inset only; on its side, a
            // phone with navigation buttons has them along this edge instead.
            Box(Modifier.windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.End))) {
                FloatingActionButton(onClick = { showComposeMenu = true }) {
                    Icon(
                        Icons.Default.Add,
                        contentDescription = stringResource(R.string.ui_start_something),
                    )
                }
                DropdownMenu(
                    expanded = showComposeMenu,
                    onDismissRequest = { showComposeMenu = false },
                ) {
                    DropdownMenuItem(
                        text = { Text(stringResource(R.string.ui_new_message)) },
                        onClick = {
                            showComposeMenu = false
                            onNewChatClick()
                        },
                    )
                    DropdownMenuItem(
                        text = { Text(stringResource(R.string.ui_add_a_friend)) },
                        onClick = {
                            showComposeMenu = false
                            onAddFriendClick()
                        },
                    )
                    DropdownMenuItem(
                        text = { Text(stringResource(R.string.ui_new_group)) },
                        onClick = {
                            showComposeMenu = false
                            onNewGroupClick()
                        },
                    )
                }
            }
        }
    ) { innerPadding ->
        // One list, warnings and cards included. Stacked above a list of their
        // own they left it no room at all in landscape or at large text sizes.
        val tipContext = LocalContext.current
        // T15 phase 3: after Wi‑Fi has repeatedly dropped out from under a
        // live mesh (see WifiDropPolicy), nudge the user to keep it on.
        val showWifiTip by WifiTipStore.showTip.collectAsState()
        // The one-time "it keeps working with no internet" hint, on the
        // surface where the first friend actually turns up. The
        // friend-added sheet offers it first, but that sheet is gone in a
        // second if somebody swipes it; this is where it waits.
        val showAirplaneHint by AirplaneDemoHintStore.showHint.collectAsState()
        // With this little room the cards alone fill the screen, and the chats
        // are what people came for.
        val configuration = LocalConfiguration.current
        val chatsFirst = summaries.isNotEmpty() &&
            (configuration.screenHeightDp < 480 || configuration.fontScale >= 1.5f)
        val optionalCards: @Composable () -> Unit = {
            sailChecklistProgress?.let { progress ->
                SailChecklistCard(
                    progress = progress,
                    onClick = onSailChecklistClick,
                    onDismiss = onDismissSailChecklist,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                )
            }
            if (showWifiTip) {
                KeepWifiOnTip(onDismiss = { WifiTipStore.dismiss(tipContext) })
            }
            if (ChatListLogic.showsAirplaneHint(showAirplaneHint, summaries)) {
                AirplaneDemoHint(
                    onDismiss = { AirplaneDemoHintStore.dismiss(tipContext) },
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                )
            }
        }
        LazyColumn(
            modifier = Modifier.padding(innerPadding).fillMaxSize(),
            // Clear of the floating button, which would sit on the last chat.
            contentPadding = PaddingValues(bottom = 88.dp),
        ) {
            // One item, always present: a warning that turned up as an item of
            // its own would be inserted above the scroll position, unseen.
            item(key = "header") {
                Column {
                    if (connectivityWarning != null) {
                        ConnectivityWarningBanner(
                            warning = connectivityWarning,
                            onClick = onConnectivityWarningClick,
                            onSecondaryClick = onConnectivityWarningSecondaryClick,
                        )
                    }
                    if (historyResetNotice) {
                        HomeNotice(
                            title = stringResource(R.string.ui_message_history_was_reset),
                            body = null,
                            actionLabel = stringResource(R.string.ui_dismiss),
                            onAction = onDismissHistoryReset,
                        )
                    }
                    if (accountReplacedNotice) {
                        HomeNotice(
                            title = stringResource(R.string.ui_this_phone_has_a_new_account),
                            body = stringResource(R.string.ui_this_phone_has_a_new_account_body),
                            actionLabel = stringResource(R.string.ui_dismiss),
                            onAction = onDismissAccountReplaced,
                        )
                    }
                    if (ownCloneWarning) {
                        HomeNotice(
                            title = stringResource(R.string.ui_another_phone_is_using_your_backup),
                            body = stringResource(R.string.ui_another_phone_is_using_your_backup_detail),
                            actionLabel = stringResource(R.string.ui_this_is_my_only_phone),
                            onAction = onDismissOwnCloneWarning,
                        )
                    }
                    MeshStatusPill(
                        text = meshStatusText,
                        dotColor = meshStatusDotColor,
                        onClick = onMeshStatusClick,
                        modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                    )
                    if (!chatsFirst) optionalCards()
                }
            }
            if (summaries.isEmpty()) {
                item(key = "empty") { EmptyChatList(onAddFriendClick) }
            }
            // FA9: contentHashCode() is an Int -- two distinct chatIds
            // can hash-collide, which LazyColumn's key must never do
            // (duplicate keys crash). The full hex encoding is
            // collision-free by construction.
            items(summaries, key = { UserIdHex.encode(it.chatId) }) { summary ->
                var showDeleteDialog by remember { mutableStateOf(false) }
                var showRowMenu by remember { mutableStateOf(false) }

                if (showDeleteDialog) {
                    AlertDialog(
                        onDismissRequest = { showDeleteDialog = false },
                        title = {
                            Text(
                                stringResource(
                                    if (summary.isGroup) R.string.ui_delete_group else R.string.ui_delete_contact,
                                ),
                            )
                        },
                        text = {
                            Text(
                                stringResource(
                                    if (summary.isGroup) R.string.ui_delete_group_history_question
                                    else R.string.ui_delete_contact_history_question,
                                ),
                            )
                        },
                        confirmButton = {
                            TextButton(onClick = {
                                showDeleteDialog = false
                                onDeleteSummary(summary)
                            }) { Text(stringResource(R.string.ui_delete)) }
                        },
                        dismissButton = {
                            TextButton(onClick = { showDeleteDialog = false }) { Text(stringResource(R.string.ui_cancel)) }
                        }
                    )
                }

                Box(modifier = Modifier.animateItem()) {
                    ChatRow(
                        summary = summary,
                        ownUserId = ownUserId,
                        onClick = { onChatClick(summary) },
                        onLongClick = { showRowMenu = true }
                    )
                    DropdownMenu(
                        expanded = showRowMenu,
                        onDismissRequest = { showRowMenu = false },
                    ) {
                        if (summary.unreadCount > 0) {
                            DropdownMenuItem(
                                text = { Text(stringResource(R.string.ui_mark_as_read)) },
                                onClick = {
                                    showRowMenu = false
                                    onMarkRead(summary)
                                },
                            )
                        }
                        DropdownMenuItem(
                            text = { Text(stringResource(R.string.ui_delete)) },
                            onClick = {
                                showRowMenu = false
                                showDeleteDialog = true
                            },
                        )
                    }
                }
            }
            if (chatsFirst) item(key = "cards") { Column { optionalCards() } }
        }
    }
}

@Composable
private fun EmptyChatList(onAddFriendClick: () -> Unit) {
    Box(
        modifier = Modifier.fillMaxWidth().padding(vertical = 40.dp),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            modifier = Modifier.padding(horizontal = 32.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(72.dp)
                    .clip(CircleShape)
                    .background(MaterialTheme.colorScheme.secondaryContainer),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    Icons.Default.Add,
                    contentDescription = null,
                    tint = MaterialTheme.colorScheme.onSecondaryContainer,
                    modifier = Modifier.size(34.dp),
                )
            }
            Text(text = stringResource(R.string.ui_all_quiet_on_deck),
                style = MaterialTheme.typography.titleMedium,
                modifier = Modifier.padding(top = 18.dp),
            )
            Text(text = stringResource(R.string.ui_add_a_friend_to_start_messaging_over_bluetooth),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(top = 6.dp),
            )
            Button(
                onClick = onAddFriendClick,
                modifier = Modifier.padding(top = 16.dp)
            ) {
                Text(stringResource(R.string.ui_add_a_friend))
            }
        }
    }
}

@Composable
private fun HomeNotice(title: String, body: String?, actionLabel: String, onAction: () -> Unit) {
    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 16.dp, vertical = 8.dp),
        shape = RoundedCornerShape(12.dp),
        color = MaterialTheme.colorScheme.errorContainer,
        contentColor = MaterialTheme.colorScheme.onErrorContainer,
    ) {
        Column(modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp)) {
            Text(
                text = title,
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = FontWeight.SemiBold,
            )
            if (body != null) {
                Text(
                    text = body,
                    style = MaterialTheme.typography.bodySmall,
                    modifier = Modifier.padding(top = 4.dp),
                )
            }
            TextButton(
                onClick = onAction,
                modifier = Modifier.padding(top = 4.dp),
            ) {
                Text(actionLabel)
            }
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
fun ChatRow(
    summary: ChatSummary,
    ownUserId: ByteArray,
    onClick: () -> Unit,
    onLongClick: () -> Unit
) {
    val context = LocalContext.current
    val displayId = remember(summary.chatId, summary.isGroup) {
        if (summary.isGroup) summary.title else formatUserId(summary.chatId)
    }
    val displayName = remember(summary.title, displayId) {
        ChatListLogic.displayNameOrId(summary.title, displayId)
    }
    val isUnread = summary.unreadCount > 0

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .combinedClickable(
                onClick = onClick,
                onLongClick = onLongClick
            )
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        AvatarBadge(
            userId = summary.chatId,
            name = summary.title,
            displayId = displayId,
            reachability = summary.reachability,
            photoBytes = if (summary.isGroup) null else summary.avatarBytes,
            isGroup = summary.isGroup,
        )

        Spacer(modifier = Modifier.width(16.dp))

        Column(modifier = Modifier.weight(1f)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    text = displayName,
                    style = MaterialTheme.typography.bodyLarge.copy(
                        fontWeight = if (isUnread) FontWeight.Bold else FontWeight.Normal
                    ),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f)
                )
                if (summary.isMuted) {
                    Text(stringResource(R.string.ui_text),
                        modifier = Modifier.padding(start = 6.dp),
                        style = MaterialTheme.typography.labelSmall,
                    )
                }
                
                if (summary.lastMessage != null) {
                    Text(
                        text = ChatListLogic.formatRelativeTime(context, summary.lastMessage.timestamp),
                        style = MaterialTheme.typography.labelSmall,
                        color = if (isUnread) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.padding(start = 8.dp)
                    )
                }
            }
            
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically
            ) {
                if (summary.draft.isNotBlank()) {
                    Text(
                        text = stringResource(R.string.ui_draft_preview, summary.draft),
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.error,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                } else if (summary.lastMessage != null) {
                    val isOwn = summary.lastMessage.senderUserId.contentEquals(ownUserId)
                    val preview = ChatListLogic.previewText(
                        summary.lastMessage,
                        groupName = if (summary.isGroup) summary.title else null,
                    )
                    val line = if (isOwn) stringResource(R.string.ui_own_message_preview, preview) else preview

                    if (isOwn) {
                        val tick = tickStatusFor(
                            summary.lastMessage.lamport,
                            summary.ownDeliveredThrough,
                            summary.ownReadThrough
                        )
                        val tint = if (summary.ownReadThrough >= summary.lastMessage.lamport) {
                            MaterialTheme.colorScheme.primary
                        } else {
                            MaterialTheme.colorScheme.onSurfaceVariant
                        }
                        SignalTick(
                            status = tick,
                            tint = tint,
                            bubbleColor = MaterialTheme.colorScheme.surface,
                            modifier = Modifier.padding(end = 4.dp)
                        )
                    }

                    Text(
                        text = line,
                        style = MaterialTheme.typography.bodyMedium.copy(
                            fontWeight = if (isUnread) FontWeight.Bold else FontWeight.Normal
                        ),
                        color = if (isUnread) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f)
                    )
                }
                
                AnimatedVisibility(
                    visible = summary.unreadCount > 0,
                    enter = scaleIn() + fadeIn(),
                    exit = scaleOut() + fadeOut(),
                ) {
                    Box(
                        modifier = Modifier
                            .padding(start = 8.dp)
                            .height(20.dp)
                            .widthIn(min = 20.dp)
                            .clip(CircleShape)
                            .background(MaterialTheme.colorScheme.primary)
                            .padding(horizontal = 6.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = ChatListLogic.unreadBadgeText(summary.unreadCount),
                            color = MaterialTheme.colorScheme.onPrimary,
                            style = MaterialTheme.typography.labelSmall.copy(fontSize = 10.sp)
                        )
                    }
                }
            }
        }
    }
}

/** T15: dismissible "keep Wi‑Fi on for nearby delivery" tip (phase 3). */
@Composable
private fun KeepWifiOnTip(onDismiss: () -> Unit) {
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.tertiaryContainer)
            .padding(horizontal = 16.dp, vertical = 12.dp),
    ) {
        Column {
            Text(
                text = stringResource(R.string.ui_keep_wifi_on_title),
                style = MaterialTheme.typography.titleSmall,
                color = MaterialTheme.colorScheme.onTertiaryContainer,
            )
            Text(
                text = stringResource(R.string.ui_keep_wifi_on_body),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onTertiaryContainer,
                modifier = Modifier.padding(top = 4.dp),
            )
            TextButton(
                onClick = onDismiss,
                modifier = Modifier.align(Alignment.End),
            ) {
                Text(stringResource(R.string.ui_got_it))
            }
        }
    }
}

@Preview(showBackground = true)
@Composable
private fun ChatListScreenEmptyPreview() {
    CruiseMeshTheme {
        ChatListScreen(
            ownUserId = byteArrayOf(0x44, 0x11),
            ownDisplayName = "Captain",
            ownAvatarPath = null,
            onChatClick = {},
            onDeleteSummary = {},
            onMarkRead = {},
            onNewChatClick = {},
            onAddFriendClick = {},
            onNewGroupClick = {},
            onProfileClick = {},
            onFriendsClick = {},
            onConnectionDetailsClick = {},
            onSettingsClick = {},
            onHelpClick = {},
            onMeshStatusClick = {},
            meshStatusText = "Mesh off",
            connectivityWarning = ConnectivityWarning(
                title = "Permissions required — mesh is off",
                body = "Without Nearby devices access, CruiseMesh cannot send or receive messages.",
                actionLabel = "Enable permissions",
            ),
            summaries = emptyList()
        )
    }
}

@Preview(showBackground = true, name = "Chat List")
@Preview(
    showBackground = true,
    name = "Chat List Dark",
    uiMode = Configuration.UI_MODE_NIGHT_YES,
)
@Composable
private fun ChatListScreenPreview() {
    val ownUserId = byteArrayOf(0x44, 0x11)
    val mayaId = byteArrayOf(0x01, 0x02)
    val eliId = byteArrayOf(0x03, 0x04)
    val noorId = byteArrayOf(0x05, 0x06)
    val samId = byteArrayOf(0x07, 0x08)
    val groupId = ByteArray(16) { 0x11 }
    fun contact(id: ByteArray, name: String) = Contact(
        userId = id,
        name = name,
        signPk = ByteArray(32),
        agreePk = ByteArray(32),
        relayUrl = null,
        relayToken = null,
    )
    fun message(senderId: ByteArray, chatId: ByteArray, text: String, lamport: ULong) = StoredMessage(
        senderUserId = senderId,
        chatId = chatId,
        lamport = lamport,
        timestamp = 1_783_614_000_000L + lamport.toLong() * 60_000L,
        kind = 1u.toUByte(),
        payload = text.toByteArray(),
        senderDeviceId = coreLegacyDeviceId(),
    )
    CruiseMeshTheme {
        ChatListScreen(
            ownUserId = ownUserId,
            ownDisplayName = "Captain",
            ownAvatarPath = null,
            onChatClick = {},
            onDeleteSummary = {},
            onMarkRead = {},
            onNewChatClick = {},
            onAddFriendClick = {},
            onNewGroupClick = {},
            onProfileClick = {},
            onFriendsClick = {},
            onConnectionDetailsClick = {},
            onSettingsClick = {},
            onHelpClick = {},
            onMeshStatusClick = {},
            meshStatusText = "Meshing · 2 nearby",
            summaries = listOf(
                ChatSummary(
                    chatId = mayaId,
                    title = "Maya",
                    isGroup = false,
                    contact = contact(mayaId, "Maya"),
                    lastMessage = message(mayaId, mayaId, "Nearby via Bluetooth", 8uL),
                    unreadCount = 2,
                    ownDeliveredThrough = 0uL,
                    ownReadThrough = 0uL,
                    reachability = ReachabilityLevel.NEARBY,
                ),
                ChatSummary(
                    chatId = eliId,
                    title = "Eli",
                    isGroup = false,
                    contact = contact(eliId, "Eli"),
                    lastMessage = message(eliId, eliId, "Online via relay", 7uL),
                    unreadCount = 0,
                    ownDeliveredThrough = 0uL,
                    ownReadThrough = 0uL,
                    reachability = ReachabilityLevel.ONLINE_RELAY,
                ),
                ChatSummary(
                    chatId = noorId,
                    title = "Noor",
                    isGroup = false,
                    contact = contact(noorId, "Noor"),
                    lastMessage = message(noorId, noorId, "Recently active", 6uL),
                    unreadCount = 0,
                    ownDeliveredThrough = 0uL,
                    ownReadThrough = 0uL,
                    reachability = ReachabilityLevel.RECENT,
                ),
                ChatSummary(
                    chatId = samId,
                    title = "Sam",
                    isGroup = false,
                    contact = contact(samId, "Sam"),
                    lastMessage = message(samId, samId, "Nearby phones can carry", 5uL),
                    unreadCount = 0,
                    ownDeliveredThrough = 0uL,
                    ownReadThrough = 0uL,
                    reachability = ReachabilityLevel.MESH_CARRY,
                ),
                ChatSummary(
                    chatId = groupId,
                    title = "Bridge Crew",
                    isGroup = true,
                    group = Group(
                        id = groupId,
                        name = "Bridge Crew",
                        memberUserIds = listOf(ownUserId, mayaId),
                        key = ByteArray(32) { 0x22 },
                        metadataRevision = 0uL,
                        metadataChangedBy = byteArrayOf(),
                    ),
                    lastMessage = message(ownUserId, groupId, "Dinner at 7?", 2uL),
                    unreadCount = 0,
                    ownDeliveredThrough = 0uL,
                    ownReadThrough = 0uL,
                    reachability = ReachabilityLevel.OFFLINE,
                ),
            )
        )
    }
}
