import SwiftUI

/// One incoming message that carries a verification code.
struct CodeEntry: Identifiable {
    let message: SMSMessage
    let code: VerificationCode
    let sender: String
    let conversationID: String
    var id: Int { message.id }

    /// Every code in the inbox, newest first, matching the search text when there is one.
    static func all(in messages: [SMSMessage], matching query: String) -> [CodeEntry] {
        messages.compactMap { message -> CodeEntry? in
            guard let code = message.verificationCode else { return nil }
            let sender = SMSParser.senderBrand(in: message.content) ?? message.number
            guard query.isEmpty || sender.localizedCaseInsensitiveContains(query)
                    || message.number.localizedCaseInsensitiveContains(query)
                    || message.content.localizedCaseInsensitiveContains(query) else { return nil }
            return CodeEntry(message: message, code: code, sender: sender,
                             conversationID: SMSParser.normalizeNumber(message.number))
        }
        .sorted { $0.message.date == $1.message.date ? $0.id > $1.id : $0.message.date > $1.message.date }
    }
}

/// Codes grouped by when they arrived: Today, Yesterday, the previous seven days, then by month.
struct CodePeriod: Identifiable {
    let title: String
    /// Today and Yesterday rows show the time alone; older rows show the date too.
    let showsDate: Bool
    var entries: [CodeEntry]
    var id: String { title }

    static func group(_ entries: [CodeEntry], now: Date) -> [CodePeriod] {
        let calendar = Calendar.autoupdatingCurrent
        let today = calendar.startOfDay(for: now)
        var periods: [CodePeriod] = []
        for entry in entries {
            let day = calendar.startOfDay(for: entry.message.date)
            let days = calendar.dateComponents([.day], from: day, to: today).day ?? 0
            let (title, showsDate): (String, Bool) = switch days {
            case ...0: (String(localized: "Today"), false)
            case 1: (String(localized: "Yesterday"), false)
            case 2..<7: (String(localized: "Previous 7 Days"), true)
            default: (entry.message.date.formatted(.dateTime.year().month(.wide)), true)
            }
            if periods.last?.title == title {
                periods[periods.count - 1].entries.append(entry)
            } else {
                periods.append(CodePeriod(title: title, showsDate: showsDate, entries: [entry]))
            }
        }
        return periods
    }
}

struct CodeRow: View {
    let entry: CodeEntry
    let showsDate: Bool
    let onCopy: () -> Void

    var body: some View {
        CodeLifetimeReader(message: entry.message, code: entry.code) { expired in
            HStack(alignment: .center, spacing: 12) {
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        if entry.message.tag == .unread {
                            Text("New")
                                .font(.caption2.weight(.bold))
                                .padding(.horizontal, 6).padding(.vertical, 1)
                                .background(.blue, in: Capsule())
                                .foregroundStyle(.white)
                        }
                        Text(entry.sender).font(.subheadline.weight(.semibold)).lineLimit(1)
                        Text(showsDate
                             ? entry.message.date.formatted(.dateTime.month(.abbreviated).day().hour().minute())
                             : entry.message.date.formatted(date: .omitted, time: .shortened))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    Text(entry.code.code)
                        .font(.system(.title, design: .rounded).weight(.bold).monospacedDigit())
                        .tracking(1.5)
                        .foregroundStyle(expired ? .secondary : .primary)
                        .lineLimit(1)
                        .minimumScaleFactor(0.6)
                        .accessibilityLabel(entry.code.code.map(String.init).joined(separator: " "))
                    CodeLifetimeLabel(message: entry.message, code: entry.code, expired: expired)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 8)
                CodeCopyButton(code: entry.code.code, prominent: !expired, compact: true, onCopy: onCopy)
            }
            .padding(.vertical, 2)
        }
    }
}
