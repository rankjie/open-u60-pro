import Foundation

@Observable
@MainActor
final class TrafficUsageViewModel {
    private(set) var report: TrafficUsageReport?
    private(set) var deviceNames: [String: String] = [:]
    private(set) var isResetting = false
    var error: String?

    private let client: AgentClient
    private let poller = PollingLoop()
    @ObservationIgnored private var namesFetchedAt: Date = .distantPast

    init(client: AgentClient) {
        self.client = client
    }

    func startPolling() {
        // The router samples connections every second while asked; polling slower would only
        // stretch its rate window.
        poller.start(interval: .seconds(1), schedule: .fixedInterval) { [weak self] in
            guard let self else { return .failure }
            return await self.refresh() ? .success : .failure
        }
    }

    func stopPolling() {
        poller.stop()
    }

    @discardableResult
    func refresh() async -> Bool {
        do {
            let report: TrafficUsageReport = try await client.get("/api/network/usage")
            if Date().timeIntervalSince(namesFetchedAt) > 30 {
                await refreshNames()
            }
            self.report = report
            error = nil
            return true
        } catch {
            if error.isCancellation { return true }
            self.error = error.localizedDescription
            return false
        }
    }

    func reset() async {
        isResetting = true
        defer { isResetting = false }
        do {
            _ = try await client.postJSON("/api/network/usage/reset")
            await refresh()
        } catch {
            if !error.isCancellation { self.error = error.localizedDescription }
        }
    }

    func name(for owner: TrafficOwner) -> String {
        switch owner.kind {
        case .device: deviceNames[owner.key] ?? owner.ips.first ?? owner.key
        case .process: TrafficUsagePresentation.processName(owner.key)
        case .other: "Other router traffic"
        }
    }

    /// Names come from the same host hints as Connected Devices. A failure keeps the previous
    /// names; rows then fall back to the address.
    private func refreshNames() async {
        guard let data = try? await client.getJSON("/api/network/clients") else { return }
        var devices = DeviceParser.parseHostHints(data["hosts"] as? [String: Any] ?? [:])
        if let leases = data["dhcp_leases"] as? [[String: Any]] {
            DeviceParser.enrichWithDHCP(devices: &devices, leases: leases)
        }
        var names = deviceNames
        for device in devices where device.displayName != device.macAddress {
            names[device.macAddress.uppercased()] = device.displayName
        }
        deviceNames = names
        namesFetchedAt = Date()
    }
}
