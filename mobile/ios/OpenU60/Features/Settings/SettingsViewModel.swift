import SwiftUI

@Observable
@MainActor
final class SettingsViewModel {
    /// Bound to the text field. Only reaches `UserDefaults` and the client once it parses as a
    /// complete IPv4 address, so the client never chases half-typed input like "192.16".
    var gatewayIP: String {
        didSet {
            guard gatewayIP != oldValue else { return }
            detectionFailed = false
            applyGatewayIfValid()
        }
    }
    var pollInterval: Double {
        didSet { UserDefaults.standard.set(pollInterval, forKey: "poll_interval") }
    }
    var darkModeOverride: Int {
        didSet { UserDefaults.standard.set(darkModeOverride, forKey: "dark_mode_override") }
    }

    var passwordInput: String = ""
    var showSavedConfirmation: Bool = false
    var isDetectingGateway: Bool = false
    var detectionFailed: Bool = false
    private(set) var hasStoredPassword: Bool = false

    private let client: AgentClient
    /// Last address actually written to `UserDefaults` and the client's base URL.
    private var committedGatewayIP: String

    init(client: AgentClient) {
        self.client = client
        let saved = UserDefaults.standard.string(forKey: "gateway_ip") ?? "192.168.0.1"
        self.gatewayIP = saved
        self.committedGatewayIP = saved
        let stored = UserDefaults.standard.double(forKey: "poll_interval")
        self.pollInterval = stored > 0 ? stored : 2.0
        self.darkModeOverride = UserDefaults.standard.integer(forKey: "dark_mode_override")
    }

    // MARK: - Gateway

    /// Called when the field loses focus or the user submits: normalises the text so the address
    /// on screen is always the address requests are going to.
    func commitGatewayIP() {
        applyGatewayIfValid()
        if gatewayIP != committedGatewayIP {
            gatewayIP = committedGatewayIP
        }
    }

    func autoDetectGateway() async {
        isDetectingGateway = true
        detectionFailed = false
        defer { isDetectingGateway = false }

        let startingIP = committedGatewayIP
        let candidates = ["192.168.0.1", "192.168.1.1", "192.168.2.1", "10.0.0.1"]

        // Probe every candidate concurrently without mutating `client.baseURL` mid-probe
        // (changing `client.baseURL` resets AppModel/SessionKey and tears down TabBarView).
        // Never sends stored credentials to unverified hosts.
        let reachable = await withTaskGroup(of: (Int, String)?.self) { group in
            for (index, ip) in candidates.enumerated() {
                group.addTask {
                    await Self.probeAgent(ip: ip) ? (index, ip) : nil
                }
            }
            var found: [(Int, String)] = []
            for await match in group {
                if let match { found.append(match) }
            }
            return found.min(by: { $0.0 < $1.0 })?.1
        }

        guard !Task.isCancelled else { return }
        if let ip = reachable {
            gatewayIP = ip
            return
        }
        detectionFailed = committedGatewayIP == startingIP
    }

    /// Confirms that `ip:9090` speaks the zte-agent API without sending credentials.
    private nonisolated static func probeAgent(ip: String) async -> Bool {
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.timeoutIntervalForRequest = 2
        config.timeoutIntervalForResource = 2.5
        let session = URLSession(configuration: config)
        defer { session.invalidateAndCancel() }

        guard let identityURL = URL(string: "\(agentURL(for: ip))/api/identity") else { return false }
        do {
            let (data, response) = try await session.data(from: identityURL)
            if let http = response as? HTTPURLResponse, http.statusCode == 200,
               let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               json["ok"] as? Bool == true,
               let payload = json["data"] as? [String: Any],
               payload["protocol"] as? Int == 1 {
                return true
            }
        } catch {
            return false
        }

        // Fallback for older agent builds without /api/identity: 200 JSON envelope or 401 unauthorized.
        guard let deviceURL = URL(string: "\(agentURL(for: ip))/api/device") else { return false }
        do {
            let (data, response) = try await session.data(from: deviceURL)
            guard let http = response as? HTTPURLResponse else { return false }
            if http.statusCode == 401 { return true }
            if http.statusCode == 200,
               let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               json["ok"] is Bool {
                return true
            }
        } catch {}
        return false
    }

    private func applyGatewayIfValid() {
        let trimmed = gatewayIP.trimmingCharacters(in: .whitespaces)
        guard trimmed != committedGatewayIP, Self.isValidIPv4(trimmed) else { return }
        committedGatewayIP = trimmed
        UserDefaults.standard.set(trimmed, forKey: "gateway_ip")
        client.baseURL = Self.agentURL(for: trimmed)
    }

    private nonisolated static func agentURL(for ip: String) -> String {
        "http://\(ip):9090"
    }

    private static func isValidIPv4(_ value: String) -> Bool {
        let parts = value.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 4 else { return false }
        return parts.allSatisfy { part in
            guard !part.isEmpty, part.count <= 3,
                  part.allSatisfy({ $0.isASCII && $0.isNumber }),
                  let octet = Int(part) else { return false }
            return octet <= 255
        }
    }

    // MARK: - Password

    func savePassword() {
        guard !passwordInput.isEmpty else { return }
        KeychainHelper.save(key: "router_password", value: passwordInput)
        passwordInput = ""
        hasStoredPassword = true
        showSavedConfirmation = true
    }

    func clearPassword() {
        KeychainHelper.delete(key: "router_password")
        passwordInput = ""
        hasStoredPassword = false
    }

    /// Reads the Keychain off the main thread, on appear rather than from `body`.
    func refreshStoredPasswordState() async {
        hasStoredPassword = await Task.detached {
            KeychainHelper.load(key: "router_password") != nil
        }.value
    }
}
