import CryptoKit
import Foundation

/// A ChatGPT sign-in through the same OAuth client Codex uses. These endpoints are not a
/// published API: they are what Codex itself calls, so a change on OpenAI's side surfaces here
/// as an HTTP error rather than being worked around.
enum ChatGPTAuth {
    static let clientID = "app_EMoamEEZ73f0CkXaXp7hrann"
    static let issuer = URL(string: "https://auth.openai.com")!
    /// The only redirect the Codex client accepts. The app answers it on its own loopback port.
    static let redirectURI = "http://localhost:1455/auth/callback"
    static let callbackPort: UInt16 = 1455

    struct PKCE {
        let verifier: String
        let challenge: String
        let state: String
        init() {
            verifier = Self.random(64)
            challenge = Data(SHA256.hash(data: Data(verifier.utf8))).base64URL
            state = Self.random(32)
        }
        private static func random(_ count: Int) -> String {
            var generator = SystemRandomNumberGenerator()
            return Data((0..<count).map { _ in UInt8.random(in: .min ... .max, using: &generator) }).base64URL
        }
    }

    static func authorizeURL(_ pkce: PKCE) -> URL {
        var components = URLComponents(url: issuer.appending(path: "oauth/authorize"), resolvingAgainstBaseURL: false)!
        components.queryItems = [
            .init(name: "response_type", value: "code"), .init(name: "client_id", value: clientID),
            .init(name: "redirect_uri", value: redirectURI), .init(name: "scope", value: "openid profile email offline_access"),
            .init(name: "code_challenge", value: pkce.challenge), .init(name: "code_challenge_method", value: "S256"),
            .init(name: "state", value: pkce.state), .init(name: "id_token_add_organizations", value: "true"),
            .init(name: "codex_cli_simplified_flow", value: "true"), .init(name: "originator", value: ChatGPTAPI.originator),
        ]
        return components.url!
    }

    static func exchange(code: String, pkce: PKCE, session: URLSession = .shared) async throws -> ChatGPTCredentials {
        var form = URLComponents()
        form.queryItems = [.init(name: "grant_type", value: "authorization_code"), .init(name: "code", value: code),
                           .init(name: "redirect_uri", value: redirectURI), .init(name: "client_id", value: clientID),
                           .init(name: "code_verifier", value: pkce.verifier)]
        var request = URLRequest(url: issuer.appending(path: "oauth/token"))
        request.httpMethod = "POST"
        request.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        request.httpBody = Data(form.percentEncodedQuery!.replacingOccurrences(of: "+", with: "%2B").utf8)
        return try await token(request, previous: nil, session: session)
    }

    static func refresh(_ credentials: ChatGPTCredentials, session: URLSession = .shared) async throws -> ChatGPTCredentials {
        var request = URLRequest(url: issuer.appending(path: "oauth/token"))
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: [
            "client_id": clientID, "grant_type": "refresh_token", "refresh_token": credentials.refreshToken])
        return try await token(request, previous: credentials, session: session)
    }

    /// Ends the sign-in on OpenAI's side, as Codex does when it logs out.
    static func revoke(_ credentials: ChatGPTCredentials, session: URLSession = .shared) async throws {
        var request = URLRequest(url: issuer.appending(path: "oauth/revoke"))
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: [
            "token": credentials.refreshToken, "token_type_hint": "refresh_token", "client_id": clientID])
        let (data, response) = try await session.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard status == 200 else { throw ChatGPTError.http(status, ChatGPTError.message(data)) }
    }

    private struct TokenResponse: Decodable {
        let access_token: String
        let refresh_token: String?
        let id_token: String?
        let expires_in: Double?
    }

    private static func token(_ request: URLRequest, previous: ChatGPTCredentials?, session: URLSession) async throws -> ChatGPTCredentials {
        let (data, response) = try await session.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard status == 200 else {
            // A refused refresh token means the sign-in is over; other failures may pass.
            if previous != nil, (400..<500).contains(status) { throw ChatGPTError.signedOut }
            throw ChatGPTError.http(status, ChatGPTError.message(data))
        }
        let token = try JSONDecoder().decode(TokenResponse.self, from: data)
        guard let refresh = token.refresh_token ?? previous?.refreshToken,
              let id = token.id_token ?? previous?.idToken else { throw ChatGPTError.badResponse }
        let expiry = try JWT.claims(token.access_token)["exp"] as? Double
        let credentials = ChatGPTCredentials(accessToken: token.access_token, refreshToken: refresh, idToken: id,
            expiresAt: Date(timeIntervalSince1970: expiry ?? Date.now.timeIntervalSince1970 + (token.expires_in ?? 3600)))
        _ = try credentials.identity
        return credentials
    }
}

struct ChatGPTCredentials: Codable, Equatable, Sendable {
    let accessToken: String
    let refreshToken: String
    let idToken: String
    let expiresAt: Date

    struct Identity: Equatable, Sendable {
        let accountID: String
        let email: String?
        let plan: String?
    }

    var identity: Identity {
        get throws {
            let claims = try JWT.claims(idToken)
            let auth = claims["https://api.openai.com/auth"] as? [String: Any]
            guard let account = auth?["chatgpt_account_id"] as? String, !account.isEmpty else { throw ChatGPTError.noAccount }
            return Identity(accountID: account, email: claims["email"] as? String, plan: auth?["chatgpt_plan_type"] as? String)
        }
    }

    func needsRefresh(at date: Date = .now) -> Bool { expiresAt.timeIntervalSince(date) < 300 }
}

enum JWT {
    static func claims(_ token: String) throws -> [String: Any] {
        let parts = token.split(separator: ".")
        guard parts.count == 3, let payload = Data(base64URL: String(parts[1])),
              let claims = try JSONSerialization.jsonObject(with: payload) as? [String: Any] else { throw ChatGPTError.badResponse }
        return claims
    }
}

enum ChatGPTError: LocalizedError, Equatable {
    case signedOut, noAccount, badResponse, emptyResponse
    case http(Int, String?)
    case refused(String)

    var errorDescription: String? {
        switch self {
        case .signedOut: "Sign in with ChatGPT to continue."
        case .noAccount: "This sign-in has no ChatGPT account."
        case .badResponse: "ChatGPT returned a response the app could not read."
        case .emptyResponse: "ChatGPT returned no result."
        case .http(429, _): "ChatGPT usage limit reached. Try again later."
        case .http(let status, let message): message.map { "ChatGPT: \($0)" } ?? "ChatGPT request failed (HTTP \(status))."
        case .refused(let message): "ChatGPT: \(message)"
        }
    }

    static func message(_ data: Data) -> String? {
        guard let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        if let error = object["error"] as? [String: Any], let message = error["message"] as? String { return message }
        if let detail = object["detail"] as? String { return detail }
        return nil
    }
}

/// Requests made with a signed-in ChatGPT account.
struct ChatGPTAPI: Sendable {
    static let originator = "codex_cli_rs"
    static let base = URL(string: "https://chatgpt.com/backend-api")!
    let accessToken: String
    let accountID: String
    var session: URLSession = .shared

    private func request(_ path: String) -> URLRequest {
        var request = URLRequest(url: Self.base.appending(path: path))
        request.httpMethod = "POST"
        request.setValue("Bearer \(accessToken)", forHTTPHeaderField: "Authorization")
        request.setValue(accountID, forHTTPHeaderField: "chatgpt-account-id")
        request.setValue(Self.originator, forHTTPHeaderField: "originator")
        request.timeoutInterval = 90
        return request
    }

    private static func check(_ response: URLResponse, body: () async throws -> Data) async throws {
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard status == 200 else {
            if status == 401 { throw ChatGPTError.signedOut }
            throw ChatGPTError.http(status, ChatGPTError.message(try await body()))
        }
    }

    /// Speech to text through ChatGPT's dictation endpoint; the language is detected.
    func transcribe(wav: Data) async throws -> String {
        let boundary = UUID().uuidString
        var request = request("transcribe")
        request.setValue("multipart/form-data; boundary=\(boundary)", forHTTPHeaderField: "Content-Type")
        var body = Data("--\(boundary)\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n".utf8)
        body.append(wav); body.append(Data("\r\n--\(boundary)--\r\n".utf8))
        let (data, response) = try await session.upload(for: request, from: body)
        try await Self.check(response) { data }
        struct Result: Decodable { let text: String }
        return try JSONDecoder().decode(Result.self, from: data).text.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// One Responses turn constrained to a JSON schema. `partial` receives the text so far.
    func respond(model: String, effort: String, instructions: String, input: String, schemaName: String, schema: [String: Any],
                 partial: @Sendable (String) async -> Void = { _ in }) async throws -> String {
        var request = request("codex/responses")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        request.httpBody = try JSONSerialization.data(withJSONObject: [
            "model": model, "instructions": instructions, "stream": true, "store": false,
            "input": [["type": "message", "role": "user", "content": [["type": "input_text", "text": input]]]],
            "tools": [], "tool_choice": "auto", "parallel_tool_calls": false, "include": [],
            "reasoning": ["effort": effort],
            "text": ["format": ["type": "json_schema", "name": schemaName, "strict": true, "schema": schema]],
        ])
        let (bytes, response) = try await session.bytes(for: request)
        try await Self.check(response) {
            var data = Data(); for try await byte in bytes.prefix(8192) { data.append(byte) }; return data
        }
        var events = ServerSentEvents()
        for try await line in bytes.lines {
            guard let event = try events.consume(line) else { continue }
            if case .delta = event { await partial(events.text) }
            if case .completed = event { break }
        }
        guard events.completed, !events.text.isEmpty else { throw ChatGPTError.emptyResponse }
        return events.text
    }
}

/// Folds a Responses event stream into its output text.
struct ServerSentEvents {
    enum Event { case delta, completed, other }
    private(set) var text = ""
    private(set) var completed = false

    mutating func consume(_ line: String) throws -> Event? {
        guard line.hasPrefix("data:") else { return nil }
        let payload = line.dropFirst(5).trimmingCharacters(in: .whitespaces)
        guard payload != "[DONE]", let object = try JSONSerialization.jsonObject(with: Data(payload.utf8)) as? [String: Any] else { return nil }
        switch object["type"] as? String {
        case "response.output_text.delta":
            text += object["delta"] as? String ?? ""
            return .delta
        case "response.completed":
            completed = true
            return .completed
        case "response.failed", "error":
            let response = object["response"] as? [String: Any]
            let error = (response?["error"] ?? object["error"]) as? [String: Any]
            throw ChatGPTError.refused(error?["message"] as? String ?? object["message"] as? String ?? "The request failed.")
        case "response.incomplete":
            throw ChatGPTError.refused("The answer was cut short.")
        default:
            return .other
        }
    }
}

extension Data {
    var base64URL: String {
        base64EncodedString().replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }
    init?(base64URL: String) {
        var value = base64URL.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        value += String(repeating: "=", count: (4 - value.count % 4) % 4)
        self.init(base64Encoded: value)
    }
}
