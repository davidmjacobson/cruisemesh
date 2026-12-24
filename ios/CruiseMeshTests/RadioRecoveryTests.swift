import CoreBluetooth
import XCTest
@testable import CruiseMesh

final class RadioRecoveryTests: XCTestCase {

    func testAirplaneModeDropsLinksButKeepsTheRegisteredService() {
        XCTAssertEqual(BleRadioChange(.poweredOff), .linksLost(serviceLost: false))
    }

    func testARadioResetAlsoLosesTheRegisteredService() {
        for state in [CBManagerState.resetting, .unauthorized, .unsupported] {
            XCTAssertEqual(BleRadioChange(state), .linksLost(serviceLost: true))
        }
    }

    func testAnUnknownStateNeverThrowsAwayRestoredLinks() {
        XCTAssertEqual(BleRadioChange(.unknown), .undecided)
        XCTAssertEqual(BleRadioChange(.poweredOn), .ready)
    }

    func testLanIsRebuiltAfterTimeAwayButNotAfterAGlance() {
        XCTAssertFalse(LanRecovery.shouldRebuild(awaySeconds: 2))
        XCTAssertTrue(LanRecovery.shouldRebuild(awaySeconds: 60))
        // The clock went back an hour at midnight, as it does on a crossing.
        XCTAssertTrue(LanRecovery.shouldRebuild(awaySeconds: -3_000))
    }

    func testLanRetriesSlowDownAndNeverStop() {
        XCTAssertEqual(LanRecovery.retryDelaySeconds(attempt: 0), 1)
        XCTAssertEqual(LanRecovery.retryDelaySeconds(attempt: 5), 60)
        XCTAssertEqual(LanRecovery.retryDelaySeconds(attempt: 500), 60)
    }
}
