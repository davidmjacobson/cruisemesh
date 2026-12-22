import CoreBluetooth
import Foundation
import os.log

/// What a change of Bluetooth state means for the links this app holds.
enum BleRadioChange: Equatable {
    /// Not settled yet. State restoration runs before the first real state
    /// arrives, so nothing it handed back may be thrown away here.
    case undecided
    case ready
    /// Every link is gone. CoreBluetooth does not promise a disconnect
    /// callback for each one, so the transport has to drop them itself.
    /// `serviceLost` is true when the system also cleared the registered
    /// service, which then has to be added again.
    case linksLost(serviceLost: Bool)

    init(_ state: CBManagerState) {
        switch state {
        case .poweredOn: self = .ready
        case .poweredOff: self = .linksLost(serviceLost: false)
        case .resetting, .unauthorized, .unsupported: self = .linksLost(serviceLost: true)
        case .unknown: self = .undecided
        @unknown default: self = .undecided
        }
    }
}

/// Dual-role BLE GATT transport (DESIGN.md §5.2) — central scan/connect + peripheral advertise.
final class BleTransport: NSObject {
    private let log = Logger(subsystem: "com.cruisemesh", category: "BleTransport")
    private let queue = DispatchQueue(label: "com.cruisemesh.ble", qos: .userInitiated)
    private var central: CBCentralManager!
    private var peripheralManager: CBPeripheralManager!

    private var inboundChar: CBMutableCharacteristic?
    private var outboundChar: CBMutableCharacteristic?

    private var peripheralsById: [String: CBPeripheral] = [:]
    private var writeChars: [String: CBCharacteristic] = [:]
    private var notifyChars: [String: CBCharacteristic] = [:]
    private var reassemblers: [String: FrameReassembler] = [:]
    private var centralMtuPayload: [String: Int] = [:]
    private var peripheralMtuPayload: [String: Int] = [:]
    private var subscribedCentrals: [String: CBCentral] = [:]
    private var pendingCentralWrites: [String: [Data]] = [:]
    private var pendingPeripheralUpdates: [String: [Data]] = [:]
    private var readyCentralAddresses = Set<String>()
    private var reconnectWorkItems: [String: DispatchWorkItem] = [:]
    private let backoff = ReconnectBackoffTracker()

    /// Every report to `MeshController` goes through here, on `queue`. A
    /// restore can fire before `start(handlers:)` has delivered the handlers
    /// (see `BleEventGate`), so events are held until then instead of being
    /// reported into nothing.
    private let events = BleEventGate()

    private var running = false

    override init() {
        super.init()
        // FI3: restoration identifiers let iOS relaunch the app in the
        // background on a BLE event after jetsam/termination and redeliver
        // this manager's prior state via `willRestoreState` below, instead
        // of the mesh silently staying dead until the user reopens the app.
        // `CruiseMeshApp`'s `AppDelegate.application(_:didFinishLaunchingWithOptions:)`
        // touches `MeshController.shared` (and therefore this initializer)
        // as early as possible on such a relaunch so these managers exist
        // in time for the system to deliver the restore callback.
        central = CBCentralManager(
            delegate: self,
            queue: queue,
            options: [CBCentralManagerOptionRestoreIdentifierKey: MeshConstants.bleCentralRestoreIdentifier]
        )
        peripheralManager = CBPeripheralManager(
            delegate: self,
            queue: queue,
            options: [CBPeripheralManagerOptionRestoreIdentifierKey: MeshConstants.blePeripheralRestoreIdentifier]
        )
    }

    /// `handlers` are installed on `queue` before anything else here runs, so
    /// they are never written from one queue while read on another, and any
    /// events a state restoration produced before this call are replayed into
    /// them in order.
    func start(handlers: BleTransportHandlers) {
        queue.async { [weak self] in
            guard let self else { return }
            self.events.open(handlers)
            self.running = true
            self.startScanIfReady()
            self.startAdvertisingIfReady()
        }
    }

    func stop() {
        queue.async { [weak self] in
            guard let self else { return }
            self.running = false
            self.events.close()
            if self.central.state == .poweredOn {
                self.central.stopScan()
                for peripheral in self.peripheralsById.values {
                    self.central.cancelPeripheralConnection(peripheral)
                }
            }
            if self.peripheralManager.state == .poweredOn {
                self.peripheralManager.stopAdvertising()
                self.peripheralManager.removeAllServices()
            }
            // FI3: `startAdvertisingIfReady` now treats a non-nil
            // inboundChar/outboundChar as "the service is still registered
            // with the peripheral manager, just (re)start advertising" --
            // true after a restore, but NOT true here, since
            // `removeAllServices()` just unregistered it. Clear both so the
            // next `start()` rebuilds the service instead of advertising
            // with nothing behind it.
            self.inboundChar = nil
            self.outboundChar = nil
            self.peripheralsById.removeAll()
            self.writeChars.removeAll()
            self.notifyChars.removeAll()
            self.reassemblers.removeAll()
            self.centralMtuPayload.removeAll()
            self.peripheralMtuPayload.removeAll()
            self.subscribedCentrals.removeAll()
            self.pendingCentralWrites.removeAll()
            self.pendingPeripheralUpdates.removeAll()
            self.readyCentralAddresses.removeAll()
            for workItem in self.reconnectWorkItems.values {
                workItem.cancel()
            }
            self.reconnectWorkItems.removeAll()
            self.backoff.clear()
        }
    }

    func sendAsCentral(address: String, frame: Data) {
        queue.async { [weak self] in
            guard let self,
                  let peripheral = self.peripheralsById[address],
                  self.writeChars[address] != nil else { return }
            let payloadSize = self.centralMtuPayload[address]
                ?? peripheral.maximumWriteValueLength(for: .withoutResponse)
            let fragments = FrameFraming.fragment(frame: frame, mtuPayloadSize: payloadSize)
            guard !fragments.isEmpty else {
                self.log.error("Frame too large for BLE fragmentation to \(address, privacy: .public)")
                return
            }
            self.pendingCentralWrites[address, default: []].append(contentsOf: fragments)
            self.flushCentralWrites(address: address)
        }
    }

    func sendAsPeripheral(address: String, frame: Data) {
        queue.async { [weak self] in
            guard let self, self.subscribedCentrals[address] != nil, self.outboundChar != nil else { return }
            let payloadSize = self.peripheralMtuPayload[address]
                ?? (FrameFraming.defaultAttMtu - FrameFraming.attHeaderOverhead)
            let fragments = FrameFraming.fragment(frame: frame, mtuPayloadSize: payloadSize)
            guard !fragments.isEmpty else {
                self.log.error("Frame too large for BLE fragmentation to \(address, privacy: .public)")
                return
            }
            self.pendingPeripheralUpdates[address, default: []].append(contentsOf: fragments)
            self.flushPeripheralUpdates(address: address)
        }
    }

    private func flushCentralWrites(address: String) {
        guard let peripheral = peripheralsById[address],
              let characteristic = writeChars[address] else {
            pendingCentralWrites.removeValue(forKey: address)
            return
        }
        while peripheral.canSendWriteWithoutResponse,
              var pending = pendingCentralWrites[address],
              !pending.isEmpty {
            let fragment = pending.removeFirst()
            pendingCentralWrites[address] = pending.isEmpty ? nil : pending
            peripheral.writeValue(fragment, for: characteristic, type: .withoutResponse)
        }
    }

    private func flushPeripheralUpdates(address: String) {
        guard let central = subscribedCentrals[address],
              let characteristic = outboundChar else {
            pendingPeripheralUpdates.removeValue(forKey: address)
            return
        }
        while var pending = pendingPeripheralUpdates[address], !pending.isEmpty {
            let fragment = pending[0]
            guard peripheralManager.updateValue(
                fragment,
                for: characteristic,
                onSubscribedCentrals: [central]
            ) else { return }
            pending.removeFirst()
            pendingPeripheralUpdates[address] = pending.isEmpty ? nil : pending
        }
    }

    private func startScanIfReady() {
        guard running, central.state == .poweredOn else { return }
        central.scanForPeripherals(
            withServices: [MeshConstants.serviceUUID],
            options: [CBCentralManagerScanOptionAllowDuplicatesKey: false]
        )
        log.info("Central scanning for CruiseMesh service")
    }

    private func startAdvertisingIfReady() {
        guard running, peripheralManager.state == .poweredOn else { return }
        // FI3: if `peripheralManager(_:willRestoreState:)` already re-adopted
        // the mesh service's characteristics (both set below), the service
        // is still registered with the peripheral manager from before the
        // relaunch -- removing and re-adding it here would needlessly drop
        // the `subscribedCentrals` state that was just restored onto
        // `outboundChar`. Only build + register a fresh service when we
        // don't already have one.
        if inboundChar == nil || outboundChar == nil {
            let inbound = CBMutableCharacteristic(
                type: MeshConstants.inboundCharacteristicUUID,
                properties: [.write, .writeWithoutResponse],
                value: nil,
                permissions: [.writeable]
            )
            let outbound = CBMutableCharacteristic(
                type: MeshConstants.outboundCharacteristicUUID,
                properties: [.notify, .read],
                value: nil,
                permissions: [.readable]
            )
            inboundChar = inbound
            outboundChar = outbound
            let service = CBMutableService(type: MeshConstants.serviceUUID, primary: true)
            service.characteristics = [inbound, outbound]
            peripheralManager.removeAllServices()
            peripheralManager.add(service)
        }
        peripheralManager.startAdvertising([
            CBAdvertisementDataServiceUUIDsKey: [MeshConstants.serviceUUID],
            CBAdvertisementDataLocalNameKey: "CruiseMesh",
        ])
        log.info("Peripheral advertising CruiseMesh service")
    }

    /// Key for a link another phone opened to this one.
    ///
    /// CoreBluetooth can give one phone the same identifier as a peripheral
    /// and as a central, and two iPhones normally connect in both directions.
    /// Sharing a key would let the two links overwrite each other's route,
    /// drop both when either ends, and mix their fragments in one reassembler.
    private static func incomingAddress(_ central: CBCentral) -> String {
        "in:" + central.identifier.uuidString
    }

    private func handleFragment(address: String, fragment: Data) {
        let reassembler = reassemblers[address] ?? FrameReassembler()
        reassemblers[address] = reassembler
        if let frame = reassembler.accept(fragment) {
            events.emit(.frame(address: address, frame: frame))
        }
    }

    private func markCentralReadyIfPossible(peripheral: CBPeripheral) {
        let address = peripheral.identifier.uuidString
        guard writeChars[address] != nil,
              notifyChars[address]?.isNotifying == true,
              readyCentralAddresses.insert(address).inserted else { return }
        centralMtuPayload[address] = peripheral.maximumWriteValueLength(for: .withoutResponse)
        events.emit(.centralConnected(address: address))
    }

    private func scheduleReconnect(peripheral: CBPeripheral, address: String, nowMs: Int64) {
        reconnectWorkItems[address]?.cancel()
        guard running, let delayMs = backoff.retryDelayMs(address: address, nowMs: nowMs) else { return }
        let workItem = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.reconnectWorkItems.removeValue(forKey: address)
            guard self.running,
                  self.central.state == .poweredOn,
                  self.peripheralsById[address] == nil,
                  peripheral.state == .disconnected else { return }
            self.peripheralsById[address] = peripheral
            peripheral.delegate = self
            self.central.connect(peripheral, options: nil)
        }
        reconnectWorkItems[address] = workItem
        queue.asyncAfter(deadline: .now() + .milliseconds(Int(delayMs)), execute: workItem)
    }

    /// Bluetooth went away under this phone's outgoing links: airplane mode,
    /// Control Center, a radio reset. Without this the old entries stay in
    /// `peripheralsById`, where `didDiscover` reads them as "already
    /// connected" and never reconnects, and the router keeps sending into
    /// links that no longer exist.
    private func dropCentralLinks() {
        let lost = readyCentralAddresses
        peripheralsById.removeAll()
        writeChars.removeAll()
        notifyChars.removeAll()
        centralMtuPayload.removeAll()
        pendingCentralWrites.removeAll()
        readyCentralAddresses.removeAll()
        reconnectWorkItems.values.forEach { $0.cancel() }
        reconnectWorkItems.removeAll()
        // Losing the radio says nothing about the peers, so nobody starts the
        // next search serving a backoff for it.
        backoff.clear()
        for address in lost {
            reassemblers.removeValue(forKey: address)
            events.emit(.centralDisconnected(address: address))
        }
    }

    /// The same for links other phones opened to this one.
    private func dropPeripheralLinks() {
        let lost = Array(subscribedCentrals.keys)
        subscribedCentrals.removeAll()
        peripheralMtuPayload.removeAll()
        pendingPeripheralUpdates.removeAll()
        for address in lost {
            reassemblers.removeValue(forKey: address)
            events.emit(.peripheralUnsubscribed(address: address))
        }
    }
}

extension BleTransport: CBCentralManagerDelegate {
    func centralManagerDidUpdateState(_ central: CBCentralManager) {
        switch BleRadioChange(central.state) {
        case .undecided: break
        case .ready: startScanIfReady()
        case .linksLost: dropCentralLinks()
        }
    }

    /// FI3: delivered on a background relaunch after jetsam/termination, for
    /// a `CBCentralManager` created (in `init`) with a restore identifier
    /// that matches a prior session's. `running` starts `false` on a fresh
    /// process, so without this, `startScanIfReady`'s `guard running` would
    /// silently no-op forever until something else calls `start()` -- there
    /// is no guarantee any UI ever appears to do that on a background-only
    /// relaunch. Restoration firing at all is itself proof the mesh was
    /// active when the process died, so it's safe to resume unconditionally
    /// here.
    ///
    /// Every other piece of connection state this transport tracks
    /// (`writeChars`, `notifyChars`, `readyCentralAddresses`,
    /// `centralMtuPayload`, ...) is in-memory only and does not survive the
    /// relaunch, so it is deliberately NOT assumed valid for the restored
    /// peripherals here -- rediscovering services on each one drives the
    /// exact same `didDiscoverServices` -> `didDiscoverCharacteristicsFor`
    /// -> `markCentralReadyIfPossible` chain a fresh connection would, which
    /// re-populates all of it and fires `onCentralConnected` normally.
    func centralManager(_ central: CBCentralManager, willRestoreState dict: [String: Any]) {
        running = true
        let peripherals = dict[CBCentralManagerRestoredStatePeripheralsKey] as? [CBPeripheral] ?? []
        log.info("Central manager restoring state: \(peripherals.count) peripheral(s)")
        for peripheral in peripherals {
            let address = peripheral.identifier.uuidString
            switch peripheral.state {
            case .connected:
                peripheral.delegate = self
                peripheralsById[address] = peripheral
                reassemblers[address] = FrameReassembler()
                peripheral.discoverServices([MeshConstants.serviceUUID])
            case .connecting:
                // A pending connect the system carried across the relaunch.
                // CoreBluetooth connects never time out, so it is still live:
                // keep the object (and ourselves as its delegate) so
                // `didConnect` picks it up exactly like a fresh connect.
                peripheral.delegate = self
                peripheralsById[address] = peripheral
            default:
                // `.disconnected`/`.disconnecting`: nothing will ever call
                // back for it. Tracking it in `peripheralsById` would make
                // `didDiscover` treat the address as already handled and
                // never reconnect, so leave it untracked and let the scan
                // restarted below rediscover and connect it normally.
                continue
            }
        }
        // Central.state may still be `.unknown` at this point (Apple
        // delivers `willRestoreState` before the first
        // `centralManagerDidUpdateState`) -- harmless either way, since
        // `startScanIfReady` re-checks `.poweredOn` itself and
        // `centralManagerDidUpdateState` will call it again once state
        // actually changes.
        startScanIfReady()
    }

    func centralManager(
        _ central: CBCentralManager,
        didDiscover peripheral: CBPeripheral,
        advertisementData: [String: Any],
        rssi RSSI: NSNumber
    ) {
        let address = peripheral.identifier.uuidString
        // Self-connection guard: skip our own instance token if present in manufacturer/service data.
        if let serviceData = advertisementData[CBAdvertisementDataServiceDataKey] as? [CBUUID: Data],
           let token = serviceData[MeshConstants.serviceUUID],
           token == MeshConstants.localInstanceId {
            return
        }
        let now = Int64(Date().timeIntervalSince1970 * 1000)
        guard backoff.canAttempt(address: address, nowMs: now) else { return }
        if peripheralsById[address] != nil { return }
        reconnectWorkItems.removeValue(forKey: address)?.cancel()
        peripheralsById[address] = peripheral
        peripheral.delegate = self
        central.connect(peripheral, options: nil)
    }

    func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
        let address = peripheral.identifier.uuidString
        reconnectWorkItems.removeValue(forKey: address)?.cancel()
        backoff.recordSuccess(address: address)
        reassemblers[address] = FrameReassembler()
        peripheral.discoverServices([MeshConstants.serviceUUID])
    }

    func centralManager(_ central: CBCentralManager, didFailToConnect peripheral: CBPeripheral, error: Error?) {
        let address = peripheral.identifier.uuidString
        let now = Int64(Date().timeIntervalSince1970 * 1000)
        peripheralsById.removeValue(forKey: address)
        guard running, central.state == .poweredOn else { return }
        backoff.recordFailure(address: address, nowMs: now)
        scheduleReconnect(peripheral: peripheral, address: address, nowMs: now)
    }

    func centralManager(_ central: CBCentralManager, didDisconnectPeripheral peripheral: CBPeripheral, error: Error?) {
        let address = peripheral.identifier.uuidString
        let now = Int64(Date().timeIntervalSince1970 * 1000)
        peripheralsById.removeValue(forKey: address)
        writeChars.removeValue(forKey: address)
        notifyChars.removeValue(forKey: address)
        reassemblers.removeValue(forKey: address)
        centralMtuPayload.removeValue(forKey: address)
        pendingCentralWrites.removeValue(forKey: address)
        readyCentralAddresses.remove(address)
        guard running else { return }
        events.emit(.centralDisconnected(address: address))
        guard central.state == .poweredOn else { return }
        backoff.recordFailure(address: address, nowMs: now)
        scheduleReconnect(peripheral: peripheral, address: address, nowMs: now)
    }
}

extension BleTransport: CBPeripheralDelegate {
    func peripheral(_ peripheral: CBPeripheral, didDiscoverServices error: Error?) {
        guard error == nil, let services = peripheral.services else {
            central.cancelPeripheralConnection(peripheral)
            return
        }
        var foundMeshService = false
        for service in services where service.uuid == MeshConstants.serviceUUID {
            foundMeshService = true
            peripheral.discoverCharacteristics(
                [MeshConstants.inboundCharacteristicUUID, MeshConstants.outboundCharacteristicUUID],
                for: service
            )
        }
        if !foundMeshService {
            central.cancelPeripheralConnection(peripheral)
        }
    }

    func peripheral(_ peripheral: CBPeripheral, didDiscoverCharacteristicsFor service: CBService, error: Error?) {
        let address = peripheral.identifier.uuidString
        guard error == nil, let characteristics = service.characteristics else {
            central.cancelPeripheralConnection(peripheral)
            return
        }
        for c in characteristics {
            if c.uuid == MeshConstants.inboundCharacteristicUUID {
                writeChars[address] = c
            } else if c.uuid == MeshConstants.outboundCharacteristicUUID {
                notifyChars[address] = c
                peripheral.setNotifyValue(true, for: c)
            }
        }
        guard writeChars[address] != nil, notifyChars[address] != nil else {
            central.cancelPeripheralConnection(peripheral)
            return
        }
        markCentralReadyIfPossible(peripheral: peripheral)
    }

    func peripheral(_ peripheral: CBPeripheral, didUpdateValueFor characteristic: CBCharacteristic, error: Error?) {
        guard let value = characteristic.value else { return }
        handleFragment(address: peripheral.identifier.uuidString, fragment: value)
    }

    func peripheralIsReady(toSendWriteWithoutResponse peripheral: CBPeripheral) {
        flushCentralWrites(address: peripheral.identifier.uuidString)
    }

    func peripheral(
        _ peripheral: CBPeripheral,
        didUpdateNotificationStateFor characteristic: CBCharacteristic,
        error: Error?
    ) {
        guard characteristic.uuid == MeshConstants.outboundCharacteristicUUID,
              error == nil,
              characteristic.isNotifying else {
            central.cancelPeripheralConnection(peripheral)
            return
        }
        markCentralReadyIfPossible(peripheral: peripheral)
    }
}

extension BleTransport: CBPeripheralManagerDelegate {
    func peripheralManagerDidUpdateState(_ peripheral: CBPeripheralManager) {
        switch BleRadioChange(peripheral.state) {
        case .undecided:
            break
        case .ready:
            startAdvertisingIfReady()
        case let .linksLost(serviceLost):
            dropPeripheralLinks()
            if serviceLost {
                // `startAdvertisingIfReady` reads these as "the service is
                // still registered", which is no longer true.
                inboundChar = nil
                outboundChar = nil
            }
        }
    }

    /// FI3: twin of `centralManager(_:willRestoreState:)` for the peripheral
    /// (advertiser) role. Re-adopts the mesh service's characteristics if
    /// the system handed them back so `startAdvertisingIfReady` below can
    /// skip rebuilding the service (see its doc), and re-seeds
    /// `subscribedCentrals`/`peripheralMtuPayload` from
    /// `CBMutableCharacteristic.subscribedCentrals` -- which the system DOES
    /// restore onto the returned characteristic objects, unlike this
    /// transport's own dictionaries -- so `sendAsPeripheral` can resume
    /// writing to already-subscribed centrals without waiting for them to
    /// resubscribe on their own. Reports each one as subscribed, same as a
    /// live `didSubscribeTo` -- `MeshController` needs that to re-register
    /// the route with `MeshRouter` and re-send `Hello`. This runs before
    /// `MeshController` has started, so `events` holds those reports until
    /// `start(handlers:)` replays them.
    func peripheralManager(_ peripheral: CBPeripheralManager, willRestoreState dict: [String: Any]) {
        running = true
        let services = dict[CBPeripheralManagerRestoredStateServicesKey] as? [CBMutableService] ?? []
        log.info("Peripheral manager restoring state: \(services.count) service(s)")
        for service in services where service.uuid == MeshConstants.serviceUUID {
            for characteristic in service.characteristics ?? [] {
                guard let mutable = characteristic as? CBMutableCharacteristic else { continue }
                if mutable.uuid == MeshConstants.inboundCharacteristicUUID {
                    inboundChar = mutable
                } else if mutable.uuid == MeshConstants.outboundCharacteristicUUID {
                    outboundChar = mutable
                    for central in mutable.subscribedCentrals ?? [] {
                        let address = Self.incomingAddress(central)
                        subscribedCentrals[address] = central
                        reassemblers[address] = FrameReassembler()
                        peripheralMtuPayload[address] = max(20, central.maximumUpdateValueLength)
                        events.emit(.peripheralSubscribed(address: address))
                    }
                }
            }
        }
        // Peripheral.state may still be `.unknown` here for the same reason
        // noted in the central twin -- `startAdvertisingIfReady` re-checks
        // `.poweredOn` itself and `peripheralManagerDidUpdateState` will
        // call it again once state actually changes.
        startAdvertisingIfReady()
    }

    func peripheralManager(
        _ peripheral: CBPeripheralManager,
        central: CBCentral,
        didSubscribeTo characteristic: CBCharacteristic
    ) {
        let address = Self.incomingAddress(central)
        subscribedCentrals[address] = central
        reassemblers[address] = FrameReassembler()
        peripheralMtuPayload[address] = max(20, central.maximumUpdateValueLength)
        events.emit(.peripheralSubscribed(address: address))
    }

    func peripheralManager(
        _ peripheral: CBPeripheralManager,
        central: CBCentral,
        didUnsubscribeFrom characteristic: CBCharacteristic
    ) {
        let address = Self.incomingAddress(central)
        subscribedCentrals.removeValue(forKey: address)
        reassemblers.removeValue(forKey: address)
        peripheralMtuPayload.removeValue(forKey: address)
        pendingPeripheralUpdates.removeValue(forKey: address)
        events.emit(.peripheralUnsubscribed(address: address))
    }

    func peripheralManager(
        _ peripheral: CBPeripheralManager,
        didReceiveWrite requests: [CBATTRequest]
    ) {
        // CoreBluetooth requires exactly one respond(to:) per didReceiveWrite
        // batch, made to the first request (FI10) — process every value,
        // then send the single response for the whole batch.
        guard let first = requests.first else { return }
        var allValid = true
        for request in requests {
            let address = Self.incomingAddress(request.central)
            if let value = request.value {
                handleFragment(address: address, fragment: value)
            } else {
                allValid = false
            }
        }
        peripheral.respond(to: first, withResult: allValid ? .success : .invalidAttributeValueLength)
    }

    /// Android reports every advertising start through a per-start callback;
    /// CoreBluetooth's equivalent is this one optional delegate method, which
    /// this transport did not implement — so an advertising start that failed
    /// left the phone undiscoverable with nothing in the log at all.
    ///
    /// Observability only. CoreBluetooth hands out no per-start handle to
    /// retire (`stopAdvertising()` takes no argument and there is exactly one
    /// advertisement per manager), it does not stop advertising when a central
    /// connects, and it exposes no advertising duty-mode knob — so none of the
    /// three restart hazards Android's `BleAdvertiserStateMachine` exists for
    /// can arise here, and there is no state to fix up in this callback.
    /// `startAdvertisingIfReady` is already re-run on every state change and
    /// on state restoration.
    func peripheralManagerDidStartAdvertising(_ peripheral: CBPeripheralManager, error: Error?) {
        if let error {
            log.error("Peripheral advertising failed to start: \(error.localizedDescription, privacy: .public)")
        } else {
            log.info("Peripheral advertising started")
        }
    }

    func peripheralManagerIsReady(toUpdateSubscribers peripheral: CBPeripheralManager) {
        for address in Array(pendingPeripheralUpdates.keys) {
            flushPeripheralUpdates(address: address)
        }
    }
}
