import SwiftUI

/// Traffic per LAN device and router process, inside the Live traffic sheet.
struct TrafficUsageCard: View {
    var viewModel: TrafficUsageViewModel
    /// The modem's own rate while the uplink is cellular and the reading is fresh; nil otherwise.
    /// Only that source includes traffic the modem forwarded in hardware.
    var cellularRate: TrafficSpeed?

    @Environment(\.scenePhase) private var scenePhase
    @State private var isVisible = false
    @State private var period: TrafficPeriod = .today
    @State private var confirmReset = false

    private var shouldPoll: Bool { isVisible && scenePhase == .active }

    var body: some View {
        let owners = viewModel.report?.owners ?? []
        let devices = TrafficUsagePresentation.ranked(owners.filter { $0.kind == .device }, period: period)
        let router = TrafficUsagePresentation.ranked(owners.filter { $0.kind != .device }, period: period)
        let largest = max(1, owners.map { $0.usage(period).total }.max() ?? 1)
        let gap = cellularRate.flatMap {
            TrafficUsagePresentation.unattributedRate(
                modemDownload: $0.downloadBytesPerSec, modemUpload: $0.uploadBytesPerSec, owners: owners)
        }

        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text("Usage").font(.headline)
                Spacer()
                menu
            }
            Picker("Period", selection: $period) {
                ForEach(TrafficPeriod.allCases) { Text($0.label).tag($0) }
            }
            .pickerStyle(.segmented)

            if let error = viewModel.error {
                Text(error).font(.caption).foregroundStyle(.red)
            }
            if let lost = viewModel.report?.eventsLost, lost > 0 {
                Label("The router missed the end of some connections \(lost) times, so totals are low.",
                      systemImage: "exclamationmark.triangle.fill")
                    .font(.footnote)
                    .foregroundStyle(.orange)
            }

            if viewModel.report == nil {
                if viewModel.error == nil {
                    ProgressView().frame(maxWidth: .infinity)
                }
            } else if owners.isEmpty && gap == nil {
                Text("No traffic yet").foregroundStyle(.secondary)
            } else {
                if !devices.isEmpty || gap != nil {
                    group("Devices") {
                        ForEach(devices) { owner in
                            UsageRow(name: viewModel.name(for: owner), owner: owner, period: period, largest: largest)
                            if owner.id != devices.last?.id || gap != nil { Divider() }
                        }
                        if let gap { UnattributedRow(download: gap.download, upload: gap.upload) }
                    }
                }
                if !router.isEmpty {
                    group("Router") {
                        ForEach(router) { owner in
                            UsageRow(name: viewModel.name(for: owner), owner: owner, period: period, largest: largest)
                            if owner.id != router.last?.id { Divider() }
                        }
                    }
                }
            }
        }
        .padding(16)
        .background(Color(uiColor: .secondarySystemGroupedBackground), in: .rect(cornerRadius: Design.corner))
        .animation(.default, value: period)
        .confirmationDialog("Reset all usage counters?", isPresented: $confirmReset, titleVisibility: .visible) {
            Button("Reset", role: .destructive) { Task { await viewModel.reset() } }
        }
        .onAppear { isVisible = true }
        .onDisappear {
            isVisible = false
            viewModel.stopPolling()
        }
        .onChange(of: shouldPoll, initial: true) { _, poll in
            if poll { viewModel.startPolling() } else { viewModel.stopPolling() }
        }
    }

    private var menu: some View {
        Menu {
            if let since = viewModel.report?.since {
                Text("Counting since \(Date(timeIntervalSince1970: since).formatted(date: .abbreviated, time: .shortened))")
            }
            Button("Reset counters", systemImage: "arrow.counterclockwise", role: .destructive) {
                confirmReset = true
            }
        } label: {
            if viewModel.isResetting {
                ProgressView()
            } else {
                Image(systemName: "ellipsis.circle").imageScale(.large)
            }
        }
        .disabled(viewModel.isResetting)
        .accessibilityLabel("Usage options")
    }

    private func group<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(title)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
                .textCase(.uppercase)
            content()
        }
    }
}

private struct UsageRow: View, Equatable {
    let name: String
    let owner: TrafficOwner
    let period: TrafficPeriod
    let largest: UInt64

    var body: some View {
        let usage = owner.usage(period)
        let active = owner.rate >= 1
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline) {
                Text(name)
                    .font(.body.weight(.medium))
                    .lineLimit(1)
                    .truncationMode(.middle)
                Spacer(minLength: 12)
                Text(DeviceParser.formatBytes(usage.total))
                    .font(.body.monospacedDigit())
                    .contentTransition(.numericText())
            }
            HStack(spacing: 10) {
                if active {
                    Text("↓ \(DeviceParser.formatSpeed(owner.downloadRate))")
                    Text("↑ \(DeviceParser.formatSpeed(owner.uploadRate))")
                } else {
                    Text("↓ \(DeviceParser.formatBytes(usage.download))")
                    Text("↑ \(DeviceParser.formatBytes(usage.upload))")
                }
                Spacer(minLength: 0)
            }
            .font(.caption.monospacedDigit())
            .foregroundStyle(active ? Color.accentColor : .secondary)
            .contentTransition(.numericText())
            GeometryReader { proxy in
                Capsule()
                    .fill(Color.accentColor.opacity(0.75))
                    .frame(width: max(2, proxy.size.width * CGFloat(usage.total) / CGFloat(largest)))
            }
            .frame(height: 3)
            .accessibilityHidden(true)
        }
        .animation(.default, value: usage)
        .accessibilityElement(children: .combine)
    }
}

private struct UnattributedRow: View {
    let download: Double
    let upload: Double

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Unattributed")
                .font(.body.weight(.medium))
            Text("Cellular traffic forwarded by the modem's hardware path is not visible per device.")
                .font(.caption)
                .foregroundStyle(.secondary)
            HStack(spacing: 10) {
                Text("↓ \(DeviceParser.formatSpeed(download))")
                Text("↑ \(DeviceParser.formatSpeed(upload))")
            }
            .font(.caption.monospacedDigit())
            .foregroundStyle(.orange)
        }
        .accessibilityElement(children: .combine)
    }
}
