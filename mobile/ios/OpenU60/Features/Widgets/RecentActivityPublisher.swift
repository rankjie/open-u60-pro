import OSLog
import SwiftUI
import WidgetKit

/// Publishes the newest threads and calls to the Recent Activity widget whenever they change.
/// A view of its own, so reading the inbox and history here does not invalidate the tab view.
struct RecentActivityPublisher: View {
    let messages: SMSViewModel
    let recordings: CallRecordingLibrary

    private static let rows = 3
    private static let log = Logger(subsystem: "com.beexio.openu60", category: "RecentActivity")

    var body: some View {
        Color.clear
            .task(id: activity) {
                let snapshot = activity
                await Task.detached(priority: .utility) {
                    do {
                        try RecentActivityStore.save(snapshot)
                        WidgetCenter.shared.reloadTimelines(ofKind: RecentActivityStore.widgetKind)
                    } catch {
                        Self.log.error("Recent activity not published: \(error.localizedDescription, privacy: .public)")
                    }
                }.value
            }
    }

    private var activity: RecentActivity {
        let threads = messages.conversations.sorted { $0.latestTime > $1.latestTime }.prefix(Self.rows)
        let calls = recordings.items.map(\.recording).sorted { $0.startedAt > $1.startedAt }.prefix(Self.rows)
        return RecentActivity(
            messages: threads.map { thread in
                let latest = thread.messages.last
                let code = latest?.verificationCode
                return .init(
                    id: thread.id,
                    sender: thread.displayName,
                    preview: thread.preview,
                    date: thread.latestTime,
                    unread: thread.unreadCount > 0,
                    code: code?.code,
                    codeExpires: code.flatMap { code in latest?.codeExpiry(code) }
                )
            },
            calls: calls.map { call in
                .init(id: call.id, number: call.number, name: call.contactName, outcome: call.outcome,
                      incoming: call.direction == "incoming", missed: call.isMissed, date: call.date)
            },
            unreadMessages: messages.unreadCount
        )
    }
}
