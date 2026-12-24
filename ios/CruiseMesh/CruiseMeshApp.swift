import Combine
import SwiftUI
import UIKit
import UserNotifications
import os.log

@main
struct CruiseMeshApp: App {
    // FI3: registers `AppDelegate` below so its
    // `application(_:didFinishLaunchingWithOptions:)` runs before SwiftUI
    // builds this struct's own view/state graph -- see that method's doc for
    // why a background BLE relaunch needs `MeshController` touched that
    // early.
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @StateObject private var account = AccountGate()

    var body: some Scene {
        WindowGroup {
            // Nothing below this line may run without the account, including
            // reading preferences: before the first unlock after a restart
            // those come back empty rather than failing, which would show the
            // terms and setup screens to somebody who finished them long ago.
            if let identity = account.identity {
                CruiseMeshRootView(identity: identity)
            } else {
                AccountUnavailableView(reason: account.unavailable) { account.refresh() }
            }
        }
    }
}

/// Opens the account when it can be opened, and keeps trying at the moments
/// the answer can change.
@MainActor
final class AccountGate: ObservableObject {
    @Published private(set) var identity: Identity?
    @Published private(set) var unavailable: AccountAccess.Unavailable?
    private var observers: [AnyCancellable] = []

    init() {
        refresh()
        for name in [
            UIApplication.protectedDataDidBecomeAvailableNotification,
            UIApplication.didBecomeActiveNotification,
        ] {
            NotificationCenter.default.publisher(for: name)
                .receive(on: DispatchQueue.main)
                .sink { [weak self] _ in MainActor.assumeIsolated { self?.refresh() } }
                .store(in: &observers)
        }
    }

    func refresh() {
        guard identity == nil else { return }
        switch AccountAccess.open() {
        case let .success(opened):
            unavailable = nil
            identity = opened
        case let .failure(reason):
            unavailable = reason
        }
    }
}

struct AccountUnavailableView: View {
    let reason: AccountAccess.Unavailable?
    let onRetry: () -> Void

    var body: some View {
        VStack(spacing: 16) {
            Image(systemName: reason == .locked ? "lock.fill" : "exclamationmark.triangle.fill")
                .font(.system(size: 44))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            message
                .multilineTextAlignment(.center)
            Button("Try again", action: onRetry)
                .buttonStyle(.borderedProminent)
        }
        .padding(32)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var message: Text {
        switch reason {
        case .locked, .none:
            return Text("Unlock this phone to open your messages.")
        case .identityUnreadable:
            return Text("CruiseMesh can't read your account right now. Nothing has been deleted. Restart this phone, then open CruiseMesh again.")
        case .messagesUnreadable:
            return Text("CruiseMesh can't open your messages right now. Nothing has been deleted. If this phone is low on storage, free up some space, then try again.")
        }
    }
}

struct CruiseMeshRootView: View {
    @Environment(\.scenePhase) private var scenePhase
    @StateObject private var appModel: AppModel
    /// `specs/multi-device-v1.md` §10 step 5. Watched from the root because the
    /// notice can land while somebody is looking at their chats, and read once at
    /// launch (see the `task` below) because a device ejected in a previous run
    /// must still know.
    @StateObject private var deviceRemoval = DeviceRemovalStatus.shared
    @State private var termsAccepted: Bool
    /// Which first-run screen this launch owes, decided from the store rather
    /// than from whichever door was tapped. "This is another of my devices" and
    /// a backup restore both mark setup complete without ever showing the
    /// permissions step, and a phone closed between the ceremony and the next
    /// launch still owes it. See `FirstRunRouter`.
    @State private var firstRun: FirstRunDestination
    @AppStorage(AppearancePreference.storageKey, store: AppDefaults.current)
    private var appearanceRawValue = AppearancePreference.system.rawValue

    private var appearance: AppearancePreference {
        AppearancePreference(storedValue: appearanceRawValue)
    }

    private var appearanceBinding: Binding<AppearancePreference> {
        Binding(
            get: { appearance },
            set: { appearanceRawValue = $0.rawValue }
        )
    }

    init(identity: Identity) {
        _appModel = StateObject(wrappedValue: AppModel(identity: identity))
        if let scenario = UITestConfiguration.scenario {
            _termsAccepted = State(initialValue: scenario.termsAccepted)
            // No UI-test scenario stands on the permissions step: every one of
            // them is either before setup or past it.
            _firstRun = State(initialValue: scenario.onboardingCompleted ? .home : .wizard)
        } else {
            _termsAccepted = State(initialValue: TermsAcceptanceStore.isCurrentVersionAccepted())
            _firstRun = State(initialValue: FirstRunRouter.destination(
                setupComplete: OnboardingStore.isCompleted(),
                permissionsStepDone: OnboardingStore.permissionsStepDone(),
                meshPermissionsGranted: OnboardingPermissions.meshPermissionGranted()
            ))
        }
    }

    var body: some View {
        SwiftUI.Group {
            if !termsAccepted {
                TermsAcceptanceView {
                    TermsAcceptanceStore.acceptCurrentVersion()
                    termsAccepted = true
                }
            } else if deviceRemoval.removed {
                // The core stage is the fact; this is the only screen that
                // may be drawn on top of it, for the reason
                // `DeviceRemovedView` states. Core already refuses to
                // advertise, author or ack from that stage and
                // `MeshController` stops itself when the notice lands -- but
                // a mesh started before that, or restarted since by a
                // background relaunch, has to be told to stay down rather
                // than left running behind a screen that says the opposite.
                DeviceRemovedView()
                    .onAppear { appModel.stopMesh() }
            } else {
                switch firstRun {
                case .home:
                    ChatListView(
                        identity: appModel.identity,
                        appModel: appModel,
                        appearance: appearanceBinding
                    )
                case .permissions:
                    // The step a door past the wizard skipped. Its own
                    // screen rather than a sheet over the chat list: the
                    // mesh is off until it is answered, so there is nothing
                    // behind it worth looking at yet.
                    PermissionsSetupView(appModel: appModel) { firstRun = .home }
                case .wizard:
                    OnboardingView(identity: appModel.identity, appModel: appModel) { next in
                        firstRun = next
                    }
                }
            }
        }
        .environmentObject(appModel)
        .defaultAppStorage(AppDefaults.current)
        .preferredColorScheme(appearance.colorScheme)
        .onAppear {
            guard !UITestConfiguration.isEnabled else { return }
            UNUserNotificationCenter.current().delegate = NotificationDelegate.shared
            MessageNotifier.configureCategories()
        }
        .task {
            // §10 step 5, at launch: a device its person ejected in an
            // earlier run holds the terminal stage in its store and must
            // find out again before it draws anything else. Off the main
            // thread for the same reason every other store read is, even
            // though this one is a single select against a one-row table.
            guard !UITestConfiguration.isEnabled else { return }
            await Task.detached(priority: .utility) {
                DeviceRemovalStatus.shared.refresh(store: AppStore.get())
            }.value
        }
        .onOpenURL { url in
            // T20: the core owns the routing table so both shells agree,
            // and so the https link and the cruisemesh:// scheme resolve
            // identically. The scheme exists because iOS does not fire a
            // Universal Link for a same-domain navigation, which leaves
            // the website's "Open in CruiseMesh" button inert in Safari.
            guard
                let route = deepLinkRoute(
                    scheme: url.scheme ?? "",
                    host: url.host ?? "",
                    path: url.path
                ),
                let fragment = url.fragment
            else { return }
            switch route {
            case .friend:
                // Always hand the fragment to the friends screen. A future
                // CMFRIEND4+/CMLINK scheme must fail soft there with
                // "update the app", not vanish.
                appModel.pendingFriendToken = fragment
            case .relaySetup:
                guard (try? parseRelaySetupText(text: fragment)) != nil else { return }
                appModel.pendingRelayCard = fragment
            case .lan:
                // Never dial or start the mesh from a link: show the
                // address and let the person decide (or say why not).
                guard let endpoint = parseLanEndpointLink(fragment) else { return }
                appModel.handleLanEndpointLink(endpoint)
            case .deviceLink:
                // A device-link offer is scanned inside the linking
                // ceremony, by the device that is already part of this
                // person. There is no screen to open cold yet, and opening
                // the wrong one would drop someone into a flow that cannot
                // finish what the link starts.
                return
            }
        }
        // Two alerts, not one alert whose content changes: a Connect
        // tap that finds the answer has changed must not have the
        // confirm alert's own dismissal wipe the refusal that replaces it.
        .alert(
            Text("Connect to this address?"),
            isPresented: lanLinkAlertBinding(confirm: true),
            presenting: appModel.lanLinkDecision
        ) { _ in
            Button("Connect") { appModel.confirmLanEndpointLink() }
            Button("Cancel", role: .cancel) {}
        } message: { decision in
            lanLinkMessage(decision)
        }
        .alert(
            lanLinkTitle(appModel.lanLinkDecision),
            isPresented: lanLinkAlertBinding(confirm: false),
            presenting: appModel.lanLinkDecision
        ) { _ in
            Button("Close", role: .cancel) {}
        } message: { decision in
            lanLinkMessage(decision)
        }
        .onChange(of: scenePhase) { phase in
            appModel.setAppForeground(phase == .active)
            if phase == .background { appModel.appEnteredBackground() }
            guard !UITestConfiguration.isEnabled else { return }
            // Flush both when leaving and when returning: mesh work can
            // continue while backgrounded, and those entries should reach
            // the persistent tester archive before a later termination.
            DiagnosticLogExport.archiveCurrentSession()
        }
    }
}

extension CruiseMeshRootView {
    /// Presents the confirm alert (`confirm: true`) or the refusal alert for
    /// the pending LAN link. A link waits, like Android's, until setup is
    /// done: no alert over the terms, permissions or onboarding screens.
    fileprivate func lanLinkAlertBinding(confirm: Bool) -> Binding<Bool> {
        Binding(
            get: {
                guard termsAccepted, !deviceRemoval.removed, firstRun == .home,
                      let decision = appModel.lanLinkDecision else { return false }
                return decision.isConfirm == confirm
            },
            set: { presented in
                guard !presented else { return }
                appModel.dismissLanEndpointLink(fromConfirmAlert: confirm)
            }
        )
    }
}

private func lanLinkTitle(_ decision: LanEndpointLinkDecision?) -> Text {
    switch decision {
    case .some(.confirm), .none:
        return Text("Connect to this address?")
    case .some(.meshOff):
        return Text("Mesh is off")
    case .some(.noWifi), .some(.otherNetwork):
        return Text("Can't connect to this address")
    }
}

private func lanLinkMessage(_ decision: LanEndpointLinkDecision) -> Text {
    let address = decision.endpoint.display
    switch decision {
    case .confirm:
        return Text("This link asks CruiseMesh to connect to \(address) on your Wi-Fi. Only connect if someone you trust shared it with you.")
    case .meshOff:
        return Text("This link points to \(address). Turn the mesh on, then open the link again.")
    case .noWifi:
        return Text("This link points to \(address), but this phone isn't on Wi-Fi. Join the same Wi-Fi network, then open the link again.")
    case .otherNetwork:
        return Text("\(address) isn't on the Wi-Fi network this phone is using. Join the same Wi-Fi network, then open the link again.")
    }
}

/// FI3: bridges `UIApplicationDelegate`'s launch-options callback into the
/// SwiftUI app lifecycle purely to catch a background BLE-triggered relaunch
/// as early as possible.
///
/// On an ordinary user-initiated launch (tapping the app icon, or a system
/// launch for any other reason) `launchOptions` never carries the Bluetooth
/// keys checked below, so this does nothing and `AppModel`'s own
/// onboarding-gated startup (`ChatListView`'s `onAppear` ->
/// `appModel.startMeshIfEnabled()`) is unaffected -- this is not a
/// replacement for that path, only a fast-path for the one scenario it
/// can't cover.
///
/// A BLE-triggered relaunch, though, may never show any UI at all (the
/// process can be woken, do its background work, and get suspended again
/// without `ChatListView` ever appearing), so waiting for that path is not
/// safe. `BleTransport`'s `CBCentralManager`/`CBPeripheralManager` were
/// created with restoration identifiers (FI3) specifically so the system
/// can redeliver `willRestoreState` to them -- but that only helps once
/// `MeshController.shared` (and therefore `BleTransport`) actually exists,
/// and the restored links only reach the mesh once `MeshController.start()`
/// hands `BleTransport` its handlers (`BleTransport.start(handlers:)`);
/// until then `BleEventGate` holds what the restore reported. Both only
/// happen when something calls into `MeshController`, which this provides
/// for the background-relaunch case specifically.
final class AppDelegate: NSObject, UIApplicationDelegate {
    private static let log = Logger(subsystem: "com.cruisemesh", category: "AppDelegate")

    func applicationWillTerminate(_ application: UIApplication) {
        guard !UITestConfiguration.isEnabled else { return }
        DiagnosticLogExport.archiveCurrentSession()
    }

    @MainActor
    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        if UITestConfiguration.isEnabled {
            UIView.setAnimationsEnabled(false)
            return true
        }
        // Battery audit, 2026-07-21: registered unconditionally, here rather
        // than in the SwiftUI `onAppear` below, for the same reason this
        // method exists at all -- a background BLE relaunch may never show
        // any UI, so MetricKit's "call this as early as possible in every
        // launch" guidance needs a hook that always runs. See
        // MetricKitCollector's doc.
        MetricKitCollector.shared.start()
        UNUserNotificationCenter.current().delegate = NotificationDelegate.shared
        MessageNotifier.configureCategories()
        MessageNotifier.registerForRemoteNotificationsIfAuthorized()
        // Same reasoning: Background App Refresh has to be sampled on the main
        // actor, and a headless relaunch is exactly the case where knowing it
        // is denied matters most.
        EnvironmentSnapshot.start()
        // Which Shore Pass this device is on, before anything tries to use it.
        RelayConfigStore.logSummary()
        let isBluetoothRelaunch = launchOptions?[.bluetoothCentrals] != nil
            || launchOptions?[.bluetoothPeripherals] != nil
        // Onboarding gates mesh startup deliberately (permissions are
        // requested as part of that flow, not before it) -- a fresh install
        // can never be a Bluetooth relaunch anyway (nothing was ever
        // scanning/advertising/connected to restore), but guard explicitly
        // rather than relying on that.
        guard isBluetoothRelaunch else { return true }
        if case .failure = AccountAccess.open() {
            // Woken before anybody has unlocked the phone since it restarted.
            // Preferences are unreadable too, so the checks below wait as well.
            unlockObserver = NotificationCenter.default.addObserver(
                forName: UIApplication.protectedDataDidBecomeAvailableNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                guard Self.startMeshInBackground() else { return }
                self?.unlockObserver.map(NotificationCenter.default.removeObserver)
                self?.unlockObserver = nil
            }
            return true
        }
        Self.startMeshInBackground()
        return true
    }

    private var unlockObserver: NSObjectProtocol?

    /// Starts the mesh with no screen showing, if the person finished setup
    /// and left it on. Returns false while the account cannot be opened.
    @discardableResult
    static func startMeshInBackground() -> Bool {
        guard case let .success(identity) = AccountAccess.open() else { return false }
        guard TermsAcceptanceStore.isCurrentVersionAccepted(),
              OnboardingStore.isCompleted(),
              AppDefaults.current.object(forKey: AppModel.meshEnabledKey) == nil
              || AppDefaults.current.bool(forKey: AppModel.meshEnabledKey)
        else { return true }
        MeshController.shared.configure(identity: identity)
        AppBadge.start(ownUserId: identity.userId)
        MeshController.shared.start()
        return true
    }

    func application(
        _ application: UIApplication,
        didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data
    ) {
        guard !UITestConfiguration.isEnabled else { return }
        RemoteNotificationTokenStore.save(deviceToken)
        RemotePushRegistrationClient.syncCurrentIfPossible()
    }

    func application(
        _ application: UIApplication,
        didFailToRegisterForRemoteNotificationsWithError error: Error
    ) {
        guard !UITestConfiguration.isEnabled else { return }
        Self.log.warning("APNs registration failed: \(error.localizedDescription, privacy: .public)")
    }

    func application(
        _ application: UIApplication,
        didReceiveRemoteNotification userInfo: [AnyHashable: Any],
        fetchCompletionHandler completionHandler: @escaping (UIBackgroundFetchResult) -> Void
    ) {
        guard userInfo["cruisemesh_relay_wake"] as? Bool == true,
              TermsAcceptanceStore.isCurrentVersionAccepted(),
              OnboardingStore.isCompleted(),
              RelayConfigStore.load() != nil
        else {
            completionHandler(.noData)
            return
        }
        let meshEnabled = AppDefaults.current.object(forKey: AppModel.meshEnabledKey) == nil
            || AppDefaults.current.bool(forKey: AppModel.meshEnabledKey)
        guard meshEnabled, case let .success(identity) = AccountAccess.open() else {
            completionHandler(.noData)
            return
        }
        MeshController.shared.configure(identity: identity)
        MeshController.shared.start()
        MeshController.shared.handleRemoteRelayWake { completed in
            completionHandler(completed ? .newData : .failed)
        }
    }
}

final class NotificationDelegate: NSObject, UNUserNotificationCenterDelegate {
    static let shared = NotificationDelegate()

    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([.banner, .sound])
    }

    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        defer { completionHandler() }
        guard TermsAcceptanceStore.isCurrentVersionAccepted() else { return }
        let info = response.notification.request.content.userInfo
        guard let hex = info[MessageNotifier.chatUserIdKey] as? String,
              let chatId = try? UserIdHex.decode(hex),
              case let .success(identity) = AccountAccess.open() else { return }
        defer { MessageNotifier.clearChatNotifications(chatId: chatId) }
        let isGroup = info[MessageNotifier.chatIsGroupKey] as? Bool ?? false
        let store = AppStore.get()

        if response.actionIdentifier == MessageNotifier.replyActionId,
           let textResponse = response as? UNTextInputNotificationResponse {
            let text = textResponse.userText.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else { return }
            // A reply from the lock screen may be the only reason this process
            // is awake, so bring the mesh up and stay long enough to use it.
            let stayAwake = {
                MainActor.assumeIsolated {
                    AppDelegate.startMeshInBackground()
                    MeshBackgroundTime.hold()
                }
            }
            if Thread.isMainThread { stayAwake() } else { DispatchQueue.main.sync(execute: stayAwake) }
            let result: SendResult
            if isGroup, let group = try? store.getGroup(groupId: chatId) {
                result = GroupSender(store: store, identity: identity).sendText(group: group, text: text)
            } else if let contact = try? store.getContact(userId: chatId) {
                result = RealMeshSender(store: store, identity: identity).sendText(contact: contact, text: text)
            } else {
                return
            }
            if result == .failed, DraftStore.load(chatId: chatId).isEmpty {
                // Nothing on screen can say so; the words are at least still
                // in the chat, marked as a draft.
                DraftStore.save(chatId: chatId, text: text)
                ChatEvents.notifyChatChanged(chatId)
            }
        } else if response.actionIdentifier == MessageNotifier.markReadActionId {
            ChatReadMarker.markRead(
                store: store,
                ownUserId: identity.userId,
                chatId: chatId,
                isGroup: isGroup
            )
            ChatEvents.notifyChatChanged(chatId)
        } else if response.actionIdentifier == UNNotificationDefaultActionIdentifier {
            DispatchQueue.main.async { NotificationOpenEvents.subject.send((chatId, isGroup)) }
        }
    }
}
