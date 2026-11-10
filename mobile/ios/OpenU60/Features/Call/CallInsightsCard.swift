import AVFoundation
import SwiftUI

/// One call at a glance: who talked how much, the moments worth hearing again, a summary and
/// the follow-ups, laid out as a single card.
struct CallInsightsCard: View {
    let recording: CallRecording
    @Binding var insights: CallInsights
    let audioURL: URL?
    let playable: Bool
    let onEdit: (CallInsights) -> Void

    var body: some View {
        VStack(spacing: 0) {
            InsightsHeader(recording: recording, insights: insights)
            CardDivider()
            TalkTimeSection(recording: recording, insights: insights)
            if !insights.moments.isEmpty {
                CardDivider()
                KeyMomentsSection(recording: recording, insights: insights, audioURL: audioURL, playable: playable)
            }
            CardDivider()
            SummarySection(text: insights.summary, model: insights.model)
            if !insights.nextSteps.isEmpty {
                CardDivider()
                NextStepsSection(recording: recording, steps: $insights.nextSteps) { onEdit(insights) }
            }
        }
    }
}

/// The card while ChatGPT works: the same frame, with progress where the results will go.
struct CallInsightsProgressCard: View {
    let recording: CallRecording
    let stage: CallAnalysisStage

    var body: some View {
        VStack(spacing: 0) {
            InsightsHeader(recording: recording, insights: nil)
            CardDivider()
            VStack(alignment: .leading, spacing: 10) {
                SectionTitle(stageTitle, trailing: stageDetail)
                ProgressView(value: fraction).tint(.primary).animation(.smooth, value: fraction)
            }
            .padding(InsightsLayout.inset)
            CardDivider()
            SummarySection(text: summary, model: CallAnalysis.model, streaming: true)
        }
    }

    private var stageTitle: LocalizedStringKey {
        switch stage {
        case .preparing: "Preparing audio"
        case .transcribing: "Transcribing"
        case .writing: "Writing insights"
        }
    }
    private var stageDetail: String? {
        if case .transcribing(let done, let total) = stage { return "\(done) of \(total)" }
        return nil
    }
    private var fraction: Double {
        switch stage {
        case .preparing: 0.02
        case .transcribing(let done, let total): 0.05 + 0.75 * Double(done) / Double(max(total, 1))
        case .writing: 0.9
        }
    }
    private var summary: String? {
        if case .writing(let text) = stage, !text.isEmpty { return text }
        return nil
    }
}

private enum InsightsLayout {
    static let inset = EdgeInsets(top: 16, leading: 16, bottom: 16, trailing: 16)
    static let marker: CGFloat = 26
}

private struct CardDivider: View {
    var body: some View { Divider().overlay(Color(uiColor: .separator).opacity(0.4)) }
}

private struct SectionTitle: View {
    let title: LocalizedStringKey
    let trailing: String?
    init(_ title: LocalizedStringKey, trailing: String? = nil) { self.title = title; self.trailing = trailing }
    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            Text(title).font(.subheadline.weight(.semibold))
            Spacer(minLength: 8)
            if let trailing {
                Text(trailing).font(.footnote).foregroundStyle(.secondary).monospacedDigit()
                    .contentTransition(.numericText())
            }
        }
    }
}

// MARK: - People

extension CallSpeaker {
    var tint: Color { self == .you ? Color(red: 0.16, green: 0.52, blue: 0.98) : Color(red: 0.62, green: 0.33, blue: 0.95) }
    var gradient: LinearGradient {
        LinearGradient(colors: self == .you ? [Color(red: 0.25, green: 0.62, blue: 1), Color(red: 0.07, green: 0.42, blue: 0.95)]
                                            : [Color(red: 0.86, green: 0.42, blue: 0.98), Color(red: 0.49, green: 0.23, blue: 0.93)],
                       startPoint: .topLeading, endPoint: .bottomTrailing)
    }
}

extension CallRecording {
    @MainActor func name(of speaker: CallSpeaker) -> String {
        speaker == .you ? String(localized: "You") : contactName ?? number ?? String(localized: "Caller")
    }
    /// The other party as a short label for tight rows.
    @MainActor func shortName(of speaker: CallSpeaker) -> String {
        guard speaker == .caller, let contact = contactName else { return speaker == .you ? String(localized: "You") : String(localized: "Caller") }
        return contact.split(separator: " ").first.map(String.init) ?? contact
    }
}

private struct PersonAvatar: View {
    let speaker: CallSpeaker
    let recording: CallRecording
    var size: CGFloat = 22

    var body: some View {
        Circle().fill(speaker.gradient)
            .overlay {
                if let initial {
                    Text(initial).font(.system(size: size * 0.46, weight: .semibold, design: .rounded))
                } else {
                    Image(systemName: "person.fill").font(.system(size: size * 0.48, weight: .semibold))
                }
            }
            .foregroundStyle(.white)
            .frame(width: size, height: size)
            .accessibilityHidden(true)
    }

    private var initial: String? {
        guard speaker == .caller, let contact = recording.contactName?.trimmingCharacters(in: .whitespaces), let first = contact.first else { return nil }
        return String(first).uppercased()
    }
}

// MARK: - Header

private struct InsightsHeader: View {
    let recording: CallRecording
    let insights: CallInsights?
    @State private var showReason = false

    var body: some View {
        HStack(alignment: .top, spacing: 12) {
            RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.primary)
                .frame(width: 40, height: 40)
                .overlay {
                    Image(systemName: recording.direction == "incoming" ? "phone.arrow.down.left.fill" : "phone.arrow.up.right.fill")
                        .font(.system(size: 17, weight: .semibold)).foregroundStyle(Color(uiColor: .systemBackground))
                }
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 4) {
                Group {
                    if let insights { Text(insights.title) }
                    else { Text("Analyzing call").redacted(reason: .placeholder).shimmering() }
                }
                .font(.headline).lineLimit(2).fixedSize(horizontal: false, vertical: true)
                Text(meta).font(.footnote).foregroundStyle(.secondary).lineLimit(1)
                if let insights, insights.risk == .high || insights.risk == .medium {
                    RiskChip(risk: insights.risk) { showReason = true }
                        .popover(isPresented: $showReason) {
                            Text(insights.riskReason).font(.subheadline).padding()
                                .frame(idealWidth: 280).fixedSize(horizontal: false, vertical: true)
                                .presentationCompactAdaptation(.popover)
                        }
                        .padding(.top, 4)
                }
            }
            Spacer(minLength: 0)
            HStack(spacing: -6) {
                ForEach([CallSpeaker.you, .caller], id: \.self) { speaker in
                    PersonAvatar(speaker: speaker, recording: recording, size: 26)
                        .overlay(Circle().stroke(Color(uiColor: .secondarySystemGroupedBackground), lineWidth: 2))
                }
            }
        }
        .padding(InsightsLayout.inset)
    }

    private var meta: String {
        var parts = [recording.callerName, recording.date.formatted(.dateTime.month(.abbreviated).day())]
        if let duration = recording.connectedDuration {
            let minutes = Int((Double(duration.components.seconds) / 60).rounded())
            parts.append(String(localized: "\(max(minutes, 1)) min"))
        }
        return parts.joined(separator: " · ")
    }
}

private struct RiskChip: View {
    let risk: CallInsights.Risk
    let action: () -> Void
    var body: some View {
        Button(action: action) {
            HStack(spacing: 4) {
                Image(systemName: "exclamationmark.triangle")
                Text(risk == .high ? "Likely scam" : "Possible scam")
            }
                .font(.caption.weight(.medium))
                .padding(.horizontal, 10).padding(.vertical, 4)
                .foregroundStyle(tint)
                .background(tint.opacity(0.1), in: .capsule)
                .overlay(Capsule().strokeBorder(tint.opacity(0.35), lineWidth: 1))
        }
        .buttonStyle(.plain)
        .accessibilityHint("Shows why")
    }
    private var tint: Color { risk == .high ? .red : .orange }
}

// MARK: - Talk time

private struct TalkTimeSection: View {
    let recording: CallRecording
    let insights: CallInsights

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            SectionTitle("Talk time", trailing: Duration.seconds(total).formatted(.time(pattern: .minuteSecond)))
            GeometryReader { proxy in
                let gap: CGFloat = total > 0 && share(.you) > 0 && share(.caller) > 0 ? 3 : 0
                HStack(spacing: gap) {
                    ForEach(speakers, id: \.self) { speaker in
                        Capsule().fill(speaker.tint.gradient)
                            .frame(width: max(0, (proxy.size.width - gap) * share(speaker)))
                    }
                }
            }
            .frame(height: 8)
            .background(Color(uiColor: .tertiarySystemFill), in: .capsule)
            HStack(spacing: 18) {
                ForEach(speakers, id: \.self) { speaker in
                    HStack(spacing: 6) {
                        RoundedRectangle(cornerRadius: 2).fill(speaker.tint).frame(width: 8, height: 8)
                        Text(recording.name(of: speaker)).lineLimit(1)
                        Text(share(speaker), format: .percent.precision(.fractionLength(0))).monospacedDigit()
                            .foregroundStyle(.secondary)
                    }
                    .accessibilityElement(children: .combine)
                }
            }
            .font(.footnote)
        }
        .padding(InsightsLayout.inset)
    }

    private let speakers = [CallSpeaker.you, .caller]
    private var total: Double { insights.talkSeconds(.you) + insights.talkSeconds(.caller) }
    private func share(_ speaker: CallSpeaker) -> Double { total > 0 ? insights.talkSeconds(speaker) / total : 0 }
}

// MARK: - Key moments

extension CallInsights.MomentKind {
    var title: LocalizedStringKey {
        switch self {
        case .money: "Money"
        case .schedule: "Schedule"
        case .request: "Request"
        case .promise: "Promise"
        case .concern: "Concern"
        }
    }
    var symbol: String {
        switch self {
        case .money: "dollarsign"
        case .schedule: "calendar"
        case .request: "questionmark.bubble"
        case .promise: "hand.thumbsup"
        case .concern: "exclamationmark.bubble"
        }
    }
}

private struct KeyMomentsSection: View {
    let recording: CallRecording
    let insights: CallInsights
    let audioURL: URL?
    let playable: Bool
    @State private var selected = 0
    @State private var touched = false
    @State private var player = ClipPlayer()
    @State private var waveforms: [[Double]]?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var moments: [CallInsights.Moment] { insights.moments }
    private var moment: CallInsights.Moment { moments[min(selected, moments.count - 1)] }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            SectionTitle("Key moments", trailing: String(localized: "\(moments.count) flagged"))
            MomentRail(moments: moments, duration: insights.duration, selected: selected) { select($0) }
            HStack {
                Text(CallInsights.clock(0))
                Spacer(minLength: 8)
                // The legend shows only when every label fits; each moment names its kind anyway.
                ViewThatFits {
                    HStack(spacing: 10) {
                        ForEach(kinds, id: \.self) { kind in
                            Label(kind.title, systemImage: kind.symbol).labelStyle(CompactLabel())
                        }
                    }
                    .lineLimit(1).fixedSize()
                    Color.clear.frame(width: 0, height: 0)
                }
                Spacer(minLength: 8)
                Text(CallInsights.clock(insights.duration))
            }
            .font(.caption).foregroundStyle(.secondary).monospacedDigit()
            MomentWell(recording: recording, moment: moment, levels: waveforms?[safe: selected], player: player, playable: playable && audioURL != nil) {
                touched = true
                guard let audioURL else { return }
                player.toggle(url: audioURL, from: moment.at, to: moment.clipEnd)
            } seek: { fraction in
                touched = true
                guard let audioURL else { return }
                player.seek(url: audioURL, from: moment.at, to: moment.clipEnd, fraction: fraction)
            }
            .id(selected)
            .transition(.opacity.combined(with: .scale(scale: 0.98, anchor: .top)))
        }
        .padding(InsightsLayout.inset)
        .sensoryFeedback(.selection, trigger: selected) { _, _ in touched }
        .task(id: [audioURL?.path, insights.createdAt.description]) {
            guard let audioURL else { return }
            let moments = moments
            // Without the audio the bars stay flat; the clip still plays if the file can be opened.
            waveforms = try? await Task.detached {
                let audio = try CallAudio(wav: Data(contentsOf: audioURL))
                return moments.map { audio.waveform(from: $0.at, to: $0.clipEnd, bars: 36) }
            }.value
        }
        // Until the first touch, the card steps through its moments on its own.
        .task(id: touched) {
            guard !touched, !reduceMotion, moments.count > 1 else { return }
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(4)) } catch { return }
                withAnimation(.smooth(duration: 0.45)) { selected = (selected + 1) % moments.count }
            }
        }
        .onChange(of: playable) { _, playable in if !playable { player.stop() } }
        .onDisappear { player.stop() }
    }

    private var kinds: [CallInsights.MomentKind] {
        CallInsights.MomentKind.allCases.filter { kind in moments.contains { $0.kind == kind } }
    }

    private func select(_ index: Int) {
        touched = true
        guard index != selected else { return }
        player.stop()
        withAnimation(.smooth(duration: 0.35)) { selected = index }
    }
}

private struct CompactLabel: LabelStyle {
    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: 3) { configuration.icon.imageScale(.small); configuration.title }
    }
}

private struct MomentRail: View {
    let moments: [CallInsights.Moment]
    let duration: Double
    let selected: Int
    let select: (Int) -> Void

    var body: some View {
        GeometryReader { proxy in
            let positions = Self.positions(moments.map { duration > 0 ? $0.at / duration : 0 }, width: proxy.size.width)
            ZStack(alignment: .leading) {
                Capsule().fill(Color(uiColor: .tertiarySystemFill)).frame(height: 2)
                Capsule().fill(Color.primary.opacity(0.55)).frame(width: positions[safe: selected] ?? 0, height: 2)
                ForEach(moments.indices, id: \.self) { index in
                    let isSelected = index == selected
                    Button { select(index) } label: {
                        Circle()
                            .fill(isSelected ? Color.primary : Color(uiColor: .secondarySystemGroupedBackground))
                            .overlay(Circle().strokeBorder(Color(uiColor: .separator).opacity(isSelected ? 0 : 0.8), lineWidth: 1))
                            .overlay {
                                Image(systemName: moments[index].kind.symbol)
                                    .font(.system(size: 11, weight: .semibold))
                                    .foregroundStyle(isSelected ? Color(uiColor: .systemBackground) : .secondary)
                            }
                            .frame(width: InsightsLayout.marker, height: InsightsLayout.marker)
                            .scaleEffect(isSelected ? 1.08 : 1)
                            .frame(width: 44, height: 44)
                            .contentShape(.circle)
                    }
                    .buttonStyle(.plain)
                    .position(x: positions[index], y: proxy.size.height / 2)
                    .accessibilityLabel(Text(moments[index].kind.title))
                    .accessibilityValue(CallInsights.clock(moments[index].at))
                    .accessibilityAddTraits(isSelected ? [.isSelected] : [])
                }
            }
            .frame(maxHeight: .infinity)
        }
        .frame(height: 30)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Key moments")
    }

    /// Spreads markers so none overlap while staying near their time.
    static func positions(_ fractions: [Double], width: CGFloat) -> [CGFloat] {
        let half = InsightsLayout.marker / 2, spacing = InsightsLayout.marker + 4
        guard width > InsightsLayout.marker else { return fractions.map { _ in half } }
        var xs = fractions.map { half + CGFloat($0) * (width - InsightsLayout.marker) }
        for index in xs.indices.dropFirst() { xs[index] = max(xs[index], xs[index - 1] + spacing) }
        if let last = xs.indices.last { xs[last] = min(xs[last], width - half) }
        for index in xs.indices.dropLast().reversed() { xs[index] = min(xs[index], xs[index + 1] - spacing) }
        return xs.map { max(half, $0) }
    }
}

private struct MomentWell: View {
    let recording: CallRecording
    let moment: CallInsights.Moment
    let levels: [Double]?
    let player: ClipPlayer
    let playable: Bool
    let toggle: () -> Void
    let seek: (Double) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                PersonAvatar(speaker: moment.speaker, recording: recording, size: 20)
                Text(recording.name(of: moment.speaker)).font(.subheadline.weight(.medium)).lineLimit(1)
                Spacer(minLength: 8)
                Label(moment.kind.title, systemImage: moment.kind.symbol).labelStyle(CompactLabel())
                Text("·")
                Text(CallInsights.clock(moment.at)).monospacedDigit()
            }
            .font(.footnote).foregroundStyle(.secondary)
            Text("“\(moment.quote)”").font(.callout).fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
            HStack(spacing: 12) {
                Button(action: toggle) {
                    Image(systemName: player.isPlaying ? "pause.fill" : "play.fill")
                        .font(.system(size: 13, weight: .bold))
                        .foregroundStyle(Color(uiColor: .systemBackground))
                        .frame(width: 34, height: 34)
                        .background(Color.primary, in: .circle)
                        .contentTransition(.symbolEffect(.replace))
                }
                .buttonStyle(TileButtonStyle())
                .disabled(!playable)
                .accessibilityLabel(player.isPlaying ? "Pause clip" : "Play clip")
                Waveform(levels: levels,
                         progress: player.progress(of: moment), seek: playable ? seek : nil)
                    .frame(height: 28)
                    .accessibilityElement()
                    .accessibilityLabel("Clip position")
                    .accessibilityValue(timeText)
                    .accessibilityAdjustableAction { direction in
                        let step = 0.1, current = player.progress(of: moment)
                        seek(min(1, max(0, current + (direction == .increment ? step : -step))))
                    }
                Text(timeText).font(.caption).monospacedDigit().foregroundStyle(.secondary)
                    .fixedSize()
            }
        }
        .padding(12)
        .background(Color(uiColor: .tertiarySystemFill).opacity(0.5), in: .rect(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Color(uiColor: .separator).opacity(0.35)))
    }

    private var timeText: String {
        let length = moment.clipEnd - moment.at
        let elapsed = player.progress(of: moment) * length
        return "\(CallInsights.clock(elapsed)) / \(CallInsights.clock(length.rounded()))"
    }
}

private struct Waveform: View {
    let levels: [Double]?
    let progress: Double
    let seek: ((Double) -> Void)?

    var body: some View {
        GeometryReader { proxy in
            let bars = levels ?? Array(repeating: 0.15, count: 36)
            HStack(alignment: .center, spacing: 0) {
                ForEach(bars.indices, id: \.self) { index in
                    let played = Double(index) / Double(bars.count) < progress
                    Capsule()
                        .fill(played ? Color.primary : Color.secondary.opacity(0.35))
                        .frame(width: 2.5, height: max(4, proxy.size.height * (0.18 + 0.82 * bars[index])))
                        .frame(maxWidth: .infinity)
                }
            }
            .frame(maxHeight: .infinity)
            .contentShape(.rect)
            .gesture(DragGesture(minimumDistance: 0).onEnded { value in
                seek?(min(1, max(0, value.location.x / max(proxy.size.width, 1))))
            })
            .animation(.linear(duration: 0.1), value: progress)
        }
    }
}

/// Plays one stretch of the recording and stops at its end.
@Observable @MainActor final class ClipPlayer {
    private(set) var isPlaying = false
    private var range: ClosedRange<Double>?
    private var position: Double = 0
    @ObservationIgnored private var player: AVAudioPlayer?
    @ObservationIgnored private var url: URL?
    @ObservationIgnored private var ticker: Task<Void, Never>?

    func progress(of moment: CallInsights.Moment) -> Double {
        guard let range, range.lowerBound == moment.at, range.upperBound > range.lowerBound else { return 0 }
        return min(1, max(0, (position - range.lowerBound) / (range.upperBound - range.lowerBound)))
    }

    func toggle(url: URL, from start: Double, to end: Double) {
        if isPlaying { pause(); return }
        let resume = range == start...end && position < end - 0.05 ? position : start
        play(url: url, range: start...end, at: resume)
    }

    func seek(url: URL, from start: Double, to end: Double, fraction: Double) {
        play(url: url, range: start...end, at: start + (end - start) * fraction)
    }

    func stop() {
        ticker?.cancel(); ticker = nil
        player?.stop(); isPlaying = false; range = nil; position = 0
    }

    private func pause() {
        ticker?.cancel(); ticker = nil
        player?.pause(); isPlaying = false
    }

    private func play(url: URL, range: ClosedRange<Double>, at time: Double) {
        do {
            if player == nil || self.url != url {
                try AVAudioSession.sharedInstance().setCategory(.playback, mode: .spokenAudio)
                try AVAudioSession.sharedInstance().setActive(true)
                player = try AVAudioPlayer(contentsOf: url); self.url = url
            }
            guard let player else { return }
            self.range = range; position = time
            player.currentTime = time
            guard player.play() else { return }
            isPlaying = true
            ticker?.cancel()
            ticker = Task { [weak self] in
                while !Task.isCancelled, let self, let player = self.player {
                    self.position = player.currentTime
                    if player.currentTime >= range.upperBound || !player.isPlaying {
                        player.pause(); self.isPlaying = false; self.position = range.upperBound; return
                    }
                    try? await Task.sleep(for: .milliseconds(50))
                }
            }
        } catch {
            isPlaying = false
        }
    }
}

// MARK: - Summary

private struct SummarySection: View {
    let text: String?
    let model: String
    var streaming = false
    @State private var copied = false

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                Image(systemName: "sparkle").foregroundStyle(.orange).font(.footnote.weight(.bold))
                    .symbolEffect(.pulse, isActive: streaming)
                Text("Summary").font(.subheadline.weight(.semibold))
                Text(model).font(.footnote).foregroundStyle(.secondary)
                Spacer(minLength: 8)
                if !streaming, let text {
                    Button {
                        UIPasteboard.general.string = text
                        copied = true
                    } label: {
                        Image(systemName: copied ? "checkmark" : "doc.on.doc")
                            .font(.footnote.weight(.medium)).foregroundStyle(.secondary)
                            .frame(width: 30, height: 30).contentShape(.rect)
                            .contentTransition(.symbolEffect(.replace))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(copied ? "Copied" : "Copy summary")
                    .sensoryFeedback(.success, trigger: copied) { _, new in new }
                    .task(id: copied) {
                        guard copied else { return }
                        try? await Task.sleep(for: .seconds(1.5)); copied = false
                    }
                }
            }
            .frame(minHeight: 30)
            if let text {
                Text(text).font(.callout).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    .animation(.easeOut(duration: 0.2), value: text)
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach([1.0, 0.92, 0.6], id: \.self) { width in
                        GeometryReader { proxy in
                            Capsule().fill(Color(uiColor: .tertiarySystemFill)).frame(width: proxy.size.width * width)
                        }
                        .frame(height: 10)
                    }
                }
                .shimmering()
                .accessibilityLabel("Summarizing")
            }
        }
        .padding(InsightsLayout.inset)
        .accessibilityElement(children: .contain)
    }
}

// MARK: - Next steps

private struct NextStepsSection: View {
    let recording: CallRecording
    @Binding var steps: [CallInsights.NextStep]
    let changed: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            SectionTitle("Next steps", trailing: String(localized: "\(steps.filter(\.done).count) of \(steps.count) done"))
                .padding(.bottom, 6)
            ForEach(steps.indices, id: \.self) { index in
                let step = steps[index]
                Button {
                    withAnimation(.snappy(duration: 0.25)) { steps[index].done.toggle() }
                    changed()
                } label: {
                    HStack(alignment: .firstTextBaseline, spacing: 12) {
                        CheckBox(on: step.done).alignmentGuide(.firstTextBaseline) { $0[VerticalAlignment.center] + 5 }
                        Text(step.label)
                            .strikethrough(step.done, color: .secondary)
                            .foregroundStyle(step.done ? .secondary : .primary)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .fixedSize(horizontal: false, vertical: true)
                        HStack(spacing: 6) {
                            PersonAvatar(speaker: step.owner, recording: recording, size: 18)
                                .alignmentGuide(.firstTextBaseline) { $0[VerticalAlignment.center] + 4 }
                            Text(recording.shortName(of: step.owner)).foregroundStyle(.secondary).lineLimit(1)
                            if let due = Self.day(step.due) {
                                Text(due, format: .dateTime.month(.abbreviated).day()).foregroundStyle(.secondary)
                                    .monospacedDigit().frame(minWidth: 44, alignment: .trailing)
                            }
                        }
                        .font(.footnote)
                    }
                    .font(.callout)
                    .padding(.vertical, 8)
                    .contentShape(.rect)
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(step.done ? [.isSelected] : [])
                .sensoryFeedback(.selection, trigger: step.done)
            }
        }
        .padding(InsightsLayout.inset)
    }

    private static func day(_ value: String?) -> Date? {
        guard let value else { return nil }
        var calendar = Calendar(identifier: .gregorian); calendar.timeZone = .current
        let parts = value.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 3 else { return nil }
        return calendar.date(from: DateComponents(year: parts[0], month: parts[1], day: parts[2]))
    }
}

private struct CheckBox: View {
    let on: Bool
    var body: some View {
        RoundedRectangle(cornerRadius: 5, style: .continuous)
            .fill(on ? Color.primary : .clear)
            .overlay(RoundedRectangle(cornerRadius: 5, style: .continuous).strokeBorder(on ? .clear : Color(uiColor: .separator), lineWidth: 1.5))
            .overlay {
                if on {
                    Image(systemName: "checkmark").font(.system(size: 10, weight: .heavy))
                        .foregroundStyle(Color(uiColor: .systemBackground))
                        .transition(.scale.combined(with: .opacity))
                }
            }
            .frame(width: 18, height: 18)
    }
}

// MARK: - Shimmer

private struct Shimmer: ViewModifier {
    @State private var phase: CGFloat = -1
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    func body(content: Content) -> some View {
        content
            .overlay {
                if !reduceMotion {
                    GeometryReader { proxy in
                        LinearGradient(colors: [.clear, Color.white.opacity(0.45), .clear], startPoint: .leading, endPoint: .trailing)
                            .frame(width: proxy.size.width * 0.6)
                            .offset(x: phase * proxy.size.width * 1.6)
                            .blendMode(.plusLighter)
                    }
                    .mask(content)
                    .allowsHitTesting(false)
                }
            }
            .onAppear {
                guard !reduceMotion else { return }
                withAnimation(.linear(duration: 1.3).repeatForever(autoreverses: false)) { phase = 1 }
            }
    }
}

private extension View {
    func shimmering() -> some View { modifier(Shimmer()) }
}

private extension Array {
    subscript(safe index: Int) -> Element? { indices.contains(index) ? self[index] : nil }
}
