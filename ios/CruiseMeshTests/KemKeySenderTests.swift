import XCTest
@testable import CruiseMesh

/// Hybrid post-quantum sealing on this shell: the key notice goes out once per
/// contact, the receiving store learns the key, and from then on core seals
/// every 1:1 envelope to that contact as a version-3 hybrid envelope.
///
/// Android twin: `KemKeySenderTest.kt`, case for case.
final class KemKeySenderTests: XCTestCase {
    private let hybridEnvelopeVersion: UInt8 = 3

    private func contact(for identity: Identity, name: String) -> Contact {
        Contact(
            userId: identity.userId,
            name: name,
            signPk: identity.signPk,
            agreePk: identity.agreePk,
            relayUrl: nil,
            relayToken: nil,
            nickname: nil
        )
    }

    func testAnnouncesOnceThenTheReceiverSealsHybrid() throws {
        let alice = generateIdentity()
        let bob = generateIdentity()
        let aliceStore = try MessageStore.open(path: ":memory:")
        let bobStore = try MessageStore.open(path: ":memory:")
        try aliceStore.upsertContact(contact: contact(for: bob, name: "Bob"))
        try bobStore.upsertContact(contact: contact(for: alice, name: "Alice"))

        var syncRequests = 0
        var sent: [Data] = []
        let told = KemKeySender.announceIfOwed(
            store: aliceStore,
            identity: alice,
            sendToUser: { recipient, _ in sent.append(recipient); return false },
            requestSync: { syncRequests += 1 },
            recordSeen: { _ in }
        )
        XCTAssertEqual(told, 1)
        XCTAssertEqual(syncRequests, 1)
        XCTAssertEqual(sent, [bob.userId])

        // Idempotent: a second pass tells nobody.
        XCTAssertEqual(
            KemKeySender.announceIfOwed(
                store: aliceStore,
                identity: alice,
                sendToUser: { _, _ in false },
                requestSync: {},
                recordSeen: { _ in }
            ),
            0
        )

        let bodies = try aliceStore
            .outboundEnvelopesAfter(chatId: bob.userId, senderUserId: alice.userId, afterLamport: 0)
            .map { try decodeExtendedMessageBody(bytes: openMessage(recipient: bob, sealed: $0.sealed).payload) }
        let notice = try XCTUnwrap(bodies.first { $0.kind == ProtocolKind.kemKey })
        let content = try decodeKemKeyContent(bytes: notice.content)
        XCTAssertEqual(content.kemPk, coreIdentityKemPublicKey(identity: alice))
        XCTAssertTrue(content.wantsYours, "Alice does not hold Bob's key yet, so she asks")

        XCTAssertTrue(try bobStore.applyContactKemKey(
            senderUserId: alice.userId,
            content: content,
            epochMs: notice.timestamp,
            nowMs: notice.timestamp
        ))
        XCTAssertNotNil(try bobStore.contactKemPublicKey(userId: alice.userId))

        let authored = try bobStore.authorPairwiseMessage(
            identity: bob,
            contact: contact(for: alice, name: "Alice"),
            kind: ProtocolKind.text,
            payload: Data("hello".utf8),
            replyToMsgId: nil,
            timestampMs: Int64(Date().timeIntervalSince1970 * 1000)
        )
        XCTAssertEqual(authored.envelope.sealed.first, hybridEnvelopeVersion)
        let opened = try openMessage(recipient: alice, sealed: authored.envelope.sealed)
        XCTAssertEqual(try decodeExtendedMessageBody(bytes: opened.payload).content, Data("hello".utf8))
    }

    func testAnIdentityWithoutAKemSeedAnnouncesNothing() throws {
        let fresh = generateIdentity()
        let legacy = Identity(
            userId: fresh.userId,
            signPk: fresh.signPk,
            signSk: fresh.signSk,
            agreePk: fresh.agreePk,
            agreeSk: fresh.agreeSk,
            kemSeed: nil
        )
        let store = try MessageStore.open(path: ":memory:")
        try store.upsertContact(contact: contact(for: generateIdentity(), name: "Bob"))
        XCTAssertEqual(
            KemKeySender.announceIfOwed(
                store: store,
                identity: legacy,
                sendToUser: { _, _ in false },
                requestSync: {},
                recordSeen: { _ in }
            ),
            0
        )
    }
}
