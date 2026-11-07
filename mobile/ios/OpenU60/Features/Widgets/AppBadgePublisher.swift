import OSLog
import SwiftUI
import UserNotifications

/// Missed calls count as new until Call History is opened, as in the Phone app.
enum MissedCalls {
    static let seenKey = "missed_calls_seen_at"

    static func unseen(in items: [CallRecordingItem], seenAt: Double) -> Int {
        items.reduce(0) { $0 + ($1.recording.isMissed && $1.recording.date.timeIntervalSince1970 > seenAt ? 1 : 0) }
    }
}

/// Keeps the app icon badge at unread messages plus unseen missed calls. A view of its own, so
/// reading the inbox and history here does not invalidate the tab view.
struct AppBadgePublisher: View {
    let messages: SMSViewModel
    let recordings: CallRecordingLibrary
    @AppStorage(MissedCalls.seenKey) private var missedCallsSeenAt = 0.0

    private static let log = Logger(subsystem: "com.beexio.openu60", category: "AppBadge")

    var body: some View {
        Color.clear
            .onAppear {
                // Calls missed before the badge existed are not news.
                if missedCallsSeenAt == 0 { missedCallsSeenAt = Date.now.timeIntervalSince1970 }
            }
            .onChange(of: count, initial: true) { _, count in
                Task {
                    do {
                        try await UNUserNotificationCenter.current().setBadgeCount(count)
                    } catch {
                        Self.log.error("Badge not set: \(error.localizedDescription, privacy: .public)")
                    }
                }
            }
    }

    private var count: Int {
        messages.unreadCount + MissedCalls.unseen(in: recordings.items, seenAt: missedCallsSeenAt)
    }
}
