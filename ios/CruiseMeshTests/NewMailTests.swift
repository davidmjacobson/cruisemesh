import XCTest
@testable import CruiseMesh

/// Android `NewMailTest.kt` twin.
final class NewMailTests: XCTestCase {
    private let me = generateIdentity()
    private let friend = generateIdentity()
    private var store: MessageStore!
    private var sent: [String] = []

    override func setUpWithError() throws {
        store = try MessageStore.open(path: ":memory:")
        MeshRouter.reset()
        SprayPolicy.reset()
    }

    override func tearDown() {
        MeshRouter.reset()
        MeshRouter.unregisterCentral()
        SprayPolicy.reset()
        super.tearDown()
    }

    private func write(_ text: String) {
        let contact = Contact(
            userId: friend.userId, name: "Friend", signPk: friend.signPk, agreePk: friend.agreePk,
            relayUrl: nil, relayToken: nil
        )
        RealMeshSender(store: store, identity: me).sendText(contact: contact, text: text)
    }

    private func connect(_ identity: Identity, address: String) {
        MeshRouter.registerCentral { [weak self] to, _ in self?.sent.append(to) }
        MeshRouter.onConnected(address: address, transport: .central)
        _ = MeshRouter.onHello(address: address, userId: identity.userId)
    }

    private func handOver() {
        NewMail.handOver(store: store, ownUserId: me.userId, peerUserId: friend.userId, address: "LINK")
    }

    func testMessagesWrittenWhileApartCrossOnceOnTheNextConnection() {
        write("one")
        write("two")
        connect(friend, address: "LINK")
        handOver()
        XCTAssertEqual(sent, ["LINK", "LINK"])
        handOver()
        XCTAssertEqual(sent.count, 2, "a flapping link must not replay them")
    }

    func testMessagesTheFriendConfirmedAreNotSentAgain() throws {
        write("one")
        try store.recordReceipt(
            chatId: friend.userId, senderUserId: me.userId, receiptType: ReceiptType.delivered,
            throughLamport: 1, viaTransport: nil, receivedAtMs: 0
        )
        connect(friend, address: "LINK")
        handOver()
        XCTAssertTrue(sent.isEmpty)
    }

    func testMailThatCannotBeSentIsKeptForTheNextConnection() {
        write("one")
        handOver()
        connect(friend, address: "LINK")
        handOver()
        XCTAssertEqual(sent.count, 1)
    }

    func testAGroupMessageIsOwedOnlyToMembersOutOfReach() {
        let near = generateIdentity()
        connect(near, address: "NEAR")
        NewMail.noteGroup(
            groupId: Data(repeating: 9, count: 16),
            memberUserIds: [me.userId, near.userId, friend.userId],
            ownUserId: me.userId,
            lamport: 5
        )
        XCTAssertTrue(SprayPolicy.takeNewMail(peerUserId: near.userId, address: "NEAR").isEmpty)
        XCTAssertTrue(SprayPolicy.takeNewMail(peerUserId: me.userId, address: "LINK").isEmpty)
        XCTAssertEqual(SprayPolicy.takeNewMail(peerUserId: friend.userId, address: "LINK").map(\.afterLamport), [4])
    }
}
