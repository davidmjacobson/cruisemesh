package com.cruisemesh.app.mesh

/**
 * How long to wait before asking Android again for a radio service it refused.
 * Every one of these used to be asked for once per network or Bluetooth
 * session, so one refusal left the phone unable to find, or be found by,
 * anybody until somebody switched the radio off and on.
 */
internal object RadioRetry {
    /**
     * Android stops reporting results to an app that starts more than five
     * scans in 30 seconds, so the first wait is long enough that retries alone
     * can never get there.
     */
    private const val FIRST_DELAY_MS = 8_000L
    private const val MAX_DELAY_MS = 2 * 60_000L

    /**
     * Android quietly demotes a scan that has run unbroken for too long (ten
     * minutes on current versions, thirty on older ones) to one that barely
     * listens. Starting it afresh sooner than that keeps it a real scan.
     */
    const val SCAN_REFRESH_MS = 8 * 60_000L

    /** @param failures how many times in a row it has been refused, from 1. */
    fun delayMs(failures: Int): Long =
        (FIRST_DELAY_MS shl (failures - 1).coerceIn(0, 10)).coerceAtMost(MAX_DELAY_MS)
}
