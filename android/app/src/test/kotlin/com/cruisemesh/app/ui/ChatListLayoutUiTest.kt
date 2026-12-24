package com.cruisemesh.app.ui

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasScrollToNodeAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.test.ext.junit.runners.AndroidJUnit4
import com.cruisemesh.app.mesh.HostCoreLibrary
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.annotation.Config

/** A phone on its side, with every notice the home screen can show at once. */
@RunWith(AndroidJUnit4::class)
@Config(qualifiers = "w640dp-h360dp-land")
class ChatListLayoutUiTest {
    companion object {
        init {
            HostCoreLibrary.load()
        }
    }

    @get:Rule
    val compose = createComposeRule()

    private var opened = ""
    private var addFriend = 0

    private fun show(summaries: List<ChatSummary>) = compose.setContent {
        CruiseMeshTheme {
            ChatListScreen(
                ownUserId = ByteArray(16) { 1 },
                ownDisplayName = "Sam",
                ownAvatarPath = null,
                onChatClick = { opened = it.title },
                onDeleteSummary = {},
                onMarkRead = {},
                onNewChatClick = {},
                onAddFriendClick = { addFriend += 1 },
                onNewGroupClick = {},
                onProfileClick = {},
                onFriendsClick = {},
                onConnectionDetailsClick = {},
                onSettingsClick = {},
                onHelpClick = {},
                onMeshStatusClick = {},
                meshStatusText = "Looking for friends nearby",
                connectivityWarning = ConnectivityWarning(
                    title = "Bluetooth is off",
                    body = "Turn it on to reach friends nearby.",
                    actionLabel = "Turn on Bluetooth",
                    severity = ConnectivityWarningSeverity.Blocking,
                ),
                historyResetNotice = true,
                accountReplacedNotice = true,
                ownCloneWarning = true,
                sailChecklistProgress = SailChecklistProgress(1, 6),
                summaries = summaries,
            )
        }
    }

    @Test
    fun chatsCanBeReachedUnderEveryNotice() {
        show(
            listOf("Maya", "Theo").mapIndexed { index, name ->
                ChatSummary(
                    chatId = ByteArray(16) { (index + 2).toByte() },
                    title = name,
                    isGroup = false,
                    lastMessage = null,
                    unreadCount = 0,
                    ownDeliveredThrough = 0uL,
                    ownReadThrough = 0uL,
                )
            },
        )
        compose.onNodeWithText("Bluetooth is off").assertIsDisplayed()

        compose.onNode(hasScrollToNodeAction()).performScrollToNode(hasText("Theo"))

        compose.onNodeWithText("Theo").assertIsDisplayed().performClick()
        assertEquals("Theo", opened)
    }

    @Test
    fun setupCardsComeAfterTheChatsWhenSpaceIsTight() {
        show(
            listOf(
                ChatSummary(
                    chatId = ByteArray(16) { 2 },
                    title = "Maya",
                    isGroup = false,
                    lastMessage = null,
                    unreadCount = 0,
                    ownDeliveredThrough = 0uL,
                    ownReadThrough = 0uL,
                ),
            ),
        )
        val list = compose.onNode(hasScrollToNodeAction())
        list.performScrollToNode(hasText("Before you sail", substring = true))
        val card = compose.onNodeWithText("Before you sail", substring = true).fetchSemanticsNode().positionInRoot.y
        val chat = compose.onNodeWithText("Maya").fetchSemanticsNode().positionInRoot.y
        assertTrue("card at $card, chat at $chat", card > chat)
    }

    @Test
    fun theFirstFriendButtonCanBeReachedAndAddsAFriend() {
        show(emptyList())

        compose.onNode(hasScrollToNodeAction()).performScrollToNode(hasText("Add a friend"))

        compose.onNodeWithText("Add a friend").performClick()
        assertEquals(1, addFriend)
    }
}
