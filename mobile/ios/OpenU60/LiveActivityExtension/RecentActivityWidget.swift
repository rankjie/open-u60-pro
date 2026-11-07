import SwiftUI
import WidgetKit

struct RecentActivityWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: RecentActivityStore.widgetKind, provider: RecentActivityProvider()) { entry in
            RecentActivityView(entry: entry)
                .containerBackground(.background, for: .widget)
        }
        .configurationDisplayName("Messages & Calls")
        .description("The newest U60 messages and calls.")
        // Home Screen sizes only: message text does not belong on the Lock Screen.
        .supportedFamilies([.systemSmall, .systemMedium, .systemLarge])
    }
}

struct RecentActivityEntry: TimelineEntry {
    let date: Date
    let record: RecentActivityRecord?
    let failure: String?
}

struct RecentActivityProvider: TimelineProvider {
    func placeholder(in context: Context) -> RecentActivityEntry {
        RecentActivityEntry(date: .now, record: RecentActivityRecord(activity: .sample, savedAt: .now), failure: nil)
    }

    func getSnapshot(in context: Context, completion: @escaping (RecentActivityEntry) -> Void) {
        completion(context.isPreview ? placeholder(in: context) : entry(at: .now))
    }

    /// The app reloads the timeline whenever it publishes. Later entries only retire expired
    /// codes and, at midnight, move timestamps from times to dates.
    func getTimeline(in context: Context, completion: @escaping (Timeline<RecentActivityEntry>) -> Void) {
        let now = Date.now
        let first = entry(at: now)
        let midnight = Calendar.current.startOfDay(for: now).addingTimeInterval(86_400)
        let expiries = first.record?.activity.messages.compactMap(\.codeExpires).filter { $0 > now && $0 < midnight } ?? []
        let entries = [first] + Set(expiries).sorted().map { RecentActivityEntry(date: $0, record: first.record, failure: first.failure) }
        completion(Timeline(entries: entries, policy: .after(midnight)))
    }

    private func entry(at date: Date) -> RecentActivityEntry {
        do {
            return RecentActivityEntry(date: date, record: try RecentActivityStore.load(), failure: nil)
        } catch {
            return RecentActivityEntry(date: date, record: nil, failure: error.localizedDescription)
        }
    }
}

// MARK: - Views

private struct RecentActivityView: View {
    let entry: RecentActivityEntry
    @Environment(\.widgetFamily) private var family

    var body: some View {
        if let activity = entry.record?.activity {
            switch family {
            case .systemSmall: SmallView(activity: activity, now: entry.date)
            case .systemMedium: MediumView(activity: activity, now: entry.date)
            default: LargeView(activity: activity, now: entry.date)
            }
        } else {
            VStack(spacing: 6) {
                Image(systemName: "message.badge").font(.title2).foregroundStyle(.secondary)
                Text(entry.failure ?? "Open OpenU60 once to show messages and calls")
                    .font(.caption).foregroundStyle(.secondary).multilineTextAlignment(.center)
            }
            .widgetURL(OpenU60Link.messages)
        }
    }
}

private struct SmallView: View {
    let activity: RecentActivity
    let now: Date

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            SectionHeader(title: "Messages", icon: "message.fill", count: activity.unreadMessages)
            if let message = activity.messages.first {
                VStack(alignment: .leading, spacing: 3) {
                    HStack(alignment: .firstTextBaseline) {
                        Text(message.sender).font(.subheadline.weight(.semibold)).lineLimit(1)
                        Spacer(minLength: 4)
                        Stamp(date: message.date, now: now)
                    }
                    if let code = message.freshCode(at: now) {
                        CodeChip(code: code)
                    }
                    Text(message.preview)
                        .font(.caption).foregroundStyle(.secondary)
                        .lineLimit(message.freshCode(at: now) == nil ? 4 : 2)
                        .privacySensitive()
                }
            } else {
                Empty(text: "No messages")
            }
            Spacer(minLength: 0)
            if let call = activity.calls.first {
                CallRow(call: call, now: now, compact: true)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .widgetURL(activity.messages.first.map { OpenU60Link.conversation($0.id) } ?? OpenU60Link.messages)
    }
}

private struct MediumView: View {
    let activity: RecentActivity
    let now: Date

    var body: some View {
        HStack(alignment: .top, spacing: 14) {
            VStack(alignment: .leading, spacing: 8) {
                SectionHeader(title: "Messages", icon: "message.fill", count: activity.unreadMessages)
                MessageList(messages: Array(activity.messages.prefix(2)), now: now)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            VStack(alignment: .leading, spacing: 8) {
                SectionHeader(title: "Calls", icon: "phone.fill", count: activity.calls.prefix(2).filter(\.missed).count)
                CallList(calls: Array(activity.calls.prefix(2)), now: now)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .frame(maxHeight: .infinity, alignment: .top)
    }
}

private struct LargeView: View {
    let activity: RecentActivity
    let now: Date

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionHeader(title: "Messages", icon: "message.fill", count: activity.unreadMessages)
            MessageList(messages: activity.messages, now: now)
            Divider()
            SectionHeader(title: "Calls", icon: "phone.fill", count: activity.calls.filter(\.missed).count)
            CallList(calls: activity.calls, now: now)
            Spacer(minLength: 0)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }
}

private struct MessageList: View {
    let messages: [RecentActivity.Message]
    let now: Date

    var body: some View {
        if messages.isEmpty {
            Empty(text: "No messages")
        } else {
            ForEach(messages) { message in
                Link(destination: OpenU60Link.conversation(message.id)) {
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(alignment: .firstTextBaseline, spacing: 4) {
                            if message.unread {
                                Circle().fill(.blue).frame(width: 6, height: 6).widgetAccentable()
                            }
                            Text(message.sender).font(.caption.weight(.semibold)).lineLimit(1)
                            Spacer(minLength: 4)
                            if let code = message.freshCode(at: now) {
                                CodeChip(code: code)
                            } else {
                                Stamp(date: message.date, now: now)
                            }
                        }
                        Text(message.preview)
                            .font(.caption2).foregroundStyle(.secondary).lineLimit(1)
                            .privacySensitive()
                    }
                }
            }
        }
    }
}

private struct CallList: View {
    let calls: [RecentActivity.Call]
    let now: Date

    var body: some View {
        if calls.isEmpty {
            Empty(text: "No calls")
        } else {
            ForEach(calls) { call in
                Link(destination: OpenU60Link.callHistory) {
                    CallRow(call: call, now: now, compact: false)
                }
            }
        }
    }
}

private struct CallRow: View {
    let call: RecentActivity.Call
    let now: Date
    let compact: Bool

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 4) {
            Image(systemName: call.incoming ? "phone.arrow.down.left" : "phone.arrow.up.right")
                .font(.caption2)
                .foregroundStyle(call.missed ? Color.red : Color.secondary)
            VStack(alignment: .leading, spacing: 1) {
                Text(call.name ?? call.number ?? "Unknown caller")
                    .font(.caption.weight(.medium)).lineLimit(1)
                    .foregroundStyle(call.missed ? Color.red : Color.primary)
                if !compact {
                    Text(call.outcome).font(.caption2).foregroundStyle(.secondary)
                }
            }
            Spacer(minLength: 4)
            Stamp(date: call.date, now: now)
        }
    }
}

private struct SectionHeader: View {
    let title: String
    let icon: String
    let count: Int

    var body: some View {
        HStack(spacing: 5) {
            Image(systemName: icon).foregroundStyle(.tint).widgetAccentable()
            Text(title)
            Spacer(minLength: 0)
            if count > 0 {
                Text("\(count)")
                    .font(.caption2.weight(.bold)).monospacedDigit()
                    .padding(.horizontal, 6).padding(.vertical, 1)
                    .background(.tint, in: Capsule())
                    .foregroundStyle(.white)
                    .widgetAccentable()
            }
        }
        .font(.caption.weight(.semibold))
        .foregroundStyle(.secondary)
    }
}

private struct CodeChip: View {
    let code: String

    var body: some View {
        Text(code)
            .font(.caption.weight(.bold).monospacedDigit())
            .padding(.horizontal, 6).padding(.vertical, 2)
            .background(.tint.opacity(0.15), in: Capsule())
            .foregroundStyle(.tint)
            .privacySensitive()
    }
}

/// Time of day for today, the date otherwise.
private struct Stamp: View {
    let date: Date
    let now: Date

    var body: some View {
        Text(Calendar.current.isDate(date, inSameDayAs: now)
             ? date.formatted(date: .omitted, time: .shortened)
             : date.formatted(.dateTime.month(.abbreviated).day()))
            .font(.caption2).monospacedDigit()
            .foregroundStyle(.secondary)
            .lineLimit(1)
    }
}

private struct Empty: View {
    let text: String
    var body: some View { Text(text).font(.caption).foregroundStyle(.tertiary) }
}

private extension RecentActivity.Message {
    func freshCode(at now: Date) -> String? {
        codeExpires.map { now < $0 } == true ? code : nil
    }
}

private extension RecentActivity {
    static let sample = RecentActivity(
        messages: [
            .init(id: "10086", sender: "10086", preview: "您的验证码是 482913，5 分钟内有效。", date: .now, unread: true, code: "482913",
                  codeExpires: .now.addingTimeInterval(300)),
            .init(id: "13800138000", sender: "13800138000", preview: "晚上到了给我打电话", date: .now.addingTimeInterval(-3_600), unread: false, code: nil, codeExpires: nil),
            .init(id: "95588", sender: "95588", preview: "您尾号 1234 的账户消费 58.00 元", date: .now.addingTimeInterval(-90_000), unread: false, code: nil, codeExpires: nil),
        ],
        calls: [
            .init(id: UUID(), number: "13800138000", name: nil, outcome: "Missed", incoming: true, missed: true, date: .now.addingTimeInterval(-600)),
            .init(id: UUID(), number: "10010", name: nil, outcome: "Outgoing", incoming: false, missed: false, date: .now.addingTimeInterval(-7_200)),
            .init(id: UUID(), number: "13900139000", name: nil, outcome: "Incoming", incoming: true, missed: false, date: .now.addingTimeInterval(-100_000)),
        ],
        unreadMessages: 1
    )
}
