import SwiftUI

enum TrafficCaption {
    static func text(updatedAt: Date?, available: Bool, source: String, now: Date) -> String {
        guard let updatedAt else { return "Live traffic unavailable" }
        let age = max(0, Int(now.timeIntervalSince(updatedAt)))
        if !available || age >= 5 {
            return "Last traffic sample · \(age)s ago · waiting for device"
        }
        if source == "uplink" { return "Live Wi-Fi upstream traffic · all devices" }
        return source == "wwandst" ? "Live cellular traffic · all devices"
            : "Estimated cellular traffic · all devices"
    }
}

/// Live traffic, its recent history and totals in one card. `chart` observes the history on
/// its own, so equality covers only the values this view draws.
struct CellularCardView<Chart: View>: View, Equatable {
    let wanIPv4: String
    let wanIPv6: String
    let speed: TrafficSpeed
    let trafficStats: TrafficStats
    let isTrafficAvailable: Bool
    let trafficUpdatedAt: Date?
    /// Measured seconds between distinct samples; sizes the odometer roll. See
    /// `DashboardViewModel.trafficSampleInterval`.
    var trafficSampleInterval: TimeInterval = 1
    @ViewBuilder let chart: Chart

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.wanIPv4 == rhs.wanIPv4 && lhs.wanIPv6 == rhs.wanIPv6 && lhs.speed == rhs.speed
            && lhs.trafficStats == rhs.trafficStats && lhs.isTrafficAvailable == rhs.isTrafficAvailable
            && lhs.trafficUpdatedAt == rhs.trafficUpdatedAt && lhs.trafficSampleInterval == rhs.trafficSampleInterval
    }

    private func trafficCaption(at now: Date) -> String {
        TrafficCaption.text(updatedAt: trafficUpdatedAt, available: isTrafficAvailable, source: trafficStats.source, now: now)
    }

    var body: some View {
        CardView {
            VStack(alignment: .leading, spacing: 12) {
                Label(trafficStats.source == "uplink" ? "Wi-Fi upstream traffic" : "Cellular traffic",
                      systemImage: "arrow.up.arrow.down")
                    .font(.subheadline.weight(.semibold))

                TimelineView(.periodic(from: .now, by: 1)) { context in
                    let fresh = isTrafficAvailable && trafficUpdatedAt.map { context.date.timeIntervalSince($0) < 5 } == true
                    HStack(spacing: 16) {
                        // Icon colours match the chart's lines.
                        VStack(alignment: .leading, spacing: 6) {
                            Label { Text("Download") } icon: { Image(systemName: "arrow.down").foregroundStyle(.blue) }
                                .font(.caption).foregroundStyle(.secondary)
                            LiveTrafficValue(bytesPerSecond: fresh ? speed.downloadBytesPerSec : nil,
                                             sampleInterval: trafficSampleInterval)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        Divider()
                        VStack(alignment: .leading, spacing: 6) {
                            Label { Text("Upload") } icon: { Image(systemName: "arrow.up").foregroundStyle(.teal) }
                                .font(.caption).foregroundStyle(.secondary)
                            LiveTrafficValue(bytesPerSecond: fresh ? speed.uploadBytesPerSec : nil,
                                             sampleInterval: trafficSampleInterval)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .fixedSize(horizontal: false, vertical: true)
                }

                chart

                TimelineView(.periodic(from: .now, by: 1)) { context in
                    Text(trafficCaption(at: context.date))
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }

                Divider()
                TrafficTotalRow(label: "Downloaded", bytes: trafficStats.rxBytes,
                                sampleInterval: trafficSampleInterval)
                TrafficTotalRow(label: "Uploaded", bytes: trafficStats.txBytes,
                                sampleInterval: trafficSampleInterval)
                if !wanIPv4.isEmpty {
                    HStack {
                        Text("WAN IP").font(.caption).foregroundStyle(.secondary)
                        Spacer()
                        Text(wanIPv4).font(.caption.monospacedDigit())
                    }
                }
                if !wanIPv6.isEmpty {
                    HStack {
                        Text("WAN IPv6").font(.caption).foregroundStyle(.secondary)
                        Spacer()
                        Text(wanIPv6)
                            .font(.caption2.monospacedDigit())
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                }
            }
        }
    }
}


private struct TrafficTotalRow: View {
    let label: String
    let bytes: UInt64
    let sampleInterval: TimeInterval
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let total = DeviceParser.bytesComponents(bytes)
        HStack {
            Text(label)
                .font(.caption)
                .foregroundStyle(.secondary)
            Spacer()
            AnimatedNumber(
                value: total.number,
                decimalPlaces: total.decimalPlaces,
                font: .caption.monospacedDigit(),
                textColor: .primary,
                animationDuration: NumberPresentation.trafficDuration(sampleInterval: sampleInterval,
                                                       reduceMotion: reduceMotion),
                suffix: total.unit
            )
        }
    }
}

struct LiveTrafficValue: View {
    let bytesPerSecond: Double?
    let sampleInterval: TimeInterval
    var font: Font = .title3.weight(.bold).monospacedDigit()
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Group {
            if let bytesPerSecond {
                let components = DeviceParser.speedComponents(bytesPerSecond)
                // Keep the same text view across samples and unit changes. Availability is
                // based on having a sample, so a polling pause never recreates these digits.
                AnimatedNumber(
                    value: components.number,
                    decimalPlaces: components.decimalPlaces,
                    font: font,
                    textColor: .primary,
                    animationDuration: NumberPresentation.trafficDuration(sampleInterval: sampleInterval,
                                                           reduceMotion: reduceMotion),
                    suffix: components.unit
                )
            } else {
                Text("—").font(font)
            }
        }
        .lineLimit(1)
        .minimumScaleFactor(0.75)
    }
}
