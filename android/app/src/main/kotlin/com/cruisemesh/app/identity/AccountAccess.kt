package com.cruisemesh.app.identity

import android.content.Context
import android.util.Log
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import com.cruisemesh.app.AppStore
import com.cruisemesh.app.R
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import uniffi.cruisemesh_core.Identity

private const val TAG = "AccountAccess"

/** Waits between automatic attempts; a restarting Keystore is back within seconds. */
private val RETRY_DELAYS_MS = listOf(250L, 750L, 2_000L)

internal sealed interface AccountState {
    data class Open(val identity: Identity) : AccountState
    data object IdentityUnavailable : AccountState
    data object MessagesUnavailable : AccountState
}

/** The one door to this phone's account: its identity, then its messages. */
internal object AccountAccess {
    @Synchronized
    fun open(context: Context): AccountState {
        val identity = when (val opening = IdentityStore.open(context)) {
            is IdentityOpening.Unavailable -> {
                Log.e(TAG, "The account cannot be read right now", opening.cause)
                return AccountState.IdentityUnavailable
            }
            is IdentityOpening.Ready -> {
                if (opening.replacedUnreadable) {
                    Log.e(TAG, "The stored account can never be read again; created a new one")
                    AccountNotices.markAccountReplaced(context)
                }
                opening.identity
            }
        }
        return try {
            AppStore.get(context)
            AccountState.Open(identity)
        } catch (error: Exception) {
            Log.e(TAG, "The message database cannot be opened right now", error)
            AccountState.MessagesUnavailable
        }
    }
}

/** Things the person has to be told once, kept until they dismiss them. */
internal object AccountNotices {
    private const val PREFS = "cruisemesh_account_notices"
    private const val HISTORY_RESET = "history_reset"
    private const val ACCOUNT_REPLACED = "account_replaced"

    private fun prefs(context: Context) =
        context.applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    fun markHistoryReset(context: Context) = prefs(context).edit().putBoolean(HISTORY_RESET, true).apply()
    fun markAccountReplaced(context: Context) = prefs(context).edit().putBoolean(ACCOUNT_REPLACED, true).apply()
    fun historyReset(context: Context): Boolean = prefs(context).getBoolean(HISTORY_RESET, false)
    fun accountReplaced(context: Context): Boolean = prefs(context).getBoolean(ACCOUNT_REPLACED, false)
    fun dismissHistoryReset(context: Context) = prefs(context).edit().remove(HISTORY_RESET).apply()
    fun dismissAccountReplaced(context: Context) = prefs(context).edit().remove(ACCOUNT_REPLACED).apply()
}

/**
 * Draws [content] once the account is open. A failure is retried a few times by
 * itself before the person is shown anything, then again whenever they ask.
 */
@Composable
internal fun AccountGate(content: @Composable (Identity) -> Unit) {
    val context = LocalContext.current
    var state by remember { mutableStateOf(AccountAccess.open(context)) }
    var attempt by remember { mutableIntStateOf(0) }
    var retrying by remember { mutableStateOf(true) }

    val open = state as? AccountState.Open
    if (open != null) {
        content(open.identity)
        return
    }
    LaunchedEffect(attempt) {
        retrying = true
        for (wait in RETRY_DELAYS_MS) {
            delay(wait)
            state = withContext(Dispatchers.IO) { AccountAccess.open(context) }
            if (state is AccountState.Open) return@LaunchedEffect
        }
        retrying = false
    }
    if (attempt == 0 && retrying) return
    AccountUnavailableScreen(
        messagesOnly = state is AccountState.MessagesUnavailable,
        retrying = retrying,
        onRetry = { attempt += 1 },
    )
}

@Composable
internal fun AccountUnavailableScreen(messagesOnly: Boolean, retrying: Boolean, onRetry: () -> Unit) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .safeDrawingPadding()
            .verticalScroll(rememberScrollState())
            .padding(32.dp),
        verticalArrangement = Arrangement.spacedBy(24.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(
            text = stringResource(
                if (messagesOnly) R.string.ui_messages_cannot_be_opened else R.string.ui_account_cannot_be_read,
            ),
            style = MaterialTheme.typography.bodyLarge,
            textAlign = TextAlign.Center,
        )
        Button(onClick = onRetry, enabled = !retrying) { Text(stringResource(R.string.ui_try_again)) }
    }
}
