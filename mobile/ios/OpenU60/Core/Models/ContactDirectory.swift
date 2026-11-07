import Contacts
import OSLog

/// The iPhone's contacts, reduced to name and phone number, for showing names in place of
/// numbers and completing numbers as they are typed. Read-only; nothing leaves the phone.
@Observable @MainActor
final class ContactDirectory {
    static let shared = ContactDirectory()

    struct Entry: Identifiable, Hashable, Sendable {
        let id: String
        let contactID: String
        let name: String
        let number: String
        /// "mobile", "home" and the like, as the Contacts app labels the number.
        let label: String?
        let key: String
    }

    private(set) var entries: [Entry] = []
    /// False when the user declined Contacts access, so screens can point to Settings.
    private(set) var accessDenied = false
    private var names: [String: String] = [:]
    private var loaded = false
    @ObservationIgnored private var observer: NSObjectProtocol?
    private static let log = Logger(subsystem: "com.beexio.openu60", category: "Contacts")

    private init() {}

    /// Asks once for access, then loads, and reloads whenever Contacts change.
    func start() async {
        guard !loaded else { return }
        loaded = true
        let store = CNContactStore()
        switch CNContactStore.authorizationStatus(for: .contacts) {
        case .notDetermined:
            do {
                guard try await store.requestAccess(for: .contacts) else { accessDenied = true; return }
            } catch {
                Self.log.error("Contacts access failed: \(error.localizedDescription, privacy: .public)")
                return
            }
        case .denied, .restricted:
            accessDenied = true
            return
        default:
            break
        }
        observer = NotificationCenter.default.addObserver(forName: .CNContactStoreDidChange, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in await self?.reload() }
        }
        await reload()
    }

    private func reload() async {
        do {
            let entries = try await Task.detached(priority: .utility) { try Self.fetch() }.value
            self.entries = entries
            var names: [String: String] = [:]
            for entry in entries where names[entry.key] == nil { names[entry.key] = entry.name }
            self.names = names
        } catch {
            Self.log.error("Contacts not loaded: \(error.localizedDescription, privacy: .public)")
        }
    }

    private nonisolated static let unreachableLabels: Set<String> = [
        CNLabelPhoneNumberHomeFax, CNLabelPhoneNumberWorkFax, CNLabelPhoneNumberOtherFax, CNLabelPhoneNumberPager,
    ]

    private nonisolated static func fetch() throws -> [Entry] {
        let formatter = CNContactFormatter.descriptorForRequiredKeys(for: .fullName)
        let keys: [CNKeyDescriptor] = [formatter, CNContactPhoneNumbersKey as CNKeyDescriptor,
                                       CNContactOrganizationNameKey as CNKeyDescriptor]
        var entries: [Entry] = []
        try CNContactStore().enumerateContacts(with: CNContactFetchRequest(keysToFetch: keys)) { contact, _ in
            let fullName = CNContactFormatter.string(from: contact, style: .fullName) ?? ""
            let name = fullName.isEmpty ? contact.organizationName : fullName
            guard !name.isEmpty else { return }
            // Fax and pager numbers can neither take a call nor an SMS.
            for phone in contact.phoneNumbers where !unreachableLabels.contains(phone.label ?? "") {
                let number = phone.value.stringValue
                guard let key = key(number) else { continue }
                let label = phone.label.map { CNLabeledValue<CNPhoneNumber>.localizedString(forLabel: $0) }
                entries.append(Entry(id: "\(contact.identifier)|\(phone.identifier)", contactID: contact.identifier, name: name,
                                     number: number, label: label, key: key))
            }
        }
        return entries.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    /// The contact name for a number, matching however either side is written
    /// (+86 138 0013 8000, 13800138000, 010-12345678 and +86 10 1234 5678 all match).
    func name(for number: String?) -> String? {
        number.flatMap(Self.key).flatMap { names[$0] }
    }

    /// Contacts whose name or number contains what was typed, best first: numbers that start
    /// with the typed digits, then names that start with the text, then anything containing it.
    func suggestions(for text: String, limit: Int = 6) -> [Entry] {
        let query = text.trimmingCharacters(in: .whitespaces)
        guard !query.isEmpty else { return [] }
        let digits = query.filter(\.isNumber)
        let numeric = !digits.isEmpty && query.allSatisfy { $0.isNumber || "+-() ".contains($0) }
        func rank(_ entry: Entry) -> Int? {
            if numeric {
                let entryDigits = entry.number.filter(\.isNumber)
                if entryDigits.hasPrefix(digits) || entry.key.hasPrefix(digits) { return 0 }
                return entryDigits.contains(digits) ? 2 : nil
            }
            if entry.name.localizedCaseInsensitiveContains(query) {
                return entry.name.lowercased().hasPrefix(query.lowercased()) ? 1 : 2
            }
            return nil
        }
        return entries.compactMap { entry in rank(entry).map { (entry, $0) } }
            .sorted { $0.1 < $1.1 }
            .prefix(limit)
            .map(\.0)
    }

    /// Digits that identify a number regardless of formatting, international prefix or trunk
    /// zero: the last nine, which is unique within one person's contacts in practice; shorter
    /// service numbers (95508, 10086) are kept whole.
    nonisolated static func key(_ number: String) -> String? {
        var digits = number.filter { $0.isASCII && $0.isNumber }
        if digits.hasPrefix("00") { digits.removeFirst(2) }
        if digits.hasPrefix("86"), digits.count >= 12 { digits.removeFirst(2) }
        if digits.hasPrefix("0"), digits.count >= 10 { digits.removeFirst() }
        guard digits.count >= 3 else { return nil }
        return String(digits.suffix(9))
    }
}
