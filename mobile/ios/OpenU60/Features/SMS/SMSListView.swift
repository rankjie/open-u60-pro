import SwiftUI

struct SMSListView: View {
    @Environment(SMSNotificationManager.self) private var notifications
    @Environment(\.scenePhase) private var scenePhase
    var viewModel: SMSViewModel
    let client: AgentClient
    let authManager: AuthManager
    /// Owned by the tab container so Home can open a thread directly.
    @Binding var messagePath: [String]
    @State private var showCompose = false
    @State private var searchText = ""
    /// Codes first: reading a code is what Messages is opened for most.
    @State private var tab: Tab = .codes
    @State private var isVisible = false

    fileprivate enum Tab: Hashable { case codes, all }

    /// Reference point every row's relative timestamp is measured from.
    @State private var now = Date()

    @Environment(\.horizontalSizeClass) private var horizontalSizeClass

    var body: some View {
        if horizontalSizeClass == .regular {
            // The unfolded Duo and iPad keep the thread list beside the open conversation.
            NavigationSplitView {
                inbox
            } detail: {
                if let route = messagePath.last,
                   let conversation = MessageRoute.conversation(for: route, in: viewModel.conversations) {
                    NavigationStack {
                        SMSConversationView(viewModel: viewModel, conversation: conversation)
                            .toolbar { inboxActions }
                    }
                    .id(conversation.id)
                } else {
                    NavigationStack {
                        ContentUnavailableView("No conversation selected", systemImage: "message")
                            .toolbar { inboxActions }
                    }
                }
            }
        } else {
            NavigationStack(path: $messagePath) {
                inbox.toolbar { inboxActions }.navigationDestination(for: String.self) { route in
                    if let conversation = MessageRoute.conversation(for: route, in: viewModel.conversations) {
                        SMSConversationView(viewModel: viewModel, conversation: conversation)
                    }
                }
            }
        }
    }

    /// Declared on the detail column in a split view: only that column's items join the
    /// Duo's side bar, where the tabs already are.
    @ToolbarContentBuilder
    private var inboxActions: some ToolbarContent {
        ToolbarItem(placement: .topBarLeading) {
            NavigationLink {
                MessageSettingsView(client: client, authManager: authManager)
            } label: {
                Label("Message settings", systemImage: "gearshape")
            }
            .labelStyle(.iconOnly)
        }
        ToolbarItem(placement: .primaryAction) {
            Button("New Message", systemImage: "square.and.pencil") { showCompose = true }
                .accessibilityIdentifier("sms-compose")
        }
    }

    private var selection: Binding<String?> {
        Binding(get: { messagePath.last }, set: { messagePath = $0.map { [$0] } ?? [] })
    }

    private var inbox: some View {
        let query = searchText.trimmingCharacters(in: .whitespacesAndNewlines)
        let entries = CodeEntry.all(in: viewModel.allMessages, matching: query)
        let conversations = filteredConversations(matching: query)
        // Pages, so a horizontal swipe moves between Codes and All as well as the segments.
        return TabView(selection: $tab) {
            codeList(entries)
                .overlay {
                    if entries.isEmpty && !viewModel.conversations.isEmpty {
                        if query.isEmpty {
                            ContentUnavailableView("No Codes", systemImage: "key")
                        } else {
                            ContentUnavailableView.search(text: searchText)
                        }
                    }
                }
                .tag(Tab.codes)
            threadList(conversations)
                .overlay {
                    if conversations.isEmpty && !query.isEmpty {
                        ContentUnavailableView.search(text: searchText)
                    }
                }
                .tag(Tab.all)
        }
        .tabViewStyle(.page(indexDisplayMode: .never))
        .navigationTitle("Messages")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .principal) {
                InboxTabPicker(tab: $tab, unreadCodes: viewModel.unreadCodeCount, unreadAll: viewModel.unreadCount)
                    .accessibilityIdentifier("sms-tab")
            }
        }
        .searchable(text: $searchText, prompt: "Search messages")
        .refreshable { await viewModel.refresh() }
        .overlay {
            if viewModel.isLoading && viewModel.conversations.isEmpty {
                ProgressView()
            } else if !viewModel.isLoading && viewModel.conversations.isEmpty && viewModel.error == nil {
                ContentUnavailableView(
                    "No Messages",
                    systemImage: "message",
                    description: Text("SMS messages will appear here")
                )
            }
        }
        .sheet(isPresented: $showCompose) {
            SMSComposeView(viewModel: viewModel) { number in
                let id = SMSParser.normalizeNumber(number)
                if viewModel.conversations.contains(where: { $0.id == id }) { messagePath = [id] }
            }
        }
        .onAppear {
            isVisible = true
            now = Date()
        }
        .onDisappear {
            isVisible = false
        }
        .task(id: isVisible && scenePhase == .active) {
            guard isVisible && scenePhase == .active else { return }
            now = Date()
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(30)) } catch { return }
                now = Date()
            }
        }
        .task(id: notifications.openRevision) {
            if let id = notifications.takeOpenMessageID(), let messageID = Int(id),
               let conversation = viewModel.conversations.first(where: { $0.messages.contains { $0.id == messageID } }) {
                messagePath = [conversation.id]
            }
        }
    }

    private func filteredConversations(matching query: String) -> [SMSConversation] {
        guard !query.isEmpty else { return viewModel.conversations }
        return viewModel.conversations.filter { conversation in
            conversation.number.localizedCaseInsensitiveContains(query)
                || conversation.senderName?.localizedCaseInsensitiveContains(query) == true
                || conversation.messages.contains { $0.content.localizedCaseInsensitiveContains(query) }
        }
    }

    /// Selection drives the split view only; on a phone a selection binding would swallow
    /// the row tap instead of pushing the conversation.
    private var listSelection: Binding<String?>? { horizontalSizeClass == .regular ? selection : nil }

    @ViewBuilder
    private var storageWarningSection: some View {
        let cap = viewModel.capacity
        if cap.isNVFull || cap.isNVNearlyFull {
            Section {
                HStack(alignment: .top, spacing: 10) {
                    Image(systemName: cap.isNVFull ? "exclamationmark.triangle.fill" : "exclamationmark.circle.fill")
                        .foregroundStyle(cap.isNVFull ? .red : .orange)
                        .imageScale(.medium)
                        .padding(.top, 2)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(cap.isNVFull
                             ? "Router SMS storage full (\(cap.nvUsed)/\(cap.nvTotal))"
                             : "Router SMS storage nearly full (\(cap.nvUsed)/\(cap.nvTotal))")
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(cap.isNVFull ? .red : .orange)
                        Text(cap.isNVFull
                             ? "New SMS messages are rejected by the U60 until old messages are deleted."
                             : "Delete old messages soon — the U60 stops receiving SMS when full.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
                .padding(.vertical, 4)
            }
        }
    }

    private func threadList(_ conversations: [SMSConversation]) -> some View {
        List(selection: listSelection) {
            storageWarningSection

            if let error = viewModel.error {
                Section {
                    Text(error)
                        .foregroundStyle(.red)
                        .font(.caption)
                }
            }

            Section {
                let showsLine = viewModel.showsLine
                ForEach(conversations) { conversation in
                    NavigationLink(value: conversation.id) {
                        SMSConversationRow(conversation: conversation, now: now, showsLine: showsLine)
                    }
                    // A long press, not a swipe: horizontal swipes page between Codes and All.
                    .contextMenu {
                        Button("Delete", systemImage: "trash", role: .destructive) {
                            Task { await viewModel.deleteConversation(conversation) }
                        }
                    }
                    .listRowInsets(EdgeInsets(top: 10, leading: 8, bottom: 10, trailing: 16))
                    .alignmentGuide(.listRowSeparatorLeading) { _ in 72 }
                    .listRowBackground(conversation.unreadCount > 0 ? Color.blue.opacity(0.08) : nil)
                }
            }
        }
        .listStyle(.plain)
        .animation(.default, value: conversations.map(\.id))
    }

    private func codeList(_ entries: [CodeEntry]) -> some View {
        List(selection: listSelection) {
            storageWarningSection

            if let error = viewModel.error {
                Section { Text(error).foregroundStyle(.red).font(.caption) }
            }
            ForEach(CodePeriod.group(entries, now: now)) { period in
                Section(period.title) {
                    ForEach(period.entries) { entry in
                        NavigationLink(value: entry.route) {
                            CodeRow(entry: entry, showsDate: period.showsDate) {
                                // Copying the code is reading the message.
                                if entry.message.tag == .unread {
                                    Task { await viewModel.markAsRead(ids: [entry.message.id]) }
                                }
                            }
                        }
                        .listRowBackground(entry.message.tag == .unread ? Color.blue.opacity(0.08) : nil)
                    }
                }
            }
        }
        .listStyle(.plain)
        .animation(.default, value: entries.map(\.id))
    }
}

// MARK: - Tabs

/// Codes / All with unread badges, which a segmented picker cannot draw.
private struct InboxTabPicker: View {
    @Binding var tab: SMSListView.Tab
    let unreadCodes: Int
    let unreadAll: Int
    @Namespace private var selection

    var body: some View {
        HStack(spacing: 2) {
            segment(.codes, title: "Codes", unread: unreadCodes)
            segment(.all, title: "All", unread: unreadAll)
        }
        .padding(3)
        .glassSurface(Capsule())
    }

    private func segment(_ value: SMSListView.Tab, title: LocalizedStringKey, unread: Int) -> some View {
        let selected = tab == value
        return Button {
            withAnimation(.snappy(duration: 0.25)) { tab = value }
        } label: {
            HStack(spacing: 5) {
                Text(title)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(selected ? .primary : .secondary)
                if unread > 0 {
                    Text("\(unread)")
                        .font(.caption2.weight(.bold).monospacedDigit())
                        .padding(.horizontal, 6)
                        .padding(.vertical, 1)
                        .background(.blue, in: Capsule())
                        .foregroundStyle(.white)
                        .contentTransition(.numericText())
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 6)
            .background {
                if selected {
                    Capsule().fill(Color.primary.opacity(0.1))
                        .matchedGeometryEffect(id: "selection", in: selection)
                }
            }
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityValue(unread > 0 ? Text("\(unread) unread") : Text(""))
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

// MARK: - Conversation Row

private struct SMSConversationRow: View {
    let conversation: SMSConversation
    /// Bumped by the list's ticker, so the timestamp keeps up without a timer of its own.
    let now: Date
    /// The line is only worth a row when the inbox spans more than one.
    let showsLine: Bool

    var body: some View {
        let unread = conversation.unreadCount > 0
        let latest = conversation.messages.last
        let code = latest?.activeCode(at: now)?.code
        let brand = conversation.senderName
        HStack(alignment: .top, spacing: 8) {
            Circle()
                .fill(unread ? Color.blue : Color.clear)
                .frame(width: 8, height: 8)
                .padding(.top, 18)
                .accessibilityHidden(true)
            ContactAvatar(number: conversation.number, name: brand)
            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline) {
                    Text(brand ?? conversation.number)
                        .font(.body.weight(unread ? .semibold : .regular))
                        .lineLimit(1)
                    Spacer(minLength: 8)
                    Text(timestamp)
                        .font(.caption.weight(unread ? .semibold : .regular))
                        .foregroundStyle(unread ? Color.blue : Color.secondary)
                        .lineLimit(1)
                }
                Text(conversation.preview)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if code != nil || (showsLine && latest?.line != nil) || brand != nil {
                    HStack(spacing: 8) {
                        if let code { CodeChip(code: code) }
                        Facts(brand == nil ? nil : conversation.number, showsLine ? latest?.line?.label : nil)
                    }
                    .padding(.top, 2)
                }
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityValue(conversation.unreadCount > 0 ? "\(conversation.unreadCount) unread messages" : "")
    }

    private var timestamp: String { SMSTimestamp.short(conversation.latestTime, now: now) }
}

enum SMSTimestamp {
    static func short(_ date: Date, now: Date) -> String {
        let calendar = Calendar.autoupdatingCurrent
        let days = calendar.dateComponents([.day], from: calendar.startOfDay(for: date),
                                            to: calendar.startOfDay(for: now)).day
        if days == 0 { return date.formatted(date: .omitted, time: .shortened) }
        if days == 1 { return String(localized: "Yesterday") }
        if let days, (2..<7).contains(days) { return date.formatted(.dateTime.weekday(.wide)) }
        return date.formatted(date: .numeric, time: .omitted)
    }
}
