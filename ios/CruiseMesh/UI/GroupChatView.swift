import AVFoundation
import Combine
import PhotosUI
import SwiftUI
import UIKit

/// Group chat thread (DESIGN.md §6.5). Local `chat_id` is the group id.
/// Own-message ticks come from per-member D9 watermarks.
struct GroupChatView: View {
    let group: Group
    let identity: Identity
    @ObservedObject private var connectivity = MeshConnectivityStatus.shared
    @ObservedObject private var connectivityClock = ConnectivityClock.shared

    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @State private var messages: [StoredMessage] = []
    @State private var rows: [GroupChatRowModel] = []
    @State private var previousScrollRowIds: [String] = []
    @State private var isNearConversationBottom = true
    @State private var showNewMessages = false
    @State private var newMessagesTargetRowId: String?
    @State private var contactsById: [Data: Contact] = [:]
    @State private var draft = ""
    @State private var showDetails = false
    @State private var confirmDelete = false
    @State private var cancellable: AnyCancellable?
    @State private var replyingTo: StoredMessage?
    @FocusState private var composerFocused: Bool
    @State private var replyMetadata: [String: MessageReplyMetadata] = [:]
    @State private var photoItem: PhotosPickerItem?
    @State private var showCamera = false
    @State private var pendingPhoto: Data?
    /// The staged photo currently open in the markup editor, or nil when it is
    /// closed (`specs/photo-markup.md`).
    @State private var drawingPhoto: DrawingPhoto?
    @State private var showVoice = false
    @State private var voiceRecorder = VoiceRecorder()
    @State private var voiceRecording = false
    /// Playback for every voice message in this group, held above the list so a
    /// message survives its bubble scrolling out of view. `@State`, not
    /// `@StateObject`: this screen holds the player but must not redraw the
    /// whole thread ten times a second while a message plays — the voice
    /// bubble is the only view that observes it.
    @State private var voicePlayback = VoiceMemoPlaybackController()
    @State private var statusMessage: String?
    @State private var viewedPhoto: ViewedPhoto?
    @State private var reactionDetails: GroupReactionDetails?
    @State private var isMuted = false
    @State private var updatedGroup: Group?
    @State private var receiptState = GroupReceiptState(members: [])

    private let store = AppStore.get()
    private var sender: GroupSender { GroupSender(store: store, identity: identity) }
    private var activeGroup: Group { updatedGroup ?? group }

    private var reachableMemberSummary: String {
        let others = activeGroup.memberUserIds.filter { $0 != identity.userId }
        let count = others.count {
            let level = connectivity.level(for: $0, nowMs: connectivityClock.nowMs)
            return level == .nearby || level == .onlineRelay
        }
        return "\(count) of \(others.count) reachable"
    }

    private var reactions: [String: [ReactionSummary]] {
        reactionSummariesByTarget(messages: messages, ownUserId: identity.userId)
    }

    private var replyingToPreview: QuotedMessagePreview? {
        replyingTo.map { target in
            quotedMessagePreview(target: target) { message in
                senderName(message.senderUserId)
            }
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            GeometryReader { geo in
                ScrollViewReader { proxy in
                    ZStack(alignment: .bottom) {
                        ScrollView {
                            LazyVStack(alignment: .leading, spacing: 2) {
                                ForEach(rows, id: \.rowId) { row in
                                    let message = row.message
                                    let messageSenderName = senderName(message.senderUserId)
                                    let messageColor = ChatListLogic.avatarHueAndInitials(
                                        userId: message.senderUserId,
                                        name: messageSenderName,
                                        displayId: formatUserId(userId: message.senderUserId)
                                    ).0
                                    let replyKey = replyMessageKey(message)
                                    GroupMessageRow(
                                        message: message,
                                        messageKey: row.rowId,
                                        isOwn: message.senderUserId == identity.userId,
                                        tick: tickFor(message),
                                        groupName: activeGroup.name,
                                        senderLabel: row.senderLabel,
                                        contactColor: messageColor,
                                        quoted: replyMetadata[replyKey]?.quoted,
                                        canReply: replyMetadata[replyKey]?.msgId != nil,
                                        reactions: row.reactions,
                                        timeLabel: row.timeLabel,
                                        voicePlayback: voicePlayback,
                                        arrivalLabel: row.arrivalLabel,
                                        onReact: { emoji in
                                            sendReaction(to: message, emoji: emoji)
                                        },
                                        onReactionDetails: { emoji in
                                            showReactionDetails(for: message, emoji: emoji)
                                        },
                                        onReply: {
                                            replyingTo = message
                                            composerFocused = true
                                        },
                                        onPhotoTap: { jpeg in
                                            viewedPhoto = ViewedPhoto(jpeg: jpeg)
                                        },
                                        onQuotedTap: { target in
                                            withAnimation {
                                                proxy.scrollTo(messageId(target), anchor: .center)
                                            }
                                        },
                                        onStatus: { statusMessage = $0 }
                                    )
                                    .swipeToReply {
                                        replyingTo = message
                                        composerFocused = true
                                    }
                                    .id(row.rowId)
                                }
                                Color.clear
                                    .frame(height: 1)
                                    .id(conversationBottomId)
                                    .onAppear {
                                        isNearConversationBottom = true
                                        if newMessagesTargetRowId == nil {
                                            showNewMessages = false
                                        }
                                    }
                                    .onDisappear { isNearConversationBottom = false }
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 8)
                            .frame(minHeight: geo.size.height, alignment: .bottom)
                        }
                        .scrollDismissesKeyboard(.interactively)

                        if showNewMessages {
                            Button {
                                scrollToAnnouncedMessage(proxy: proxy)
                            } label: {
                                Label("New messages", systemImage: "arrow.down")
                                    .font(.subheadline.weight(.semibold))
                                    .padding(.horizontal, 14)
                                    .padding(.vertical, 9)
                                    .background(.regularMaterial, in: Capsule())
                            }
                            .buttonStyle(.plain)
                            .padding(.bottom, 12)
                            .accessibilityIdentifier("group-chat.new-messages")
                        }
                    }
                    .onChange(of: rows.map(\.rowId)) { rowIds in
                        handleConversationRowsChanged(rowIds, proxy: proxy)
                    }
                    .onAppear {
                        previousScrollRowIds = rows.map(\.rowId)
                        DispatchQueue.main.async {
                            scrollToLatest(proxy: proxy, animated: false)
                        }
                    }
                }
            }

            ChatComposerBar(
                replyingToPreview: replyingToPreview,
                pendingPhoto: pendingPhoto,
                draft: $draft,
                photoItem: $photoItem,
                showCamera: $showCamera,
                showVoice: $showVoice,
                composerFocused: $composerFocused,
                voiceRecorder: voiceRecorder,
                canSend: canSend,
                onCancelReply: { replyingTo = nil },
                onRemovePhoto: { pendingPhoto = nil },
                onDrawPhoto: {
                    guard let pendingPhoto else { return }
                    drawingPhoto = DrawingPhoto(jpeg: pendingPhoto)
                },
                onSend: sendCurrentDraft,
                onVoiceFinished: sendVoice,
                onVoiceError: { statusMessage = $0 }
            )
        }
        .navigationTitle(activeGroup.name)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .principal) {
                Button { showDetails = true } label: {
                    HStack {
                        AvatarView(userId: activeGroup.id, name: activeGroup.name, size: 32, isGroup: true)
                        VStack(alignment: .leading) {
                            Text(activeGroup.name)
                                .font(.headline)
                            Text("\(reachableMemberSummary) · tap for details")
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
                .buttonStyle(.plain)
            }
        }
        .onAppear {
            updatedGroup = (try? store.getGroup(groupId: group.id)) ?? group
            draft = DraftStore.load(chatId: activeGroup.id)
            isMuted = ChatMuteStore.isMuted(activeGroup.id)
            ChatVisibility.setVisible(activeGroup.id)
            MessageNotifier.clearChatNotifications(chatId: activeGroup.id)
            MeshController.shared.notifyChatViewed(chatId: activeGroup.id)
            loadContacts()
            reload()
            cancellable = ChatEvents.subject.sink { chatId in
                if chatId == activeGroup.id { reload() }
            }
        }
        .onDisappear {
            ChatVisibility.clearVisible(activeGroup.id)
            ChatEvents.notifyChatChanged(activeGroup.id)
            voiceRecorder.cancel()
            voicePlayback.stop()
        }
        .onChange(of: scenePhase) { phase in
            // Backgrounding leaves the view "appeared" (no onDisappear), so a
            // locked phone would otherwise keep this chat marked visible —
            // false read receipts and suppressed notifications while asleep
            // (FI1). Mirrors Android's ON_STOP/ON_START ChatVisibility reset.
            if phase == .background {
                ChatVisibility.clearVisible(activeGroup.id)
            } else if phase == .active {
                ChatVisibility.setVisible(activeGroup.id)
                MessageNotifier.clearChatNotifications(chatId: activeGroup.id)
                MeshController.shared.notifyChatViewed(chatId: activeGroup.id)
            }
        }
        .onChange(of: draft) { DraftStore.save(chatId: activeGroup.id, text: $0) }
        .chatAttachmentPipeline(
            photoItem: $photoItem,
            showCamera: $showCamera,
            showVoice: $showVoice,
            voiceRecording: $voiceRecording,
            voiceRecorder: voiceRecorder,
            onPhotoReady: { pendingPhoto = $0 },
            onAttachmentError: { statusMessage = $0 },
            onVoiceSend: sendVoice
        )
        .sheet(isPresented: $showDetails) {
            GroupDetailsSheet(
                group: activeGroup,
                identity: identity,
                contacts: Array(contactsById.values),
                connectivity: connectivity,
                nowMs: connectivityClock.nowMs,
                nameForMember: senderName,
                isMuted: isMuted,
                onMutedChange: {
                    isMuted = $0
                    ChatMuteStore.setMuted($0, chatId: activeGroup.id)
                    ChatEvents.notifyChatChanged(activeGroup.id)
                },
                onRename: { name in
                    guard let changed = sender.renameGroup(group: activeGroup, name: name) else { return false }
                    updatedGroup = changed
                    return true
                },
                onAddMembers: { contacts in
                    guard let changed = sender.addMembers(group: activeGroup, additions: contacts) else { return false }
                    updatedGroup = changed
                    return true
                }
            ) {
                showDetails = false
                confirmDelete = true
            }
        }
        .sheet(item: $reactionDetails) { details in
            GroupReactionDetailsSheet(details: details, nameForMember: senderName)
        }
        .fullScreenCover(item: $viewedPhoto) { photo in
            PhotoViewerOverlay(jpeg: photo.jpeg)
        }
        // Presented at the screen's outer level, like the photo viewer, so it
        // covers the whole conversation rather than nesting inside the composer.
        .fullScreenCover(item: $drawingPhoto) { photo in
            PhotoMarkupEditor(
                jpeg: photo.jpeg,
                onCancel: { drawingPhoto = nil },
                onConfirm: { annotated in
                    // Straight back into the staged slot, so the caption and
                    // reply target already in the composer are untouched. The
                    // editor has already re-run the size guard on these bytes.
                    pendingPhoto = annotated
                    drawingPhoto = nil
                }
            )
        }
        .alert("Notice", isPresented: Binding(
            get: { statusMessage != nil },
            set: { if !$0 { statusMessage = nil } }
        )) {
            Button("OK", role: .cancel) { statusMessage = nil }
        } message: {
            Text(statusMessage ?? "")
        }
        .alert("Delete \(activeGroup.name)?", isPresented: $confirmDelete) {
            Button("Delete", role: .destructive) {
                _ = try? store.deleteGroup(groupId: activeGroup.id)
                dismiss()
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Removes this group and its message history from this device. Other members keep their copy.")
        }
    }

    private var canSend: Bool {
        pendingPhoto != nil || !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private func sendCurrentDraft() {
        let replyToMsgId = replyingTo.flatMap { replyMetadata[replyMessageKey($0)]?.msgId }
        let groupSender = sender
        let group = activeGroup
        let outcome = ComposerSendPolicy.attempt(
            draft: draft,
            pendingPhoto: pendingPhoto,
            sendPhoto: { photo, caption in
                groupSender.sendAttachment(
                    group: group,
                    attachment: AttachmentPayload(
                        mediaType: .image,
                        mimeType: "image/jpeg",
                        durationMs: 0,
                        blob: photo,
                        caption: caption
                    ),
                    replyToMsgId: replyToMsgId
                )
            },
            sendText: { text in
                groupSender.sendText(group: group, text: text, replyToMsgId: replyToMsgId)
            }
        )
        // Assigned back unconditionally: the composer empties only when
        // `ComposerSendPolicy` says the message is durably queued.
        draft = outcome.draft
        pendingPhoto = outcome.pendingPhoto
        switch outcome.status {
        case .queued:
            replyingTo = nil
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            reload()
        case .notQueued:
            statusMessage = String(localized: "Couldn't send. Your message is still here.")
        case .nothingToSend:
            break
        }
    }

    private func sendVoice(url: URL, durationMs: Int32) {
        defer { try? FileManager.default.removeItem(at: url) }
        guard let data = try? Data(contentsOf: url), !data.isEmpty else {
            statusMessage = String(localized: "Could not save that voice message")
            return
        }
        guard data.count <= AttachmentPayload.maxBlobBytes else {
            statusMessage = String(localized: "That voice message is too long to send. Try a shorter one.")
            return
        }
        let result = sender.sendAttachment(
            group: activeGroup,
            attachment: AttachmentPayload(
                mediaType: .audio,
                mimeType: VoiceRecorder.plan.mimeType,
                durationMs: durationMs,
                blob: data
            ),
            replyToMsgId: replyingTo.flatMap { replyMetadata[replyMessageKey($0)]?.msgId }
        )
        guard result == .stored else {
            statusMessage = String(localized: "Could not save that voice message")
            return
        }
        replyingTo = nil
        reload()
    }

    private func senderName(_ userId: Data) -> String {
        if userId == identity.userId { return "You" }
        if let contact = contactsById[userId] {
            let name = coreContactDisplayName(contact: contact)
            if !name.isEmpty { return name }
        }
        return ChatListLogic.unknownGroupMemberLabel(displayId: formatUserId(userId: userId))
    }

    private func messageId(_ message: StoredMessage) -> String {
        "\(UserIdHex.encode(message.senderUserId))-\(message.lamport)-\(message.kind)"
    }

    /// Scrolls to the newest message and retries if the bottom of the thread
    /// did not come into view. Same LazyVStack undershoot and same bounded
    /// correction as `ChatView.scrollToLatest`; keep the two in step.
    private func scrollToLatest(
        proxy: ScrollViewProxy,
        animated: Bool = true,
        attemptsLeft: Int = 2
    ) {
        guard let last = rows.last else { return }
        if animated {
            withAnimation { proxy.scrollTo(conversationBottomId, anchor: .bottom) }
        } else {
            proxy.scrollTo(conversationBottomId, anchor: .bottom)
        }
        guard attemptsLeft > 0 else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + (animated ? 0.5 : 0.15)) {
            guard !isNearConversationBottom, rows.last?.rowId == last.rowId else { return }
            scrollToLatest(proxy: proxy, animated: false, attemptsLeft: attemptsLeft - 1)
        }
    }

    private var conversationBottomId: String {
        "group-chat-bottom-\(UserIdHex.encode(activeGroup.id))"
    }

    private func handleConversationRowsChanged(_ rowIds: [String], proxy: ScrollViewProxy) {
        let decision = ConversationScrollPolicy.decide(
            previousRowIds: previousScrollRowIds,
            currentRowIds: rowIds,
            lateArrivalRowIds: Set(rows.filter { $0.arrivalLabel != nil }.map(\.rowId)),
            isNearBottom: isNearConversationBottom,
            newestIsOwnMessage: rows.last?.message.senderUserId == identity.userId
        )
        previousScrollRowIds = rowIds

        switch decision {
        case .none:
            break
        case .autoScroll:
            showNewMessages = false
            newMessagesTargetRowId = nil
            DispatchQueue.main.async { scrollToLatest(proxy: proxy) }
        case .showNewMessages(let targetRowId):
            showNewMessages = true
            newMessagesTargetRowId = targetRowId
        }
    }

    private func scrollToAnnouncedMessage(proxy: ScrollViewProxy) {
        if let target = newMessagesTargetRowId {
            withAnimation { proxy.scrollTo(target, anchor: .center) }
        } else {
            scrollToLatest(proxy: proxy)
        }
        showNewMessages = false
        newMessagesTargetRowId = nil
    }

    private func loadContacts() {
        let contacts = (try? store.listContacts()) ?? []
        contactsById = Dictionary(uniqueKeysWithValues: contacts.map { ($0.userId, $0) })
    }

    private func reload() {
        let loadedMessages = (try? store.messagesForChat(chatId: activeGroup.id)) ?? []
        messages = loadedMessages
        rows = GroupChatRowModel.build(
            from: loadedMessages,
            ownUserId: identity.userId,
            senderLabel: senderName,
            lateArrivalMs: loadLateArrivalTimes(
                store: store,
                chatId: activeGroup.id,
                visibleMessages: loadedMessages.filter { isVisibleChatKind($0.kind) },
                ownUserId: identity.userId
            )
        )
        replyMetadata = loadMessageReplyMetadata(
            store: store,
            messages: loadedMessages.filter { isVisibleChatKind($0.kind) }
        ) { message in
            senderName(message.senderUserId)
        }
        if let stored = try? store.getGroup(groupId: activeGroup.id) {
            updatedGroup = stored
        }
        receiptState = (try? store.groupReceiptState(
            groupId: activeGroup.id,
            authorUserId: identity.userId,
            memberUserIds: activeGroup.memberUserIds
        )) ?? GroupReceiptState(members: [])
    }

    private func tickFor(_ message: StoredMessage) -> TickStatus? {
        guard message.senderUserId == identity.userId else { return nil }
        switch coreGroupTickStatusFor(
            lamport: message.lamport,
            messageTimestamp: message.timestamp,
            authorUserId: identity.userId,
            state: receiptState
        ) {
        case .sent: return .sent
        case .delivered: return .delivered
        case .read: return .read
        }
    }

    private func sendReaction(to message: StoredMessage, emoji: String) {
        let target = MessageTarget(
            senderUserId: message.senderUserId,
            lamport: message.lamport,
            kind: message.kind
        )
        let existingOwn = reactions[target.stableKey]?.contains {
            $0.emoji == emoji && $0.reactedByOwnUser
        } ?? false
        sender.sendReaction(group: activeGroup, target: target, emoji: existingOwn ? "" : emoji)
        reload()
    }

    private func showReactionDetails(for message: StoredMessage, emoji: String) {
        let target = MessageTarget(
            senderUserId: message.senderUserId,
            lamport: message.lamport,
            kind: message.kind
        )
        let memberUserIds = reactorUserIdsForReaction(
            messages: messages,
            target: target,
            emoji: emoji
        ).sorted { lhs, rhs in
            if lhs == rhs { return false }
            if lhs == identity.userId { return true }
            if rhs == identity.userId { return false }
            let nameOrder = senderName(lhs).localizedCaseInsensitiveCompare(senderName(rhs))
            if nameOrder != .orderedSame { return nameOrder == .orderedAscending }
            return lhs.lexicographicallyPrecedes(rhs)
        }
        reactionDetails = GroupReactionDetails(
            emoji: emoji,
            memberUserIds: memberUserIds
        )
    }
}

private struct GroupReactionDetails: Identifiable {
    let id = UUID()
    let emoji: String
    let memberUserIds: [Data]
}

private struct GroupReactionDetailsSheet: View {
    let details: GroupReactionDetails
    let nameForMember: (Data) -> String
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List(details.memberUserIds, id: \.self) { memberId in
                let name = nameForMember(memberId)
                HStack(spacing: 12) {
                    AvatarView(userId: memberId, name: name, size: 36)
                    Text(name)
                }
            }
            .navigationTitle("\(details.emoji) \(String(localized: "Reactions"))")
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium])
    }
}

/// A single row of a group chat thread, precomputed once per `reload()`
/// (FI8's twin of `ChatRowModel`): sender-label run detection and the
/// reaction summary used to be recomputed per row per SwiftUI body pass
/// (each recomputation itself O(n) over the message list — `visible` /
/// `reactions` were computed properties re-filtering/re-scanning all
/// messages on every access), making the whole body O(n^2) for an
/// n-message thread. `build(from:ownUserId:senderLabel:)` computes all of
/// it in one O(n) pass over the (already-loaded) messages.
struct GroupChatRowModel: Equatable {
    let message: StoredMessage
    let rowId: String
    let senderLabel: String?
    let timeLabel: String
    let reactions: [ReactionSummary]
    /// "Arrived 5:14 PM", set only for a message spliced in above content that
    /// was already here -- see `core/src/late_arrival.rs`.
    let arrivalLabel: String?

    private static let timeFormatter: DateFormatter = {
        let f = DateFormatter()
        f.timeStyle = .short
        f.dateStyle = .none
        return f
    }()

    static func build(
        from messages: [StoredMessage],
        ownUserId: Data,
        senderLabel: (Data) -> String,
        lateArrivalMs: [String: Int64] = [:]
    ) -> [GroupChatRowModel] {
        let visible = messages.filter { isVisibleChatKind($0.kind) }
        let reactionsByTarget = reactionSummariesByTarget(messages: messages, ownUserId: ownUserId)
        var rows: [GroupChatRowModel] = []
        rows.reserveCapacity(visible.count)
        for (index, message) in visible.enumerated() {
            let label: String?
            if message.senderUserId == ownUserId {
                label = nil
            } else if index > 0 && visible[index - 1].senderUserId == message.senderUserId {
                label = nil
            } else {
                label = senderLabel(message.senderUserId)
            }
            let date = Date(timeIntervalSince1970: TimeInterval(message.timestamp) / 1000)
            let target = MessageTarget(senderUserId: message.senderUserId, lamport: message.lamport, kind: message.kind)
            rows.append(GroupChatRowModel(
                message: message,
                rowId: message.stableGroupRowId,
                senderLabel: label,
                timeLabel: timeFormatter.string(from: date),
                reactions: reactionsByTarget[target.stableKey] ?? [],
                arrivalLabel: lateArrivalMs[lateArrivalRowKey(message)].map { arrival in
                    String(
                        format: String(localized: "Arrived %@"),
                        timeFormatter.string(from: Date(timeIntervalSince1970: TimeInterval(arrival) / 1000))
                    )
                }
            ))
        }
        return rows
    }
}

private struct GroupMessageRow: View {
    let message: StoredMessage
    /// Stable across reloads and scrolling; identifies a voice message to the
    /// group's player.
    let messageKey: String
    let isOwn: Bool
    let tick: TickStatus?
    let groupName: String
    let senderLabel: String?
    let contactColor: Color
    let quoted: QuotedMessagePreview?
    let canReply: Bool
    let reactions: [ReactionSummary]
    let timeLabel: String
    /// The group's voice player. Not observed here: only the voice bubble
    /// itself redraws while a message plays.
    let voicePlayback: VoiceMemoPlaybackController
    var arrivalLabel: String? = nil
    let onReact: (String) -> Void
    let onReactionDetails: (String) -> Void
    let onReply: () -> Void
    let onPhotoTap: (Data) -> Void
    let onQuotedTap: (StoredMessage) -> Void
    var onStatus: (String) -> Void = { _ in }
    @State private var showInfo = false

    var body: some View {
        let outboundExpiry = isOwn
            ? ((try? AppStore.get().outboundMessageExpiry(
                chatId: message.chatId,
                senderUserId: message.senderUserId,
                lamport: message.lamport
            )) ?? nil)
            : nil

        if message.kind == ProtocolKind.groupInvite {
            Text(ChatListLogic.previewText(message, groupName: groupName))
                .font(.caption2)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .center)
                .padding(.vertical, 6)
        } else {
            HStack {
                if isOwn { Spacer(minLength: 40) }
                VStack(alignment: isOwn ? .trailing : .leading, spacing: 2) {
                    if let senderLabel {
                        Text(senderLabel)
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(contactColor)
                            .padding(.leading, 6)
                    }
                    VStack(alignment: .leading, spacing: 6) {
                        if let quoted {
                            QuotedMessageBlock(
                                preview: quoted,
                                accentColor: isOwn ? .white : contactColor,
                                contentColor: isOwn ? .white : .primary,
                                onTap: quoted.target.map { target in
                                    { onQuotedTap(target) }
                                }
                            )
                        }
                        if message.kind == ProtocolKind.attachmentManifest {
                            if let attachment = AttachmentPayload.decode(message.payload) {
                                switch attachment.mediaType {
                                case .image:
                                    ChatImageView(
                                        jpeg: attachment.blob,
                                        onOpen: onPhotoTap
                                    )
                                case .audio:
                                    VoiceMemoPlayerView(
                                        messageKey: messageKey,
                                        blob: attachment.blob,
                                        durationMs: attachment.durationMs,
                                        playback: voicePlayback
                                    )
                                }
                                if !attachment.caption.isEmpty {
                                    MessageBodyText(
                                        text: attachment.caption,
                                        isOwn: isOwn,
                                        onStatus: onStatus
                                    )
                                }
                            } else {
                                Text("Unsupported attachment")
                            }
                        } else {
                            MessageBodyText(
                                text: String(data: message.payload, encoding: .utf8) ?? "",
                                isOwn: isOwn,
                                onStatus: onStatus
                            )
                        }
                        HStack(spacing: 5) {
                            Spacer(minLength: 0)
                            Text(timeLabel)
                                .font(.caption2)
                                .foregroundStyle(
                                    (isOwn ? Color.white : Color.primary).opacity(0.7)
                                )
                            if isOwn, let tick {
                                SignalTickView(status: tick, tint: .white)
                            }
                        }
                    }
                        .padding(10)
                        // Same as ChatView: composite the translucent contact
                        // tint over the system background so the lifted
                        // context-menu preview is opaque instead of letting
                        // neighbouring bubbles bleed through.
                        .background(
                            RoundedRectangle(cornerRadius: 18, style: .continuous)
                                .fill(Color(.systemBackground))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 18, style: .continuous)
                                        .fill(isOwn ? Color.accentColor : contactColor.opacity(0.24))
                                )
                        )
                        .foregroundStyle(isOwn ? Color.white : Color.primary)
                        .contentShape(
                            .contextMenuPreview,
                            RoundedRectangle(cornerRadius: 18, style: .continuous)
                        )
                        .contextMenu {
                            MessageActionsMenu(
                                canReply: canReply,
                                copyText: messageCopyText(message),
                                imageData: messageImageData(message),
                                ownReaction: reactions.first(where: { $0.reactedByOwnUser })?.emoji,
                                onReact: onReact,
                                onReply: onReply,
                                onCopy: {
                                    UIPasteboard.general.string = messageCopyText(message)
                                    onStatus("Copied")
                                },
                                onStatus: onStatus,
                                onInfo: { showInfo = true }
                            )
                        }
                    if !reactions.isEmpty {
                        ReactionPillRow(
                            reactions: reactions,
                            isOwn: isOwn,
                            onReact: onReactionDetails
                        )
                    }
                    // Set only for a message spliced in above content already
                    // here (core/src/late_arrival.rs). The bubble keeps the
                    // sender's time; this says when it reached us.
                    if let arrivalLabel {
                        Text(arrivalLabel)
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }
                if !isOwn { Spacer(minLength: 40) }
            }
            .padding(.vertical, 2)
            .sheet(isPresented: $showInfo) {
                MessageInfoSheet(rows: groupMessageInfoRows(
                    message: message,
                    isOwn: isOwn,
                    tick: tick,
                    arrival: try? AppStore.get().messageArrival(
                        chatId: message.chatId,
                        senderUserId: message.senderUserId,
                        lamport: message.lamport
                    ),
                    receiptState: (try? AppStore.get().groupReceiptState(
                        groupId: message.chatId,
                        authorUserId: message.senderUserId,
                        memberUserIds: (try? AppStore.get().getGroup(groupId: message.chatId))?.memberUserIds ?? []
                    )) ?? GroupReceiptState(members: []),
                    ownUserId: message.senderUserId,
                    senderName: { userId in
                        if let contact = try? AppStore.get().getContact(userId: userId) {
                            let name = coreContactDisplayName(contact: contact)
                            if !name.isEmpty { return name }
                        }
                        return formatUserId(userId: userId)
                    },
                    outboundExpiryMs: outboundExpiry,
                    senderDisplayId: isOwn ? nil : formatUserId(userId: message.senderUserId)
                ))
            }
        }
    }
}

private struct GroupDetailsSheet: View {
    let group: Group
    let identity: Identity
    let contacts: [Contact]
    @ObservedObject var connectivity: MeshConnectivityStatus
    let nowMs: Int64
    let nameForMember: (Data) -> String
    let isMuted: Bool
    let onMutedChange: (Bool) -> Void
    let onRename: (String) -> Bool
    let onAddMembers: ([Contact]) -> Bool
    let onDelete: () -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var showRename = false
    @State private var renameDraft = ""
    @State private var showAddMembers = false
    @State private var selectedMemberIds = Set<Data>()
    @State private var actionError: String?

    private var availableContacts: [Contact] {
        contacts
            .filter { !group.memberUserIds.contains($0.userId) }
            .sorted {
                coreContactDisplayName(contact: $0)
                    .localizedCaseInsensitiveCompare(coreContactDisplayName(contact: $1)) == .orderedAscending
            }
    }

    var body: some View {
        NavigationStack {
            List {
                Section("Group") {
                    LabeledContent("Name", value: group.name)
                    LabeledContent("Members", value: "\(group.memberUserIds.count)")
                    Toggle("Mute notifications", isOn: Binding(
                        get: { isMuted },
                        set: onMutedChange
                    ))
                    Button("Rename group") {
                        renameDraft = group.name
                        actionError = nil
                        showRename = true
                    }
                    Button("Add members") {
                        selectedMemberIds = []
                        actionError = nil
                        showAddMembers = true
                    }
                    .disabled(availableContacts.isEmpty)
                }
                Section("Members") {
                    ForEach(group.memberUserIds, id: \.self) { memberId in
                        let contactName = contacts.first(where: { $0.userId == memberId }).map {
                            coreContactDisplayName(contact: $0)
                        }.flatMap { $0.isEmpty ? nil : $0 }
                        let isUnknownMember = memberId != identity.userId && contactName == nil
                        HStack(spacing: 12) {
                            AvatarView(
                                userId: memberId,
                                name: isUnknownMember ? "" : nameForMember(memberId),
                                size: 36,
                                reachability: memberId == identity.userId
                                    ? nil
                                    : connectivity.level(for: memberId, nowMs: nowMs)
                            )
                            VStack(alignment: .leading, spacing: 2) {
                                Text(memberId == identity.userId ? "You" : nameForMember(memberId))
                                if isUnknownMember {
                                    Text(formatUserId(userId: memberId))
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                    }
                }
                Section {
                    Button("Leave / delete group", role: .destructive, action: onDelete)
                }
            }
            .navigationTitle("Details")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .sheet(isPresented: $showRename) {
            NavigationStack {
                Form {
                    TextField("Group name", text: $renameDraft)
                    if let actionError {
                        Text(actionError).foregroundStyle(.red)
                    }
                }
                .navigationTitle("Rename group")
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Cancel") { showRename = false }
                    }
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Rename") {
                            if onRename(renameDraft) {
                                showRename = false
                            } else {
                                actionError = "Couldn't rename the group. The change was not queued."
                            }
                        }
                        .disabled(
                            renameDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                || renameDraft.trimmingCharacters(in: .whitespacesAndNewlines) == group.name
                        )
                    }
                }
            }
        }
        .sheet(isPresented: $showAddMembers) {
            NavigationStack {
                List(availableContacts, id: \.userId) { contact in
                    let displayName = ChatListLogic.displayNameOrId(
                        name: coreContactDisplayName(contact: contact),
                        displayId: formatUserId(userId: contact.userId)
                    )
                    let isSelected = selectedMemberIds.contains(contact.userId)
                    Button {
                        if isSelected {
                            selectedMemberIds.remove(contact.userId)
                        } else {
                            selectedMemberIds.insert(contact.userId)
                        }
                    } label: {
                        HStack(spacing: 12) {
                            Image(systemName: isSelected
                                ? "checkmark.circle.fill" : "circle")
                            AvatarView(
                                userId: contact.userId,
                                name: coreContactDisplayName(contact: contact),
                                size: 36,
                                reachability: connectivity.level(for: contact.userId, nowMs: nowMs)
                            )
                            Text(displayName)
                        }
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(displayName)
                    .accessibilityValue(isSelected ? "Selected" : "Not selected")
                    .accessibilityAddTraits(isSelected ? .isSelected : [])
                }
                .overlay(alignment: .bottom) {
                    if let actionError {
                        Text(actionError)
                            .foregroundStyle(.red)
                            .padding()
                            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12))
                    }
                }
                .navigationTitle("Add members")
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Cancel") { showAddMembers = false }
                    }
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Add (\(selectedMemberIds.count))") {
                            let additions = availableContacts.filter { selectedMemberIds.contains($0.userId) }
                            if onAddMembers(additions) {
                                showAddMembers = false
                            } else {
                                actionError = "Couldn't add members. No invitations were queued."
                            }
                        }
                        .disabled(selectedMemberIds.isEmpty)
                    }
                }
            }
        }
    }
}

private extension StoredMessage {
    var stableGroupRowId: String {
        "\(UserIdHex.encode(senderUserId))-\(lamport)-\(kind)"
    }
}
