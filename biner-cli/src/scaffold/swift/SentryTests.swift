import XCTest
@testable import @MODULE@

final class SentryTests: XCTestCase {
    @MainActor
    func testDSNRejectsPrivateCredentialsAndInsecureTransport() {
        XCTAssertNil(SentryDiagnostics.publicDSN("https://public:secret@sentry.example.com/42"))
        XCTAssertNil(SentryDiagnostics.publicDSN("http://public@sentry.example.com/42"))
        XCTAssertNil(SentryDiagnostics.publicDSN("https://public@sentry.example.com/42?token=secret"))
        XCTAssertNotNil(SentryDiagnostics.publicDSN("https://public@sentry.example.com/42"))
    }
}
