import PostHog

@MainActor
protocol AnalyticsRecording {
    func record(_ approvedEvent: StaticString)
}

@MainActor
final class PostHogAnalytics: AnalyticsRecording {
    private let client: PostHogSDK
    private let consent: () -> Bool
    private var active = true
    private static var configured = false

    static func start(configuration: ApplicationConfiguration, consent: @escaping () -> Bool) throws -> PostHogAnalytics {
        guard consent(), !configured else { throw IntegrationConfigurationError.notAuthorized }
        guard let token = configuration.value("POSTHOG_API_KEY"),
              ApplicationConfiguration.matchesPublicToken(token, prefix: "phc_"),
              let host = ingestionHost(configuration.value("POSTHOG_HOST")) else {
            throw IntegrationConfigurationError.missingOrInvalidPublicConfiguration
        }
        let options = PostHogConfig(projectToken: token, host: host)
        options.captureApplicationLifecycleEvents = false
        options.captureScreenViews = false
        options.enableSwizzling = false
        options.capturePushNotificationSubscriptions = false
        options.capturePushNotificationOpened = false
        options.preloadFeatureFlags = false
        options.sendFeatureFlagEvent = false
        options.personProfiles = .never
        options.sessionReplay = false
        options.surveys = false
        options.errorTrackingConfig.autoCapture = false
        options.persistOptOut = false
        let client = PostHogSDK.with(options)
        configured = true
        return PostHogAnalytics(client: client, consent: consent)
    }

    private init(client: PostHogSDK, consent: @escaping () -> Bool) {
        self.client = client
        self.consent = consent
    }

    func record(_ approvedEvent: StaticString) {
        guard active, consent() else { return }
        let event = approvedEvent.description
        guard event.wholeMatch(of: #/[a-z][a-z0-9_]{0,63}/#) != nil else { return }
        client.capture(event)
    }

    // Call immediately if consent is withdrawn; do not start again without consent.
    func stop() {
        guard active else { return }
        active = false
        client.optOut()
        client.close()
        Self.configured = false
    }

    static func ingestionHost(_ raw: String?) -> String? {
        switch raw {
        case "https://us.i.posthog.com", "https://eu.i.posthog.com": raw
        default: nil
        }
    }
}
