# Data usage per device and process

Home → **Live traffic** lists internet traffic per LAN device and per router process below
the chart: live download/upload rate and totals for today, the last 7 days, the last 30 days
and since the counters were reset (card menu).

## How the router counts

`zte-agent/src/traffic_usage.rs` reads the kernel's connection-tracking byte counters
(`nf_conntrack_acct`, on in the firmware). This is the same source the firmware's own
per-client traffic uses on this platform (`zte_router` falls back to conntrack because
Qualcomm ECM is not loaded).

- Each connection is attributed once, when first seen: to the LAN device that opened it, by
  MAC from the `br-lan` neighbour table (IPv4 and IPv6), or, for the router's own
  connections, to the process holding the socket (`/proc/net/{tcp,udp}[6]` inode →
  `/proc/<pid>/fd`). Router connections are matched in batches at most every 5 seconds,
  and their bytes are held until then. A batch reads each socket table once and scans the
  descriptors of processes already seen using the internet. A scan of all processes
  (~70–100 ms) runs at most once a minute, only for a process not seen before. Router
  connections whose socket closed before a batch (short-lived commands, dnsmasq's per-query
  sockets), and forwarded traffic that is neither from nor to a LAN device, are **Other
  router traffic**. LAN ↔ router, loopback, multicast and link-local traffic is not counted.
- Only byte deltas are added, so live samples and the final counters in the DESTROY event
  never count a byte twice. Totals advance from conntrack NEW/DESTROY netlink events; there
  is no timer while nobody is asking. The event thread drains its queue, then sleeps one
  second, so it wakes at most once a second however many connections open or close. It also
  wakes once when a pending router connection's batch is due. `GET /api/network/usage`
  starts a 1-second sampler (table dump) for live rates; it parks 20 seconds after the last
  request.
- Totals are kept per local calendar day for 31 days, plus all-time totals, in
  `/data/openu60-traffic/usage.json` (written at most every 5 minutes and on reset; a crash
  loses at most that window). At most 128 owners are kept; the least recently active go first.
- If the kernel drops events (netlink buffer overflow), the API reports `events_lost` and the
  app shows that totals are low. Nothing is estimated.

PandaFan's core re-sends LAN devices' proxied traffic from the router, so while it is
connected that traffic appears both under the device and under **PandaFan**.

Apps inside a LAN device are not visible: the firmware's app recognition
(`zte_smart_manage`) was removed for privacy (see [privacy](privacy.md)).

## Cost

Nothing is added to the packet path: no firewall rules, and IPA offload is unchanged.
IPACM and two other processes already subscribe to the same conntrack events
(`/proc/net/netlink`, groups 7), so the kernel builds them anyway; this adds one more
delivery per connection, not per packet. Measured on 2026-11-02 (Wi-Fi uplink) for the
event thread; the rest of the agent used about 500 ms per minute over the same windows:

| Window | Connections | CPU | Wakeups |
|---|---|---|---|
| Idle, steady state, 120 s | — | <10 ms | 12 |
| Load, 45 s (LAN client + router) | 3,700 opened (≈80/s) | 170 ms | 45 |
| Following 150 s while they ended | 7,300 conntrack entries closed | 180 ms | 43 |

The live sampler and the app's 1-second polling run only while the Live traffic sheet is open.

## Cellular hardware offload

On the SIM uplink the IPA hardware NAT (`IPACM_cfg.xml`, 4096 IPv4 entries) forwards
established LAN connections without the kernel, and their conntrack counters stop
advancing. Wi-Fi uplink and PandaFan traffic go through the kernel and are counted fully;
the per-station Wi-Fi counters are not an alternative (they also miss the IPA path:
2026-11-02, `wlan2` reported 352 rx bytes against 265 MB on the interface). While the
uplink is cellular, the sheet compares the modem's own live rate (the chart's
`/api/network/speeds` reading) with the devices' sum and shows the difference as **Unattributed** when it exceeds 32 KB/s and 20 %.
How much cellular LAN traffic stays visible per device has not been measured yet.

## API

`GET /api/network/usage` → `since`, `window_ms`, `events_lost`, and `owners[]` with `kind`
(`device`, `process`, `other`), `id` (MAC, process name or `other`), `ips`,
`download_rate`/`upload_rate` (bytes/s), `connections`, `last_active`, and
`today`/`last_7_days`/`last_30_days`/`all` as `{download, upload}` bytes.
`POST /api/network/usage/reset` clears all totals.

## Verification

On 2026-11-02 (Wi-Fi uplink) a temporary namespace client on `br-lan` downloaded 5,000,000
bytes and the router's own `curl` uploaded 9,474,600 bytes during one run: the client's
MAC was credited 5,216,312 bytes down and `curl` 9,504,918 bytes up (payload plus TLS/TCP
overhead), with live rates following both transfers.
