import XCTest
@testable import @MODULE@

final class CloudKitTests: XCTestCase {
    func testPrivateStoreRequiresBothAppIdentityAndApprovedAccess() throws {
        let denied = CloudKitPrivateDatabase(configuration: .init(
            expectedBundleIdentifier: "org.example.fixture", actualBundleIdentifier: nil, values: [:]
        ))
        XCTAssertThrowsError(try denied.containerIdentifier(approvedAccess: true))
        let matching = CloudKitPrivateDatabase(configuration: .init(
            expectedBundleIdentifier: "org.example.fixture", actualBundleIdentifier: "org.example.fixture", values: [:]
        ))
        XCTAssertThrowsError(try matching.containerIdentifier(approvedAccess: false))
        XCTAssertEqual(try matching.containerIdentifier(approvedAccess: true), CloudKitPrivateDatabase.containerIdentifier)
    }
}
