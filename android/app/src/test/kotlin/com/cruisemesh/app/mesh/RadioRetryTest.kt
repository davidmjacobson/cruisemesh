package com.cruisemesh.app.mesh

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class RadioRetryTest {
    @Test
    fun `waits grow and then stay bounded`() {
        assertEquals(listOf(8_000L, 16_000L, 32_000L, 64_000L, 120_000L), (1..5).map(RadioRetry::delayMs))
        assertEquals(120_000L, RadioRetry.delayMs(Int.MAX_VALUE))
        assertEquals(8_000L, RadioRetry.delayMs(0))
    }

    @Test
    fun `retries alone never reach Android's limit of five scans in 30 seconds`() {
        val starts = generateSequence(0L to 1) { (at, n) -> (at + RadioRetry.delayMs(n)) to n + 1 }
            .takeWhile { it.first < 30_000L }
            .count()
        assertTrue("$starts starts", starts < 5)
    }

    @Test
    fun `a scan is refreshed before Android demotes it`() {
        assertTrue(RadioRetry.SCAN_REFRESH_MS < 10 * 60_000L)
    }
}
