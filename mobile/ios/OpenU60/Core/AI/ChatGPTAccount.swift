import AuthenticationServices
import Foundation
import Network
import Observation
import SwiftUI

/// The ChatGPT account the app uses for transcription and call insights. Tokens stay in the
/// Keychain on this iPhone and are refreshed shortly before they expire.
@Observable @MainActor final class ChatGPTAccount {
    static let shared = ChatGPTAccount()
    private static let keychainKey = "chatgpt_credentials"
    private(set) var identity: ChatGPTCredentials.Identity?
    var isSignedIn: Bool { identity != nil }
    @ObservationIgnored private var credentials: ChatGPTCredentials?
    @ObservationIgnored private var refreshing: Task<ChatGPTCredentials, Error>?

    private init() {
        guard let saved = KeychainHelper.load(key: Self.keychainKey) else { return }
        do {
            let credentials = try JSONDecoder().decode(ChatGPTCredentials.self, from: Data(saved.utf8))
            identity = try credentials.identity
            self.credentials = credentials
        } catch {
            // Saved by an incompatible build: the only way forward is a new sign-in.
            KeychainHelper.delete(key: Self.keychainKey)
        }
    }

    /// Opens OpenAI's sign-in page. Its redirect goes to a listener on this iPhone's loopback
    /// port, which answers by sending the browser to the app's scheme to close the sheet.
    func signIn(using session: WebAuthenticationSession) async throws {
        let pkce = ChatGPTAuth.PKCE()
        let callback = try LoopbackCallback(port: ChatGPTAuth.callbackPort, state: pkce.state)
        defer { callback.stop() }
        try await callback.ready()
        _ = try await session.authenticate(using: ChatGPTAuth.authorizeURL(pkce), callbackURLScheme: LoopbackCallback.scheme,
                                           preferredBrowserSession: .shared)
        let code = try callback.result()
        try store(try await ChatGPTAuth.exchange(code: code, pkce: pkce))
    }

    /// Forgets the sign-in here at once. Revoking it with OpenAI is best effort: offline, the
    /// token simply goes unused until it expires.
    func signOut() {
        if let credentials { Task.detached { try? await ChatGPTAuth.revoke(credentials) } }
        forget()
    }

    private func forget() {
        refreshing?.cancel(); refreshing = nil
        credentials = nil; identity = nil
        KeychainHelper.delete(key: Self.keychainKey)
    }

    func api() async throws -> ChatGPTAPI {
        guard var current = credentials else { throw ChatGPTError.signedOut }
        if current.needsRefresh() {
            let task = refreshing ?? Task { [current] in try await ChatGPTAuth.refresh(current) }
            refreshing = task
            defer { if refreshing == task { refreshing = nil } }
            do { current = try await task.value }
            catch ChatGPTError.signedOut { forget(); throw ChatGPTError.signedOut }
            if credentials != current { try store(current) }
        }
        return ChatGPTAPI(accessToken: current.accessToken, accountID: try current.identity.accountID)
    }

    private func store(_ value: ChatGPTCredentials) throws {
        let identity = try value.identity
        KeychainHelper.save(key: Self.keychainKey, value: String(decoding: try JSONEncoder().encode(value), as: UTF8.self))
        credentials = value; self.identity = identity
    }
}

/// Receives the OAuth redirect on `http://localhost:<port>/auth/callback`.
private final class LoopbackCallback: @unchecked Sendable {
    static let scheme = "openu60-chatgpt"
    private let listener: NWListener
    private let state: String
    private let lock = NSLock()
    private var outcome: Result<String, Error>?
    private var started: CheckedContinuation<Void, Error>?
    private var startResult: Result<Void, Error>?

    enum Failure: LocalizedError {
        case portBusy, noCode, denied(String)
        var errorDescription: String? {
            switch self {
            case .portBusy: "Another app is using the sign-in port. Close it and try again."
            case .noCode: "Sign-in did not finish."
            case .denied(let reason): "Sign-in was refused: \(reason)"
            }
        }
    }

    init(port: UInt16, state: String) throws {
        let parameters = NWParameters.tcp
        parameters.requiredInterfaceType = .loopback
        parameters.allowLocalEndpointReuse = true
        listener = try NWListener(using: parameters, on: NWEndpoint.Port(rawValue: port)!)
        self.state = state
        listener.newConnectionHandler = { [weak self] connection in self?.serve(connection) }
        listener.stateUpdateHandler = { [weak self] state in
            switch state {
            case .ready: self?.started(.success(()))
            case .failed, .cancelled: self?.started(.failure(Failure.portBusy))
            default: break
            }
        }
        listener.start(queue: .global(qos: .userInitiated))
    }

    func ready() async throws {
        try await withCheckedThrowingContinuation { continuation in
            lock.lock()
            if let startResult { lock.unlock(); continuation.resume(with: startResult); return }
            started = continuation; lock.unlock()
        }
    }

    private func started(_ result: Result<Void, Error>) {
        lock.lock()
        guard startResult == nil else { lock.unlock(); return }
        startResult = result; let waiting = started; started = nil
        lock.unlock()
        waiting?.resume(with: result)
    }

    func stop() { listener.cancel() }

    func result() throws -> String {
        lock.lock(); defer { lock.unlock() }
        guard let outcome else { throw Failure.noCode }
        return try outcome.get()
    }

    private func serve(_ connection: NWConnection) {
        connection.start(queue: .global(qos: .userInitiated))
        connection.receive(minimumIncompleteLength: 1, maximumLength: 16384) { [weak self] data, _, _, _ in
            guard let self else { connection.cancel(); return }
            let request = data.flatMap { String(data: $0, encoding: .utf8) } ?? ""
            let target = request.split(separator: " ", maxSplits: 2).dropFirst().first.map(String.init) ?? ""
            let response: String
            if let url = URL(string: "http://localhost" + target), url.path == "/auth/callback" {
                // Only this request's state may end the sign-in; anything else is ignored.
                response = self.record(url)
                    ? "HTTP/1.1 302 Found\r\nLocation: \(Self.scheme)://done\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    : "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                response = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            }
            connection.send(content: Data(response.utf8), completion: .contentProcessed { _ in connection.cancel() })
        }
    }

    private func record(_ url: URL) -> Bool {
        let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems ?? []
        func value(_ name: String) -> String? { items.first { $0.name == name }?.value }
        guard value("state") == state else { return false }
        let outcome: Result<String, Error> = value("code").map { .success($0) }
            ?? .failure(Failure.denied(value("error_description") ?? value("error") ?? "unknown"))
        lock.lock(); if self.outcome == nil { self.outcome = outcome }; lock.unlock()
        return true
    }
}
