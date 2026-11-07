import Foundation
import Security

/// The newest message threads and calls, as last loaded by the app, for the Recent Activity
/// widget. The app owns the data; the widget only renders this snapshot.
struct RecentActivity: Codable, Equatable, Sendable {
    struct Message: Codable, Equatable, Sendable, Identifiable {
        /// The conversation ID the app navigates to.
        let id: String
        let sender: String
        let preview: String
        let date: Date
        let unread: Bool
        /// A verification code in the latest incoming message, if it has one.
        let code: String?
        /// When the code stops being shown: its stated lifetime, otherwise a day after arrival.
        let codeExpires: Date?
    }

    struct Call: Codable, Equatable, Sendable, Identifiable {
        let id: UUID
        let number: String?
        /// The contact saved for the number on this iPhone.
        let name: String?
        let outcome: String
        let incoming: Bool
        let missed: Bool
        let date: Date
    }

    var messages: [Message]
    var calls: [Call]
    var unreadMessages: Int
}

struct RecentActivityRecord: Codable, Sendable {
    let activity: RecentActivity
    let savedAt: Date
}

/// Stores the snapshot as a keychain item in a group the app and widget extension share.
/// The signing profiles carry the team keychain group but no App Group, so the keychain is the
/// container both processes can reach. Readable after first unlock, so the widget renders
/// while the phone is locked.
enum RecentActivityStore {
    static let widgetKind = "RecentActivity"

    enum StoreError: LocalizedError {
        case missingAccessGroup
        case keychain(OSStatus)

        var errorDescription: String? {
            switch self {
            case .missingAccessGroup: "OpenU60SharedKeychainGroup is missing from Info.plist"
            case .keychain(let status): "Keychain error \(status)"
            }
        }
    }

    private static let service = "com.beexio.openu60.recent-activity"
    private static let account = "snapshot"

    private static func baseQuery() throws -> [String: Any] {
        guard let group = Bundle.main.object(forInfoDictionaryKey: "OpenU60SharedKeychainGroup") as? String,
              !group.isEmpty else { throw StoreError.missingAccessGroup }
        return [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecAttrAccessGroup as String: group,
        ]
    }

    static func save(_ activity: RecentActivity, at date: Date = .now) throws {
        let data = try JSONEncoder().encode(RecentActivityRecord(activity: activity, savedAt: date))
        let query = try baseQuery()
        let update: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlock,
        ]
        let status = SecItemUpdate(query as CFDictionary, update as CFDictionary)
        if status == errSecItemNotFound {
            let added = SecItemAdd(query.merging(update) { $1 } as CFDictionary, nil)
            guard added == errSecSuccess else { throw StoreError.keychain(added) }
        } else if status != errSecSuccess {
            throw StoreError.keychain(status)
        }
    }

    /// `nil` when the app has not published a snapshot yet.
    static func load() throws -> RecentActivityRecord? {
        var query = try baseQuery()
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else { throw StoreError.keychain(status) }
        return try JSONDecoder().decode(RecentActivityRecord.self, from: data)
    }
}

/// Links from the widget into the app.
enum OpenU60Link {
    static let scheme = "openu60"

    static func conversation(_ id: String) -> URL {
        var components = URLComponents()
        components.scheme = scheme
        components.host = "messages"
        components.path = "/" + id
        return components.url!
    }

    static let messages = URL(string: "openu60://messages")!
    static let callHistory = URL(string: "openu60://calls/history")!
}
