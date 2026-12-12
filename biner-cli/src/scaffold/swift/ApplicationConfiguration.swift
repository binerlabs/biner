import Foundation

struct ApplicationConfiguration {
    static let application = Self(
        expectedBundleIdentifier: "@BUNDLE_ID@",
        actualBundleIdentifier: Bundle.main.bundleIdentifier,
        values: Bundle.main.infoDictionary ?? [:]
    )

    let expectedBundleIdentifier: String
    let actualBundleIdentifier: String?
    let values: [String: Any]

    var hasExpectedIdentity: Bool { actualBundleIdentifier == expectedBundleIdentifier }

    func value(_ key: String) -> String? {
        guard hasExpectedIdentity,
              let value = values[key] as? String,
              !value.isEmpty,
              value == value.trimmingCharacters(in: .whitespacesAndNewlines),
              !value.contains("$("),
              !value.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains)
        else { return nil }
        return value
    }

    static func matchesPublicToken(_ value: String, prefix: String) -> Bool {
        guard let suffix = value.stripPrefix(prefix), !suffix.isEmpty else { return false }
        return suffix.utf8.allSatisfy {
            (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0)
        }
    }
}

private extension String {
    func stripPrefix(_ prefix: String) -> Substring? {
        hasPrefix(prefix) ? dropFirst(prefix.count) : nil
    }
}

enum IntegrationConfigurationError: Error, Equatable {
    case missingOrInvalidPublicConfiguration
    case notAuthorized
}
