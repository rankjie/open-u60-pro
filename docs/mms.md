# MMS

An MMS reaches the router as a WAP-push SMS (an MMS notification) carrying the message's
size, subject and download address. `zte_topsw_wms` stores such an SMS as the placeholder
text `multimedia_information` and deletes the modem's copy, so the address is lost; the
firmware screen shows "MMS center / device does not support MMS".

## Capture

`zte-agent/src/mms/wms.rs` is a second QMI WMS client on the modem (node 3, over QRTR). It
registers for new-message event reports and reads each stored GSM message with `RAW_READ`
as soon as it is reported, before the firmware's cleanup deletes it. Ordinary SMS are
ignored. A message addressed to WAP port 2948 is joined with its other parts (concatenated
pushes), unwrapped from WSP and parsed as an `m-notification-ind`. The record is kept in
`/data/openu60-mms/index.json` (at most 200; a repeated notification with the same
transaction and address is ignored). If the read loses the race against the firmware, the
agent log shows `[mms] raw read of stored message …`.

The placeholder SMS and the record are paired by the SMS sender and service-centre time
stamp, which the firmware copies into its database. `POST /api/sms/list` adds `mms` to every
placeholder message: the record, or `{"status":"unavailable"}` when nothing was captured
for it (for example, it arrived before this agent was installed). The placeholder text
itself reads `MMS message` in the list, push alerts and forwarding.

| `status` | Meaning |
|---|---|
| `notified` | Captured; can be downloaded until `expiresAt` |
| `downloading` | A download is running |
| `downloaded` | `parts` holds the content |
| `failed` | `error` says why; can be retried |
| `unavailable` | Placeholder without a captured notification |

## Download

Downloads happen only when the user asks (`POST /api/mms/{id}/download`, answered `202`
while the download runs in the background; poll `GET /api/mms/{id}`). Abroad
(`simcard_roam` = `International`) the agent refuses with `409
roaming_confirmation_required` unless the body carries `"roamingConfirmed": true`; the app
asks the user first, saying that roaming data may be charged.

MMS is only reachable through the carrier's MMS APN and proxy. Known carriers: China
Unicom (460-01/06/09: APN `3gwap`, proxy `10.0.0.172:80`, MMSC
`http://mmsc.myuni.com.cn`). Other SIMs get `409 mms_carrier_unsupported`.

`zte-agent/src/mms/pdn.rs` then:

1. Adds a firewall chain (`openu60_mms`, IPv4 and IPv6) that drops everything leaving any
   cellular interface (`rmnet_data+`) which did not already have an address, except TCP to
   the MMS proxy. The router's own traffic and LAN clients therefore cannot fall onto the
   new connection even if the firmware makes it the default route.
2. Sets firmware data context 2 to the MMS APN (`zwrt_data set_wwanapn`) and enables it
   (`set_wwaniface`, `roam_enable` 1 only when roaming), waits up to 45 s for its interface,
   and routes the proxy's address through it.
3. Fetches the message with `curl` through the proxy on that interface (limit: twice the
   announced size plus 64 KB, at most 2 MB), parses the `m-retrieve-conf`, and sends an
   `m-acknowledge-ind`.
4. Disables context 2, removes the route and the firewall chain. A marker file makes the
   next agent start do the same if the process died with the connection open, and an
   interrupted download is then marked `failed`.

Parts are stored under `/data/openu60-mms/{id}/{index}`; text parts are also decoded into
the record (UTF-8, UTF-16, GBK/GB18030, Big5 and other declared charsets).
`GET /api/mms/{id}/parts/{index}/{offset}` returns a part in 48 KB base64 chunks. The iOS
app caches fetched parts and shows pictures and text in the conversation; other attachments
can be shared.

## Verification

Unit tests cover the SMS, WSP and MMS decoding, pairing, concatenation and the API
refusals; the iOS harness (`mobile/ios/scripts/test_sms_cache.sh`) covers the roaming
confirmation, progress and chunked parts. On the router (2026-10-27), the capture client
starts and the existing placeholder row is matched by the pairing query. Not yet verified
with a real MMS: capture timing against the firmware's deletion, the context 2 connection
and route, and download from the Unicom MMSC.
