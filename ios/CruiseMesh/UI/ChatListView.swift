import Combine
import SwiftUI
import UIKit

struct ChatSummary: Identifiable {
    var id: Data { chatId }
    let chatId: Data
    let title: String
    let isGroup: Bool
    let contact: Contact?
    let group: Group?
    let lastMessage: StoredMessage?
    let unreadCount: Int
    let ownDeliveredThrough: UInt64
    let ownReadThrough: UInt64
    let avatarData: Data?
    let draft: String
    let isMuted: Bool
}

/// Navigation target for the chat list — a 1:1 contact chat or a group chat.
enum ChatRoute: Hashable {
    case contact(Data)
    case group(Data)
}

private enum MissingConversationKind {
    case contact
    case group

    var message: String {
        switch self {
        case .contact:
            "This friend is no longer available on this device."
        case .group:
            "This group is no longer available on this device."
        }
    }
}

private struct MissingConversationView: View {
    let kind: MissingConversationKind

    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(spacing: 16) {
            Image(systemName: "exclamationmark.bubble.fill")
                .font(.system(size: 48))
                .foregroundStyle(.secondary)
            Text("Conversation no longer available")
                .font(.title2.weight(.semibold))
                .multilineTextAlignment(.center)
            Text(kind.message)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            Button("Back to chats") { dismiss() }
                .buttonStyle(.borderedProminent)
        }
        .padding(32)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .navigationTitle("Conversation unavailable")
        .navigationBarTitleDisplayMode(.inline)
        .accessibilityIdentifier("screen.missing-conversation")
    }
}

struct ChatListView: View {
    let identity: Identity
    @ObservedObject var appModel: AppModel
    @Binding var appearance: AppearancePreference
    @ObservedObject private var bluetooth = BluetoothAccess.shared
    @ObservedObject private var runtime = MeshRuntimeStatus.shared
    @ObservedObject private var connectivity = MeshConnectivityStatus.shared
    @ObservedObject private var connectivityClock = ConnectivityClock.shared
    @ObservedObject private var lanDiagnostics = LanTransportDiagnostics.shared
    @State private var summaries: [ChatSummary] = []
    @State private var hasContacts = false
    @State private var showFriends = false
    @State private var showProfile = false
    @State private var showNewGroup = false
    @State private var showMeshHelp = false
    @State private var showSettings = false
    @State private var showConnectionDetails = false
    @State private var showShorePass = false
    @State private var showHelp = false
    @State private var cancellable: AnyCancellable?
    @State private var bluetoothAudioWarningDismissed = false
    @State private var publishedFriendDirectory = false
    @State private var showStoreRecoveryNotice = false
    @State private var ownCloneWarning = false
    @State private var pendingDeleteSummary: ChatSummary?
    @State private var path: [ChatRoute] = []
    @State private var showReplacedAccountNotice = ReplacedAccountNoticeStore.isPending()
    @AppStorage("hideBluetoothAudioWarning") private var hideBluetoothAudioWarning = false
    @StateObject private var sailChecklist = SailChecklistModel()
    @State private var showSailChecklist = false
    /// Read once when the view is built; the store is the durable answer and
    /// this only has to keep the card gone for the rest of this launch.
    @State private var sailCardDismissed = SailChecklistCardStore.isDismissed()
    /// The one-time "it keeps working with no internet" hint. Re-read on every
    /// reload so a dismissal in the friend-added sheet clears it here too.
    @State private var showAirplaneHint = AirplaneDemoHintStore.shouldShow()
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @Environment(\.verticalSizeClass) private var verticalSizeClass

    private var connectivityWarning: ConnectivityWarning? {
        if bluetooth.isAuthorizationBlocked {
            return ConnectivityWarning(
                title: "Bluetooth permission required — mesh is off",
                body: "Without Bluetooth access, CruiseMesh cannot scan, connect, send, or receive messages. The app will not work as designed until you allow Bluetooth in Settings.",
                actionLabel: "Open Settings",
                severity: .blocking
            )
        }
        if bluetooth.isRadioOff {
            return ConnectivityWarning(
                title: String(localized: "Bluetooth is off"),
                body: String(
                    localized: "Turn it on in Control Center so CruiseMesh can find phones near you. It can stay on in airplane mode. Friends on the same Wi-Fi can still reach you."
                ),
                actionLabel: String(localized: "Open Settings"),
                severity: .blocking
            )
        }
        // FI7: a denied Local Network permission leaves LAN discovery
        // silently dead (Bluetooth mesh still works). Only worth surfacing
        // once there's someone to reach over Wi-Fi.
        if isLocalNetworkWarningActive {
            return ConnectivityWarning(
                title: String(localized: "Local network access is off"),
                body: String(
                    localized: "CruiseMesh can't reach nearby phones over Wi-Fi without it. Enable Local Network access in Settings — Bluetooth delivery still works."
                ),
                actionLabel: String(localized: "Open Settings"),
                severity: .caution
            )
        }
        if runtime.bluetoothAudioConnected,
           !bluetoothAudioWarningDismissed,
           !hideBluetoothAudioWarning {
            return ConnectivityWarning(
                title: String(localized: "Bluetooth audio connected"),
                body: String(
                    localized: "The mesh is still running, but wireless earbuds/speakers can slow nearby delivery. Watch for glitches."
                ),
                actionLabel: String(localized: "Dismiss"),
                secondaryActionLabel: String(localized: "Don't show this again"),
                severity: .caution
            )
        }
        return nil
    }

    /// FI7: whether the LAN-permission branch of `connectivityWarning` is
    /// the one currently showing, so the banner's button dispatches to
    /// Settings instead of the (unrelated) Bluetooth-audio dismiss action.
    private var isLocalNetworkWarningActive: Bool {
        hasContacts && lanDiagnostics.snapshot.localNetworkPermissionLikelyDenied
    }

    var body: some View {
        NavigationStack(path: $path) {
            SwiftUI.Group {
                if summaries.isEmpty {
                    GeometryReader { geo in
                        ScrollView {
                            VStack(spacing: 24) {
                                VStack(spacing: 12) {
                                    Image(systemName: "bubble.left.and.bubble.right")
                                        .font(.system(size: 44))
                                        .foregroundStyle(.secondary)
                                    Text("All quiet on deck")
                                        .font(.title2.weight(.semibold))
                                    Text("Add a friend to start messaging over Bluetooth — no Wi-Fi needed.")
                                        .font(.subheadline)
                                        .foregroundStyle(.secondary)
                                        .multilineTextAlignment(.center)
                                        .padding(.horizontal, 32)
                                    Button("Add a friend") { showFriends = true }
                                        .buttonStyle(.borderedProminent)
                                        .padding(.top, 6)
                                }
                                homeCards
                            }
                            .padding(.vertical, 24)
                            .frame(maxWidth: .infinity, minHeight: geo.size.height)
                        }
                    }
                } else {
                    List {
                        // Rows rather than part of the pinned inset: at large
                        // text sizes and in landscape the pinned cards took
                        // the whole screen and left no room for the chats.
                        if !showsChatsFirst { homeCardRows }
                        ForEach(summaries) { summary in
                            NavigationLink(value: route(for: summary)) {
                                ChatRowView(
                                    summary: summary,
                                    ownUserId: identity.userId,
                                    reachability: summary.isGroup ? nil : connectivity.level(
                                        for: summary.chatId,
                                        nowMs: connectivityClock.nowMs
                                    )
                                )
                            }
                            .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                                Button(role: .destructive) {
                                    pendingDeleteSummary = summary
                                } label: {
                                    Label("Delete", systemImage: "trash")
                                }
                                if summary.unreadCount > 0 {
                                    Button {
                                        markRead(summary)
                                    } label: {
                                        Label("Mark as read", systemImage: "envelope.open")
                                    }
                                    .tint(.blue)
                                }
                            }
                        }
                        if showsChatsFirst { homeCardRows }
                    }
                    .listStyle(.plain)
                }
            }
            .navigationTitle("CruiseMesh")
            .navigationDestination(for: ChatRoute.self) { route in
                switch route {
                case .contact(let userId):
                    if let contact = try? AppStore.get().getContact(userId: userId) {
                        // A notification can replace one chat with another at
                        // the same depth; without its own identity the screen
                        // would keep the previous chat's draft and messages.
                        ChatView(contact: contact, identity: identity).id(userId)
                    } else {
                        MissingConversationView(kind: .contact)
                    }
                case .group(let groupId):
                    if let group = try? AppStore.get().getGroup(groupId: groupId) {
                        GroupChatView(group: group, identity: identity).id(groupId)
                    } else {
                        MissingConversationView(kind: .group)
                    }
                }
            }
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button { showProfile = true } label: {
                        AvatarView(
                            userId: identity.userId,
                            name: appModel.displayName,
                            size: 32,
                            photo: ProfilePhotoStore.loadAvatarImage()
                        )
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Menu {
                        Button("New message") { showFriends = true }
                        Button("Add a friend") { showFriends = true }
                        Button("New group") { showNewGroup = true }
                    } label: {
                        Image(systemName: "plus.circle")
                    }
                    .accessibilityLabel("New chat")
                    .accessibilityIdentifier("home.new-chat-menu")
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Menu {
                        Button("Friends") { showFriends = true }
                        Button("Connection details") { showConnectionDetails = true }
                        Button("Settings") { showSettings = true }
                        Button("Help & support") { showHelp = true }
                    } label: {
                        Image(systemName: "ellipsis.circle")
                    }
                    .accessibilityLabel("More")
                    .accessibilityIdentifier("home.more-menu")
                }
            }
            .safeAreaInset(edge: .top) {
                VStack(spacing: 0) {
                    if showStoreRecoveryNotice {
                        HStack(alignment: .top, spacing: 10) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .foregroundStyle(.orange)
                            Text("Message history could not be read and was reset.")
                                .font(.caption)
                                .fixedSize(horizontal: false, vertical: true)
                            Spacer(minLength: 0)
                            Button("Dismiss") { showStoreRecoveryNotice = false }
                                .font(.caption.weight(.semibold))
                        }
                        .padding(10)
                        .background(Color.orange.opacity(0.16))
                    }
                    if showReplacedAccountNotice {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("This phone has a new CruiseMesh account")
                                .font(.subheadline.weight(.semibold))
                            Text("Your messages came across from your old phone, but your account can't. Friends need to add you again before you can message each other.")
                                .font(.caption)
                                .fixedSize(horizontal: false, vertical: true)
                            Button("Dismiss") {
                                ReplacedAccountNoticeStore.dismiss()
                                showReplacedAccountNotice = false
                            }
                            .font(.caption.weight(.semibold))
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(10)
                        .background(Color.orange.opacity(0.16))
                    }
                    if ownCloneWarning {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("Another phone is using your CruiseMesh backup")
                                .font(.subheadline.weight(.semibold))
                            // Updated for specs/multi-device-v1.md §9: there is
                            // now somewhere to send them. Restoring the same
                            // backup onto a second live phone is the failure this
                            // warns about, and "Set up as a new device" in the
                            // restore flow is the way out of it.
                            Text("Both phones will get out of step. Use one phone for now. To use both, set the other one up again and choose \"Set up as a new device\".")
                                .font(.caption)
                            Button("This is my only phone") {
                                do {
                                    try AppStore.get().clearIdentityCloneWarning(userId: identity.userId)
                                    ownCloneWarning = false
                                } catch {
                                    // Keep the safety warning visible unless the
                                    // durable row was actually removed.
                                }
                            }
                            .font(.caption.weight(.semibold))
                            .accessibilityIdentifier("home.dismiss-clone-warning")
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(10)
                        .background(Color.red.opacity(0.12))
                    }
                    if let warning = connectivityWarning {
                        ConnectivityWarningBanner(
                            warning: warning,
                            onAction: {
                                if warning.severity == .blocking {
                                    bluetooth.openSystemSettings()
                                } else if isLocalNetworkWarningActive {
                                    openSystemSettings()
                                } else {
                                    bluetoothAudioWarningDismissed = true
                                }
                            },
                            onSecondaryAction: warning.severity == .caution && !isLocalNetworkWarningActive ? {
                                hideBluetoothAudioWarning = true
                                bluetoothAudioWarningDismissed = true
                            } : nil
                        )
                    }
                    MeshStatusPill {
                        if bluetooth.isAuthorizationBlocked || bluetooth.isRadioOff {
                            bluetooth.openSystemSettings()
                        } else if case .stopped = runtime.state {
                            appModel.startMesh()
                        } else {
                            showMeshHelp = true
                        }
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 6)
                }
            }
            .sheet(isPresented: $showFriends) {
                FriendsView(
                    identity: identity,
                    appModel: appModel,
                    initialToken: appModel.pendingFriendToken
                ) {
                    showFriends = false
                    appModel.pendingFriendToken = nil
                    reload()
                }
            }
            .sheet(isPresented: $showNewGroup) {
                NewGroupView(identity: identity) { group in
                    showNewGroup = false
                    reload()
                    path.append(ChatRoute.group(group.id))
                }
            }
            .sheet(isPresented: $showProfile) {
                ProfileView(identity: identity, appModel: appModel)
            }
            .sheet(isPresented: $showMeshHelp) {
                MeshStatusSheet(appModel: appModel)
            }
            .sheet(isPresented: $showSettings) {
                SettingsView(
                    identity: identity,
                    appModel: appModel,
                    appearance: $appearance
                )
            }
            .sheet(isPresented: $showConnectionDetails) {
                ConnectionDetailsView(appModel: appModel)
            }
            .sheet(isPresented: $showShorePass, onDismiss: {
                appModel.pendingRelayCard = nil
            }) {
                NavigationStack {
                    ShorePassView(initialCard: appModel.pendingRelayCard, appModel: appModel)
                }
            }
            .sheet(isPresented: $showHelp) {
                HelpSupportView(appModel: appModel)
            }
            .sheet(isPresented: $showSailChecklist, onDismiss: { sailChecklist.refresh() }) {
                // The sheet supplies the stack and the Close button; the
                // Settings push supplies neither (see SailChecklistView).
                NavigationStack {
                    SailChecklistView(appModel: appModel, isModal: true)
                }
            }
            .onAppear {
                reload()
                sailChecklist.refresh()
                // The same events that reload the list recompute the card, so
                // the offline-test step ticks the moment the airplane-mode
                // message lands instead of on the next resume.
                // Joining a mesh delivers messages in bursts of dozens, and
                // one reload covers all of them.
                cancellable = ChatEvents.subject
                    .throttle(for: .milliseconds(250), scheduler: DispatchQueue.main, latest: true)
                    .sink { _ in
                        reload()
                        sailChecklist.refresh()
                    }
                appModel.startMeshIfEnabled()
                if AppStore.consumeRecoveryNotice() { showStoreRecoveryNotice = true }
                if !UITestConfiguration.isEnabled && !publishedFriendDirectory {
                    publishedFriendDirectory = true
                    ProfileSyncSender.queueToAllContacts(
                        store: AppStore.get(),
                        identity: identity,
                        displayName: appModel.displayName,
                        epoch: ProfileStore.loadOwnAvatarEpoch()
                    )
                    FriendDirectorySender.queueToAllContacts(store: AppStore.get(), identity: identity)
                }
                if appModel.pendingFriendToken != nil { showFriends = true }
                if appModel.pendingRelayCard != nil { showShorePass = true }
            }
            .onChange(of: runtime.bluetoothAudioConnected) { connected in
                if connected { return }
                bluetoothAudioWarningDismissed = false
            }
            // Every step the card counts changes because somebody left the app
            // and came back -- a permission alert, a trip to Settings, the
            // first message that arrived over Bluetooth while the phone was
            // locked. Coming back to the front is the one moment worth
            // re-reading them all.
            .onChange(of: scenePhase) { phase in
                guard phase == .active else { return }
                sailChecklist.refresh()
            }
            .onChange(of: hasContacts) { _ in sailChecklist.refresh() }
            .onChange(of: appModel.pendingFriendToken) { token in
                if token != nil { showFriends = true }
            }
            .onChange(of: appModel.pendingRelayCard) { card in
                if card != nil { showShorePass = true }
            }
            .onReceive(NotificationOpenEvents.subject) { event in
                guard let (chatId, isGroup) = event else { return }
                // Handled: this subject replays its last value.
                NotificationOpenEvents.subject.send(nil)
                openFromNotification(isGroup ? .group(chatId) : .contact(chatId))
            }
            .alert(item: $pendingDeleteSummary) { summary in
                Alert(
                    title: Text(String(localized: "Delete \(summary.title)?")),
                    message: Text(deleteConfirmationMessage(summary)),
                    primaryButton: .destructive(Text("Delete")) {
                        delete(summary)
                    },
                    secondaryButton: .cancel()
                )
            }
        }
        .accessibilityIdentifier("screen.chat-list")
    }

    /// With this little room the cards alone fill the screen, and the chats
    /// are what people came for.
    private var showsChatsFirst: Bool {
        dynamicTypeSize.isAccessibilitySize || verticalSizeClass == .compact
    }

    private var homeCardRows: some View {
        homeCards
            .listRowSeparator(.hidden)
            .listRowInsets(EdgeInsets(top: 6, leading: 12, bottom: 6, trailing: 12))
    }

    /// Setup prompts that scroll away with the chats.
    @ViewBuilder
    private var homeCards: some View {
        // hasLoaded keeps a cold launch from flashing the card
        // before the first real read (notification callback
        // included) has landed.
        if sailChecklist.hasLoaded, SailChecklistCard.isVisible(
            report: sailChecklist.report,
            dismissed: sailCardDismissed
        ) {
            SailChecklistCardView(
                report: sailChecklist.report,
                onOpen: { showSailChecklist = true },
                onDismiss: {
                    SailChecklistCardStore.dismiss()
                    sailCardDismissed = true
                }
            )
            .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        }
        // The surface where the first friend actually turns up.
        // The friend-added sheet offers the same card first, but
        // that sheet is gone in a second if somebody swipes it;
        // this is where the hint waits until it is read.
        if showAirplaneHint, hasContacts {
            AirplaneDemoHint {
                AirplaneDemoHintStore.markShown()
                showAirplaneHint = false
            }
        }
    }

    /// Shows the chat a notification named, whatever was open before: a sheet
    /// would otherwise cover it, and stacking it on another chat would make
    /// Back return there instead of to the list.
    private func openFromNotification(_ route: ChatRoute) {
        showFriends = false
        showProfile = false
        showNewGroup = false
        showMeshHelp = false
        showSettings = false
        showConnectionDetails = false
        showShorePass = false
        showHelp = false
        showSailChecklist = false
        guard path != [route] else { return }
        path = [route]
    }

    private func route(for summary: ChatSummary) -> ChatRoute {
        summary.isGroup ? .group(summary.chatId) : .contact(summary.chatId)
    }

    @MainActor
    private func delete(_ summary: ChatSummary) {
        if summary.isGroup {
            _ = try? AppStore.get().deleteGroup(groupId: summary.chatId)
        } else {
            try? AppStore.get().deleteContact(userId: summary.chatId, nowMs: Int64(Date().timeIntervalSince1970 * 1000))
            FriendDirectorySender.queueToAllContacts(store: AppStore.get(), identity: identity)
            MeshController.shared.contactListChanged()
        }
        ChatEvents.notifyChatChanged(summary.chatId)
        reload()
    }

    private func deleteConfirmationMessage(_ summary: ChatSummary) -> String {
        summary.isGroup
            ? String(localized: "This deletes the group and its chat history from this phone.")
            : String(localized: "This removes the contact and deletes your chat history.")
    }

    @MainActor
    private func markRead(_ summary: ChatSummary) {
        let store = AppStore.get()
        ChatReadMarker.markRead(
            store: store,
            ownUserId: identity.userId,
            chatId: summary.chatId,
            isGroup: summary.isGroup
        )
        MessageNotifier.clearChatNotifications(chatId: summary.chatId)
        ChatEvents.notifyChatChanged(summary.chatId)
        reload()
    }

    private func unreadCount(chatId: Data, store: MessageStore) -> Int {
        Int((try? store.semanticUnreadCount(chatId: chatId, ownUserId: identity.userId)) ?? 0)
    }

    private func reload() {
        let store = AppStore.get()
        ownCloneWarning = (try? store.hasIdentityCloneWarning(userId: identity.userId)) ?? false
        let contacts = (try? store.listContacts()) ?? []
        hasContacts = !contacts.isEmpty
        showAirplaneHint = AirplaneDemoHintStore.shouldShow()
        // `chatPreview` reads one row per chat. Loading each history to find
        // its last message pulled every photo in it through memory, on the
        // main thread, on every incoming message.
        let direct: [ChatSummary] = contacts.map { c in
            let preview = try? store.chatPreview(chatId: c.userId, ownUserId: identity.userId)
            return ChatSummary(
                chatId: c.userId,
                title: coreContactDisplayName(contact: c),
                isGroup: false,
                contact: c,
                group: nil,
                lastMessage: preview?.lastMessage,
                unreadCount: unreadCount(chatId: c.userId, store: store),
                ownDeliveredThrough: preview?.ownDeliveredThrough ?? 0,
                ownReadThrough: preview?.ownReadThrough ?? 0,
                avatarData: preview?.avatarBytes,
                draft: DraftStore.load(chatId: c.userId),
                isMuted: ChatMuteStore.isMuted(c.userId)
            )
        }
        let groups = (try? store.listGroups()) ?? []
        let groupSummaries: [ChatSummary] = groups.map { g in
            let preview = try? store.chatPreview(chatId: g.id, ownUserId: identity.userId)
            return ChatSummary(
                chatId: g.id,
                title: g.name,
                isGroup: true,
                contact: nil,
                group: g,
                lastMessage: preview?.lastMessage,
                unreadCount: unreadCount(chatId: g.id, store: store),
                ownDeliveredThrough: preview?.ownDeliveredThrough ?? 0,
                ownReadThrough: preview?.ownReadThrough ?? 0,
                avatarData: nil,
                draft: DraftStore.load(chatId: g.id),
                isMuted: ChatMuteStore.isMuted(g.id)
            )
        }
        summaries = (direct + groupSummaries)
            .sorted { ($0.lastMessage?.timestamp ?? 0) > ($1.lastMessage?.timestamp ?? 0) }
    }
}

private struct ChatRowView: View {
    let summary: ChatSummary
    let ownUserId: Data
    let reachability: ReachabilityLevel?

    private var displayName: String {
        summary.isGroup
            ? summary.title
            : ChatListLogic.displayNameOrId(name: summary.title, displayId: formatUserId(userId: summary.chatId))
    }

    var body: some View {
        HStack(spacing: 12) {
            AvatarView(
                userId: summary.chatId,
                name: summary.title,
                size: 48,
                photo: summary.avatarData.flatMap { UIImage(data: $0) },
                isGroup: summary.isGroup,
                reachability: reachability
            )
            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text(displayName)
                        .font(.headline)
                        .fontWeight(summary.unreadCount > 0 ? .bold : .semibold)
                    Spacer()
                    if summary.isMuted {
                        Image(systemName: "bell.slash.fill")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    if let last = summary.lastMessage {
                        Text(ChatListLogic.formatRelativeTime(timestampMs: last.timestamp))
                            .font(.caption)
                            .foregroundStyle(summary.unreadCount > 0 ? Color.accentColor : .secondary)
                    }
                }
                HStack {
                    if !summary.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        Text("Draft: \(summary.draft)")
                            .font(.subheadline)
                            .foregroundStyle(.red)
                            .lineLimit(1)
                    } else if let last = summary.lastMessage {
                        let isOwn = last.senderUserId == ownUserId
                        if isOwn {
                            SignalTickView(status: tickStatusFor(
                                lamport: last.lamport,
                                deliveredThrough: summary.ownDeliveredThrough,
                                readThrough: summary.ownReadThrough
                            ))
                        }
                        Text((isOwn ? "You: " : "") + ChatListLogic.previewText(last, groupName: summary.isGroup ? summary.title : nil))
                            .font(.subheadline)
                            .foregroundStyle(summary.unreadCount > 0 ? .primary : .secondary)
                            .lineLimit(1)
                    }
                    Spacer()
                    if summary.unreadCount > 0 {
                        Text(unreadBadgeText(summary.unreadCount))
                            .font(.caption2.bold())
                            .foregroundStyle(.white)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 3)
                            .background(Capsule().fill(Color.accentColor))
                    }
                }
            }
        }
        .padding(.vertical, 4)
    }
}

private struct MeshStatusSheet: View {
    @ObservedObject var appModel: AppModel
    @ObservedObject private var runtime = MeshRuntimeStatus.shared
    @Environment(\.dismiss) private var dismiss
    // How many other people's messages this phone is carrying (DTN mule
    // queue). Snapshot when the sheet appears; `carriedLen` is the read-only
    // core accessor.
    @State private var carriedCount: UInt64 = 0

    private var meshOn: Binding<Bool> {
        Binding(
            get: {
                if case .stopped = runtime.state { return false }
                return true
            },
            set: { enabled in
                if enabled {
                    appModel.startMesh()
                } else {
                    appModel.stopMesh()
                }
            }
        )
    }

    var body: some View {
        NavigationStack {
            List {
                Section("Current status") {
                    HStack {
                        StatusDot(color: dotColor(for: runtime.state))
                        Text(runtime.pillText)
                    }
                    Toggle("Mesh running", isOn: meshOn)
                }
                Section("Reachability dots") {
                    let legendService = InternetDeliveryService.of(RelayConfigStore.load())
                    let legendLabel = legendService == .shorePass ? "Shore Pass" : "Relay"
                    let legendDetail = legendService == .shorePass ? "Online through Shore Pass" : "Online through relay"
                    LegendRow(color: .green, label: "Nearby", detail: "Direct Bluetooth link")
                    LegendRow(color: .blue, label: legendLabel, detail: legendDetail)
                    LegendRow(color: .orange, label: "Recent", detail: "Seen recently")
                    LegendRow(color: .orange, hollow: true, label: "Carried", detail: "Nearby phones may carry messages")
                    LegendRow(color: .gray, label: "Offline", detail: "No recent route")
                }
                if carriedCount > 0 {
                    Section {
                        Text(carriedCount == 1
                            ? "Carrying 1 message for others"
                            : "Carrying \(carriedCount) messages for others")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                Section {
                    Text("Open the app when you sit down with family so phones can sync over Bluetooth.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                    NavigationLink {
                        ConnectionDetailsView(appModel: appModel)
                    } label: {
                        Label("Connection details", systemImage: "point.3.connected.trianglepath.dotted")
                    }
                }
            }
            .onAppear { carriedCount = (try? AppStore.get().carriedLen()) ?? 0 }
            .navigationTitle("Mesh status")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium, .large])
    }

    private func dotColor(for state: MeshRuntimeState) -> Color {
        switch state {
        case .stopped: return .gray
        case .starting: return .orange
        case .meshing: return .green
        case .syncingViaRelay: return .blue
        }
    }
}

private struct LegendRow: View {
    let color: Color
    var hollow = false
    let label: String
    let detail: String

    var body: some View {
        HStack(spacing: 12) {
            StatusDot(color: color, hollow: hollow)
            VStack(alignment: .leading, spacing: 2) {
                Text(label)
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }
}

private struct StatusDot: View {
    let color: Color
    var hollow = false

    var body: some View {
        ZStack {
            Circle()
                .fill(hollow ? Color.clear : color)
            Circle()
                .stroke(color, lineWidth: hollow ? 2 : 0)
        }
        .frame(width: 12, height: 12)
    }
}

private func unreadBadgeText(_ count: Int) -> String {
    count > 99 ? "99+" : "\(max(0, count))"
}

/// FI7: deep-links to this app's Settings page, where the Local Network
/// toggle lives alongside Bluetooth/Notifications — the same destination
/// `BluetoothAccess.openSystemSettings()` uses, kept as its own free
/// function here since this isn't a Bluetooth concern.
private func openSystemSettings() {
    guard let url = URL(string: UIApplication.openSettingsURLString) else { return }
    UIApplication.shared.open(url)
}
