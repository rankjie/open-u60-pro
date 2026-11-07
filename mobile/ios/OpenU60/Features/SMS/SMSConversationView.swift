import SwiftUI

struct SMSConversationView: View {
    var viewModel: SMSViewModel
    let conversation: SMSConversation
    @State private var messageText = ""
    @State private var sendFailure: String?
    @FocusState private var messageFocused: Bool
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass

    private var messages: [SMSMessage] {
        viewModel.conversations.first(where: { $0.id == conversation.id })?.messages ?? conversation.messages
    }

    private var timeline: [MessageTimelineItem] {
        let messages = messages
        return messages.enumerated().map { index, message in
            let showDate = index == 0 || message.date.timeIntervalSince(messages[index - 1].date) > 300
                || !Calendar.autoupdatingCurrent.isDate(message.date, inSameDayAs: messages[index - 1].date)
            // The line is stated where it starts or changes, not under every bubble.
            let showsLine = showDate || message.line != messages[index - 1].line
            return MessageTimelineItem(message: message, showDate: showDate, showsLine: showsLine)
        }
    }

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 8) {
                    ForEach(timeline) { item in
                        if item.showDate {
                            Text(item.message.date.formatted(date: .abbreviated, time: .shortened))
                                .font(.caption2.weight(.medium))
                                .foregroundStyle(.secondary)
                                .padding(.top, 12)
                                .padding(.bottom, 6)
                                .frame(maxWidth: .infinity)
                        }
                        SMSBubbleView(message: item.message,
                                      isLatest: item.message.id == messages.last?.id,
                                      showsLine: item.showsLine,
                                      viewModel: viewModel)
                            .id(item.message.id)
                    }
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
            }
            // Lands on the newest message at first layout, unlike an onAppear scrollTo
            // that fires before the LazyVStack has materialized its rows.
            .defaultScrollAnchor(.bottom)
            .onChange(of: messages.count) {
                guard let lastId = messages.last?.id else { return }
                withAnimation {
                    proxy.scrollTo(lastId, anchor: .bottom)
                }
            }
        }
        .background(Color(.systemBackground))
        .safeAreaInset(edge: .bottom, spacing: 0) {
            VStack(spacing: 0) {
                if let sendFailure {
                    Label(sendFailure, systemImage: "exclamationmark.circle.fill")
                        .font(.footnote)
                        .foregroundStyle(.red)
                        .padding(.horizontal, 16)
                        .padding(.top, 8)
                }
                SMSInputBar(text: $messageText, isFocused: $messageFocused, isSending: viewModel.isSending) {
                    let text = messageText
                    guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
                    sendFailure = nil
                    Task {
                        // Only clear the field once the agent accepted it, so a failed send
                        // leaves the user's text intact to retry.
                        if await viewModel.sendSMS(to: conversation.number, message: text) {
                            if messageText == text { messageText = "" }
                        } else {
                            sendFailure = viewModel.error ?? "Message not sent"
                        }
                    }
                }
            }
            .legacyBarBackground()
        }
        .navigationTitle(conversation.displayName)
        .scrollDismissesKeyboard(.interactively)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar(horizontalSizeClass == .regular ? .automatic : .hidden, for: .tabBar)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                if messageFocused {
                    Button("Hide keyboard", systemImage: "keyboard.chevron.compact.down") {
                        messageFocused = false
                    }
                    .labelStyle(.iconOnly)
                    .accessibilityIdentifier("dismiss-keyboard")
                }
            }
            ToolbarItem(placement: .principal) {
                VStack(spacing: 2) {
                    ContactAvatar(number: conversation.number, name: conversation.brand, size: 28)
                    Text(conversation.displayName)
                        .font(.caption.weight(.medium))
                        .lineLimit(1)
                }
                .accessibilityElement(children: .combine)
            }
        }
        .task(id: messages.filter { $0.tag == .unread }.map(\.id)) {
            // Mark unread messages as read when conversation is opened
            let unreadIds = messages.filter { $0.tag == .unread }.map(\.id)
            await viewModel.markAsRead(ids: unreadIds)
        }
    }
}

private struct MessageTimelineItem: Identifiable {
    let message: SMSMessage
    let showDate: Bool
    let showsLine: Bool
    var id: Int { message.id }
}

// MARK: - Bubble View

private struct SMSBubbleView: View {
    let message: SMSMessage
    let isLatest: Bool
    let showsLine: Bool
    let viewModel: SMSViewModel

    private var isOutgoing: Bool { !message.tag.isIncoming }

    var body: some View {
        HStack {
            if isOutgoing { Spacer(minLength: 60) }

            VStack(alignment: isOutgoing ? .trailing : .leading, spacing: 2) {
                if let mms = message.mms {
                    MMSCard(mms: mms, viewModel: viewModel)
                } else if let code = message.verificationCode {
                    VerificationCodeCard(message: message, code: code)
                } else {
                    Text(message.content)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 10)
                        .background(isOutgoing ? Color.green : Color(.systemGray5), in: RoundedRectangle(cornerRadius: 18))
                        .foregroundStyle(isOutgoing ? .white : .primary)
                        .textSelection(.enabled)
                }

                HStack(spacing: 4) {
                    if showsLine, let line = message.line {
                        Text("\(isOutgoing ? "From" : "To") \(line.label)")
                            .foregroundStyle(.secondary)
                    }
                    if message.tag == .failed {
                        Image(systemName: "exclamationmark.circle.fill")
                            .foregroundStyle(.red)
                            .font(.caption2)
                            .accessibilityLabel("Not delivered")
                    }
                    if message.tag == .failed {
                        Text("Not Delivered").foregroundStyle(.red)
                    } else if message.tag == .draft {
                        Text("Draft").foregroundStyle(.secondary)
                    } else if isLatest && message.tag == .sent {
                        Text("Sent").foregroundStyle(.secondary)
                    }
                }
                .font(.caption2)
                .padding(.horizontal, 6)
            }

            if !isOutgoing { Spacer(minLength: 60) }
        }
    }
}

// MARK: - Verification code

/// An incoming message with a one-time code: the code large enough to read at a glance, one
/// copy button, how long it stays valid, then the message itself.
private struct VerificationCodeCard: View {
    let message: SMSMessage
    let code: VerificationCode

    var body: some View {
        CodeLifetimeReader(message: message, code: code) { expired in
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 6) {
                    Label("Verification code", systemImage: "key.fill")
                        .layoutPriority(1)
                    Spacer(minLength: 8)
                    CodeLifetimeLabel(message: message, code: code, expired: expired)
                }
                .font(.footnote.weight(.medium))
                .foregroundStyle(.secondary)

                HStack(alignment: .center, spacing: 12) {
                    Text(code.code)
                        .font(.system(size: 34, weight: .bold, design: .rounded).monospacedDigit())
                        .tracking(2)
                        .foregroundStyle(expired ? .secondary : .primary)
                        .lineLimit(1)
                        .minimumScaleFactor(0.6)
                        .textSelection(.enabled)
                        .accessibilityLabel(code.code.map(String.init).joined(separator: " "))
                    Spacer(minLength: 0)
                    CodeCopyButton(code: code.code, prominent: !expired)
                }

                Divider()

                Text(highlightedContent)
                    .font(.callout)
                    .textSelection(.enabled)
            }
            .padding(14)
            .frame(maxWidth: 420, alignment: .leading)
            .background(Color(.systemGray5), in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        }
    }

    /// The message with its code emphasised, so the source of the number is plain.
    private var highlightedContent: AttributedString {
        var text = AttributedString(message.content)
        if let range = text.range(of: code.code) {
            text[range].font = .callout.weight(.semibold)
            text[range].foregroundColor = .accentColor
        }
        return text
    }
}
