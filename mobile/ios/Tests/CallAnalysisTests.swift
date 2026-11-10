import Foundation

private var failures = 0
private func expect(_ condition: @autoclosure () -> Bool, _ message: String, line: Int = #line) {
    if !condition() { failures += 1; print("FAIL line \(line): \(message)") }
}

/// Stereo 8 kHz audio with a 1 kHz-ish tone on one channel for each (speaker, start, end).
private func call(_ parts: [(CallSpeaker, Double, Double)], length: Double, noise: Int16 = 0) -> CallAudio {
    let rate = 8000, frames = Int(length * Double(rate))
    var samples = [Int16](repeating: 0, count: frames * 2)
    for frame in 0..<frames {
        for channel in 0..<2 { samples[frame * 2 + channel] = frame % 2 == 0 ? noise : -noise }
    }
    for (speaker, start, end) in parts {
        for frame in Int(start * Double(rate))..<min(frames, Int(end * Double(rate))) {
            samples[frame * 2 + speaker.channel] = Int16(3000 * sin(Double(frame) * 0.8))
        }
    }
    return CallAudio(sampleRate: rate, samples: samples)
}

private func near(_ value: Double, _ target: Double, _ tolerance: Double = 0.25) -> Bool { abs(value - target) <= tolerance }

private func testTurnsFollowTheConversation() {
    let audio = call([(.caller, 0.5, 3), (.you, 3.5, 5), (.caller, 5.6, 8), (.caller, 8.4, 10)], length: 11, noise: 60)
    let turns = audio.turns()
    expect(turns.map(\.speaker) == [.caller, .you, .caller], "turns alternate and a short pause stays inside one turn: \(turns)")
    expect(near(turns[0].start, 0.5) && near(turns[0].end, 3), "first turn spans the speech: \(turns[0])")
    expect(near(turns[2].start, 5.6) && near(turns[2].end, 10), "a 0.4 s pause is bridged: \(turns[2])")
}

private func testPauseIsSplitWhenTheOtherSideSpeaks() {
    let audio = call([(.caller, 0, 2), (.you, 2.3, 2.9), (.caller, 3.2, 5)], length: 6)
    let caller = audio.turns().filter { $0.speaker == .caller }
    expect(caller.count == 2, "a reply between two stretches keeps them apart: \(caller)")
}

private func testSilenceAndClicksAreNotSpeech() {
    expect(call([], length: 5, noise: 80).turns().isEmpty, "background noise is not a turn")
    expect(call([(.you, 1, 1.1)], length: 3).turns().isEmpty, "a 0.1 s click is not a turn")
}

private func testLongMonologueIsCutBelowTheLimit() {
    let audio = call([(.caller, 0, 100)], length: 100)
    let turns = audio.turns(longest: 45)
    expect(turns.count == 3, "100 s of speech becomes three turns: \(turns)")
    expect(turns.allSatisfy { $0.end - $0.start <= 45.01 }, "no turn exceeds the limit")
    expect(zip(turns, turns.dropFirst()).allSatisfy { $0.end == $1.start }, "pieces are contiguous")
}

private func testWAVRoundTripAndChannelExtraction() throws {
    let audio = call([(.you, 1, 2)], length: 3)
    let mono = audio.monoWAV(.you, from: 1, to: 2)
    expect(mono.count == 44 + 8000 * 2, "one second of mono 16-bit audio")
    expect(mono[22] == 1 && mono[24] == 0x40 && mono[25] == 0x1F, "header says mono 8000 Hz")
    // The stereo parser reads back what the agent writes, including a recording cut short.
    var stereo = Data("RIFF".utf8)
    func append<T: FixedWidthInteger>(_ value: T) { withUnsafeBytes(of: value.littleEndian) { stereo.append(contentsOf: $0) } }
    append(UInt32(36 + 400)); stereo.append(Data("WAVEfmt ".utf8)); append(UInt32(16)); append(UInt16(1)); append(UInt16(2))
    append(UInt32(8000)); append(UInt32(32000)); append(UInt16(4)); append(UInt16(16)); stereo.append(Data("data".utf8)); append(UInt32(400))
    for value in [Int16(100), -200, 300, -400] { append(value) }
    let parsed = try CallAudio(wav: stereo)
    expect(parsed.samples == [100, -200, 300, -400] && parsed.frames == 2, "truncated data reads what is present: \(parsed.samples)")
    var mono16 = stereo; mono16[22] = 1
    expect((try? CallAudio(wav: mono16)) == nil, "mono input is refused")
}

private func testWaveformIsNormalised() {
    let levels = call([(.caller, 0, 1)], length: 2).waveform(from: 0, to: 2, bars: 4)
    expect(levels.count == 4 && levels[0] == 1 && levels[3] == 0, "loud start, silent end: \(levels)")
}

private func testPartialSummaryWhileStreaming() {
    let cases: [(String, String?)] = [
        (#"{"title":"A","sum"#, nil),
        (#"{"title":"A","summary":"#, nil),
        (#"{"title":"A","summary":"Dana con"#, "Dana con"),
        (#"{"title":"A", "summary" : "Line\none \"quoted\" ét"#, "Line\none \"quoted\" ét"),
        (#"{"title":"A","summary":"half \u00"#, "half "),
        (#"{"title":"A","summary":"done","risk":{"#, "done"),
    ]
    for (json, expected) in cases {
        expect(CallAnalysis.partialString("summary", in: json) == expected, "\(json) -> \(String(describing: CallAnalysis.partialString("summary", in: json)))")
    }
}

private func testEventStreamCollectsTextAndFailures() throws {
    var events = ServerSentEvents()
    for line in ["event: response.output_text.delta", #"data: {"type":"response.output_text.delta","delta":"{\"a\":"}"#,
                 "", #"data: {"type":"response.output_text.delta","delta":"1}"}"#, #"data: {"type":"response.completed","response":{}}"#] {
        _ = try events.consume(line)
    }
    expect(events.text == #"{"a":1}"# && events.completed, "deltas join and completion is seen")
    var failed = ServerSentEvents()
    do {
        _ = try failed.consume(#"data: {"type":"response.failed","response":{"error":{"message":"Model overloaded"}}}"#)
        expect(false, "a failed response throws")
    } catch let error as ChatGPTError { expect(error == .refused("Model overloaded"), "failure message is kept: \(error)") }
}

private func testMomentLandsOnItsQuote() {
    let line = CallInsights.Line(speaker: .caller, start: 10, end: 20, text: "0123456789ABCDEFGHIJ")
    let placed = CallAnalysis.moment(.init(line: 0, kind: .money, quote: "“ABCDE”"), lines: [line])
    expect(placed.map { near($0.at, 14.5, 0.01) && near($0.clipEnd, 18.2, 0.01) } == true, "quote halfway through the turn: \(String(describing: placed))")
    let reworded = CallAnalysis.moment(.init(line: 0, kind: .money, quote: "something else"), lines: [line])
    expect(reworded.map { $0.at == 10 && $0.clipEnd == 18 } == true, "an unmatched quote plays the turn's opening")
    expect(CallAnalysis.moment(.init(line: 3, kind: .money, quote: "x"), lines: [line]) == nil, "an unknown turn is dropped")
}

private func testDraftsDecodeTheSchemaShapes() throws {
    let overview = #"{"title":"T","summary":"S","risk":{"level":"high","reason":"R"},"moments":[{"line":0,"kind":"concern","quote":"q"}]}"#
    let draft = try JSONDecoder().decode(CallAnalysis.Overview.self, from: Data(overview.utf8))
    expect(draft.risk.level == .high && draft.moments.first?.kind == .concern, "overview fields decode")
    let steps = #"{"nextSteps":[{"label":"L","owner":"you","due":null},{"label":"M","owner":"caller","due":"2026-11-12"}]}"#
    let decoded = try JSONDecoder().decode(CallAnalysis.Steps.self, from: Data(steps.utf8))
    expect(decoded.nextSteps[1].due == "2026-11-12" && decoded.nextSteps[0].due == nil, "steps decode with null and set days")
    for schema in [CallAnalysis.overviewSchema, CallAnalysis.stepsSchema] {
        let properties = schema["properties"] as? [String: Any]
        expect(Set(properties?.keys.map { $0 } ?? []) == Set(schema["required"] as? [String] ?? []), "strict schema requires every property")
    }
}

private func token(_ claims: [String: Any]) -> String {
    let payload = try! JSONSerialization.data(withJSONObject: claims)
    return "e30.\(payload.base64URL).sig"
}

private func testIdentityComesFromTheIDToken() throws {
    let credentials = ChatGPTCredentials(accessToken: "a", refreshToken: "r",
        idToken: token(["email": "a@example.com", "https://api.openai.com/auth": ["chatgpt_account_id": "acct", "chatgpt_plan_type": "plus"]]),
        expiresAt: Date(timeIntervalSince1970: 1000))
    let identity = try credentials.identity
    expect(identity == .init(accountID: "acct", email: "a@example.com", plan: "plus"), "claims read: \(identity)")
    expect(credentials.needsRefresh(at: Date(timeIntervalSince1970: 800)), "refreshes within five minutes of expiry")
    expect(!credentials.needsRefresh(at: Date(timeIntervalSince1970: 600)), "keeps a token with time left")
    let workspaceless = ChatGPTCredentials(accessToken: "a", refreshToken: "r", idToken: token(["email": "a@example.com"]), expiresAt: .now)
    expect((try? workspaceless.identity) == nil, "a sign-in without a ChatGPT account is refused")
}

private func testAuthorizeURLCarriesPKCE() {
    let pkce = ChatGPTAuth.PKCE()
    let items = URLComponents(url: ChatGPTAuth.authorizeURL(pkce), resolvingAgainstBaseURL: false)!.queryItems!
    func value(_ name: String) -> String? { items.first { $0.name == name }?.value }
    expect(value("code_challenge") == pkce.challenge && value("state") == pkce.state && value("redirect_uri") == ChatGPTAuth.redirectURI,
           "authorize URL carries this request's PKCE and state")
    expect(pkce.verifier.count >= 43 && !pkce.verifier.contains("="), "verifier is unpadded base64url")
}

@main struct CallAnalysisTests {
    static func main() throws {
        testTurnsFollowTheConversation()
        testPauseIsSplitWhenTheOtherSideSpeaks()
        testSilenceAndClicksAreNotSpeech()
        testLongMonologueIsCutBelowTheLimit()
        try testWAVRoundTripAndChannelExtraction()
        testWaveformIsNormalised()
        testPartialSummaryWhileStreaming()
        try testEventStreamCollectsTextAndFailures()
        testMomentLandsOnItsQuote()
        try testDraftsDecodeTheSchemaShapes()
        try testIdentityComesFromTheIDToken()
        testAuthorizeURLCarriesPKCE()
        if failures > 0 { print("\(failures) failure(s)"); exit(1) }
        print("CallAnalysisTests passed")
    }
}
