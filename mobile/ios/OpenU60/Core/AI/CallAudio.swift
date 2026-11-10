import Foundation

/// Which side of the call a stretch of audio belongs to. The U60 records the network's audio
/// (the other party) on the left channel and the phone that took the call on the right.
enum CallSpeaker: String, Codable, Sendable {
    case caller, you
    var channel: Int { self == .caller ? 0 : 1 }
}

/// A finished U60 call recording: 16-bit stereo PCM, one speaker per channel.
struct CallAudio: Sendable {
    static let frameSeconds = 0.02
    let sampleRate: Int
    /// Interleaved left/right samples.
    let samples: [Int16]
    var frames: Int { samples.count / 2 }
    var duration: Double { Double(frames) / Double(sampleRate) }

    enum Failure: LocalizedError {
        case unsupported
        var errorDescription: String? { "The recording is not 16-bit stereo PCM audio." }
    }

    init(sampleRate: Int, samples: [Int16]) { self.sampleRate = sampleRate; self.samples = samples }

    init(wav data: Data) throws {
        guard data.count >= 12, data.prefix(4) == Data("RIFF".utf8), data[8..<12] == Data("WAVE".utf8) else { throw Failure.unsupported }
        func u16(_ at: Int) -> Int { Int(data[at]) | Int(data[at + 1]) << 8 }
        func u32(_ at: Int) -> Int { u16(at) | u16(at + 2) << 16 }
        var offset = 12, rate: Int?, body: Range<Int>?
        while offset + 8 <= data.count {
            let id = data[offset..<offset + 4], size = u32(offset + 4), start = offset + 8
            if id == Data("fmt ".utf8) {
                guard size >= 16, start + 16 <= data.count, u16(start) == 1, u16(start + 2) == 2, u16(start + 14) == 16 else { throw Failure.unsupported }
                rate = u32(start + 4)
            } else if id == Data("data".utf8) {
                // A recording cut short keeps the header's size; read what is actually there.
                body = start..<min(data.count, start + size)
                break
            }
            offset = start + size + (size & 1)
        }
        guard let rate, rate > 0, let body else { throw Failure.unsupported }
        let count = (body.count / 4) * 2
        var samples = [Int16](repeating: 0, count: count)
        _ = samples.withUnsafeMutableBytes { target in
            data.copyBytes(to: target, from: body.lowerBound..<body.lowerBound + count * 2)
        }
        for index in samples.indices { samples[index] = Int16(littleEndian: samples[index]) }
        self.init(sampleRate: rate, samples: samples)
    }

    private var frameLength: Int { max(1, Int(Double(sampleRate) * Self.frameSeconds)) }

    /// Root-mean-square level of each 20 ms frame on one channel.
    func levels(channel: Int) -> [Double] {
        let length = frameLength
        return stride(from: 0, to: frames, by: length).map { start in
            let end = min(frames, start + length)
            var sum = 0.0
            for frame in start..<end { let value = Double(samples[frame * 2 + channel]); sum += value * value }
            return (sum / Double(end - start)).squareRoot()
        }
    }

    /// Stretches of speech on one channel, in seconds.
    func speech(_ speaker: CallSpeaker) -> [ClosedRange<Double>] {
        let levels = levels(channel: speaker.channel)
        guard !levels.isEmpty else { return [] }
        // The quiet tenth of the call is that line's background and speech stands well above it.
        // A side that never falls silent has no background to measure, so the bar is capped
        // at half its loud level.
        let sorted = levels.sorted()
        let floor = sorted[sorted.count / 10], loud = sorted[sorted.count * 9 / 10]
        let threshold = max(250, min(floor * 3, loud / 2))
        let bridge = Int(0.5 / Self.frameSeconds), shortest = Int(0.25 / Self.frameSeconds)
        var runs: [Range<Int>] = []
        var start: Int?, silence = 0
        for (index, level) in levels.enumerated() {
            if level >= threshold {
                if start == nil { start = index }
                silence = 0
            } else if let open = start {
                silence += 1
                if silence > bridge { runs.append(open..<(index - silence + 1)); start = nil; silence = 0 }
            }
        }
        if let start { runs.append(start..<(levels.count - silence)) }
        let pad = 0.15
        return runs.filter { $0.count >= shortest }.map {
            max(0, Double($0.lowerBound) * Self.frameSeconds - pad)...min(duration, Double($0.upperBound) * Self.frameSeconds + pad)
        }
    }

    /// Speech grouped into turns small enough to transcribe one at a time, in call order. A
    /// speaker's pauses stay inside one turn while the other side is silent, up to `longest`.
    func turns(longest: Double = 45) -> [CallTurn] {
        let caller = speech(.caller), you = speech(.you)
        func overlaps(_ gap: ClosedRange<Double>, _ other: [ClosedRange<Double>]) -> Bool {
            other.contains { $0.overlaps(gap) }
        }
        var turns: [CallTurn] = []
        for (speaker, stretches, other) in [(CallSpeaker.caller, caller, you), (.you, you, caller)] {
            var current: ClosedRange<Double>?
            for stretch in stretches {
                if let open = current, stretch.lowerBound - open.upperBound < 2,
                   stretch.upperBound - open.lowerBound <= longest,
                   !overlaps(open.upperBound...max(open.upperBound, stretch.lowerBound), other) {
                    current = open.lowerBound...stretch.upperBound
                } else {
                    if let open = current { turns += split(open, speaker: speaker, longest: longest) }
                    current = stretch
                }
            }
            if let open = current { turns += split(open, speaker: speaker, longest: longest) }
        }
        return turns.sorted { $0.start == $1.start ? $0.speaker == .caller : $0.start < $1.start }
    }

    /// Cuts an over-long stretch at its quietest moment near each limit, so words stay whole.
    private func split(_ range: ClosedRange<Double>, speaker: CallSpeaker, longest: Double) -> [CallTurn] {
        var pieces: [CallTurn] = [], start = range.lowerBound
        let levels = levels(channel: speaker.channel)
        while range.upperBound - start > longest {
            let from = Int((start + longest * 0.6) / Self.frameSeconds), to = Int((start + longest) / Self.frameSeconds)
            let quietest = (from..<min(to, levels.count)).min { levels[$0] < levels[$1] } ?? to
            let cut = Double(quietest) * Self.frameSeconds
            pieces.append(CallTurn(speaker: speaker, start: start, end: cut)); start = cut
        }
        pieces.append(CallTurn(speaker: speaker, start: start, end: range.upperBound))
        return pieces
    }

    /// One channel of a time range as a mono WAV file.
    func monoWAV(_ speaker: CallSpeaker, from start: Double, to end: Double) -> Data {
        let first = max(0, Int(start * Double(sampleRate))), last = min(frames, Int(end * Double(sampleRate)))
        let count = max(0, last - first)
        var data = Data(capacity: 44 + count * 2)
        func append<T: FixedWidthInteger>(_ value: T) { withUnsafeBytes(of: value.littleEndian) { data.append(contentsOf: $0) } }
        data.append(Data("RIFF".utf8)); append(UInt32(36 + count * 2)); data.append(Data("WAVEfmt ".utf8))
        append(UInt32(16)); append(UInt16(1)); append(UInt16(1)); append(UInt32(sampleRate)); append(UInt32(sampleRate * 2))
        append(UInt16(2)); append(UInt16(16)); data.append(Data("data".utf8)); append(UInt32(count * 2))
        for frame in first..<(first + count) { append(samples[frame * 2 + speaker.channel]) }
        return data
    }

    /// Peak level of both channels across a time range, as `bars` values from 0 to 1.
    func waveform(from start: Double, to end: Double, bars: Int) -> [Double] {
        let first = max(0, Int(start * Double(sampleRate))), last = min(frames, Int(end * Double(sampleRate)))
        guard last > first, bars > 0 else { return Array(repeating: 0, count: max(bars, 0)) }
        let peaks = (0..<bars).map { bar -> Double in
            let from = first + (last - first) * bar / bars, to = max(from + 1, first + (last - first) * (bar + 1) / bars)
            var peak = 0
            for frame in from..<min(to, last) { peak = max(peak, abs(Int(samples[frame * 2])), abs(Int(samples[frame * 2 + 1]))) }
            return Double(peak)
        }
        let loudest = peaks.max() ?? 0
        return peaks.map { loudest > 0 ? $0 / loudest : 0 }
    }
}

struct CallTurn: Equatable, Sendable {
    let speaker: CallSpeaker
    let start: Double
    let end: Double
}
