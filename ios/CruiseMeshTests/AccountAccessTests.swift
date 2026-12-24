import XCTest
@testable import CruiseMesh

/// A launch that cannot read the account must never be mistaken for a phone
/// that has none: the answer to the second is to create a new account over
/// the top of the first.
final class AccountAccessTests: XCTestCase {

    func testOnlyAnAbsentItemMeansThereIsNoAccount() {
        XCTAssertEqual(IdentityStore.classify(status: errSecItemNotFound, data: nil), .missing)
    }

    func testAPhoneNotYetUnlockedSinceRestartIsLockedNotMissing() {
        XCTAssertEqual(IdentityStore.classify(status: errSecInteractionNotAllowed, data: nil), .locked)
    }

    func testOtherKeychainErrorsAreFailuresNotMissing() {
        for status in [errSecNotAvailable, errSecIO, errSecInternalError] {
            XCTAssertEqual(IdentityStore.classify(status: status, data: nil), .failed(status))
        }
    }

    func testStoredIdentityRoundTrips() {
        let identity = generateIdentity()
        XCTAssertEqual(
            IdentityStore.classify(status: errSecSuccess, data: IdentityStore.encodeIdentity(identity)),
            .found(identity)
        )
    }

    func testUndecodableBytesAreKeptForInspection() {
        let bytes = Data([1, 2, 3])
        XCTAssertEqual(IdentityStore.classify(status: errSecSuccess, data: bytes), .unreadable(bytes))
    }

    func testOnlyADamagedDatabaseIsMovedAside() throws {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent(UUID().uuidString, isDirectory: true)
        // The directory does not exist yet: SQLite cannot open anything there.
        XCTAssertThrowsError(
            try MessageStore.open(path: directory.appendingPathComponent("messages.sqlite").path)
        ) { XCTAssertFalse(AppStore.shouldMoveAside(after: $0)) }

        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let damaged = directory.appendingPathComponent("damaged.sqlite")
        try Data(repeating: 0x5A, count: 8_192).write(to: damaged)
        XCTAssertThrowsError(try MessageStore.open(path: damaged.path)) {
            XCTAssertTrue(AppStore.shouldMoveAside(after: $0))
        }
    }
}
