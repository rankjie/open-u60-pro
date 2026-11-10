import Foundation
import Observation

/// Runs call analyses for the app's lifetime, so leaving a call's page does not stop one.
@Observable @MainActor final class CallAnalyzer {
    static let shared = CallAnalyzer()
    private(set) var stages: [UUID: CallAnalysisStage] = [:]
    private(set) var errors: [UUID: String] = [:]
    /// Results finished while the app was open; saved copies are read from the library.
    private(set) var finished: [UUID: CallInsights] = [:]

    func analyze(_ recording: CallRecording, library: CallRecordingLibrary, account: ChatGPTAccount) {
        let id = recording.id
        guard stages[id] == nil else { return }
        stages[id] = .preparing; errors[id] = nil
        Task {
            defer { stages[id] = nil }
            do {
                guard recording.isFinished else { throw RecordingError.stillRecording }
                let api = try await account.api()
                let url = try await library.download(recording)
                let context = CallAnalysisContext(callerName: recording.contactName, incoming: recording.direction == "incoming",
                                                  startedAt: recording.date)
                let insights = try await Self.run(url, context: context, api: api) { [weak self] stage in
                    await MainActor.run { if self?.stages[id] != nil { self?.stages[id] = stage } }
                }
                try library.saveInsights(insights, id: id)
                finished[id] = insights
                // The transcript also syncs to U60 like an on-device one; a long call keeps it here only.
                do { try await library.saveTranscript(insights.transcript(callerName: recording.callerName), locale: "chatgpt", id: id) }
                catch RecordingError.transcriptTooLarge {}
            } catch {
                if !error.isCancellation { errors[id] = error.localizedDescription }
            }
        }
    }

    func update(_ insights: CallInsights, id: UUID, library: CallRecordingLibrary) throws {
        try library.saveInsights(insights, id: id)
        if finished[id] != nil { finished[id] = insights }
    }

    private nonisolated static func run(_ url: URL, context: CallAnalysisContext, api: ChatGPTAPI,
                                        progress: @escaping @Sendable (CallAnalysisStage) async -> Void) async throws -> CallInsights {
        let audio = try CallAudio(wav: Data(contentsOf: url))
        return try await CallAnalysis.run(audio: audio, context: context, api: api, progress: progress)
    }
}
