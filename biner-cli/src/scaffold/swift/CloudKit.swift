import CloudKit

protocol PrivateCloudDatabase {
    func database(approvedAccess: Bool) throws -> CKDatabase
}

struct CloudKitPrivateDatabase: PrivateCloudDatabase {
    static let containerIdentifier = "@CONTAINER_ID@"
    let configuration: ApplicationConfiguration

    func database(approvedAccess: Bool) throws -> CKDatabase {
        let identifier = try containerIdentifier(approvedAccess: approvedAccess)
        return CKContainer(identifier: identifier).privateCloudDatabase
    }

    func containerIdentifier(approvedAccess: Bool) throws -> String {
        guard configuration.hasExpectedIdentity, approvedAccess else {
            throw IntegrationConfigurationError.notAuthorized
        }
        return Self.containerIdentifier
    }
}
