import RevenueCat

struct PurchaseOutcome: Equatable {
    let isActive: Bool
    let cancelled: Bool
}

@MainActor
protocol AppPurchasing {
    func isActive(entitlement: String) async throws -> Bool
    func purchase(offering: String, package: String, entitlement: String) async throws -> PurchaseOutcome
    func restore(entitlement: String) async throws -> Bool
}

@MainActor
struct RevenueCatPurchasing: AppPurchasing {
    private let purchases: Purchases

    static func start(configuration: ApplicationConfiguration, appUserID: String? = nil) throws -> Self {
        guard let key = configuration.value("REVENUECAT_API_KEY"),
              acceptsKey(key, simulatorDebug: supportsTestStore) else {
            throw IntegrationConfigurationError.missingOrInvalidPublicConfiguration
        }
        guard !Purchases.isConfigured else { throw CommerceError.alreadyConfigured }
        Purchases.logLevel = .warn
        return Self(purchases: Purchases.configure(withAPIKey: key, appUserID: appUserID))
    }

    static func acceptsKey(_ key: String, simulatorDebug: Bool) -> Bool {
        ApplicationConfiguration.matchesPublicToken(key, prefix: "appl_")
        || simulatorDebug && ApplicationConfiguration.matchesPublicToken(key, prefix: "test_")
    }

    private static var supportsTestStore: Bool {
        #if DEBUG && targetEnvironment(simulator)
        true
        #else
        false
        #endif
    }

    enum CommerceError: Error {
        case alreadyConfigured
        case packageUnavailable
    }

    func isActive(entitlement: String) async throws -> Bool {
        let info = try await purchases.customerInfo()
        return info.entitlements[entitlement]?.isActive == true
    }

    func purchase(offering: String, package: String, entitlement: String) async throws -> PurchaseOutcome {
        let offerings = try await purchases.offerings()
        guard let selected = offerings.all[offering]?.availablePackages.first(where: { $0.identifier == package }) else {
            throw CommerceError.packageUnavailable
        }
        let result = try await purchases.purchase(package: selected)
        return PurchaseOutcome(
            isActive: result.customerInfo.entitlements[entitlement]?.isActive == true,
            cancelled: result.userCancelled
        )
    }

    func restore(entitlement: String) async throws -> Bool {
        let info = try await purchases.restorePurchases()
        return info.entitlements[entitlement]?.isActive == true
    }
}
