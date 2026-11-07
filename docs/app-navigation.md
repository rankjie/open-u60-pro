# App navigation

The normal OpenU60 app has four tabs: Home, Calls, Messages, and Settings. Home
states each reading once. Its only bar item, Internet source, shows the SIM or
Wi-Fi symbol for the current source and opens the SIM Hotspot / Wi-Fi Repeater
switch. Bar items with a symbol (Home's Internet source, Calls' History) move to
the side bar on the iPhone Duo outer display.

Home starts with the internet card: Cellular and the network type for SIM
Hotspot, or the upstream network and band for Wi-Fi Repeater, the connection
state, live cellular download/upload and the last minute of measured samples.
Signal, Battery, Devices and CPU tiles follow in a grid (two columns on a phone,
one row when wide), then the newest unread message thread with its verification
code. Each tile is one number and one line of facts (the Signal tile is titled
with the carrier): SINR, band and the data session's QCI (5QI on 5G SA); battery
power flow (USB input, then the battery's charge or draw, and runtime while
discharging); the hotspot name; CPU temperature. A quiet line at the bottom
shows Local, P2P or Relay for the app- to-router connection, and the data age
only once it is ten seconds old; it opens the connection-details sheet with the
current route, local address, remote pairing and server status, and the router's
internet source. Regular width (the unfolded iPhone Duo, iPad) lists connected
devices and the three newest threads side by side instead. Every signal-bar icon
(Home, signal details, Device Info, eSIM, Live Activity) shows the measured
level: 4 bars from RSRP at -80/-90/-100/-110 dBm, 3G from RSCP, and Wi-Fi scan
results by dBm. Battery percentage uses validated device telemetry. Battery
readings older than ten seconds are shown dimmed with their age. Unknown values
display a dash. Traffic rates expire after five seconds without a fresh sample
and are explicitly labeled cellular traffic when stale; the history chart is
cleared whenever the sample chain breaks rather than bridging the gap. No
generated chart or estimated reading is presented as a measured value.

A paired router's last confirmed Home readings (not traffic) are stored per
router UUID and shown at launch with their age until the first refresh. With a
saved password the app opens straight to the tabs and signs in behind them; an
unreachable router leaves it marked offline on cached state, and only a refused
password returns to the login screen.

While USB is connected, the phone-charging switch sits in the corner of the Battery
tile, with a warning mark when the last change failed. The battery sheet repeats it
with the reason output last stopped and the power reserve. Both switches ask for
confirmation before turning charging on or off. Signal Live Activity controls live inside signal details. Wi-Fi
sharing has an explicit button instead of an invisible card-wide tap target.
Frequent actions sit on the Home sheets they belong to: Wi-Fi & devices links to the
hotspot name and password, Live traffic to the speed test, the battery sheet holds the
charge limit and opens Battery & power, and connection details offer Reboot behind the router password.
Wi-Fi & devices labels each band by its current role: Upstream shows the selected
network and connection state, Hotspot shows the broadcast network, and unused
bands show Disabled. Home and its detail sheets share one internet-status poller.
The Internet card shows SIM Hotspot or Wi-Fi Repeater beside its heading. The
Internet sheet omits a page title and follows the selected source. SIM Hotspot
shows carrier, the SIM-provided phone number (or an explicit not-stored state),
and cellular connection state, with
a mobile data switch and links to roaming & airplane mode, network mode, APN and SIM
settings. It does not scan Wi-Fi.
The phone-number row opens an editor from both Internet and SIM settings. Manual
numbers are saved on U60 by ICCID in `/data/openu60-sim/phone-numbers.json` and
shared by all connected phones. `PUT /api/sim/phone-number` takes `iccid` and
`number`, rejects a changed or unready SIM, and persists atomically. An empty
number removes the manual entry and restores the SIM-provided number. This is
display metadata; it does not write to the SIM card or change the carrier account.
Choosing **Use Wi-Fi repeater** explicitly opens upstream selection. Repeater
mode starts with the upstream → U60 → hotspot diagram, then the selected bands
and network list. Accessibility text sizes use a vertical path.

Password and PIN fields have an eye button that shows the text while typing.

With Contacts access (asked once, at first launch of the tabs), numbers show the saved
contact name throughout: message threads, Codes, conversation titles, Home, call history,
the current call and the widget, with the number as a second line. A saved contact takes
precedence over a service sender's signature. Numbers match however they are written
(+86 138 0013 8000 and 13800138000, 010-12345678 and +86 10 1234 5678) by their last
nine digits after the international prefix and trunk zero; short service numbers match
whole. Calls' Contacts button (beside History, so on the Duo outer display it sits in the
side bar) lists contacts A–Z, Chinese names under their pinyin initial, with search;
picking a number calls it at once when connected, otherwise fills the dialer, and a
contact with several numbers asks which. Declined access shows a link to Settings.
The dialer completes as digits are typed: the best matching contact to tap and
any others in a menu, and the saved name once the number is complete. The number, the
contact row and an error each have a fixed-height row, so none of them moves the keypad or
Call. The message
recipient field takes a name or a number and lists matching contacts. Fax and pager
numbers are left out. Contacts are read on the iPhone only.

Settings groups device networking, cellular/SIM, security, and system controls.
Power & system splits Battery & power (charge limit, power saving, fast boot, auto
sleep) from Restart & reset (Reboot, then Factory Reset). Hotspot settings show each
band's switch, name and password; channel, bandwidth, power, security, hidden network
and Wi-Fi 7 sit one level down under Advanced and share the same Apply.
Hub rows show the last known state (connected devices, network type, battery,
unread messages, connection route) without issuing requests of their own; opening
Settings before Home has polled triggers one batched refresh. Settings screens
report progress in the navigation bar and results in a bottom banner: errors stay
until dismissed or replaced, confirmations fade after four seconds.
Service settings contain message notifications/forwarding, schedules, diagnostics,
and advanced tools. App connection, appearance/refresh, and About have their own
pages. Common actions precede radio locks and other advanced settings. Tools that
only displayed a placeholder are omitted. Existing working tools remain available.

Settings → PandaFan embeds the RouterPanda page. Account login, line selection,
connection and settings control the core on U60 through the same Local/P2P/Relay
transport as other device operations. The native touchscreen shares that runtime
through Home menu → 帮助 → PandaFan. See [PandaFan on U60](panda-router.md).

Home's Live traffic sheet ranks LAN devices and router processes below the chart, by
traffic for today, 7 days, 30 days or since reset, with each one's live rate. On the
SIM uplink, traffic the modem forwarded in hardware is shown as Unattributed. See
[Data usage](traffic-usage.md).

The server list also shows the paths to the selected server: its HTTPS address and the
QUIC doors the service advertises (server README, "QUIC doors"), each with its measured
latency, or, when it did not answer, why: the HTTP status, no answer within 4 seconds, or
what the door's QUIC tunnel reported (handshake unfinished or timed out, pin mismatch,
connection closed). Automatic uses the first path that answers before each connection; a chosen path
is used while it answers. Connection details name the path in use.

Calls owns the dialer, in-call controls, and connection/pairing sheet. Its server
row and Home's connection details lead to one shared server list with manual
selection and address management. Empty Call recalls the selected U60's latest
outgoing number without dialing; another tap places the call. Incoming numbers
are not used for recall. History includes incoming, outgoing and missed calls;
the dialer shows the current U60 line, while History and individual SMS retain
their own number/SIM snapshots from the event. Old entries without a snapshot
show Line unknown, and a card without a stored number shows its SIM suffix.
recordings belong to individual call details. Star and pound have independently
centered glyphs, with keypad dimensions based on the physical iPhone's Phone app.
A valid CallKit answer requests the current
call screen immediately, before microphone permission or the modem response.
The request survives creation of the authenticated tab view, selects Calls,
clears its history navigation path and closes its connection sheet. Returning
to the app during a call or restoring an ongoing call requests the same route;
ordinary ringing snapshots do not repeatedly interrupt navigation. Ending the
call clears the pending presentation request.

On 2026-10-22, a real incoming call on L16 verified notification-answer
navigation in the complete signed app: Settings was selected while the Calls
stack retained a recording detail, and answering from the system banner opened
the current call controls directly. The isolated lifecycle checks cover the
answer request before asynchronous work, repeated ringing snapshots, foreground
reopening, restoration of ongoing calls and stale actions after call end.

Messages shows an unread badge on its tab, updated by push delivery as well as
list reads. The app icon badge is unread messages plus missed calls not yet seen in
Call History (the Calls tab shows the latter); the app sets it while it runs, so a
push that arrives while it is suspended does not change it. Messages opens on Codes:
every incoming verification code, newest first, grouped into Today, Yesterday, the
previous seven days and then months, each with its full message and a copy
button. Copying marks the message read. A code turns grey with a plain button once
copied (remembered on this iPhone) or once its stated lifetime has run out. All is the thread list. A horizontal swipe pages between the two as well as the
switch, which badges each with its unread count (unread code messages for Codes,
all unread for All). Because swipes page, a thread is deleted from its long-press
menu. The gear opens message settings. Unread rows in both are tinted, and unread
codes are tagged New. Threads from service senders are named by their signature
(for example 【京东】), which is removed from the preview.

A code is a 4–8 digit run (or two groups of three, as in 123 456) closest to a code
keyword and within 40 characters of it, preferring one after the keyword; letters-
and-digits codes count only right after a specific keyword (验证码：A7K9Q2). Card
endings (尾号), quantities and dates, phone numbers (after 致电, 客服 and the like, or
the sender's own number) and parts of web or mail addresses are not codes. A
stated lifetime (1分钟内有效, valid for 10 minutes) gives the code a countdown and
retires it at expiry; without one, a code is current for a day. In a conversation an
incoming code message is a card with the code, a copy button, the countdown and the
message with the code highlighted. Thread rows, Home and the widget offer current
codes only. The
SIM line is shown on rows only when the inbox spans more than one known line, and in a
conversation only where it starts or changes. At regular width Messages is a
split view of threads and the open conversation. Message
settings have one shared destination from Settings and the contextual Messages
menu. Messages always shows all storage locations together. Compose and message
screens keep explicit keyboard dismissal and normal back/cancel navigation.

The Messages & Calls widget (Home Screen sizes only) shows the newest threads with unread
dots and day-fresh verification codes, and the newest calls with missed calls in red. It
renders what the app last loaded: the app republishes whenever its inbox or call history
changes (with each code's expiry, at which the widget redraws), to a keychain item in the `com.beexio.openu60.shared` group, because the signing
profiles carry no App Group. Rows open `openu60://messages/<thread>` or
`openu60://calls/history`.

History and Messages restore a persistent, router-UUID-scoped cache before any
network request. Returning to either page reuses a successful refresh for 30
seconds; pull-to-refresh and a new SMS notification bypass that window. Requests
run with existing rows visible. List reconciliation inserts, updates, moves and
removes only affected IDs; unchanged records are left in place. Complete history
pagination is required before reconciling removals, so a failed later page cannot
truncate the cache. Network errors and cancellation retain cached content.
Acknowledged message reads/deletes and recording deletion update the cache too;
an older request cannot undo them. A router change clears the previous device's
visible rows and loads that router's cache. Devices used only through local login
still support SMS; disk caching starts once a stable router UUID is available
through pairing, rather than treating a reusable LAN address as device identity.
Cache files use atomic writes and iOS file protection; malformed or unwritable
files surface an error and can be repaired by a successful refresh.

Verification on 2026-10-21 used the complete Beexio-signed app on L16, without
verification-shell build flags. Build, native navigation, light/dark layouts, and
management via the deployed server were checked. Multi-phone ringing, exclusive
answer ownership, reconnect behavior, and per-phone SMS/VoIP retry persistence
are covered by server and isolated native lifecycle tests. Simultaneous real
PushKit/CallKit operation on L16 and L17 still needs device tests.
