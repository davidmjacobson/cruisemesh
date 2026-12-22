import Foundation
import os

/// Messages somebody wrote while the person they are for was out of reach
/// (Android `NewMail.kt` twin). Core holds a reconnect's full exchange back
/// for up to a minute; these go across at once. When to is core's call
/// (`note_new_mail` in `spray_policy.rs`); this only turns the answer into
/// frames.
enum NewMail {
    private static let log = Logger(subsystem: "com.cruisemesh", category: "NewMail")

    /// `acknowledgedThrough` is the last message of ours the contact confirmed.
    static func noteDirect(contactUserId: Data, acknowledgedThrough: UInt64) {
        SprayPolicy.noteNewMail(
            peerUserId: contactUserId, chatId: contactUserId, afterLamport: acknowledgedThrough
        )
    }

    /// Members in reach just received the message itself, so only the others
    /// are owed it.
    static func noteGroup(groupId: Data, memberUserIds: [Data], ownUserId: Data, lamport: UInt64) {
        for member in memberUserIds where member != ownUserId && MeshRouter.routeFor(userId: member) == nil {
            SprayPolicy.noteNewMail(peerUserId: member, chatId: groupId, afterLamport: lamport - 1)
        }
    }

    /// Sends `peerUserId` what is waiting for them on `address`.
    static func handOver(store: MessageStore, ownUserId: Data, peerUserId: Data, address: String) {
        for mail in SprayPolicy.takeNewMail(peerUserId: peerUserId, address: address) {
            var bytes = 0
            do {
                let confirmed = mail.chatId == peerUserId
                    ? try store.receiptThrough(
                        chatId: peerUserId, senderUserId: ownUserId, receiptType: ReceiptType.delivered
                    )
                    : try store.groupReceiptThrough(
                        groupId: mail.chatId, authorUserId: ownUserId,
                        memberUserId: peerUserId, receiptType: ReceiptType.delivered
                    )
                let waiting = try store.outboundEnvelopesAfter(
                    chatId: mail.chatId,
                    senderUserId: ownUserId,
                    afterLamport: max(mail.afterLamport, confirmed)
                )
                for envelope in waiting {
                    let frame = encodeOutboundEnvelopeFrame(envelope)
                    guard MeshRouter.sendToUserId(userId: peerUserId, frame: frame) else {
                        SprayPolicy.noteNewMail(
                            peerUserId: peerUserId, chatId: mail.chatId, afterLamport: envelope.lamport - 1
                        )
                        break
                    }
                    bytes += frame.count
                }
            } catch {
                // Still queued; the exchange core is holding back will offer it.
                log.warning("Could not hand over waiting messages: \(error.localizedDescription, privacy: .public)")
            }
            SprayPolicy.noteBytesQueued(address: address, bytes: bytes)
        }
    }
}
