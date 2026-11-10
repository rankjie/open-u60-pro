import Foundation

/// What ChatGPT made of one recorded call, kept on the iPhone beside the recording.
struct CallInsights: Codable, Equatable, Sendable {
    struct Line: Codable, Equatable, Sendable {
        let speaker: CallSpeaker
        let start: Double
        let end: Double
        let text: String
    }
    enum Risk: String, Codable, Sendable { case none, low, medium, high }
    enum MomentKind: String, Codable, CaseIterable, Sendable { case money, schedule, request, promise, concern }
    struct Moment: Codable, Equatable, Sendable {
        let kind: MomentKind
        let speaker: CallSpeaker
        let quote: String
        /// Where the quote is heard, estimated from its place in the transcribed turn.
        let at: Double
        let clipEnd: Double
    }
    struct NextStep: Codable, Equatable, Sendable {
        let label: String
        let owner: CallSpeaker
        /// Calendar day as YYYY-MM-DD.
        let due: String?
        var done: Bool
    }

    let model: String
    let createdAt: Date
    let duration: Double
    let lines: [Line]
    let talk: [Double]
    let title: String
    let summary: String
    let risk: Risk
    let riskReason: String
    let moments: [Moment]
    var nextSteps: [NextStep]

    func talkSeconds(_ speaker: CallSpeaker) -> Double { talk[speaker.channel] }

    /// The transcript as plain text, one turn per line.
    func transcript(callerName: String) -> String {
        lines.map { "\(Self.clock($0.start)) \($0.speaker == .you ? "You" : callerName): \($0.text)" }.joined(separator: "\n")
    }

    static func clock(_ seconds: Double) -> String {
        let whole = max(0, Int(seconds.rounded(.down)))
        return String(format: "%d:%02d", whole / 60, whole % 60)
    }
}

/// Facts about the call the model needs to read the transcript the right way round.
struct CallAnalysisContext: Sendable {
    let callerName: String?
    let incoming: Bool
    let startedAt: Date
    var timeZone: TimeZone = .current
}

enum CallAnalysisStage: Equatable, Sendable {
    case preparing
    case transcribing(done: Int, total: Int)
    case writing(summary: String)
}

enum CallAnalysisError: LocalizedError {
    case noSpeech
    var errorDescription: String? { "No speech was found in this recording." }
}

enum CallAnalysis {
    /// Fast enough to have the summary on screen within a few seconds; the task is extraction.
    static let model = "gpt-6-luna"
    /// Next steps need dates worked out from "Thursday" or "next week", which the fast model
    /// gets wrong more often. Asked in parallel, so the answer does not take longer.
    static let stepsModel = "gpt-6.1-sol"
    static let parallelTranscriptions = 6

    static func run(audio: CallAudio, context: CallAnalysisContext, api: ChatGPTAPI,
                    progress: @escaping @Sendable (CallAnalysisStage) async -> Void) async throws -> CallInsights {
        await progress(.preparing)
        let turns = audio.turns()
        guard !turns.isEmpty else { throw CallAnalysisError.noSpeech }
        await progress(.transcribing(done: 0, total: turns.count))
        let texts = try await transcribe(turns, audio: audio, api: api) { done in
            await progress(.transcribing(done: done, total: turns.count))
        }
        let lines = zip(turns, texts).compactMap { turn, text in
            text.isEmpty ? nil : CallInsights.Line(speaker: turn.speaker, start: turn.start, end: turn.end, text: text)
        }
        guard !lines.isEmpty else { throw CallAnalysisError.noSpeech }
        await progress(.writing(summary: ""))
        let input = prompt(lines, context: context)
        async let stepsOutput = api.respond(model: stepsModel, effort: "low", instructions: instructions(context, task: stepsTask),
                                            input: input, schemaName: "call_next_steps", schema: stepsSchema)
        let output = try await api.respond(model: model, effort: "none", instructions: instructions(context, task: overviewTask),
                                           input: input, schemaName: "call_overview", schema: overviewSchema) { text in
            await progress(.writing(summary: partialString("summary", in: text) ?? ""))
        }
        let draft = try JSONDecoder().decode(Overview.self, from: Data(output.utf8))
        let steps = try JSONDecoder().decode(Steps.self, from: Data(try await stepsOutput.utf8))
        let talk = [CallSpeaker.caller, .you].map { speaker in audio.speech(speaker).reduce(0) { $0 + $1.upperBound - $1.lowerBound } }
        return CallInsights(
            model: model, createdAt: .now, duration: audio.duration, lines: lines, talk: talk,
            title: draft.title, summary: draft.summary, risk: draft.risk.level, riskReason: draft.risk.reason,
            moments: draft.moments.compactMap { moment($0, lines: lines) }.sorted { $0.at < $1.at },
            nextSteps: steps.nextSteps.map { .init(label: $0.label, owner: $0.owner == "you" ? .you : .caller, due: $0.due, done: false) })
    }

    private static func transcribe(_ turns: [CallTurn], audio: CallAudio, api: ChatGPTAPI,
                                   done: @escaping @Sendable (Int) async -> Void) async throws -> [String] {
        try await withThrowingTaskGroup(of: (Int, String).self) { group in
            var texts = Array(repeating: "", count: turns.count), next = 0, finished = 0
            func start() {
                guard next < turns.count else { return }
                let index = next, turn = turns[index]; next += 1
                // A little audio either side keeps first and last words whole.
                let wav = audio.monoWAV(turn.speaker, from: turn.start - 0.1, to: turn.end + 0.1)
                group.addTask { (index, try await transcribeOnce(wav, api: api)) }
            }
            for _ in 0..<parallelTranscriptions { start() }
            for try await (index, text) in group {
                texts[index] = text; finished += 1
                await done(finished)
                start()
            }
            return texts
        }
    }

    /// One retry covers a dropped connection or a server hiccup; anything else is reported.
    private static func transcribeOnce(_ wav: Data, api: ChatGPTAPI) async throws -> String {
        do { return try await api.transcribe(wav: wav) }
        catch let error as ChatGPTError {
            guard case .http(let status, _) = error, status >= 500 else { throw error }
        } catch let error as URLError where error.code != .cancelled {}
        try await Task.sleep(for: .seconds(1.5))
        return try await api.transcribe(wav: wav)
    }

    static func instructions(_ context: CallAnalysisContext, task: String) -> String {
        let day = DateFormatter()
        day.locale = Locale(identifier: "en_US_POSIX"); day.timeZone = context.timeZone
        day.dateFormat = "EEEE yyyy-MM-dd HH:mm"
        let caller = context.callerName.map { "\"\($0)\"" } ?? "an unknown number"
        return """
        You review a recorded phone call for the owner of the phone line, labelled "You". The other party is \(caller), \
        labelled "Caller". \(context.incoming ? "The caller phoned You." : "You placed the call.") The call started \
        \(day.string(from: context.startedAt)) (\(context.timeZone.identifier)). Each transcript line is a numbered turn \
        with its time; machine transcription may misspell names or numbers.
        Write every field in the language most of the call was spoken in, addressing the owner as "you".
        \(task)
        """
    }

    static let overviewTask = """
        title: the call's subject in at most 6 words.
        summary: 2 or 3 plain sentences on what was said and decided. No preamble.
        risk: how likely the call is a scam or fraud attempt (impersonation, pressure, requests for codes, \
        passwords, payments or personal data). reason: one short sentence, empty when level is none.
        moments: at most 5 turns that matter later: money (prices, payments, amounts), schedule (dates, times, \
        appointments), request (something asked of someone), promise (a commitment), concern (a complaint, \
        warning or pressure). line is the turn number; quote is a short exact excerpt of that turn's text.
        """

    static let stepsTask = """
        nextSteps: at most 4 concrete follow-ups that were agreed or that the call clearly calls for, each owned \
        by you or caller. Leave the list empty when nothing needs doing; never invent tasks. due: the calendar \
        day as YYYY-MM-DD when a day is stated or implied, resolved from the call's start; otherwise null.
        """

    static func prompt(_ lines: [CallInsights.Line], context: CallAnalysisContext) -> String {
        lines.enumerated().map { index, line in
            "#\(index) \(CallInsights.clock(line.start))-\(CallInsights.clock(line.end)) \(line.speaker == .you ? "You" : "Caller"): \(line.text)"
        }.joined(separator: "\n")
    }

    struct Overview: Decodable {
        struct Risk: Decodable { let level: CallInsights.Risk; let reason: String }
        struct Moment: Decodable { let line: Int; let kind: CallInsights.MomentKind; let quote: String }
        let title: String
        let summary: String
        let risk: Risk
        let moments: [Moment]
    }
    struct Steps: Decodable {
        struct Step: Decodable { let label: String; let owner: String; let due: String? }
        let nextSteps: [Step]
    }

    private static func object(_ properties: [(String, [String: Any])]) -> [String: Any] {
        ["type": "object", "additionalProperties": false, "required": properties.map(\.0),
         "properties": Dictionary(uniqueKeysWithValues: properties)]
    }
    private static let string: [String: Any] = ["type": "string"]

    /// Summary comes early in the object so it can be shown while the rest is still written.
    static let overviewSchema: [String: Any] = {
        object([
            ("title", string), ("summary", string),
            ("risk", object([("level", ["type": "string", "enum": ["none", "low", "medium", "high"]]), ("reason", string)])),
            ("moments", ["type": "array", "items": object([
                ("line", ["type": "integer"]),
                ("kind", ["type": "string", "enum": CallInsights.MomentKind.allCases.map(\.rawValue)]),
                ("quote", string)])]),
        ])
    }()

    static let stepsSchema: [String: Any] = object([
        ("nextSteps", ["type": "array", "items": object([
            ("label", string), ("owner", ["type": "string", "enum": ["you", "caller"]]),
            ("due", ["type": ["string", "null"]])])]),
    ])

    /// Places a quote inside its turn. Speech runs at an even pace closely enough to land the
    /// clip on the right words; a quote the model reworded falls back to the turn's opening.
    static func moment(_ draft: Overview.Moment, lines: [CallInsights.Line]) -> CallInsights.Moment? {
        guard lines.indices.contains(draft.line) else { return nil }
        let line = lines[draft.line], text = line.text, length = Double(max(text.count, 1))
        let quote = draft.quote.trimmingCharacters(in: CharacterSet(charactersIn: "\"“”'‘’「」『』 .,。，…"))
        let span = line.end - line.start
        var start = line.start, end = min(line.end, line.start + 8)
        if !quote.isEmpty, let range = text.range(of: quote, options: [.caseInsensitive, .diacriticInsensitive]) {
            let from = Double(text.distance(from: text.startIndex, to: range.lowerBound)) / length
            let to = Double(text.distance(from: text.startIndex, to: range.upperBound)) / length
            start = max(line.start, line.start + from * span - 0.5)
            end = min(line.end, max(line.start + to * span + 0.7, start + 2))
        }
        return .init(kind: draft.kind, speaker: line.speaker, quote: draft.quote, at: start, clipEnd: end)
    }

    /// The value of a string field in JSON that may still be arriving.
    static func partialString(_ key: String, in json: String) -> String? {
        guard let keyRange = json.range(of: "\"\(key)\"") else { return nil }
        var index = keyRange.upperBound
        func skipSpace() { while index < json.endIndex, json[index].isWhitespace { index = json.index(after: index) } }
        skipSpace()
        guard index < json.endIndex, json[index] == ":" else { return nil }
        index = json.index(after: index); skipSpace()
        guard index < json.endIndex, json[index] == "\"" else { return nil }
        index = json.index(after: index)
        var value = ""
        while index < json.endIndex {
            let character = json[index]
            if character == "\"" { return value }
            if character == "\\" {
                let next = json.index(after: index)
                guard next < json.endIndex else { return value }
                var after = json.index(after: next)
                switch json[next] {
                case "n": value.append("\n")
                case "t": value.append("\t")
                case "r": break
                case "u":
                    guard let hexEnd = json.index(next, offsetBy: 5, limitedBy: json.endIndex),
                          let code = UInt32(json[after..<hexEnd], radix: 16) else { return value }
                    if let scalar = Unicode.Scalar(code) { value.unicodeScalars.append(scalar) }
                    after = hexEnd
                default: value.append(json[next])
                }
                index = after
                continue
            }
            value.append(character)
            index = json.index(after: index)
        }
        return value
    }
}
