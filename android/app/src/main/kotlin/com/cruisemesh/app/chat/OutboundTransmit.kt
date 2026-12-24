package com.cruisemesh.app.chat

import java.util.concurrent.Executor
import java.util.concurrent.Executors

/**
 * Where a stored message is handed to the radios. Every send replays the whole
 * unacknowledged backlog of its chat, photos included, so doing it on the
 * caller's thread froze the composer for longer the longer a friend was away.
 *
 * One thread, so frames still leave in the order they were written.
 */
internal object OutboundTransmit {
    val executor: Executor = Executors.newSingleThreadExecutor { task -> Thread(task, "outbound-transmit") }
}
