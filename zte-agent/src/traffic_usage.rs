//! Internet usage per LAN device and per router process, from the kernel's
//! conntrack byte counters (`nf_conntrack_acct`).
//!
//! Every connection is attributed once, when it is first seen: to the LAN
//! device that opened it (by MAC, from the `br-lan` neighbour table), or, for
//! the router's own connections, to the process that owns the socket. Byte
//! deltas are added to the owner as they are observed, so nothing is counted
//! twice and a finished connection's final counters (from the DESTROY event)
//! are never lost. Totals advance from conntrack events alone; there is no
//! timer while the app is not asking for live rates.
//!
//! Limit: the IPA hardware NAT forwards established IPv4 connections on the
//! cellular uplink without the kernel, and conntrack counters stop advancing
//! for those connections. The Wi-Fi uplink and PandaFan's TUN are forwarded by
//! the kernel and fully counted. The app shows cellular traffic the kernel did
//! not see as unattributed rather than guessing who it belongs to.

// Netlink constants are only read by the Linux I/O module.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const STORE_PATH: &str = "/data/openu60-traffic/usage.json";
const LAN_BRIDGE: &str = "br-lan";
/// Live rates are sampled every second while the app asks for them, then the
/// sampler parks until the next request.
const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const SAMPLE_LINGER: Duration = Duration::from_secs(20);
/// Rate window: newest sample against the one this many ticks earlier.
const RATE_RING: usize = 3;
/// Totals reach `/data` at most this often (and on reset). A crash loses at
/// most this much accounting.
const SAVE_INTERVAL: Duration = Duration::from_secs(300);
const DAYS_KEPT: i64 = 31;
/// Keeps the saved file well under `private_read`'s 256 KiB limit; the least
/// recently active owners are dropped first.
const MAX_OWNERS: usize = 128;
/// A tracked connection missing from this many consecutive dumps is dropped
/// (its DESTROY event was lost). One miss is tolerated because dumps can skip
/// entries while the table is changing.
const DUMP_MISSES_TO_DROP: u8 = 3;
/// Router connections are matched to processes in batches at most this often,
/// never per event. A batch reads the socket tables once and scans the file
/// descriptors of the few processes already seen using the internet.
const SOCKET_RESOLVE_INTERVAL: Duration = Duration::from_secs(5);
/// Scanning every process's file descriptors costs ~70-100 ms on the router
/// (360 processes, 2000 descriptors), so it runs at most this often. Only a
/// process not yet seen using the internet needs one.
const FULL_SOCKET_SCAN_INTERVAL: Duration = Duration::from_secs(60);
/// After handling a batch of conntrack events the thread sleeps this long, so
/// it wakes at most once per interval however many connections open or close.
/// The 4 MiB receive buffer holds a few thousand events.
const EVENT_COALESCE: Duration = Duration::from_secs(1);
const CONTEXT_REFRESH: Duration = Duration::from_secs(15);
const PERIODIC_SWEEP_INTERVAL: Duration = Duration::from_secs(600);
const OVERFLOW_SWEEP_COOLDOWN: Duration = Duration::from_secs(30);
const FLOWS_SWEEP_THRESHOLD: usize = 8192;
const MAX_BATCH_EVENTS: usize = 2048;

// ---------------------------------------------------------------------------
// Conntrack messages
// ---------------------------------------------------------------------------

const NFNL_SUBSYS_CTNETLINK: u16 = 1;
const IPCTNL_MSG_CT_NEW: u16 = 0;
const IPCTNL_MSG_CT_GET: u16 = 1;
const IPCTNL_MSG_CT_DELETE: u16 = 2;
const CT_NEW: u16 = (NFNL_SUBSYS_CTNETLINK << 8) | IPCTNL_MSG_CT_NEW;
const CT_GET: u16 = (NFNL_SUBSYS_CTNETLINK << 8) | IPCTNL_MSG_CT_GET;
const CT_DELETE: u16 = (NFNL_SUBSYS_CTNETLINK << 8) | IPCTNL_MSG_CT_DELETE;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLA_TYPE_MASK: u16 = 0x3fff;

const CTA_TUPLE_ORIG: u16 = 1;
const CTA_TUPLE_REPLY: u16 = 2;
const CTA_COUNTERS_ORIG: u16 = 9;
const CTA_COUNTERS_REPLY: u16 = 10;
const CTA_ID: u16 = 12;
const CTA_TUPLE_IP: u16 = 1;
const CTA_TUPLE_PROTO: u16 = 2;
const CTA_IP_V4_SRC: u16 = 1;
const CTA_IP_V4_DST: u16 = 2;
const CTA_IP_V6_SRC: u16 = 3;
const CTA_IP_V6_DST: u16 = 4;
const CTA_PROTO_NUM: u16 = 1;
const CTA_PROTO_SRC_PORT: u16 = 2;
const CTA_PROTO_DST_PORT: u16 = 3;
const CTA_COUNTERS_BYTES: u16 = 2;
const CTA_COUNTERS32_BYTES: u16 = 4;

const RTM_NEWNEIGH: u16 = 28;
const RTM_GETNEIGH: u16 = 30;
const NDA_DST: u16 = 1;
const NDA_LLADDR: u16 = 2;
const NUD_INCOMPLETE: u16 = 0x01;
const NUD_FAILED: u16 = 0x20;

const IPPROTO_TCP: u8 = 6;
const IPPROTO_UDP: u8 = 17;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tuple {
    src: IpAddr,
    dst: IpAddr,
    sport: u16,
    dport: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CtFlow {
    id: u32,
    proto: u8,
    orig: Tuple,
    reply: Tuple,
    /// Absent when accounting is off or the message carries no counters (NEW).
    orig_bytes: Option<u64>,
    reply_bytes: Option<u64>,
}

/// `(type, flags, payload)` of each netlink message in `buf`.
fn nl_messages(buf: &[u8]) -> Vec<(u16, u16, &[u8])> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 16 <= buf.len() {
        let len = u32::from_ne_bytes(buf[at..at + 4].try_into().unwrap()) as usize;
        if len < 16 || at + len > buf.len() {
            break;
        }
        let kind = u16::from_ne_bytes(buf[at + 4..at + 6].try_into().unwrap());
        let flags = u16::from_ne_bytes(buf[at + 6..at + 8].try_into().unwrap());
        out.push((kind, flags, &buf[at + 16..at + len]));
        at += (len + 3) & !3;
    }
    out
}

/// `(type, payload)` of each netlink attribute in `buf`.
fn nl_attrs(buf: &[u8]) -> Vec<(u16, &[u8])> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 4 <= buf.len() {
        let len = u16::from_ne_bytes(buf[at..at + 2].try_into().unwrap()) as usize;
        if len < 4 || at + len > buf.len() {
            break;
        }
        let kind = u16::from_ne_bytes(buf[at + 2..at + 4].try_into().unwrap()) & NLA_TYPE_MASK;
        out.push((kind, &buf[at + 4..at + len]));
        at += (len + 3) & !3;
    }
    out
}

fn be_u64(b: &[u8]) -> Option<u64> {
    match b.len() {
        8 => Some(u64::from_be_bytes(b.try_into().ok()?)),
        4 => Some(u32::from_be_bytes(b.try_into().ok()?) as u64),
        _ => None,
    }
}

fn parse_tuple(buf: &[u8]) -> Option<(Tuple, u8)> {
    let (mut src, mut dst, mut proto, mut sport, mut dport) = (None, None, None, 0, 0);
    for (kind, data) in nl_attrs(buf) {
        match kind {
            CTA_TUPLE_IP => {
                for (k, v) in nl_attrs(data) {
                    let ip = match (k, v.len()) {
                        (CTA_IP_V4_SRC | CTA_IP_V4_DST, 4) => {
                            IpAddr::from(<[u8; 4]>::try_from(v).ok()?)
                        }
                        (CTA_IP_V6_SRC | CTA_IP_V6_DST, 16) => {
                            IpAddr::from(<[u8; 16]>::try_from(v).ok()?)
                        }
                        _ => continue,
                    };
                    if matches!(k, CTA_IP_V4_SRC | CTA_IP_V6_SRC) {
                        src = Some(ip);
                    } else {
                        dst = Some(ip);
                    }
                }
            }
            CTA_TUPLE_PROTO => {
                for (k, v) in nl_attrs(data) {
                    match (k, v.len()) {
                        (CTA_PROTO_NUM, 1) => proto = Some(v[0]),
                        (CTA_PROTO_SRC_PORT, 2) => sport = u16::from_be_bytes([v[0], v[1]]),
                        (CTA_PROTO_DST_PORT, 2) => dport = u16::from_be_bytes([v[0], v[1]]),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Some((
        Tuple {
            src: src?,
            dst: dst?,
            sport,
            dport,
        },
        proto?,
    ))
}

fn parse_counter(buf: &[u8]) -> Option<u64> {
    nl_attrs(buf)
        .into_iter()
        .find(|(k, _)| matches!(*k, CTA_COUNTERS_BYTES | CTA_COUNTERS32_BYTES))
        .and_then(|(_, v)| be_u64(v))
}

/// A ctnetlink message payload (after `nlmsghdr`): `nfgenmsg` then attributes.
fn parse_ct(payload: &[u8]) -> Option<CtFlow> {
    let attrs = nl_attrs(payload.get(4..)?);
    let mut id = None;
    let (mut orig, mut reply, mut ob, mut rb) = (None, None, None, None);
    for (kind, data) in attrs {
        match kind {
            CTA_TUPLE_ORIG => orig = parse_tuple(data),
            CTA_TUPLE_REPLY => reply = parse_tuple(data),
            CTA_COUNTERS_ORIG => ob = parse_counter(data),
            CTA_COUNTERS_REPLY => rb = parse_counter(data),
            CTA_ID if data.len() == 4 => id = Some(u32::from_be_bytes(data.try_into().ok()?)),
            _ => {}
        }
    }
    let (orig, proto) = orig?;
    let (reply, _) = reply?;
    Some(CtFlow {
        id: id?,
        proto,
        orig,
        reply,
        orig_bytes: ob,
        reply_bytes: rb,
    })
}

/// `RTM_NEWNEIGH` payload on `ifindex` → (address, MAC as `AA:BB:..`).
fn parse_neigh(payload: &[u8], ifindex: i32) -> Option<(IpAddr, String)> {
    if payload.len() < 12 {
        return None;
    }
    let msg_ifindex = i32::from_ne_bytes(payload[4..8].try_into().ok()?);
    let state = u16::from_ne_bytes(payload[8..10].try_into().ok()?);
    if msg_ifindex != ifindex || state & (NUD_INCOMPLETE | NUD_FAILED) != 0 {
        return None;
    }
    let (mut ip, mut mac) = (None, None);
    for (kind, data) in nl_attrs(&payload[12..]) {
        match (kind, data.len()) {
            (NDA_DST, 4) => ip = Some(IpAddr::from(<[u8; 4]>::try_from(data).ok()?)),
            (NDA_DST, 16) => ip = Some(IpAddr::from(<[u8; 16]>::try_from(data).ok()?)),
            (NDA_LLADDR, 6) => mac = Some(format_mac(data)),
            _ => {}
        }
    }
    Some((ip?, mac?))
}

fn format_mac(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(":")
}

// ---------------------------------------------------------------------------
// Attribution
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Owner {
    /// A LAN device, by MAC (or by address if the neighbour table has none).
    Device(String),
    /// A router process, by `comm`.
    Process(String),
    /// Router traffic whose socket closed before it could be resolved, and
    /// forwarded traffic that is neither from nor to a LAN device.
    Other,
}

impl Owner {
    fn key(&self) -> String {
        match self {
            Owner::Device(id) => format!("device/{id}"),
            Owner::Process(name) => format!("process/{name}"),
            Owner::Other => "other/other".into(),
        }
    }

    fn from_key(key: &str) -> Option<Owner> {
        let (kind, id) = key.split_once('/')?;
        match kind {
            "device" => Some(Owner::Device(id.into())),
            "process" => Some(Owner::Process(id.into())),
            "other" => Some(Owner::Other),
            _ => None,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Owner::Device(_) => "device",
            Owner::Process(_) => "process",
            Owner::Other => "other",
        }
    }

    fn id(&self) -> &str {
        match self {
            Owner::Device(id) | Owner::Process(id) => id,
            Owner::Other => "other",
        }
    }
}

/// How a connection is counted: who owns it, and whether the owner's upload
/// is the original direction.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Attribution {
    /// Not internet traffic (LAN ↔ router, loopback, multicast).
    Skip,
    Count { owner: Owner, upload_is_orig: bool },
    /// A router connection; the process is looked up by its local socket.
    RouterSocket { local_port: u16, remote_port: u16, upload_is_orig: bool },
}

/// Addresses the router owns, the LAN prefixes and the LAN neighbours.
#[derive(Default)]
struct NetContext {
    local: HashSet<IpAddr>,
    lan: Vec<(IpAddr, u8)>,
    neighbours: HashMap<IpAddr, String>,
}

fn in_prefix(ip: IpAddr, net: IpAddr, prefix: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let p = prefix.min(32) as u32;
            let mask = if p == 0 { 0 } else { u32::MAX << (32 - p) };
            u32::from(a) & mask == u32::from(b) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let p = prefix.min(128) as u32;
            let mask = if p == 0 { 0 } else { u128::MAX << (128 - p) };
            u128::from(a) & mask == u128::from(b) & mask
        }
        _ => false,
    }
}

fn is_link_scoped(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_multicast() || a.is_broadcast() || a.is_link_local(),
        IpAddr::V6(a) => a.is_multicast() || (a.segments()[0] & 0xffc0) == 0xfe80,
    }
}

impl NetContext {
    fn is_local(&self, ip: IpAddr) -> bool {
        ip.is_loopback() || self.local.contains(&ip)
    }

    /// The LAN device using `ip`, if it is one.
    fn device(&self, ip: IpAddr) -> Option<Owner> {
        if self.is_local(ip) {
            return None;
        }
        if let Some(mac) = self.neighbours.get(&ip) {
            return Some(Owner::Device(mac.clone()));
        }
        if !is_link_scoped(ip) && self.lan.iter().any(|(net, p)| in_prefix(ip, *net, *p)) {
            return Some(Owner::Device(ip.to_string()));
        }
        None
    }

    /// Whether `ip` is on the router or the LAN (never internet).
    fn is_inside(&self, ip: IpAddr) -> bool {
        self.is_local(ip) || is_link_scoped(ip) || self.device(ip).is_some()
    }

    fn attribute(&self, flow: &CtFlow) -> Attribution {
        let (o, r) = (&flow.orig, &flow.reply);
        if let Some(device) = self.device(o.src) {
            if self.is_inside(o.dst) {
                return Attribution::Skip;
            }
            return Attribution::Count { owner: device, upload_is_orig: true };
        }
        // Port forward / DMZ: the reply comes from the LAN device.
        if let Some(device) = self.device(r.src) {
            if self.is_inside(o.src) {
                return Attribution::Skip;
            }
            return Attribution::Count { owner: device, upload_is_orig: false };
        }
        if self.is_local(o.src) {
            if self.is_inside(o.dst) {
                return Attribution::Skip;
            }
            return Attribution::RouterSocket {
                local_port: o.sport,
                remote_port: o.dport,
                upload_is_orig: true,
            };
        }
        if self.is_local(o.dst) {
            if is_link_scoped(o.src) {
                return Attribution::Skip;
            }
            return Attribution::RouterSocket {
                local_port: o.dport,
                remote_port: o.sport,
                upload_is_orig: false,
            };
        }
        if is_link_scoped(o.dst) {
            return Attribution::Skip;
        }
        Attribution::Count { owner: Owner::Other, upload_is_orig: true }
    }
}

/// Socket inodes of `/proc/net/{tcp,udp}[6]` tables, indexed once per batch
/// (the TCP table holds thousands of TIME_WAIT rows under load).
#[derive(Default)]
struct SocketIndex {
    connected: HashMap<(u16, u16), u64>,
    /// Listening TCP and unconnected UDP sockets, by local port.
    unconnected: HashMap<u16, u64>,
}

impl SocketIndex {
    fn add(&mut self, table: &str) {
        let port = |col: &str| {
            col.rsplit_once(':')
                .and_then(|(_, p)| u16::from_str_radix(p, 16).ok())
        };
        for line in table.lines() {
            let cols: Vec<&str> = line.split_whitespace().take(10).collect();
            if cols.len() < 10 {
                continue;
            }
            let (Some(local), Some(remote), Ok(inode)) =
                (port(cols[1]), port(cols[2]), cols[9].parse::<u64>())
            else {
                continue; // header line
            };
            if inode == 0 {
                continue; // TIME_WAIT: no socket left
            }
            if remote == 0 {
                self.unconnected.entry(local).or_insert(inode);
            } else {
                self.connected.entry((local, remote)).or_insert(inode);
            }
        }
    }

    /// The socket bound to `local_port` and connected to `remote_port`, or else
    /// bound to `local_port` and unconnected. A socket connected elsewhere is a
    /// reused port, not this connection.
    fn inode(&self, local_port: u16, remote_port: u16) -> Option<u64> {
        self.connected
            .get(&(local_port, remote_port))
            .or_else(|| self.unconnected.get(&local_port))
            .copied()
    }
}

/// A router connection's local socket, as conntrack sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SocketKey {
    proto: u8,
    local_port: u16,
    remote_port: u16,
}

/// Maps local sockets to the process holding them.
struct SocketOwners {
    /// Socket inode → (pid, process name).
    by_inode: HashMap<u64, (u32, String)>,
    /// Processes that have held a router connection's socket.
    internet_users: HashSet<u32>,
    full_scan: Option<Instant>,
}

impl SocketOwners {
    fn new() -> Self {
        Self {
            by_inode: HashMap::new(),
            internet_users: HashSet::new(),
            full_scan: None,
        }
    }

    /// Resolves what it can: `Some(name)` for a socket whose holder was found,
    /// `None` for a socket that no longer exists. Sockets whose holder was not
    /// found yet are left out and retried by the next batch.
    fn resolve(&mut self, keys: &[SocketKey]) -> HashMap<SocketKey, Option<String>> {
        let index = |paths: &[&str]| {
            let mut index = SocketIndex::default();
            for path in paths {
                if let Ok(table) = std::fs::read_to_string(path) {
                    index.add(&table);
                }
            }
            index
        };
        let needs = |proto| keys.iter().any(|k| k.proto == proto);
        let tcp = if needs(IPPROTO_TCP) { index(&["/proc/net/tcp", "/proc/net/tcp6"]) } else { SocketIndex::default() };
        let udp = if needs(IPPROTO_UDP) { index(&["/proc/net/udp", "/proc/net/udp6"]) } else { SocketIndex::default() };
        let inodes: Vec<(SocketKey, Option<u64>)> = keys
            .iter()
            .map(|k| {
                let index = match k.proto {
                    IPPROTO_TCP => &tcp,
                    IPPROTO_UDP => &udp,
                    _ => return (*k, None),
                };
                (*k, index.inode(k.local_port, k.remote_port))
            })
            .collect();
        let missing = |owners: &Self| {
            inodes.iter().filter_map(|(_, i)| *i).any(|i| !owners.by_inode.contains_key(&i))
        };
        if missing(self) {
            let users: Vec<u32> = self.internet_users.iter().copied().collect();
            for pid in users {
                if !self.scan_pid(pid) {
                    self.internet_users.remove(&pid);
                }
            }
        }
        let mut scanned_all = false;
        if missing(self) && self.full_scan.is_none_or(|t| t.elapsed() >= FULL_SOCKET_SCAN_INTERVAL) {
            scanned_all = true;
            self.full_scan = Some(Instant::now());
            self.by_inode.clear();
            let Ok(procs) = std::fs::read_dir("/proc") else { return HashMap::new() };
            for entry in procs.flatten() {
                if let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() {
                    self.scan_pid(pid);
                }
            }
        }
        let mut out = HashMap::new();
        for (key, inode) in inodes {
            match inode {
                None => {
                    out.insert(key, None);
                }
                Some(inode) => {
                    if let Some((pid, name)) = self.by_inode.get(&inode) {
                        self.internet_users.insert(*pid);
                        out.insert(key, Some(name.clone()));
                    } else if scanned_all {
                        // No process holds it (a kernel socket, or it closed
                        // during the scan): stop retrying.
                        out.insert(key, None);
                    }
                }
            }
        }
        out
    }

    /// Records `pid`'s sockets; false when the process is gone.
    fn scan_pid(&mut self, pid: u32) -> bool {
        let dir = PathBuf::from(format!("/proc/{pid}"));
        let Ok(fds) = std::fs::read_dir(dir.join("fd")) else { return false };
        let mut name = None;
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else { continue };
            let Some(inode) = target
                .to_str()
                .and_then(|t| t.strip_prefix("socket:["))
                .and_then(|s| s.strip_suffix(']'))
                .and_then(|s| s.parse::<u64>().ok())
            else {
                continue;
            };
            let name = name.get_or_insert_with(|| {
                std::fs::read_to_string(dir.join("comm"))
                    .map(|s| s.trim().to_string())
                    .unwrap_or_else(|_| pid.to_string())
            });
            self.by_inode.insert(inode, (pid, name.clone()));
        }
        if self.by_inode.len() > 16_384 {
            // Only targeted scans add without a full rebuild; bound them.
            self.by_inode.clear();
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

/// `[download, upload]` bytes from the owner's point of view.
type Bytes = [u64; 2];

fn add(into: &mut Bytes, down: u64, up: u64) {
    into[0] = into[0].saturating_add(down);
    into[1] = into[1].saturating_add(up);
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
struct OwnerUsage {
    total: Bytes,
    /// Local calendar day number (days since the Unix epoch in router time).
    days: BTreeMap<i64, Bytes>,
    /// Unix seconds of the last counted byte.
    last_active: u64,
    /// Addresses the device was seen using (devices only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ips: Vec<String>,
}

/// What a newly seen connection belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Resolution {
    Skip,
    Owner(Owner, bool),
    /// A router connection waiting for the next socket batch.
    Socket(SocketKey, bool),
}

struct Tracked {
    /// `None` for connections that are not internet traffic, and while
    /// `pending`.
    owner: Option<Owner>,
    /// Router connection whose process is not resolved yet. Its bytes are not
    /// counted until it is, so they all reach the right process.
    pending: Option<SocketKey>,
    upload_is_orig: bool,
    orig: u64,
    reply: u64,
    dump_misses: u8,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    version: u32,
    since: u64,
    owners: BTreeMap<String, OwnerUsage>,
}

struct Ledger {
    since: u64,
    flows: HashMap<u32, Tracked>,
    owners: HashMap<Owner, OwnerUsage>,
    dirty: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Observation {
    /// Startup: record the counters as the baseline without counting them.
    Baseline,
    Live,
    Destroyed,
}

impl Ledger {
    fn fresh(now: u64) -> Self {
        Self {
            since: now,
            flows: HashMap::new(),
            owners: HashMap::new(),
            dirty: true,
        }
    }

    /// Counts `flow`'s counters since it was last observed. `resolve` is only
    /// called for a connection seen for the first time.
    fn observe(
        &mut self,
        flow: &CtFlow,
        observation: Observation,
        day: i64,
        now: u64,
        resolve: &mut dyn FnMut(&CtFlow) -> Resolution,
    ) {
        let (orig, reply) = (flow.orig_bytes.unwrap_or(0), flow.reply_bytes.unwrap_or(0));
        let tracked = match self.flows.entry(flow.id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let (owner, pending, upload_is_orig) = match resolve(flow) {
                    Resolution::Skip => return,
                    Resolution::Owner(owner, up) => (Some(owner), None, up),
                    Resolution::Socket(key, up) => (None, Some(key), up),
                };
                entry.insert(Tracked {
                    owner,
                    pending,
                    upload_is_orig,
                    orig: 0,
                    reply: 0,
                    dump_misses: 0,
                })
            }
        };
        tracked.dump_misses = 0;
        if tracked.pending.is_some() {
            match observation {
                // Hold the bytes back for the process it will resolve to.
                Observation::Live => return,
                // Its socket is gone; nothing can resolve it any more.
                Observation::Destroyed => {
                    tracked.pending = None;
                    tracked.owner = Some(Owner::Other);
                }
                Observation::Baseline => {}
            }
        }
        // Counters only grow for one conntrack id; a smaller value means the
        // message carried none (NEW events), which is not a delta.
        let d_orig = orig.saturating_sub(tracked.orig);
        let d_reply = reply.saturating_sub(tracked.reply);
        tracked.orig = tracked.orig.max(orig);
        tracked.reply = tracked.reply.max(reply);
        let owner = tracked.owner.clone();
        let upload_is_orig = tracked.upload_is_orig;
        let (up, down) = if tracked.upload_is_orig {
            (d_orig, d_reply)
        } else {
            (d_reply, d_orig)
        };
        if observation == Observation::Destroyed {
            self.flows.remove(&flow.id);
        }
        let Some(owner) = owner else { return };
        if observation == Observation::Baseline || (up == 0 && down == 0) {
            return;
        }
        let device_ip = matches!(owner, Owner::Device(_)).then(|| {
            if upload_is_orig { flow.orig.src } else { flow.reply.src }
        });
        let usage = self.owners.entry(owner.clone()).or_default();
        add(&mut usage.total, down, up);
        add(usage.days.entry(day).or_default(), down, up);
        usage.last_active = now;
        self.dirty = true;
        if let Some(ip) = device_ip {
            self.note_ip(&owner, ip);
        }
    }

    fn has_pending(&self) -> bool {
        self.flows.values().any(|t| t.pending.is_some())
    }

    fn pending_sockets(&self) -> Vec<SocketKey> {
        let keys: HashSet<SocketKey> = self.flows.values().filter_map(|t| t.pending).collect();
        keys.into_iter().collect()
    }

    /// Assigns resolved processes to pending connections; a socket that is
    /// gone or unreadable is Other. Held bytes are counted at the next
    /// observation.
    fn settle(&mut self, owners: &HashMap<SocketKey, Option<String>>) {
        for tracked in self.flows.values_mut() {
            let Some(key) = tracked.pending else { continue };
            let Some(found) = owners.get(&key) else { continue };
            tracked.pending = None;
            tracked.owner = Some(found.clone().map(Owner::Process).unwrap_or(Owner::Other));
        }
    }

    /// After a complete dump: forget connections whose DESTROY was missed.
    fn sweep(&mut self, seen: &HashSet<u32>) {
        self.flows.retain(|id, t| {
            if seen.contains(id) {
                return true;
            }
            t.dump_misses += 1;
            t.dump_misses < DUMP_MISSES_TO_DROP
        });
        if self.flows.capacity() > self.flows.len().saturating_mul(4).max(256) {
            self.flows.shrink_to_fit();
        }
    }

    fn note_ip(&mut self, owner: &Owner, ip: IpAddr) {
        if !matches!(owner, Owner::Device(_)) {
            return;
        }
        let ip = ip.to_string();
        if owner.id() == ip {
            return;
        }
        if let Some(usage) = self.owners.get_mut(owner) {
            if !usage.ips.contains(&ip) {
                usage.ips.push(ip);
                if usage.ips.len() > 4 {
                    usage.ips.remove(0);
                }
                self.dirty = true;
            }
        }
    }

    fn prune(&mut self, today: i64) {
        for usage in self.owners.values_mut() {
            usage.days.retain(|day, _| *day > today - DAYS_KEPT);
        }
        if self.owners.len() > MAX_OWNERS {
            let mut by_age: Vec<(u64, Owner)> = self
                .owners
                .iter()
                .map(|(o, u)| (u.last_active, o.clone()))
                .collect();
            by_age.sort();
            for (_, owner) in by_age.into_iter().take(self.owners.len() - MAX_OWNERS) {
                self.owners.remove(&owner);
            }
        }
    }

    fn totals(&self) -> HashMap<Owner, Bytes> {
        self.owners.iter().map(|(o, u)| (o.clone(), u.total)).collect()
    }

    fn connections(&self) -> HashMap<Owner, u32> {
        let mut out = HashMap::new();
        for owner in self.flows.values().filter_map(|t| t.owner.clone()) {
            *out.entry(owner).or_insert(0) += 1;
        }
        out
    }

    fn to_saved(&self) -> Saved {
        Saved {
            version: 1,
            since: self.since,
            owners: self.owners.iter().map(|(o, u)| (o.key(), u.clone())).collect(),
        }
    }

    fn from_saved(saved: Saved) -> Result<Self, String> {
        if saved.version != 1 {
            return Err(format!("unsupported version {}", saved.version));
        }
        let mut owners = HashMap::new();
        for (key, usage) in saved.owners {
            let owner = Owner::from_key(&key).ok_or_else(|| format!("invalid owner {key}"))?;
            owners.insert(owner, usage);
        }
        Ok(Self {
            since: saved.since,
            flows: HashMap::new(),
            owners,
            dirty: false,
        })
    }
}

fn period(usage: &OwnerUsage, today: i64, days: i64) -> Value {
    let mut sum = [0u64; 2];
    for (_, b) in usage.days.range(today - days + 1..=today) {
        add(&mut sum, b[0], b[1]);
    }
    json!({"download": sum[0], "upload": sum[1]})
}

// ---------------------------------------------------------------------------
// Rates
// ---------------------------------------------------------------------------

struct RateSample {
    at: Instant,
    totals: HashMap<Owner, Bytes>,
}

/// Bytes per second per owner between the oldest and newest sample.
fn rates(ring: &VecDeque<RateSample>) -> (HashMap<Owner, [f64; 2]>, u64) {
    let (Some(old), Some(new)) = (ring.front(), ring.back()) else {
        return (HashMap::new(), 0);
    };
    let secs = new.at.duration_since(old.at).as_secs_f64();
    if secs < 0.1 {
        return (HashMap::new(), 0);
    }
    let out = new
        .totals
        .iter()
        .map(|(owner, now)| {
            let before = old.totals.get(owner).copied().unwrap_or([0, 0]);
            let rate = |i: usize| now[i].saturating_sub(before[i]) as f64 / secs;
            (owner.clone(), [rate(0), rate(1)])
        })
        .collect();
    (out, (secs * 1000.0) as u64)
}

// ---------------------------------------------------------------------------
// Service
// ---------------------------------------------------------------------------

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Router-local calendar day of `unix` seconds (uses `/etc/localtime`).
#[allow(deprecated)] // libc::time_t is 64-bit on aarch64 musl.
fn local_day(unix: u64) -> i64 {
    let t = unix as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let offset = if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        0
    } else {
        tm.tm_gmtoff as i64
    };
    (unix as i64 + offset).div_euclid(86_400)
}

struct Resolver {
    context: NetContext,
    refreshed: Option<Instant>,
    sockets: SocketOwners,
}

impl Resolver {
    fn refresh(&mut self, force: bool) {
        if !force && self.refreshed.is_some_and(|t| t.elapsed() < CONTEXT_REFRESH) {
            return;
        }
        self.refreshed = Some(Instant::now());
        match io::interfaces() {
            Ok((local, lan)) => {
                self.context.local = local;
                self.context.lan = lan;
            }
            Err(e) => eprintln!("[traffic] interface addresses: {e}"),
        }
        match io::neighbours() {
            // Keep addresses whose neighbour entry expired: a finished
            // connection's DESTROY can arrive minutes after the device left.
            Ok(found) => self.context.neighbours.extend(found),
            Err(e) => eprintln!("[traffic] neighbour table: {e}"),
        }
        if self.context.neighbours.len() > 4096 {
            self.context.neighbours.clear();
        }
    }

    fn is_unplaced(attribution: &Attribution) -> bool {
        match attribution {
            Attribution::Count { owner: Owner::Other, .. } => true,
            Attribution::Count { owner: Owner::Device(id), .. } => id.parse::<IpAddr>().is_ok(),
            _ => false,
        }
    }

    fn refresh_if_needed(&mut self, flows: &[CtFlow]) {
        if self.refreshed.is_some_and(|t| t.elapsed() < CONTEXT_REFRESH) {
            return;
        }
        if self.refreshed.is_none()
            || flows.iter().any(|f| Self::is_unplaced(&self.context.attribute(f)))
        {
            self.refresh(false);
        }
    }

    fn resolve_cached(&self, flow: &CtFlow) -> Resolution {
        match self.context.attribute(flow) {
            Attribution::Skip => Resolution::Skip,
            Attribution::Count { owner, upload_is_orig } => Resolution::Owner(owner, upload_is_orig),
            Attribution::RouterSocket {
                local_port,
                remote_port,
                upload_is_orig,
            } => Resolution::Socket(
                SocketKey {
                    proto: flow.proto,
                    local_port,
                    remote_port,
                },
                upload_is_orig,
            ),
        }
    }
}

struct Inner {
    ledger: Mutex<Ledger>,
    resolver: Mutex<Resolver>,
    ring: Mutex<VecDeque<RateSample>>,
    last_request: Mutex<Option<Instant>>,
    wake: Condvar,
    events_lost: AtomicU64,
    last_save: Mutex<Instant>,
    last_sweep: Mutex<Instant>,
    last_socket_resolve: Mutex<Option<Instant>>,
    store: PathBuf,
    /// Why accounting is not running, if it is not.
    failure: Mutex<Option<String>>,
}

impl Inner {
    fn ingest(&self, flows: &[CtFlow], observation: Observation) {
        if flows.is_empty() {
            return;
        }
        // Perform any netlink table refresh before acquiring the ledger lock so
        // API status readers never block behind netlink I/O.
        self.resolver.lock().unwrap().refresh_if_needed(flows);
        let now = unix_now();
        let day = local_day(now);
        let mut ledger = self.ledger.lock().unwrap();
        let resolver = self.resolver.lock().unwrap();
        for flow in flows {
            ledger.observe(flow, observation, day, now, &mut |f| resolver.resolve_cached(f));
        }
    }

    /// Matches pending router connections to processes, at most once per
    /// `SOCKET_RESOLVE_INTERVAL`.
    fn resolve_pending(&self) {
        let mut last = self.last_socket_resolve.lock().unwrap();
        if last.is_some_and(|t| t.elapsed() < SOCKET_RESOLVE_INTERVAL) {
            return;
        }
        let keys = self.ledger.lock().unwrap().pending_sockets();
        if keys.is_empty() {
            return;
        }
        *last = Some(Instant::now());
        let owners = self.resolver.lock().unwrap().sockets.resolve(&keys);
        self.ledger.lock().unwrap().settle(&owners);
    }

    /// Dumps the conntrack table, counts every live connection's progress and
    /// forgets the ones whose DESTROY event was missed.
    fn dump(&self, observation: Observation) -> Result<(), String> {
        self.resolver.lock().unwrap().refresh(observation == Observation::Baseline);
        let flows = io::dump()?;
        self.ingest(&flows, observation);
        if observation == Observation::Baseline {
            // Startup: resolve now, so the next observation counts by process.
            *self.last_socket_resolve.lock().unwrap() = None;
        }
        self.resolve_pending();
        let seen: HashSet<u32> = flows.iter().map(|f| f.id).collect();
        self.ledger.lock().unwrap().sweep(&seen);
        *self.last_sweep.lock().unwrap() = Instant::now();
        Ok(())
    }

    fn save_if_due(&self, force: bool) {
        let mut last = self.last_save.lock().unwrap();
        if !force && last.elapsed() < SAVE_INTERVAL {
            return;
        }
        let bytes = {
            let mut ledger = self.ledger.lock().unwrap();
            if !ledger.dirty && !force {
                return;
            }
            ledger.prune(local_day(unix_now()));
            ledger.dirty = false;
            serde_json::to_vec(&ledger.to_saved()).expect("usage ledger serializes")
        };
        *last = Instant::now();
        if let Err(e) = crate::remote_calling::storage::private_write(&self.store, &bytes) {
            eprintln!("[traffic] save {}: {e}", self.store.display());
            self.ledger.lock().unwrap().dirty = true;
        }
    }

    fn is_idle(last_request: &Option<Instant>) -> bool {
        last_request.is_none_or(|t| t.elapsed() > SAMPLE_LINGER)
    }

    fn sample(&self) {
        if let Err(e) = self.dump(Observation::Live) {
            eprintln!("[traffic] dump: {e}");
            return;
        }
        let totals = self.ledger.lock().unwrap().totals();
        let mut ring = self.ring.lock().unwrap();
        if ring.len() >= RATE_RING {
            ring.pop_front();
        }
        ring.push_back(RateSample {
            at: Instant::now(),
            totals,
        });
    }

    fn run_sampler(&self) {
        loop {
            {
                let guard = self.last_request.lock().unwrap();
                let _active = self
                    .wake
                    .wait_while(guard, |t| Self::is_idle(t))
                    .unwrap_or_else(|p| p.into_inner());
            }
            std::thread::sleep(SAMPLE_INTERVAL);
            self.sample();
            self.save_if_due(false);
        }
    }

    /// How long the event thread may block: until the next socket batch is
    /// allowed while router connections wait for one, or until the next
    /// periodic conntrack sweep when flows are tracked.
    fn event_wait(&self) -> Option<Duration> {
        let (has_pending, has_flows) = {
            let ledger = self.ledger.lock().unwrap();
            (ledger.has_pending(), !ledger.flows.is_empty())
        };
        let mut wait: Option<Duration> = None;
        if has_pending {
            let last = *self.last_socket_resolve.lock().unwrap();
            let d = last.map_or(Duration::ZERO, |t| SOCKET_RESOLVE_INTERVAL.saturating_sub(t.elapsed()));
            wait = Some(d);
        }
        if has_flows {
            let sweep_in = PERIODIC_SWEEP_INTERVAL.saturating_sub(self.last_sweep.lock().unwrap().elapsed());
            wait = Some(match wait {
                Some(w) => w.min(sweep_in),
                None => sweep_in,
            });
        }
        wait
    }

    fn run_events(&self, socket: io::EventSocket) {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let readable = match socket.wait(self.event_wait()) {
                Ok(readable) => readable,
                Err(e) => {
                    eprintln!("[traffic] conntrack events: {e}");
                    std::thread::sleep(EVENT_COALESCE);
                    continue;
                }
            };
            let mut created = Vec::new();
            let mut destroyed = Vec::new();
            let mut overflowed = false;
            while readable && created.len() + destroyed.len() < MAX_BATCH_EVENTS {
                match socket.recv(&mut buf, false) {
                    Ok(Some(n)) => {
                        for (kind, _, payload) in nl_messages(&buf[..n]) {
                            let target = match kind {
                                CT_NEW => &mut created,
                                CT_DELETE => &mut destroyed,
                                _ => continue,
                            };
                            if let Some(flow) = parse_ct(payload) {
                                target.push(flow);
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(io::RecvError::Overflow) => {
                        // The kernel dropped events: those connections' final
                        // bytes are lost. Reported in the API, never estimated.
                        overflowed = true;
                        let lost = self.events_lost.fetch_add(1, Ordering::Relaxed) + 1;
                        eprintln!("[traffic] conntrack event buffer overflowed ({lost} times)");
                        break;
                    }
                    Err(io::RecvError::Other(e)) => {
                        eprintln!("[traffic] conntrack events: {e}");
                        break;
                    }
                }
            }
            self.ingest(&created, Observation::Live);
            // While the new sockets are still open; also before counting
            // finished connections, so one that ends inside this batch still
            // finds its process.
            self.resolve_pending();
            self.ingest(&destroyed, Observation::Destroyed);
            let flow_count = self.ledger.lock().unwrap().flows.len();
            let since_sweep = self.last_sweep.lock().unwrap().elapsed();
            let need_sweep = (overflowed && since_sweep >= OVERFLOW_SWEEP_COOLDOWN)
                || (flow_count > FLOWS_SWEEP_THRESHOLD && since_sweep >= OVERFLOW_SWEEP_COOLDOWN)
                || (flow_count > 0 && since_sweep >= PERIODIC_SWEEP_INTERVAL);
            if need_sweep {
                if let Err(e) = self.dump(Observation::Live) {
                    eprintln!("[traffic] periodic sweep dump: {e}");
                    *self.last_sweep.lock().unwrap() = Instant::now();
                }
            }
            self.save_if_due(false);
            if readable {
                std::thread::sleep(EVENT_COALESCE);
            }
        }
    }
}

pub struct TrafficUsage {
    inner: Arc<Inner>,
}

fn load(path: &Path) -> Ledger {
    let now = unix_now();
    if !path.exists() {
        return Ledger::fresh(now);
    }
    let bytes = match crate::remote_calling::storage::private_read(path) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("[traffic] cannot read {}: {e}; starting a new ledger", path.display());
            let _ = std::fs::rename(path, path.with_extension(format!("unreadable-{now}")));
            return Ledger::fresh(now);
        }
    };
    match serde_json::from_slice::<Saved>(&bytes)
        .map_err(|e| e.to_string())
        .and_then(Ledger::from_saved)
    {
        Ok(ledger) => ledger,
        Err(e) => {
            eprintln!("[traffic] invalid {}: {e}; starting a new ledger", path.display());
            let _ = std::fs::rename(path, path.with_extension(format!("invalid-{now}")));
            Ledger::fresh(now)
        }
    }
}

impl TrafficUsage {
    pub fn new() -> Self {
        let store = PathBuf::from(STORE_PATH);
        Self {
            inner: Arc::new(Inner {
                ledger: Mutex::new(load(&store)),
                resolver: Mutex::new(Resolver {
                    context: NetContext::default(),
                    refreshed: None,
                    sockets: SocketOwners::new(),
                }),
                ring: Mutex::new(VecDeque::with_capacity(RATE_RING)),
                last_request: Mutex::new(None),
                wake: Condvar::new(),
                events_lost: AtomicU64::new(0),
                last_save: Mutex::new(Instant::now()),
                last_sweep: Mutex::new(Instant::now()),
                last_socket_resolve: Mutex::new(None),
                store,
                failure: Mutex::new(None),
            }),
        }
    }

    /// Subscribes to conntrack events, then records the live table as the
    /// baseline (subscribing first means no connection can finish unseen).
    pub fn start(&self) {
        let socket = match io::EventSocket::open() {
            Ok(socket) => socket,
            Err(e) => {
                eprintln!("[traffic] conntrack events unavailable: {e}");
                *self.inner.failure.lock().unwrap() = Some(e);
                return;
            }
        };
        if let Err(e) = self.inner.dump(Observation::Baseline) {
            eprintln!("[traffic] initial conntrack dump: {e}");
        }
        let events = Arc::clone(&self.inner);
        crate::system::spawn_named("traffic-events", move || events.run_events(socket));
        let sampler = Arc::clone(&self.inner);
        crate::system::spawn_named("traffic-sampler", move || sampler.run_sampler());
    }

    /// GET /api/network/usage
    pub fn status(&self) -> (u16, Value) {
        if let Some(e) = self.inner.failure.lock().unwrap().clone() {
            return (503, json!({"ok": false, "error": format!("traffic accounting unavailable: {e}")}));
        }
        let was_idle = {
            let mut last = self.inner.last_request.lock().unwrap();
            let idle = Inner::is_idle(&last);
            *last = Some(Instant::now());
            idle
        };
        if was_idle {
            // Fresh totals now; rates start from this sample.
            self.inner.ring.lock().unwrap().clear();
            self.inner.sample();
            self.inner.wake.notify_one();
        }
        let (rates, window_ms) = rates(&self.inner.ring.lock().unwrap());
        let ledger = self.inner.ledger.lock().unwrap();
        let connections = ledger.connections();
        let today = local_day(unix_now());
        let mut owners: Vec<(&Owner, &OwnerUsage)> = ledger.owners.iter().collect();
        owners.sort_by(|a, b| b.1.total.iter().sum::<u64>().cmp(&a.1.total.iter().sum()));
        let owners: Vec<Value> = owners
            .into_iter()
            .map(|(owner, usage)| {
                let rate = rates.get(owner).copied().unwrap_or([0.0, 0.0]);
                json!({
                    "kind": owner.kind(),
                    "id": owner.id(),
                    "ips": usage.ips,
                    "download_rate": rate[0],
                    "upload_rate": rate[1],
                    "connections": connections.get(owner).copied().unwrap_or(0),
                    "last_active": usage.last_active,
                    "today": period(usage, today, 1),
                    "last_7_days": period(usage, today, 7),
                    "last_30_days": period(usage, today, 30),
                    "all": {"download": usage.total[0], "upload": usage.total[1]},
                })
            })
            .collect();
        (
            200,
            json!({"ok": true, "data": {
                "since": ledger.since,
                "window_ms": window_ms,
                "events_lost": self.inner.events_lost.load(Ordering::Relaxed),
                "owners": owners,
            }}),
        )
    }

    /// POST /api/network/usage/reset — clears all totals; live connections
    /// keep counting from their current counters.
    pub fn reset(&self) -> (u16, Value) {
        {
            let mut ledger = self.inner.ledger.lock().unwrap();
            let flows = std::mem::take(&mut ledger.flows);
            *ledger = Ledger::fresh(unix_now());
            ledger.flows = flows;
        }
        self.inner.ring.lock().unwrap().clear();
        self.inner.events_lost.store(0, Ordering::Relaxed);
        self.inner.save_if_due(true);
        (200, json!({"ok": true}))
    }
}

// ---------------------------------------------------------------------------
// Netlink I/O (Linux only)
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod io {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    const NETLINK_ROUTE: i32 = 0;
    const NETLINK_NETFILTER: i32 = 12;
    const NFNLGRP_CONNTRACK_NEW: u32 = 1;
    const NFNLGRP_CONNTRACK_DESTROY: u32 = 3;
    const NLM_F_REQUEST: u16 = 0x01;
    const NLM_F_DUMP: u16 = 0x300;

    pub enum RecvError {
        Overflow,
        Other(String),
    }

    fn socket(protocol: i32, groups: u32) -> Result<OwnedFd, String> {
        let fd = unsafe {
            libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, protocol)
        };
        if fd < 0 {
            return Err(format!("netlink socket: {}", std::io::Error::last_os_error()));
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as u16;
        addr.nl_groups = groups;
        let rc = unsafe {
            libc::bind(
                fd.as_raw_fd(),
                &addr as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_nl>() as u32,
            )
        };
        if rc < 0 {
            return Err(format!("netlink bind: {}", std::io::Error::last_os_error()));
        }
        Ok(fd)
    }

    /// `Ok(None)` when non-blocking and nothing is queued.
    fn recv(fd: &OwnedFd, buf: &mut [u8], blocking: bool) -> Result<Option<usize>, RecvError> {
        let flags = if blocking { 0 } else { libc::MSG_DONTWAIT };
        loop {
            let n =
                unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), flags) };
            if n >= 0 {
                return Ok(Some(n as usize));
            }
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) => return Ok(None),
                Some(libc::ENOBUFS) => return Err(RecvError::Overflow),
                _ => return Err(RecvError::Other(err.to_string())),
            }
        }
    }

    /// Sends a dump request and returns every reply message's payload of `kind`.
    fn request_dump(protocol: i32, kind: u16, body: &[u8], want: u16) -> Result<Vec<Vec<u8>>, String> {
        let fd = socket(protocol, 0)?;
        let tv = libc::timeval { tv_sec: 5, tv_usec: 0 };
        unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                &tv as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
        }
        let len = 16 + body.len();
        let mut msg = Vec::with_capacity(len);
        msg.extend_from_slice(&(len as u32).to_ne_bytes());
        msg.extend_from_slice(&kind.to_ne_bytes());
        msg.extend_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
        msg.extend_from_slice(&1u32.to_ne_bytes());
        msg.extend_from_slice(&0u32.to_ne_bytes());
        msg.extend_from_slice(body);
        let sent = unsafe { libc::send(fd.as_raw_fd(), msg.as_ptr().cast(), msg.len(), 0) };
        if sent < 0 {
            return Err(format!("netlink send: {}", std::io::Error::last_os_error()));
        }
        let mut out = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = recv(&fd, &mut buf, true)
                .map_err(|e| match e {
                    RecvError::Overflow => "netlink dump overflowed".to_string(),
                    RecvError::Other(e) => format!("netlink recv: {e}"),
                })?
                .unwrap_or(0);
            if n == 0 {
                return Err("netlink dump ended early".into());
            }
            for (k, _, payload) in nl_messages(&buf[..n]) {
                match k {
                    NLMSG_DONE => return Ok(out),
                    NLMSG_ERROR => {
                        let code = payload
                            .get(..4)
                            .map(|b| i32::from_ne_bytes(b.try_into().unwrap()))
                            .unwrap_or(0);
                        if code != 0 {
                            return Err(format!(
                                "netlink error: {}",
                                std::io::Error::from_raw_os_error(-code)
                            ));
                        }
                    }
                    k if k == want => out.push(payload.to_vec()),
                    _ => {}
                }
            }
        }
    }

    pub fn dump() -> Result<Vec<CtFlow>, String> {
        // nfgenmsg: AF_UNSPEC dumps both families.
        let payloads = request_dump(NETLINK_NETFILTER, CT_GET, &[0, 0, 0, 0], CT_NEW)?;
        Ok(payloads.iter().filter_map(|p| parse_ct(p)).collect())
    }

    pub fn neighbours() -> Result<HashMap<IpAddr, String>, String> {
        let name = std::ffi::CString::new(LAN_BRIDGE).unwrap();
        let ifindex = unsafe { libc::if_nametoindex(name.as_ptr()) } as i32;
        if ifindex == 0 {
            return Err(format!("{LAN_BRIDGE} not found"));
        }
        // ndmsg: AF_UNSPEC for both families.
        let payloads = request_dump(NETLINK_ROUTE, RTM_GETNEIGH, &[0u8; 12], RTM_NEWNEIGH)?;
        Ok(payloads.iter().filter_map(|p| parse_neigh(p, ifindex)).collect())
    }

    /// (all local addresses, LAN prefixes on the bridge).
    pub fn interfaces() -> Result<(HashSet<IpAddr>, Vec<(IpAddr, u8)>), String> {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if unsafe { libc::getifaddrs(&mut head) } != 0 {
            return Err(format!("getifaddrs: {}", std::io::Error::last_os_error()));
        }
        let mut local = HashSet::new();
        let mut lan = Vec::new();
        let mut cur = head;
        while !cur.is_null() {
            let ifa = unsafe { &*cur };
            cur = ifa.ifa_next;
            let (Some(addr), Some(mask)) = (sockaddr_ip(ifa.ifa_addr), sockaddr_ip(ifa.ifa_netmask))
            else {
                continue;
            };
            local.insert(addr);
            let name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) };
            if name.to_bytes() == LAN_BRIDGE.as_bytes() {
                let prefix = match mask {
                    IpAddr::V4(m) => u32::from(m).count_ones(),
                    IpAddr::V6(m) => u128::from(m).count_ones(),
                } as u8;
                lan.push((addr, prefix));
            }
        }
        unsafe { libc::freeifaddrs(head) };
        Ok((local, lan))
    }

    fn sockaddr_ip(sa: *const libc::sockaddr) -> Option<IpAddr> {
        if sa.is_null() {
            return None;
        }
        unsafe {
            match (*sa).sa_family as i32 {
                libc::AF_INET => {
                    let sin = &*(sa as *const libc::sockaddr_in);
                    Some(IpAddr::from(u32::from_be(sin.sin_addr.s_addr).to_be_bytes()))
                }
                libc::AF_INET6 => {
                    let sin6 = &*(sa as *const libc::sockaddr_in6);
                    Some(IpAddr::from(sin6.sin6_addr.s6_addr))
                }
                _ => None,
            }
        }
    }

    pub struct EventSocket(OwnedFd);

    impl EventSocket {
        pub fn open() -> Result<Self, String> {
            let groups = (1 << (NFNLGRP_CONNTRACK_NEW - 1)) | (1 << (NFNLGRP_CONNTRACK_DESTROY - 1));
            let fd = socket(NETLINK_NETFILTER, groups)?;
            // Bursts of short connections must not overflow the queue while
            // the thread resolves a socket owner. FORCE exceeds rmem_max as root.
            let size: libc::c_int = 4 * 1024 * 1024;
            unsafe {
                libc::setsockopt(
                    fd.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_RCVBUFFORCE,
                    &size as *const _ as *const libc::c_void,
                    std::mem::size_of::<libc::c_int>() as u32,
                );
            }
            Ok(Self(fd))
        }

        pub fn recv(&self, buf: &mut [u8], blocking: bool) -> Result<Option<usize>, RecvError> {
            recv(&self.0, buf, blocking)
        }

        /// Whether events are queued, waiting up to `timeout` (`None`: forever).
        pub fn wait(&self, timeout: Option<Duration>) -> Result<bool, String> {
            let mut fd = libc::pollfd {
                fd: self.0.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = timeout.map_or(-1, |t| t.as_millis().min(i32::MAX as u128) as i32);
            match unsafe { libc::poll(&mut fd, 1, ms) } {
                n if n > 0 => Ok(true),
                0 => Ok(false),
                _ => {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::EINTR) {
                        Ok(false)
                    } else {
                        Err(format!("poll: {err}"))
                    }
                }
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod io {
    use super::*;

    pub enum RecvError {
        Overflow,
        Other(String),
    }

    pub fn dump() -> Result<Vec<CtFlow>, String> {
        Err("conntrack requires Linux".into())
    }

    pub fn neighbours() -> Result<HashMap<IpAddr, String>, String> {
        Err("neighbour table requires Linux".into())
    }

    pub fn interfaces() -> Result<(HashSet<IpAddr>, Vec<(IpAddr, u8)>), String> {
        Err("interfaces require Linux".into())
    }

    pub struct EventSocket;

    impl EventSocket {
        pub fn open() -> Result<Self, String> {
            Err("conntrack requires Linux".into())
        }

        pub fn wait(&self, _timeout: Option<Duration>) -> Result<bool, String> {
            Err("conntrack requires Linux".into())
        }

        pub fn recv(&self, _buf: &mut [u8], _blocking: bool) -> Result<Option<usize>, RecvError> {
            Err(RecvError::Other("conntrack requires Linux".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn context() -> NetContext {
        NetContext {
            local: [ip("192.168.0.1"), ip("192.168.1.111"), ip("10.20.30.40")].into(),
            lan: vec![(ip("192.168.0.1"), 24), (ip("2001:db8:1::1"), 64)],
            neighbours: [
                (ip("192.168.0.157"), "E6:EE:B1:60:44:C8".to_string()),
                (ip("2001:db8:1::abcd"), "E6:EE:B1:60:44:C8".to_string()),
            ]
            .into(),
        }
    }

    fn flow(id: u32, src: &str, dst: &str, rsrc: &str, rdst: &str, ob: u64, rb: u64) -> CtFlow {
        CtFlow {
            id,
            proto: IPPROTO_TCP,
            orig: Tuple { src: ip(src), dst: ip(dst), sport: 50000, dport: 443 },
            reply: Tuple { src: ip(rsrc), dst: ip(rdst), sport: 443, dport: 50000 },
            orig_bytes: Some(ob),
            reply_bytes: Some(rb),
        }
    }

    /// A connection whose endpoints do not matter to the ledger.
    fn f(id: u32) -> CtFlow {
        flow(id, "192.168.0.157", "1.1.1.1", "1.1.1.1", "10.20.30.40", 0, 0)
    }

    fn device(mac: &str) -> Owner {
        Owner::Device(mac.into())
    }

    #[test]
    fn attributes_connections_by_direction_and_endpoint() {
        let c = context();
        let mac = "E6:EE:B1:60:44:C8";
        // NATed IPv4 from a LAN device: upload is the original direction.
        assert_eq!(
            c.attribute(&flow(1, "192.168.0.157", "1.1.1.1", "1.1.1.1", "10.20.30.40", 0, 0)),
            Attribution::Count { owner: device(mac), upload_is_orig: true }
        );
        // IPv6 global address of the same device maps to its MAC.
        assert_eq!(
            c.attribute(&flow(2, "2001:db8:1::abcd", "2606:4700::1", "2606:4700::1", "2001:db8:1::abcd", 0, 0)),
            Attribution::Count { owner: device(mac), upload_is_orig: true }
        );
        // LAN address with no neighbour entry is still a device, keyed by address.
        assert_eq!(
            c.attribute(&flow(3, "192.168.0.99", "8.8.8.8", "8.8.8.8", "10.20.30.40", 0, 0)),
            Attribution::Count { owner: device("192.168.0.99"), upload_is_orig: true }
        );
        // Port forward: the reply comes from the device, so upload is the reply.
        assert_eq!(
            c.attribute(&flow(4, "5.6.7.8", "10.20.30.40", "192.168.0.157", "5.6.7.8", 0, 0)),
            Attribution::Count { owner: device(mac), upload_is_orig: false }
        );
        // Device to router, device multicast, and loopback are not internet.
        assert_eq!(
            c.attribute(&flow(5, "192.168.0.157", "192.168.0.1", "192.168.0.1", "192.168.0.157", 0, 0)),
            Attribution::Skip
        );
        assert_eq!(
            c.attribute(&flow(6, "192.168.0.157", "224.0.0.251", "224.0.0.251", "192.168.0.157", 0, 0)),
            Attribution::Skip
        );
        assert_eq!(
            c.attribute(&flow(7, "127.0.0.1", "127.0.0.1", "127.0.0.1", "127.0.0.1", 0, 0)),
            Attribution::Skip
        );
        // Router's own outbound and inbound connections resolve by local socket.
        assert_eq!(
            c.attribute(&flow(8, "192.168.1.111", "1.1.1.1", "1.1.1.1", "192.168.1.111", 0, 0)),
            Attribution::RouterSocket { local_port: 50000, remote_port: 443, upload_is_orig: true }
        );
        assert_eq!(
            c.attribute(&flow(9, "5.6.7.8", "10.20.30.40", "10.20.30.40", "5.6.7.8", 0, 0)),
            Attribution::RouterSocket { local_port: 443, remote_port: 50000, upload_is_orig: false }
        );
        // Forwarded traffic unrelated to the LAN or the router is counted, not dropped.
        assert_eq!(
            c.attribute(&flow(10, "198.18.0.5", "1.1.1.1", "1.1.1.1", "198.18.0.5", 0, 0)),
            Attribution::Count { owner: Owner::Other, upload_is_orig: true }
        );
    }

    fn observe(l: &mut Ledger, f: &CtFlow, obs: Observation, day: i64, owner: Option<Owner>, up_orig: bool) {
        l.observe(f, obs, day, 1000, &mut |_| match owner.clone() {
            Some(owner) => Resolution::Owner(owner, up_orig),
            None => Resolution::Skip,
        });
    }

    #[test]
    fn counts_deltas_once_across_live_samples_and_destroy() {
        let mut l = Ledger::fresh(0);
        let d = device("AA");
        // Existing at startup: baseline only.
        observe(&mut l, &f(1).with(100, 1000), Observation::Baseline, 10, Some(d.clone()), true);
        observe(&mut l, &f(1).with(150, 3000), Observation::Live, 10, None, true);
        // NEW events carry no counters and must not reset the baseline.
        observe(&mut l, &f(1).without_counters(), Observation::Live, 10, None, true);
        observe(&mut l, &f(1).with(160, 3500), Observation::Destroyed, 11, None, true);
        let usage = &l.owners[&d];
        assert_eq!(usage.total, [2500, 60]);
        assert_eq!(usage.days[&10], [2000, 50]);
        assert_eq!(usage.days[&11], [500, 10]);
        assert!(l.flows.is_empty());
        assert_eq!(usage.ips, vec!["192.168.0.157".to_string()]);
        // A connection only seen at its DESTROY is counted in full.
        observe(&mut l, &f(2).with(10, 20), Observation::Destroyed, 11, Some(d.clone()), false);
        assert_eq!(l.owners[&d].total, [2510, 80]);
        // Skipped connections are never stored in flows or counted.
        observe(&mut l, &f(3).with(10, 20), Observation::Live, 11, None, true);
        assert!(l.flows.is_empty());
        observe(&mut l, &f(3).with(10, 20), Observation::Destroyed, 11, None, true);
        assert_eq!(l.owners.len(), 1);
        assert!(l.flows.is_empty());
    }

    #[test]
    fn router_connections_wait_for_their_process() {
        let mut l = Ledger::fresh(0);
        let key = SocketKey { proto: IPPROTO_UDP, local_port: 4000, remote_port: 443 };
        let socket = |_: &CtFlow| Resolution::Socket(key, true);
        // Bytes seen before the socket batch are held back, not given to Other.
        l.observe(&f(1).with(100, 1000), Observation::Live, 1, 1, &mut socket.clone());
        assert!(l.owners.is_empty());
        assert_eq!(l.pending_sockets(), vec![key]);
        l.settle(&[(key, Some("pandacore".to_string()))].into());
        l.observe(&f(1).with(150, 3000), Observation::Live, 1, 1, &mut socket.clone());
        assert_eq!(l.owners[&Owner::Process("pandacore".into())].total, [3000, 150]);
        // A connection that ends before any batch resolved it is Other.
        l.observe(&f(2).with(0, 0), Observation::Live, 1, 1, &mut socket.clone());
        l.observe(&f(2).with(7, 9), Observation::Destroyed, 1, 1, &mut socket.clone());
        assert_eq!(l.owners[&Owner::Other].total, [9, 7]);
        // A socket the batch could not find is Other too.
        l.observe(&f(3).with(1, 2), Observation::Live, 1, 1, &mut socket.clone());
        l.settle(&[(key, None)].into());
        l.observe(&f(3).with(1, 2), Observation::Live, 1, 1, &mut socket.clone());
        assert_eq!(l.owners[&Owner::Other].total, [11, 8]);
        assert!(l.pending_sockets().is_empty());
    }

    #[test]
    fn drops_connections_missing_from_repeated_dumps() {
        let mut l = Ledger::fresh(0);
        observe(&mut l, &f(1).with(1, 1), Observation::Live, 1, Some(device("A")), true);
        for _ in 0..DUMP_MISSES_TO_DROP - 1 {
            l.sweep(&HashSet::new());
            assert!(l.flows.contains_key(&1));
        }
        l.sweep(&HashSet::new());
        assert!(l.flows.is_empty());
    }

    #[test]
    fn periods_sum_the_trailing_days() {
        let mut usage = OwnerUsage::default();
        for (day, bytes) in [(70, 1), (93, 10), (99, 100), (100, 1000)] {
            usage.days.insert(day, [bytes, 0]);
        }
        assert_eq!(period(&usage, 100, 1)["download"], 1000);
        assert_eq!(period(&usage, 100, 7)["download"], 1100);
        assert_eq!(period(&usage, 100, 30)["download"], 1110);
    }

    #[test]
    fn rates_divide_the_window_delta() {
        let start = Instant::now();
        let mut ring = VecDeque::new();
        ring.push_back(RateSample { at: start, totals: [(device("A"), [1000, 0])].into() });
        ring.push_back(RateSample {
            at: start + Duration::from_secs(2),
            totals: [(device("A"), [5000, 200]), (device("B"), [400, 0])].into(),
        });
        let (r, window) = rates(&ring);
        assert_eq!(window, 2000);
        assert_eq!(r[&device("A")], [2000.0, 100.0]);
        // A new owner's whole total arrived inside the window.
        assert_eq!(r[&device("B")], [200.0, 0.0]);
    }

    #[test]
    fn saved_ledger_round_trips_and_prunes() {
        let mut l = Ledger::fresh(5);
        observe(&mut l, &f(1).with(1, 2), Observation::Destroyed, 50, Some(Owner::Process("pandacore".into())), true);
        observe(&mut l, &f(2).with(3, 4), Observation::Destroyed, 10, Some(Owner::Other), true);
        l.prune(50);
        assert!(l.owners[&Owner::Other].days.is_empty());
        let json = serde_json::to_vec(&l.to_saved()).unwrap();
        let back = Ledger::from_saved(serde_json::from_slice(&json).unwrap()).unwrap();
        assert_eq!(back.since, 5);
        assert_eq!(back.owners, l.owners);
    }

    #[test]
    fn finds_socket_inode_of_the_connected_peer_or_unconnected_socket() {
        let mut index = SocketIndex::default();
        index.add("  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 00000000:2382 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 111 1 0 100 0 0 10 0\n\
   1: 6F01A8C0:2382 0101A8C0:C350 01 00000000:00000000 00:00000000 00000000     0        0 222 1 0 20 4 30 10 -1\n\
   2: 6F01A8C0:C000 0101A8C0:01BB 01 00000000:00000000 00:00000000 00000000     0        0 333 1 0 20 4 30 10 -1\n\
   3: 6F01A8C0:C001 0101A8C0:01BB 06 00000000:00000000 03:00000F3A 00000000     0        0 0 3 0000000000000000\n");
        assert_eq!(index.inode(0x2382, 0xC350), Some(222));
        assert_eq!(index.inode(0x2382, 1), Some(111));
        assert_eq!(index.inode(1, 1), None);
        assert_eq!(index.inode(0xC000, 0x01BB), Some(333));
        // The local port is reused by a socket connected to another peer.
        assert_eq!(index.inode(0xC000, 0x0050), None);
        // TIME_WAIT rows carry no socket.
        assert_eq!(index.inode(0xC001, 0x01BB), None);
    }

    fn attr(kind: u16, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&((4 + data.len()) as u16).to_ne_bytes());
        out.extend_from_slice(&kind.to_ne_bytes());
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out
    }

    fn nested(kind: u16, parts: &[Vec<u8>]) -> Vec<u8> {
        attr(kind | 0x8000, &parts.concat())
    }

    #[test]
    fn parses_conntrack_messages() {
        let tuple = |src: [u8; 4], dst: [u8; 4], sport: u16, dport: u16| {
            vec![
                nested(CTA_TUPLE_IP, &[attr(CTA_IP_V4_SRC, &src), attr(CTA_IP_V4_DST, &dst)]),
                nested(
                    CTA_TUPLE_PROTO,
                    &[
                        attr(CTA_PROTO_NUM, &[IPPROTO_TCP]),
                        attr(CTA_PROTO_SRC_PORT, &sport.to_be_bytes()),
                        attr(CTA_PROTO_DST_PORT, &dport.to_be_bytes()),
                    ],
                ),
            ]
        };
        let mut payload = vec![2u8, 0, 0, 0];
        payload.extend(nested(CTA_TUPLE_ORIG, &tuple([192, 168, 0, 157], [1, 1, 1, 1], 50000, 443)));
        payload.extend(nested(CTA_TUPLE_REPLY, &tuple([1, 1, 1, 1], [10, 20, 30, 40], 443, 50000)));
        payload.extend(nested(CTA_COUNTERS_ORIG, &[attr(CTA_COUNTERS_BYTES, &1234u64.to_be_bytes())]));
        payload.extend(nested(CTA_COUNTERS_REPLY, &[attr(CTA_COUNTERS32_BYTES, &99u32.to_be_bytes())]));
        payload.extend(attr(CTA_ID, &7u32.to_be_bytes()));
        let mut msg = Vec::new();
        msg.extend_from_slice(&((16 + payload.len()) as u32).to_ne_bytes());
        msg.extend_from_slice(&CT_DELETE.to_ne_bytes());
        msg.extend_from_slice(&[0u8; 10]);
        msg.extend(payload);
        let messages = nl_messages(&msg);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].0, CT_DELETE);
        let flow = parse_ct(messages[0].2).unwrap();
        assert_eq!(flow, self::flow(7, "192.168.0.157", "1.1.1.1", "1.1.1.1", "10.20.30.40", 1234, 99));
    }

    #[test]
    fn parses_bridge_neighbours_only() {
        let mut payload = vec![2u8, 0, 0, 0];
        payload.extend_from_slice(&5i32.to_ne_bytes());
        payload.extend_from_slice(&0x02u16.to_ne_bytes()); // NUD_REACHABLE
        payload.extend_from_slice(&[0, 1]);
        payload.extend(attr(NDA_DST, &[192, 168, 0, 157]));
        payload.extend(attr(NDA_LLADDR, &[0xe6, 0xee, 0xb1, 0x60, 0x44, 0xc8]));
        assert_eq!(
            parse_neigh(&payload, 5),
            Some((ip("192.168.0.157"), "E6:EE:B1:60:44:C8".into()))
        );
        assert_eq!(parse_neigh(&payload, 6), None);
        payload[8..10].copy_from_slice(&NUD_FAILED.to_ne_bytes());
        assert_eq!(parse_neigh(&payload, 5), None);
    }

    impl CtFlow {
        fn with(mut self, orig: u64, reply: u64) -> Self {
            self.orig_bytes = Some(orig);
            self.reply_bytes = Some(reply);
            self
        }

        fn without_counters(mut self) -> Self {
            self.orig_bytes = None;
            self.reply_bytes = None;
            self
        }
    }
}
