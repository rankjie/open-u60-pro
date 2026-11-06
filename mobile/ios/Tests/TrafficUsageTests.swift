import Foundation

// Run: sh mobile/ios/scripts/test_traffic_usage.sh
@main
struct TrafficUsageTests {
    static func owner(_ kind: String, _ id: String, today: UInt64, all: UInt64,
                      down: Double = 0, up: Double = 0) -> String {
        """
        {"kind":"\(kind)","id":"\(id)","ips":[],"download_rate":\(down),"upload_rate":\(up),
         "connections":1,"last_active":1,"today":{"download":\(today),"upload":0},
         "last_7_days":{"download":\(today),"upload":0},"last_30_days":{"download":\(all),"upload":0},
         "all":{"download":\(all),"upload":5}}
        """
    }

    static func main() {
        let json = """
        {"since":1793606004,"window_ms":2027,"events_lost":2,"owners":[
         \(owner("device", "AA:BB:CC:DD:EE:01", today: 10, all: 900, down: 300_000, up: 1_000)),
         \(owner("device", "AA:BB:CC:DD:EE:02", today: 50, all: 100, down: 100_000)),
         \(owner("process", "pandacore", today: 50, all: 400, down: 390_000)),
         \(owner("other", "other", today: 0, all: 1))]}
        """
        let report = try! JSONDecoder().decode(TrafficUsageReport.self, from: Data(json.utf8))
        precondition(report.eventsLost == 2 && report.windowMs == 2027 && report.owners.count == 4)
        let first = report.owners[0]
        precondition(first.kind == .device && first.key == "AA:BB:CC:DD:EE:01")
        precondition(first.usage(.all) == TrafficBytes(download: 900, upload: 5) && first.usage(.all).total == 905)

        // Ranking follows the chosen period; equal totals keep a stable order.
        let today = TrafficUsagePresentation.ranked(report.owners, period: .today).map(\.key)
        precondition(today == ["AA:BB:CC:DD:EE:02", "pandacore", "AA:BB:CC:DD:EE:01", "other"], "\(today)")
        let all = TrafficUsagePresentation.ranked(report.owners, period: .all).map(\.key)
        precondition(all == ["AA:BB:CC:DD:EE:01", "pandacore", "AA:BB:CC:DD:EE:02", "other"], "\(all)")

        // Modem rate matching the devices: nothing unattributed, and PandaFan's re-sent bytes
        // do not count as attributed.
        precondition(TrafficUsagePresentation.unattributedRate(
            modemDownload: 410_000, modemUpload: 1_000, owners: report.owners) == nil)
        // Hardware-forwarded cellular traffic leaves a large gap.
        let gap = TrafficUsagePresentation.unattributedRate(
            modemDownload: 4_400_000, modemUpload: 60_000, owners: report.owners)
        precondition(gap?.download == 4_000_000 && gap?.upload == 59_000)
        // A small absolute gap is noise even when it is a large share.
        precondition(TrafficUsagePresentation.unattributedRate(
            modemDownload: 420_000, modemUpload: 20_000, owners: report.owners) == nil)
        precondition(TrafficUsagePresentation.processName("pandacore") == "PandaFan")
        precondition(TrafficUsagePresentation.processName("ntpd") == "ntpd")
        print("traffic usage decoding, ranking and attribution checks passed")
    }
}
