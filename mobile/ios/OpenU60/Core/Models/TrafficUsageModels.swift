import Foundation

/// `GET /api/network/usage`: internet traffic per LAN device and per router process, counted
/// by the router from kernel connection tracking.
struct TrafficUsageReport: Decodable, Equatable {
    /// Unix seconds when counting started (first run or last reset).
    let since: TimeInterval
    /// Span the live rates were measured over; 0 until two samples exist.
    let windowMs: Int
    /// Times the kernel dropped connection-end events; those connections' last bytes are missing.
    let eventsLost: Int
    let owners: [TrafficOwner]

    enum CodingKeys: String, CodingKey {
        case since, owners
        case windowMs = "window_ms"
        case eventsLost = "events_lost"
    }
}

struct TrafficBytes: Decodable, Equatable {
    let download: UInt64
    let upload: UInt64

    var total: UInt64 { download &+ upload }
}

enum TrafficPeriod: String, CaseIterable, Identifiable {
    case today, week, month, all

    var id: Self { self }

    var label: String {
        switch self {
        case .today: "Today"
        case .week: "7 days"
        case .month: "30 days"
        case .all: "All"
        }
    }
}

struct TrafficOwner: Decodable, Equatable, Identifiable {
    enum Kind: String, Decodable {
        /// A LAN device; `key` is its MAC (or its address when the router has no MAC for it).
        case device
        /// A router process; `key` is its process name.
        case process
        /// Router traffic whose process could not be resolved, and other forwarded traffic.
        case other
    }

    let kind: Kind
    let key: String
    let ips: [String]
    let downloadRate: Double
    let uploadRate: Double
    let connections: Int
    let today: TrafficBytes
    let lastSevenDays: TrafficBytes
    let lastThirtyDays: TrafficBytes
    let all: TrafficBytes

    var id: String { "\(kind.rawValue)/\(key)" }
    var rate: Double { downloadRate + uploadRate }

    func usage(_ period: TrafficPeriod) -> TrafficBytes {
        switch period {
        case .today: today
        case .week: lastSevenDays
        case .month: lastThirtyDays
        case .all: all
        }
    }

    enum CodingKeys: String, CodingKey {
        case kind, ips, connections, today, all
        case key = "id"
        case downloadRate = "download_rate"
        case uploadRate = "upload_rate"
        case lastSevenDays = "last_7_days"
        case lastThirtyDays = "last_30_days"
    }
}

enum TrafficUsagePresentation {
    /// Largest first; ties keep a stable order so rows do not swap between polls.
    static func ranked(_ owners: [TrafficOwner], period: TrafficPeriod) -> [TrafficOwner] {
        owners.sorted {
            let (a, b) = ($0.usage(period).total, $1.usage(period).total)
            return a != b ? a > b : $0.id < $1.id
        }
    }

    /// Cellular traffic the kernel did not see, in bytes per second (download, upload).
    ///
    /// The modem's hardware path forwards established LAN connections without the kernel, so
    /// conntrack stops counting them while the modem's own counters keep the true rate. Router
    /// processes are left out of the attributed sum: PandaFan's core re-sends LAN devices'
    /// proxied traffic, which would otherwise be counted twice. Returns nil when the gap is
    /// within measurement noise.
    static func unattributedRate(modemDownload: Double, modemUpload: Double,
                                 owners: [TrafficOwner]) -> (download: Double, upload: Double)? {
        let devices = owners.filter { $0.kind == .device }
        let download = max(0, modemDownload - devices.reduce(0) { $0 + $1.downloadRate })
        let upload = max(0, modemUpload - devices.reduce(0) { $0 + $1.uploadRate })
        let significant = { (gap: Double, total: Double) in gap >= 32_768 && gap >= total * 0.2 }
        guard significant(download, modemDownload) || significant(upload, modemUpload) else { return nil }
        return (download, upload)
    }

    static func processName(_ process: String) -> String {
        switch process {
        case "pandacore": "PandaFan"
        case "zte-agent": "OpenU60 agent"
        case "tailscaled": "Tailscale"
        case "dnsmasq": "DNS"
        default: process
        }
    }
}
