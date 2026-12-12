import XCTest
@testable import @MODULE@

final class ApplicationConfigurationTests: XCTestCase {
    func testBuildValuesRequireTheExactAppBundle() {
        let configuration = ApplicationConfiguration(
            expectedBundleIdentifier: "org.example.one",
            actualBundleIdentifier: "org.example.two",
            values: ["PUBLIC_VALUE": "approved-value"]
        )
        XCTAssertNil(configuration.value("PUBLIC_VALUE"))
    }

    func testUnresolvedBuildVariablesDoNotActivateServices() {
        let configuration = ApplicationConfiguration(
            expectedBundleIdentifier: "org.example.fixture",
            actualBundleIdentifier: "org.example.fixture",
            values: ["UNRESOLVED": "$(UNRESOLVED)", "RESOLVED": "approved-value"]
        )
        XCTAssertNil(configuration.value("UNRESOLVED"))
        XCTAssertEqual(configuration.value("RESOLVED"), "approved-value")
    }
}
