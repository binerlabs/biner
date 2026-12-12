import XCTest
@testable import @MODULE@

final class PostHogTests: XCTestCase {
    @MainActor
    func testIngestionRegionMustBeExplicitAndUnmodified() {
        XCTAssertNil(PostHogAnalytics.ingestionHost(nil))
        XCTAssertNil(PostHogAnalytics.ingestionHost("https://us.i.posthog.com@other.example.com"))
        XCTAssertNil(PostHogAnalytics.ingestionHost("http://us.i.posthog.com"))
        XCTAssertEqual(PostHogAnalytics.ingestionHost("https://eu.i.posthog.com"), "https://eu.i.posthog.com")
    }
}
