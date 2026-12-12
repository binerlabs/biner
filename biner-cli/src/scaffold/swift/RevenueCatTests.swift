import XCTest
@testable import @MODULE@

final class RevenueCatTests: XCTestCase {
    @MainActor
    func testTestStoreIsLimitedToDebuggerSimulatorConfiguration() {
        XCTAssertFalse(RevenueCatPurchasing.acceptsKey("test_Fixture", simulatorDebug: false))
        XCTAssertTrue(RevenueCatPurchasing.acceptsKey("test_Fixture", simulatorDebug: true))
        XCTAssertFalse(RevenueCatPurchasing.acceptsKey("sk_Fixture", simulatorDebug: true))
        XCTAssertTrue(RevenueCatPurchasing.acceptsKey("appl_Fixture", simulatorDebug: false))
    }
}
