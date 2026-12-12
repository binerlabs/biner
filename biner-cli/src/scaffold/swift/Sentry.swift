import Foundation
import Sentry

@MainActor
protocol DiagnosticsRecording {
    func record(_ approvedCode: StaticString)
}

@MainActor
final class SentryDiagnostics: DiagnosticsRecording {
    private let consent: () -> Bool
    private var active = true
    private static var configured = false

    static func start(configuration: ApplicationConfiguration, consent: @escaping () -> Bool) throws -> SentryDiagnostics {
        guard consent(), !configured, !SentrySDK.isEnabled else { throw IntegrationConfigurationError.notAuthorized }
        guard let dsn = publicDSN(configuration.value("SENTRY_DSN")),
              let version = configuration.value("CFBundleShortVersionString"),
              let build = configuration.value("CFBundleVersion") else {
            throw IntegrationConfigurationError.missingOrInvalidPublicConfiguration
        }
        let release = "\(configuration.expectedBundleIdentifier)@\(version)+\(build)"
        SentrySDK.start { options in
            options.dsn = dsn
            options.releaseName = release
            options.dist = build
            #if DEBUG
            options.environment = "development"
            #else
            options.environment = "production"
            #endif
            options.sendDefaultPii = false
            options.enableCrashHandler = false
            options.enableAutoSessionTracking = false
            options.enableAppHangTracking = false
            options.enableAppHangTrackingV2 = false
            options.enableSwizzling = false
            options.enableNetworkBreadcrumbs = false
            options.attachStacktrace = false
            options.attachScreenshot = false
            options.attachViewHierarchy = false
            options.maxBreadcrumbs = 0
            options.tracesSampleRate = 0
            options.shutdownTimeInterval = 0
        }
        configured = true
        return SentryDiagnostics(consent: consent)
    }

    private init(consent: @escaping () -> Bool) { self.consent = consent }

    func record(_ approvedCode: StaticString) {
        guard active, consent() else { return }
        let code = approvedCode.description
        guard code.wholeMatch(of: #/[a-z][a-z0-9_]{0,63}/#) != nil else { return }
        SentrySDK.capture(message: code)
    }

    // Call immediately if consent is withdrawn; do not start again without consent.
    func stop() {
        guard active else { return }
        active = false
        SentrySDK.close()
        Self.configured = false
    }

    static func publicDSN(_ value: String?) -> String? {
        guard let value,
              let url = URLComponents(string: value),
              url.scheme == "https", let host = url.host, host.contains("."),
              let key = url.user, ApplicationConfiguration.matchesPublicToken(key, prefix: ""),
              url.password == nil, url.query == nil, url.fragment == nil,
              let project = url.path.split(separator: "/").last, !project.isEmpty,
              project.utf8.allSatisfy({ (48...57).contains($0) }) else { return nil }
        return value
    }
}
