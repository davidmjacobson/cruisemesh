package com.cruisemesh.app.mesh

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCallback
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.bluetooth.le.BluetoothLeScanner
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanFilter
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.content.Context
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.ParcelUuid
import android.util.Log
import com.cruisemesh.app.chat.UserIdHex

private const val TAG = "BleCentral"
private const val REQUESTED_MTU = 517

// Live capture 2026-07-10 (two phones side by side in a car): a connectGatt
// at 20:18:02.645 produced no callback at all until status=147 at
// 20:18:32.662 -- a hung connect held one of Android's ~7 GATT client slots
// for a full 30 seconds. With the dual-role mesh using 2 links per peer
// pair, one unreachable (stale/rotated) address starves the slot pool and
// every other peer churns status=133 waiting for a free slot. The connect
// setup burst (connect -> MTU -> discover -> subscribe) takes ~300 ms in
// practice at CONNECTION_PRIORITY_HIGH, so 12 s is generous headroom while
// still freeing the slot well before the stack's own ~30 s give-up.
private const val CONNECT_TIMEOUT_MS = 12_000L

// Dense-fleet churn guard (2026-07-24 capture: a house full of family phones
// all running CruiseMesh). The scan callback used to connectGatt to *every*
// discovered advertiser -- hundreds of one-shot rotating RPAs, ~1 connect/s,
// 488 status=133 failures in 7 minutes -- and the per-address backoff never
// engaged because no rotated address is ever seen twice. Android exposes only
// ~7-8 concurrent ACL links, shared between this central role and the
// peripheral (GATT-server) role, so an uncapped central both burns radio on
// doomed connects and squeezes the slot pool. Cap the central role's live
// links (in-flight + established) below that ceiling and stop issuing new
// connects once full: this bounds the churn while leaving headroom for the
// peripheral role, which is rationed separately at MAX_PERIPHERAL_LINKS = 3
// (see PeripheralLinkAdmission) so a contact whose central can't get a slot can
// still reach us on the inbound half of the dual-role link. 5 + 3 is the whole
// budget: the two roles describe one pool, and neither number may be raised on
// the assumption that the other side is unbounded. Freed slots (a peer rotated
// away or a link torn down) let the scan pick up whoever is discovered next.
// This only bites in dense environments; a typical few-phone family sits far
// below the cap and is unaffected.
private const val MAX_CENTRAL_LINKS = 5

// How many of MAX_CENTRAL_LINKS a contact may never take away from strangers.
// A new friend is, by definition, a stranger on their first connection, and
// the priority rule added alongside this (contact with mail > contact >
// unknown) would otherwise make a phone that has already filled its budget
// with contacts unable to meet anybody new. See CentralConnectAdmission's
// class doc for the two rules this number drives.
private const val UNKNOWN_LINK_RESERVE = 1

// onScanResult fires once per advertisement in range, so in a saturated room
// the at-cap path is hit hundreds of times a minute -- throttle its log so it
// reports the condition without reproducing the very spam it prevents. Every
// other reason a candidate is refused (our own advertisement, a duplicate of
// a peer already linked) arrives at the same rate and is throttled the same
// way, but on its own clock -- see [logRejection].
private const val AT_CAP_LOG_INTERVAL_MS = 10_000L

/**
 * Scanner + GATT-client (central) half of the dual BLE role (DESIGN.md §5.2).
 * Scans for the CruiseMesh service UUID, connects, and exchanges frames over
 * the inbound/outbound characteristics. One connection is tracked per
 * discovered device address.
 *
 * Connection churn hardening (2026-07-08 status=133 retry-loop bug): a
 * [ReconnectBackoffTracker] replaces the old flat cooldown -- repeated
 * failures to the same peer back off exponentially and, past a failure
 * budget, that peer is given up on (slow probing only). A second layer --
 * [MAX_CENTRAL_LINKS] -- caps the central role's concurrent links and stops
 * issuing new connects once full, bounding the dense-fleet connect storm.
 *
 * Both of those were keyed on the BLE *address*, which is not a peer. Under
 * Bluetooth privacy an address is a resolvable private address that rotates
 * every ~15 minutes, so a churning fleet is never seen twice under the same
 * key: the backoff never engaged, and the budget could be spent several times
 * over on one phone reachable under several addresses while a contact with
 * mail waiting got nothing. Both are now keyed on
 * [CentralConnectAdmission.identityKeyFor] instead -- the peer's advertised
 * instance token, upgraded to its user id once HELLO names it, and falling
 * back to the address only when the advertisement carries neither (an iOS
 * peer; CoreBluetooth cannot advertise service data at all). That class also
 * owns which candidate wins a contested slot; see its doc for the ranking and
 * for the reserve that keeps strangers -- every new friend's first
 * connection -- from being starved by contacts.
 *
 * Since a device can't reliably read its own BLE address (it rotates, and
 * BluetoothAdapter#getAddress is a dummy constant since API 23) to filter out
 * its own advertisement, [MeshConstants.LOCAL_INSTANCE_ID] is compared
 * against each scan result's service data as a self-connection guard. The old
 * guard stopped there and went blind on every scan result that carried no
 * service data -- which our own advertisement produces routinely, since a
 * legacy advertisement is two PDUs and the bare ADV_IND half arrives with no
 * scan response merged in. That is the self-dial seen in the field every few
 * seconds. The classification is now sticky per address inside
 * [CentralConnectAdmission], so one sighting carrying our token is enough to
 * refuse that address for as long as it is remembered.
 *
 * The token is a random *per-process* value on purpose, and must stay one: a
 * device-wide or build-wide constant would be identical on every phone
 * running the app, and the guard would then reject the whole mesh. Two
 * packages of this app on one handset (a debug build beside a release build)
 * therefore hold two distinct tokens and see each other as ordinary peers,
 * which is what makes that pair usable as a test rig.
 *
 * Frames larger than one ATT write are fragmented per DESIGN.md §5.2: right
 * after connecting we negotiate the largest MTU the peer allows, then chunk
 * outbound frames with [FrameFraming] (queued and sent one at a time — a
 * GATT connection allows only one in-flight write) and reassemble inbound
 * notifications with a per-peer [FrameReassembler].
 *
 * Milestone 1 (DESIGN.md §5.2, §7.3): callers need to know *which* peer a
 * frame came from to route replies and receipts, so [onFrameReceived] now
 * carries the device address alongside the frame bytes. [onPeerConnected]
 * fires once this link can carry frames (see the existing descriptor-write
 * comment below); [onPeerDisconnected] fires so callers (MeshRouter, via
 * MeshService) can drop a stale address mapping instead of sending into the
 * void.
 *
 * Link-death hardening (2026-07-10 silent-blackhole bug, see the log
 * evidence above [CONNECT_TIMEOUT_MS]): a hung connectGatt now gets a
 * watchdog that frees the GATT slot instead of squatting on it for ~30 s
 * (see [connectWatchdogs]/[fullyConnected]), and a failed write is now
 * treated as proof the link is dead -- [tearDownLink] runs so MeshRouter
 * unmaps the address instead of continuing to report `sendToUserId` success
 * into the void. Frames already queued for a torn-down address are not
 * lost: they live in the persistent store and redeliver via digest sync the
 * next time that peer (or its readvertised address) reconnects.
 *
 * Thread-safety hardening (FA2, 2026-07-20): every map above is per-address
 * shared state mutated from GATT binder threads (each callback below), the
 * main thread ([scanCallback], the connect watchdog), and any caller thread
 * via [sendFrame] (MeshRouter dispatches into this class from peripheral
 * binder threads, LAN reader threads, and the relay-sync thread). This is
 * the exact race [BlePeripheral] was already hardened against (see its
 * `lock` doc comment) -- BleCentral never got the same fix, so e.g. the old
 * check-then-act on the write-in-flight set could let two threads both
 * observe "not in flight" and both issue a GATT write for the same address
 * at once. [lock] now guards every read-modify-write of the per-address maps
 * (mirrors [BlePeripheral]'s single-lock design); the write-queue/in-flight
 * admission decision itself is extracted into [GattWriteQueue], a plain
 * Android-import-free class unit-tested directly (TODO.md §3.4 pattern, same
 * as [NotifyFailureTracker]/[ReconnectBackoffTracker]). GATT/binder calls
 * (`connectGatt`, `writeCharacteristic`, `gatt.close()`, ...) are kept
 * outside [lock] where possible -- decisions are computed under the lock,
 * the framework call happens after -- so this class never holds a lock
 * across a binder call.
 *
 * Adaptive scan duty (battery, 2026-07-21): [setScanDutyMode] lets
 * [MeshService] drive the scan's [ScanSettings] mode from [RadioPowerPolicy]
 * instead of the old hardcoded always-BALANCED setting -- see that class's
 * doc for the escalate/dwell rules and why this can never scan *more*
 * aggressively than the status quo it replaces. [currentScanMode] defaults
 * to LOW_POWER; [start] builds the scanner with whatever mode is current at
 * that moment, and a later [setScanDutyMode] call restarts an already-active
 * scan (stop then start, mirroring the SCAN_FAILED_ALREADY_STARTED note on
 * [start] below) only when the mode actually changes.
 */
@SuppressLint("MissingPermission")
class BleCentral(
    private val context: Context,
    private val onFrameReceived: (address: String, frame: ByteArray) -> Unit,
    private val onPeerConnected: (String) -> Unit = {},
    private val onPeerDisconnected: (String) -> Unit = {},
    /**
     * How much a user id is worth a scarce slot. Supplied by [MeshService]
     * from its cached contact set and [PendingPeerMail]; a plain in-memory
     * lookup, never a store read, because it is called on the scan callback
     * for every advertisement in a saturated room.
     */
    peerStanding: (userIdHex: String) -> BlePeerStanding = { BlePeerStanding.UNKNOWN },
) {
    private val bluetoothManager =
        context.getSystemService(Context.BLUETOOTH_SERVICE) as BluetoothManager
    private val adapter: BluetoothAdapter? = bluetoothManager.adapter
    private var scanner: BluetoothLeScanner? = null
    private val connections = mutableMapOf<String, BluetoothGatt>()
    private val backoff = ReconnectBackoffTracker()
    private val negotiatedMtu = mutableMapOf<String, Int>()
    private val reassemblers = mutableMapOf<String, FrameReassembler>()
    private val writeQueue = GattWriteQueue()
    private val scanDiagnostics = mutableMapOf<String, ScanDiagnostics>()
    private val selfInstanceToken = MeshConstants.LOCAL_INSTANCE_ID.toHex()
    private val connectAdmission = CentralConnectAdmission(
        maxActive = MAX_CENTRAL_LINKS,
        selfInstanceToken = selfInstanceToken,
        unknownReserve = UNKNOWN_LINK_RESERVE,
        standingOf = peerStanding,
    )

    // Battery: which ScanSettings mode [start]/[restartScan] build with --
    // see [setScanDutyMode] and RadioPowerPolicy's class doc. Volatile (not
    // under [lock]): read only from [buildScanSettings] on whichever thread
    // calls [start]/[restartScan] (always the main thread in practice, via
    // MeshService), written only from [setScanDutyMode] (also main thread);
    // a plain field is enough and keeps this off [lock]'s per-address-map
    // contract.
    @Volatile private var currentScanMode = RadioDutyMode.LOW_POWER

    // Guards every read-modify-write of the per-address state above
    // (connections, negotiatedMtu, reassemblers, scanDiagnostics,
    // fullyConnected, connectWatchdogs) -- see the FA2 hardening note in this
    // class's doc comment. [GattWriteQueue] is its own leaf-synchronized
    // class (mirrors [NotifyFailureTracker]), so it is safe to call with or
    // without this lock held; call sites below take it anyway for a single
    // consistent locking story. Lock ordering: only leaf locks
    // ([GattWriteQueue]'s, [ReconnectBackoffTracker]'s underlying core
    // mutex) are ever taken while holding this one, so callouts made after
    // releasing it (onPeerConnected/onPeerDisconnected/onFrameReceived, all
    // called outside the lock below) cannot deadlock against it.
    private val lock = Any()

    // G5: do not run connectGatt / scan follow-up on the main looper. GATT
    // callbacks arrive on a binder thread; post delayed work and connect
    // initiation onto a dedicated worker so UI ANRs are not starved by radio
    // setup during dense discovery.
    private val workerThread = HandlerThread("BleCentral-worker").apply { start() }
    private val handler = Handler(workerThread.looper)

    // Scan lifecycle only, like every caller of [start], [stop] and
    // [setScanDutyMode]; [scanner] and [scanFailures] are confined to it.
    private val mainHandler = Handler(Looper.getMainLooper())
    private var scanFailures = 0
    private val rescanRunnable = Runnable { restartScan() }

    /** Whether a scan has been started and not stopped. */
    val isRunning: Boolean get() = scanner != null

    // Per-address pending "connect is taking too long" timer, keyed the same
    // way as [connections] so a watchdog can always be found and cancelled
    // by address alone. Guarded by [lock].
    private val connectWatchdogs = mutableMapOf<String, Runnable>()

    // Addresses that have completed the full connect -> MTU -> discover ->
    // subscribe setup burst (i.e. onPeerConnected has fired for them). The
    // watchdog only acts on an address that is tracked in [connections] but
    // missing from this set -- once setup completes, the connection is
    // healthy and the watchdog is cancelled (see onDescriptorWrite) rather
    // than left to fire uselessly. Guarded by [lock].
    private val fullyConnected = mutableSetOf<String>()

    // Epoch-ms of the last log line for each reason a candidate was refused;
    // throttles those lines per [AT_CAP_LOG_INTERVAL_MS]. Guarded by [lock].
    private val lastRejectionLogMs = mutableMapOf<CentralConnectAdmission.Outcome, Long>()

    /**
     * Advertised service UUIDs + device name + whether our service *data*
     * (the scan-response payload the self-connection guard reads, distinct
     * from the advertised UUID list) was present, captured at discovery
     * time for logging. `hasServiceData` exists specifically to settle the
     * open question in known-issue #2 of HANDOFF.md's churn notes: is a
     * churning address missing scan-response service data (a guard blind
     * spot) or is it a genuinely stale rotated peer address? If churn logs
     * ever show `hasServiceData=false` for a churning peer that still
     * advertises our service UUID, that's the guard blind spot; if it's
     * always `true`, the guard is seeing the data and rejecting for some
     * other reason, and rotated stale addresses are the more likely cause.
     */
    private data class ScanDiagnostics(
        val serviceUuids: List<String>,
        val deviceName: String?,
        val hasServiceData: Boolean,
    ) {
        override fun toString() = "serviceUuids=$serviceUuids name=${deviceName ?: "?"} hasServiceData=$hasServiceData"
    }

    private val scanCallback = object : ScanCallback() {
        override fun onScanResult(callbackType: Int, result: ScanResult) {
            scanFailures = 0
            val device = result.device
            val record = result.scanRecord
            val ownInstanceData = record?.getServiceData(ParcelUuid(MeshConstants.SERVICE_UUID))
            val diagnostics = ScanDiagnostics(
                serviceUuids = record?.serviceUuids?.map { it.toString() } ?: emptyList(),
                deviceName = record?.deviceName,
                hasServiceData = ownInstanceData != null,
            )
            synchronized(lock) { scanDiagnostics[device.address] = diagnostics }

            val now = System.currentTimeMillis()
            val instanceToken = ownInstanceData?.toHex()
            // Identity, not address: a peer that rotates its RPA keeps the
            // same advertised token (and, once HELLO has named it, the same
            // user id), so its backoff history and its one slot follow it
            // across the rotation instead of resetting on every new address.
            val identityKey = connectAdmission.identityKeyFor(device.address, instanceToken)
            if (!backoff.canAttempt(identityKey, now)) return
            // Reserve before posting. Counting both pending and established
            // addresses closes the async admission race where a dense burst
            // queued far more than MAX_CENTRAL_LINKS before the worker had
            // inserted even its first BluetoothGatt into [connections].
            val attempt = connectAdmission.tryReserve(device.address, instanceToken, now)
            val reservation = attempt.reservation
            if (reservation == null) {
                logRejection(attempt, device.address, diagnostics, now)
                return
            }
            // A preempted link is torn down before this connect is issued, so
            // the radio is never asked to hold both. The teardown goes on the
            // worker looper for the same reason connectGatt does (G5): this
            // callback runs on the main thread and gatt.disconnect()/close()
            // are binder calls. Handler order is FIFO, so the eviction always
            // runs before the connect it made room for. Nothing queued for
            // the evicted peer is lost: it lives in the persistent store and
            // redelivers via digest sync the next time that peer is linked.
            attempt.preemptedAddress?.let { evicted ->
                Log.i(
                    TAG,
                    "Yielding central slot held by $evicted to a higher-priority peer (${device.address})",
                )
                handler.post { dropLink(evicted, "preempted by a higher-priority peer") }
            }
            Log.d(TAG, "Discovered peer ${device.address}, connecting ($diagnostics)")
            // G5: connectGatt off main / binder — post to worker looper.
            val posted = handler.post {
                if (!connectAdmission.beginConnect(reservation)) return@post
                val gatt = try {
                    device.connectGatt(context, false, gattClientCallback)
                } catch (error: RuntimeException) {
                    connectAdmission.cancel(reservation)
                    Log.w(TAG, "connectGatt failed for ${device.address}", error)
                    return@post
                }
                if (gatt == null) {
                    connectAdmission.cancel(reservation)
                    Log.w(TAG, "connectGatt returned null for ${device.address}")
                    return@post
                }
                val accepted = synchronized(lock) {
                    if (!connectAdmission.completeConnect(reservation)) {
                        false
                    } else {
                        connections[device.address] = gatt
                        scheduleConnectWatchdogLocked(device.address, gatt)
                        true
                    }
                }
                if (!accepted) runCatching { gatt.close() }
            }
            if (!posted) connectAdmission.cancel(reservation)
        }

        override fun onScanFailed(errorCode: Int) {
            Log.w(TAG, "Scan failed: $errorCode")
            // The scan with these settings is already running after all.
            if (errorCode == SCAN_FAILED_ALREADY_STARTED) return
            mainHandler.post {
                if (scanner == null) return@post
                scanFailures += 1
                scheduleRescan(RadioRetry.delayMs(scanFailures))
            }
        }
    }

    private val gattClientCallback = object : BluetoothGattCallback() {
        override fun onConnectionStateChange(gatt: BluetoothGatt, status: Int, newState: Int) {
            when (newState) {
                BluetoothProfile.STATE_CONNECTED -> {
                    // HIGH (minimum ~7.5 ms connection interval) *only* for the
                    // connect/MTU/discover/CCCD setup burst, which is prone to
                    // status=133 on back-to-back GATT ops at the balanced
                    // interval. It is relaxed back to BALANCED in
                    // onDescriptorWrite once the link is fully set up -- holding
                    // 7.5 ms at rest pegs the shared 2.4 GHz radio and starves
                    // the phone's own Bluetooth (A2DP) audio (HANDOFF: BLE
                    // coexistence blocker). The mesh only ships occasional small
                    // text frames, so it does not need a fast link at rest.
                    gatt.requestConnectionPriority(BluetoothGatt.CONNECTION_PRIORITY_HIGH)
                    // discoverServices() is deferred to onMtuChanged: like the
                    // descriptor-write/characteristic-write pair below, a
                    // BluetoothGatt allows only one in-flight op at a time.
                    gatt.requestMtu(REQUESTED_MTU)
                }
                BluetoothProfile.STATE_DISCONNECTED -> {
                    val address = gatt.device.address
                    val diagnostics = synchronized(lock) { scanDiagnostics[address] }
                    val peerKey = backoffKey(address)
                    val failures = backoff.recordFailure(peerKey, System.currentTimeMillis())
                    Log.i(
                        TAG,
                        "Peer $address disconnected (status=$status, consecutive failures=$failures) ($diagnostics)",
                    )
                    if (backoff.isGivenUp(peerKey)) {
                        Log.w(
                            TAG,
                            "Backing off $address to slow probing after $failures consecutive " +
                                "failures (stale address, or a live peer in a transient radio " +
                                "storm); next probe in ~${ReconnectBackoffTracker.GIVE_UP_PROBE_MS}ms, " +
                                "sooner under a fresh advertisement address ($diagnostics)",
                        )
                    }
                    tearDownLink(gatt, "disconnected (status=$status)")
                }
            }
        }

        override fun onMtuChanged(gatt: BluetoothGatt, mtu: Int, status: Int) {
            val effective = if (status == BluetoothGatt.GATT_SUCCESS) mtu else FrameFraming.DEFAULT_ATT_MTU
            Log.i(TAG, "MTU negotiated for ${gatt.device.address}: $effective (status=$status)")
            synchronized(lock) { negotiatedMtu[gatt.device.address] = effective }
            gatt.discoverServices()
        }

        override fun onServicesDiscovered(gatt: BluetoothGatt, status: Int) {
            val service = gatt.getService(MeshConstants.SERVICE_UUID) ?: return
            val outbound = service.getCharacteristic(MeshConstants.OUTBOUND_CHARACTERISTIC_UUID) ?: return
            gatt.setCharacteristicNotification(outbound, true)
            val cccd = outbound.getDescriptor(MeshConstants.CLIENT_CONFIG_DESCRIPTOR_UUID) ?: return
            cccd.value = BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE
            gatt.writeDescriptor(cccd)
            Log.i(TAG, "Services discovered for ${gatt.device.address}; subscribing to outbound")
            // Do not touch this gatt again until onDescriptorWrite confirms the
            // subscription: BluetoothGatt allows only one in-flight operation at
            // a time and silently rejects (returns false) anything issued sooner.
        }

        @Deprecated("Deprecated in Android API 33+; minSdk 31 still needs this overload")
        override fun onCharacteristicChanged(
            gatt: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
        ) {
            if (characteristic.uuid != MeshConstants.OUTBOUND_CHARACTERISTIC_UUID) return
            val address = gatt.device.address
            // Only the map access needs the lock; reassembly and frame
            // handling stay outside it so inbound processing never
            // serializes against the send paths (mirrors BlePeripheral's
            // onCharacteristicWriteRequest).
            val reassembler = synchronized(lock) {
                reassemblers.getOrPut(address) { FrameReassembler() }
            }
            reassembler.accept(characteristic.value)?.let { onFrameReceived(address, it) }
        }

        override fun onDescriptorWrite(
            gatt: BluetoothGatt,
            descriptor: BluetoothGattDescriptor,
            status: Int,
        ) {
            Log.i(TAG, "Descriptor write for ${gatt.device.address} status=$status")
            if (status == BluetoothGatt.GATT_SUCCESS) {
                // Setup burst is done -- drop the connection interval back from
                // HIGH (~7.5 ms) to BALANCED so an idle mesh link stops hogging
                // the shared radio and killing Bluetooth audio (HANDOFF: BLE
                // coexistence blocker). Frames still flow fine at the balanced
                // interval; this only trades a little added latency on the
                // occasional text frame for the phone's audio staying usable.
                gatt.requestConnectionPriority(BluetoothGatt.CONNECTION_PRIORITY_BALANCED)
                val address = gatt.device.address
                // Fully connected: clear this peer's failure history so a
                // peer that connects reliably never accumulates backoff.
                backoff.recordSuccess(backoffKey(address))
                // Setup is done -- the connect watchdog (1a) no longer has
                // anything to guard against, and must not fire and tear
                // down a perfectly healthy link.
                synchronized(lock) {
                    fullyConnected += address
                    cancelConnectWatchdogLocked(address)
                }
                onPeerConnected(address)
            }
        }

        @Deprecated("Deprecated in Android API 33+; minSdk 31 still needs this overload")
        override fun onCharacteristicWrite(
            gatt: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
            status: Int,
        ) {
            Log.i(TAG, "Characteristic write for ${gatt.device.address} status=$status")
            writeQueue.completeWrite(gatt.device.address)
            if (status != BluetoothGatt.GATT_SUCCESS) {
                // A failed write on a link this class still believes is
                // live is exactly the observed blackhole: the far side's
                // supervision-timeout death (status=147) is invisible here
                // except as a rejected write, and the old code just logged
                // and moved on, leaving the address mapped in MeshRouter
                // forever ("sendToUserId" kept returning true while frames
                // evaporated). Tear the link down so the address gets
                // unmapped -- the fragment we just failed to deliver is not
                // lost, it lives in the persistent store and redelivers via
                // digest sync the next time this peer (or its readvertised
                // address) reconnects.
                Log.w(
                    TAG,
                    "onCharacteristicWrite: write failed for ${gatt.device.address} " +
                        "(status=$status); tearing down link",
                )
                backoff.recordFailure(backoffKey(gatt.device.address), System.currentTimeMillis())
                tearDownLink(gatt, "characteristic write failed (status=$status)")
                return
            }
            sendNextQueuedFragment(gatt)
        }
    }

    fun start() {
        val btAdapter = adapter ?: run {
            Log.w(TAG, "No Bluetooth adapter; cannot start central role")
            return
        }
        if (scanner != null) {
            // Idempotent for the same reason as BlePeripheral.start(): a
            // second start must not disturb live connections (the duplicate
            // startScan alone just fails with SCAN_FAILED_ALREADY_STARTED,
            // but keeping the guard symmetric makes the contract obvious).
            Log.i(TAG, "start: central role already running; ignoring")
            return
        }
        val nextScanner = btAdapter.bluetoothLeScanner ?: run {
            Log.w(TAG, "Bluetooth LE scanner unavailable; cannot start central role")
            return
        }
        synchronized(lock) { connectAdmission.startSession() }
        scanner = nextScanner
        scanFailures = 0
        try {
            nextScanner.startScan(listOf(buildScanFilter()), buildScanSettings(), scanCallback)
            scheduleRescan(RadioRetry.SCAN_REFRESH_MS)
        } catch (error: RuntimeException) {
            scanner = null
            synchronized(lock) { connectAdmission.stopSession() }
            Log.w(TAG, "Unable to start BLE scan", error)
        }
    }

    /**
     * Battery (2026-07-21): [MeshService] calls this with [RadioPowerPolicy]'s
     * latest decision. A no-op unless [mode] actually differs from
     * [currentScanMode] -- callers are expected to call this unconditionally
     * on every policy tick (see that class's doc), so this guard is what
     * keeps a steady BALANCED or LOW_POWER decision from restarting the scan
     * over and over. When the scan isn't running yet (or has been stopped),
     * only the field updates -- [start] picks up whatever mode is current
     * when it next builds the scanner.
     */
    fun setScanDutyMode(mode: RadioDutyMode) {
        if (mode == currentScanMode) return
        currentScanMode = mode
        if (scanner != null) restartScan()
    }

    /**
     * BALANCED (restored from LOW_POWER 2026-07-10; made adaptive again
     * 2026-07-21): the LOW_POWER scan duty cycle was too small for the
     * central to catch a peer's advertising window, so direct connects
     * churned with status=133 and the initial connect was flaky/slow --
     * that's why [RadioPowerPolicy] escalates to BALANCED whenever a fast
     * discovery actually matters (screen on with no links, a link just
     * changed, or mail is waiting for someone we can't reach) rather than
     * running LOW_POWER unconditionally. Since the mesh no longer pauses for
     * Bluetooth audio, BALANCED periods still favor connection reliability
     * exactly as the 2026-07-10 fix intended; LOW_POWER periods are the new
     * battery win. (Result batching via setReportDelay would help further
     * but routes results to onBatchScanResults, which this callback doesn't
     * implement.)
     */
    private fun buildScanSettings(): ScanSettings = ScanSettings.Builder()
        .setScanMode(
            when (currentScanMode) {
                RadioDutyMode.LOW_POWER -> ScanSettings.SCAN_MODE_LOW_POWER
                RadioDutyMode.BALANCED -> ScanSettings.SCAN_MODE_BALANCED
            },
        )
        .build()

    private fun buildScanFilter(): ScanFilter = ScanFilter.Builder()
        .setServiceUuid(ParcelUuid(MeshConstants.SERVICE_UUID))
        .build()

    /**
     * Applies a scan-mode change to an already-running scan. Per the comment
     * on [start] (SCAN_FAILED_ALREADY_STARTED), `startScan` alone while a
     * scan with different settings is already active does not swap the
     * settings in place -- stop first, then start fresh with the new
     * [buildScanSettings]. [setScanDutyMode]'s equality guard already keeps
     * this from firing on every policy tick, so this only runs on a real
     * mode change, keeping well under Android's 5-scans-per-30s throttle
     * (see [RadioPowerPolicy]'s doc for the dwell math).
     */
    private fun restartScan() {
        val activeScanner = scanner ?: return
        try {
            activeScanner.stopScan(scanCallback)
        } catch (e: Exception) {
            Log.w(TAG, "restartScan: stopScan failed (adapter likely off): ${e.message}")
            scanFailures += 1
            scheduleRescan(RadioRetry.delayMs(scanFailures))
            return
        }
        try {
            activeScanner.startScan(listOf(buildScanFilter()), buildScanSettings(), scanCallback)
        } catch (e: RuntimeException) {
            Log.w(TAG, "restartScan: startScan failed (adapter likely off): ${e.message}")
            scanFailures += 1
            scheduleRescan(RadioRetry.delayMs(scanFailures))
            return
        }
        Log.i(TAG, "restartScan: applied scan duty mode $currentScanMode")
        // A refusal arrives later, through onScanFailed, and replaces this.
        scheduleRescan(RadioRetry.SCAN_REFRESH_MS)
    }

    private fun scheduleRescan(delayMs: Long) {
        mainHandler.removeCallbacks(rescanRunnable)
        mainHandler.postDelayed(rescanRunnable, delayMs)
    }

    fun stop() {
        // stopScan throws IllegalStateException if the adapter is already off --
        // which is exactly the case when stop() runs in response to Bluetooth
        // being turned off. Swallow it; the scan is gone either way.
        try {
            scanner?.stopScan(scanCallback)
        } catch (e: Exception) {
            Log.w(TAG, "stopScan during stop() failed (adapter likely off): ${e.message}")
        }
        scanner = null
        mainHandler.removeCallbacks(rescanRunnable)
        // Drop queued connect tasks. A task already inside connectGatt is
        // invalidated by stopSession and closes its returned GATT instead of
        // publishing it back into a stopped central.
        handler.removeCallbacksAndMessages(null)
        // gatt.close() is a binder call -- snapshot the connections under the
        // lock, then close them after releasing it, mirroring BlePeripheral's
        // notifyFrame() pattern of taking the lock only to copy state out.
        val connectionsSnapshot = synchronized(lock) {
            connectAdmission.stopSession()
            connectWatchdogs.clear()
            fullyConnected.clear()
            val snapshot = connections.values.toList()
            connections.clear()
            negotiatedMtu.clear()
            reassemblers.clear()
            scanDiagnostics.clear()
            lastRejectionLogMs.clear()
            snapshot
        }
        connectionsSnapshot.forEach { runCatching { it.close() } }
        writeQueue.clearAll()
    }

    /**
     * Write a frame to a specific connected peer's inbound characteristic,
     * fragmenting per the peer's negotiated MTU if needed (DESIGN.md §5.2).
     */
    fun sendFrame(deviceAddress: String, frame: ByteArray) {
        val gatt = synchronized(lock) { connections[deviceAddress] } ?: run {
            Log.w(TAG, "sendFrame: no connection tracked for $deviceAddress")
            return
        }
        val mtu = synchronized(lock) { negotiatedMtu[deviceAddress] } ?: FrameFraming.DEFAULT_ATT_MTU
        val payloadSize = mtu - FrameFraming.ATT_HEADER_OVERHEAD
        val fragments = FrameFraming.fragmentOrNull(frame, payloadSize) ?: run {
            Log.w(TAG, "sendFrame: dropping ${frame.size}-byte frame for $deviceAddress -- too large to fragment")
            return
        }
        writeQueue.enqueue(deviceAddress, fragments)
        Log.d(TAG, "sendFrame: queued ${fragments.size} fragment(s) for $deviceAddress (${frame.size} bytes)")
        sendNextQueuedFragment(gatt)
    }

    /**
     * Admits and writes this address's next queued fragment, unless one is
     * already in flight (a GATT connection allows only one outstanding
     * characteristic write at a time). [GattWriteQueue.admitNext] does the
     * in-flight check, the FIFO pop, and the slot reservation atomically --
     * see that class's doc comment for the race this closes. The reservation
     * happens before the GATT call below, so a concurrent caller for the
     * same address (another thread racing in via [sendFrame], or the async
     * onCharacteristicWrite ack) can never observe the slot as free while a
     * write is actually in flight, without this class having to hold [lock]
     * across the binder call itself.
     */
    private fun sendNextQueuedFragment(gatt: BluetoothGatt) {
        val address = gatt.device.address
        val fragment = writeQueue.admitNext(address) ?: return
        val service = gatt.getService(MeshConstants.SERVICE_UUID) ?: run {
            Log.w(TAG, "sendNextQueuedFragment: service not found on $address")
            writeQueue.completeWrite(address)
            return
        }
        val inbound = service.getCharacteristic(MeshConstants.INBOUND_CHARACTERISTIC_UUID) ?: run {
            Log.w(TAG, "sendNextQueuedFragment: inbound characteristic not found on $address")
            writeQueue.completeWrite(address)
            return
        }
        inbound.value = fragment
        // writeCharacteristic can throw on an oversized value; keep it from
        // unwinding this GATT callback (mirrors BlePeripheral). FrameFraming
        // already caps fragments at the ATT limit, so this is a safety net.
        val written = try {
            gatt.writeCharacteristic(inbound)
        } catch (e: Exception) {
            Log.w(TAG, "sendNextQueuedFragment: write threw for $address (${e.message}); dropping fragment")
            false
        }
        if (!written) {
            // Same reasoning as the onCharacteristicWrite failure branch: a
            // rejected write on a link we believe is established (the
            // in-flight guard above only lets one write through at a time,
            // so this is not a "too busy" rejection) means the link isn't
            // usable -- dead peer or stale gatt. Leaving it mapped would
            // black-hole every future send to this address. tearDownLink
            // clears the write queue's reservation for us; on success the
            // slot stays reserved until the async onCharacteristicWrite ack
            // calls writeQueue.completeWrite.
            Log.w(TAG, "sendNextQueuedFragment: writeCharacteristic rejected for $address; tearing down link")
            backoff.recordFailure(backoffKey(address), System.currentTimeMillis())
            tearDownLink(gatt, "writeCharacteristic rejected")
        }
    }

    /**
     * HELLO on [address] named the peer. Binds the link to that identity so
     * later sightings of the same advertised token resolve straight to it,
     * and drops the redundant link when this identity turns out to already
     * hold another central slot.
     *
     * This is the only place a *tokenless* peer can be deduped. An iPhone
     * cannot advertise service data at all, so its rotated addresses look
     * like different peers right up until they say who they are; two of them
     * can each win a slot, and only this callback can tell that they were one
     * phone all along. The younger link is dropped -- the older one is the
     * one the router has already elected and been sending on.
     *
     * The slot is released synchronously (the caller is entitled to a correct
     * count the moment it returns) but the teardown is posted to the worker
     * looper: this runs inside the HELLO handler, on a binder thread, and
     * tearing the link down inline would unmap a route that same handler is
     * still in the middle of using.
     */
    fun onPeerIdentified(address: String, userIdHex: String) {
        val redundant = connectAdmission.onIdentified(address, userIdHex) ?: return
        Log.i(
            TAG,
            "Dropping $redundant: same peer as $address under a second address, holding two central slots",
        )
        handler.post { dropLink(redundant, "duplicate central link for one identity") }
    }

    /** Tears down the live link on [address], if this class still holds one. */
    private fun dropLink(address: String, reason: String) {
        val gatt = synchronized(lock) { connections[address] } ?: run {
            connectAdmission.disconnect(address)
            return
        }
        runCatching { gatt.disconnect() }
        tearDownLink(gatt, reason)
    }

    /**
     * The key this link's reconnect history is filed under. The admission
     * policy already holds one identity key per live address and upgrades it
     * when HELLO names the peer, so asking it here keeps the failure and
     * success paths -- which only ever have a [BluetoothGatt], i.e. an
     * address -- filing against the same key the scan callback consults.
     */
    private fun backoffKey(address: String): String = connectAdmission.identityKeyOf(address)

    /**
     * Reports a refused candidate at most once per [AT_CAP_LOG_INTERVAL_MS]
     * *per reason*. Every branch here is reachable hundreds of times a minute
     * in a crowded room -- one advertisement per peer per scan window -- so
     * an unthrottled line would be the log spam this class exists to prevent,
     * and a single shared throttle would let whichever reason fires fastest
     * hide the others.
     */
    private fun logRejection(
        attempt: CentralConnectAdmission.Attempt,
        address: String,
        diagnostics: ScanDiagnostics,
        nowMs: Long,
    ) {
        val message = when (attempt.outcome) {
            CentralConnectAdmission.Outcome.SELF ->
                "Ignoring our own advertisement from $address ($diagnostics)"
            CentralConnectAdmission.Outcome.DUPLICATE_IDENTITY ->
                "Ignoring $address: already linked to that peer under another address ($diagnostics)"
            CentralConnectAdmission.Outcome.AT_CAPACITY ->
                "At central link cap (${attempt.activeCount}/$MAX_CENTRAL_LINKS); not connecting newly " +
                    "discovered peers (e.g. $address) until a slot frees or a higher-priority peer " +
                    "claims one -- dense-fleet connect-churn guard ($diagnostics)"
            else -> return
        }
        val shouldLog = synchronized(lock) {
            val last = lastRejectionLogMs[attempt.outcome] ?: 0L
            (nowMs - last >= AT_CAP_LOG_INTERVAL_MS).also {
                if (it) lastRejectionLogMs[attempt.outcome] = nowMs
            }
        }
        if (shouldLog) Log.i(TAG, message)
    }

    /**
     * Schedules the connect watchdog (see [CONNECT_TIMEOUT_MS]) for a
     * freshly-issued connectGatt. If [address] has not reached
     * [fullyConnected] by the time this fires, the connect is presumed
     * hung -- the Android BLE stack was observed live holding a client slot
     * for ~30 s with no callback at all before finally delivering
     * status=147, and with only ~7 client slots shared across the whole
     * dual-role mesh, one hung connect starves every other peer. Freeing
     * the slot at 12 s (instead of waiting out the stack's own timeout)
     * keeps the slot pool available for peers that can actually connect.
     *
     * Callers must hold [lock] (schedules [connectWatchdogs]); the watchdog
     * [Runnable] itself fires later off the main looper and takes [lock]
     * itself when it does, since by then the scheduling call has long since
     * returned.
     */
    private fun scheduleConnectWatchdogLocked(address: String, gatt: BluetoothGatt) {
        val watchdog = Runnable {
            val hung = synchronized(lock) {
                !(address in fullyConnected || connections[address] !== gatt)
            }
            if (!hung) {
                // Already completed setup, or superseded by a newer
                // connection attempt for this address -- nothing to do.
                return@Runnable
            }
            Log.w(TAG, "connect watchdog: $address stuck for ${CONNECT_TIMEOUT_MS}ms; freeing slot")
            runCatching { gatt.disconnect() }
            runCatching { gatt.close() }
            val peerKey = backoffKey(address)
            tearDownLink(gatt, "connect watchdog timeout (${CONNECT_TIMEOUT_MS}ms)")
            backoff.recordFailure(peerKey, System.currentTimeMillis())
        }
        connectWatchdogs[address] = watchdog
        handler.postDelayed(watchdog, CONNECT_TIMEOUT_MS)
    }

    /** Callers must hold [lock]; see [scheduleConnectWatchdogLocked]. */
    private fun cancelConnectWatchdogLocked(address: String) {
        connectWatchdogs.remove(address)?.let { handler.removeCallbacks(it) }
    }

    /**
     * Single per-address teardown path shared by the normal
     * STATE_DISCONNECTED callback, the connect watchdog, and the
     * send-failure paths (onCharacteristicWrite / sendNextQueuedFragment) so
     * none of them can drift out of sync with each other -- a link that's
     * cleared from these maps but never signalled to MeshRouter (or vice
     * versa) is exactly the silent-blackhole bug this class is hardened
     * against. Always safe to call more than once for the same gatt
     * (BluetoothGatt#close is idempotent); callers that already know the
     * disconnect reason (status, failure count, diagnostics) log that
     * themselves before calling in, so [reason] only needs to identify
     * *which* call site triggered the teardown.
     *
     * Takes [lock] itself for the map cleanup, then calls out to
     * [onPeerDisconnected] and `gatt.close()` (a binder call) after
     * releasing it -- neither needs to run while other threads are blocked
     * out of the maps, and this keeps a binder call from ever happening
     * while [lock] is held.
     */
    private fun tearDownLink(gatt: BluetoothGatt, reason: String) {
        val address = gatt.device.address
        Log.i(TAG, "tearDownLink: $address ($reason)")
        val removedCurrent = synchronized(lock) {
            val tracked = connections[address]
            if (tracked !== gatt) {
                false
            } else {
                connections.remove(address)
                connectAdmission.disconnect(address)
                negotiatedMtu.remove(address)
                reassemblers.remove(address)
                fullyConnected.remove(address)
                cancelConnectWatchdogLocked(address)
                true
            }
        }
        if (removedCurrent) {
            writeQueue.clear(address)
            onPeerDisconnected(address)
        }
        gatt.close()
    }
}

/**
 * Lowercase hex, reusing the one encoder this app already has rather than a
 * second implementation of the same four lines.
 */
private fun ByteArray.toHex(): String = UserIdHex.encode(this)
