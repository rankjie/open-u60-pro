//! MMS: the firmware drops incoming MMS notifications (it stores a placeholder SMS), so the
//! agent captures them from the modem itself (`wms`), keeps a record per message, and on the
//! user's request downloads the message over the carrier's MMS APN (see docs/mms.md).

pub mod pdu;
mod pdn;
mod wms;

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tiny_http::Method;
use uuid::Uuid;

use crate::remote_calling::storage::{private_read_limit, private_write_limit};

const ROOT: &str = "/data/openu60-mms";
const MAX_RECORDS: usize = 200;
const CHUNK: usize = 49152;
/// The firmware's SMS-database content for an MMS notification ("multimedia_information").
const PLACEHOLDER_CONTENT: &str = "006D0075006C00740069006D0065006400690061005F0069006E0066006F0072006D006100740069006F006E";
const MAX_MESSAGE_BYTES: u64 = 2 * 1048576;
const MAX_INDEX_BYTES: usize = 4 * 1048576;

struct DownloadingGuard(Arc<Mms>);
impl Drop for DownloadingGuard {
    fn drop(&mut self) {
        self.0.downloading.store(false, Ordering::Release);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PartMeta {
    pub content_type: String,
    pub name: Option<String>,
    pub size: u64,
    /// Decoded text of a text/plain part.
    pub text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Record {
    pub id: Uuid,
    /// SMS sender and service-centre time stamp of the notification: what the firmware's
    /// placeholder row also carries, used to pair the two.
    pub sender: String,
    pub timestamp: [i32; 7],
    pub received_at: u64,
    pub transaction_id: String,
    pub from: Option<String>,
    pub subject: Option<String>,
    pub message_class: Option<String>,
    pub size: u64,
    pub expires_at: Option<u64>,
    pub location: String,
    /// notified | downloading | downloaded | failed
    pub status: String,
    pub error: Option<String>,
    pub parts: Vec<PartMeta>,
}

impl Record {
    fn view(&self) -> Value {
        json!({"id":self.id,"from":self.from,"subject":self.subject,"messageClass":self.message_class,
            "size":self.size,"expiresAt":self.expires_at,"receivedAt":self.received_at,
            "status":self.status,"error":self.error,
            "parts":self.parts.iter().enumerate().map(|(index, p)| json!({"index":index,
                "contentType":p.content_type,"name":p.name,"size":p.size,"text":p.text})).collect::<Vec<_>>()})
    }
}

pub struct Mms {
    root: PathBuf,
    records: Mutex<Option<Vec<Record>>>,
    downloading: AtomicBool,
}

impl Default for Mms {
    fn default() -> Self {
        Self::at(Path::new(ROOT))
    }
}

impl Mms {
    fn at(root: &Path) -> Self {
        Self { root: root.to_path_buf(), records: Mutex::new(None), downloading: AtomicBool::new(false) }
    }

    fn index(&self) -> PathBuf {
        self.root.join("index.json")
    }

    fn part_path(&self, id: Uuid, index: usize) -> PathBuf {
        self.root.join(id.to_string()).join(index.to_string())
    }

    fn load<'a>(&self, slot: &'a mut Option<Vec<Record>>) -> Result<&'a mut Vec<Record>, String> {
        if slot.is_none() {
            let records = match private_read_limit(&self.index(), MAX_INDEX_BYTES) {
                Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "mms_index_corrupt")?,
                Err(_) if !self.index().exists() => Vec::new(),
                Err(e) => return Err(e),
            };
            *slot = Some(records);
        }
        Ok(slot.as_mut().unwrap())
    }

    fn save(&self, records: &[Record]) -> Result<(), String> {
        let encoded = serde_json::to_vec(records).map_err(|_| "mms_index_encode")?;
        private_write_limit(&self.index(), &encoded, MAX_INDEX_BYTES)
    }

    /// Starts capturing notifications and settles anything a previous process left mid-download.
    pub fn start(self: &Arc<Self>) {
        if let Err(e) = pdn::recover(&self.root) {
            eprintln!("[mms] leftover MMS connection cleanup failed: {e}");
        }
        {
            let mut slot = self.records.lock().unwrap();
            match self.load(&mut slot) {
                Ok(records) => {
                    let mut changed = false;
                    for r in records.iter_mut().filter(|r| r.status == "downloading") {
                        r.status = "failed".into();
                        r.error = Some("interrupted".into());
                        changed = true;
                    }
                    if changed {
                        if let Err(e) = self.save(records) {
                            eprintln!("[mms] {e}");
                        }
                    }
                }
                Err(e) => eprintln!("[mms] {e}"),
            }
        }
        let mms = Arc::clone(self);
        crate::system::spawn_named("mms-capture", move || mms.capture_loop());
    }

    fn capture_loop(&self) {
        let mut assembly = Assembly::default();
        loop {
            match wms::Wms::connect() {
                Ok(mut wms) => {
                    eprintln!("[mms] listening for MMS notifications");
                    loop {
                        match wms.next_message() {
                            Ok(raw) => self.receive_sms(&raw, &mut assembly),
                            // The firmware deleted the stored message first; anything else is the link.
                            Err(e) if e.starts_with("raw read") => eprintln!("[mms] {e}"),
                            Err(e) => {
                                eprintln!("[mms] WMS: {e}");
                                break;
                            }
                        }
                    }
                }
                Err(e) => eprintln!("[mms] WMS connect: {e}"),
            }
            std::thread::sleep(Duration::from_secs(10));
        }
    }

    fn receive_sms(&self, raw: &[u8], assembly: &mut Assembly) {
        let deliver = match pdu::parse_deliver(raw) {
            Ok(d) => d,
            Err(e) => return eprintln!("[mms] unreadable incoming SMS: {e}"),
        };
        if !deliver.is_wap_push() {
            return;
        }
        let Some((sender, timestamp, push)) = assembly.add(deliver) else { return };
        let notification = match pdu::wap_push_mms_body(&push).and_then(pdu::parse_notification) {
            Ok(n) => n,
            Err("not_mms_push") => return,
            Err(e) => return eprintln!("[mms] unreadable MMS notification from {sender}: {e}"),
        };
        if let Err(e) = self.record_notification(sender, timestamp, notification, crate::conn_watchdog::unix_now()) {
            eprintln!("[mms] {e}");
        }
    }

    fn record_notification(&self, sender: String, timestamp: [i32; 7], n: pdu::Notification, now: u64) -> Result<(), String> {
        let mut slot = self.records.lock().unwrap();
        let records = self.load(&mut slot)?;
        // A carrier repeats a notification it thinks went unanswered.
        if records.iter().any(|r| r.transaction_id == n.transaction_id && r.location == n.location) {
            return Ok(());
        }
        let expires_at = n.expiry.map(|e| match e {
            pdu::Expiry::At(at) => at,
            pdu::Expiry::After(seconds) => now + seconds,
        });
        records.push(Record {
            id: Uuid::new_v4(),
            sender,
            timestamp,
            received_at: now,
            transaction_id: n.transaction_id,
            from: n.from,
            subject: n.subject,
            message_class: n.message_class,
            size: n.size,
            expires_at,
            location: n.location,
            status: "notified".into(),
            error: None,
            parts: Vec::new(),
        });
        while records.len() > MAX_RECORDS {
            let old = records.remove(0);
            let _ = fs::remove_dir_all(self.root.join(old.id.to_string()));
        }
        self.save(records)
    }

    /// Adds `mms` to every message in an SMS list that is the firmware's MMS placeholder and
    /// pairs with a captured notification.
    pub fn decorate(&self, data: &mut Value) -> Result<(), String> {
        let Some(messages) = data.get_mut("messages").and_then(Value::as_array_mut) else { return Ok(()) };
        let ids: Vec<u64> = messages.iter().filter_map(|m| m["id"].as_u64().or_else(|| m["id"].as_str()?.parse().ok())).collect();
        if ids.is_empty() {
            return Ok(());
        }
        let ids = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
        let rows = crate::sms::query_database(
            &format!("SELECT id,hex(Number),Year,Month,Day,Hour,Minute,Second,TimeZone FROM sms WHERE id IN ({ids}) AND Content='{PLACEHOLDER_CONTENT}';"),
            1048576,
        )?;
        let mut slot = self.records.lock().unwrap();
        let records = self.load(&mut slot)?;
        let paired = pair(&rows, records)?;
        for message in messages {
            let Some(id) = message["id"].as_u64().or_else(|| message["id"].as_str()?.parse().ok()) else { continue };
            match paired.get(&id) {
                Some(Some(record)) => message["mms"] = record.view(),
                // Arrived while nothing captured notifications: the firmware kept no way to fetch it.
                Some(None) => message["mms"] = json!({"status":"unavailable"}),
                None => {}
            }
        }
        Ok(())
    }

    /// Look up the live MMS status for an archived placeholder row using its sender and
    /// `YY,MM,DD,HH,MM,SS,TZ` timestamp (zero SQLite I/O).
    pub fn lookup_placeholder(&self, number: &str, date: &str) -> Value {
        let parts: Vec<&str> = date.split(',').collect();
        if parts.len() != 7 {
            return json!({"status": "unavailable"});
        }
        let mut timestamp = [0i32; 7];
        for (slot, field) in timestamp.iter_mut().zip(parts.iter()) {
            let Ok(v) = field.trim().trim_start_matches('+').parse::<i32>() else {
                return json!({"status": "unavailable"});
            };
            *slot = v;
        }
        let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
        let b = digits(number);
        let mut slot = self.records.lock().unwrap();
        let Ok(records) = self.load(&mut slot) else {
            return json!({"status": "unavailable"});
        };
        let found = records.iter().rev().find(|r| {
            let a = digits(&r.sender);
            r.timestamp == timestamp && !a.is_empty() && !b.is_empty() && (a.ends_with(&b) || b.ends_with(&a))
        });
        match found {
            Some(record) => record.view(),
            None => json!({"status": "unavailable"}),
        }
    }

    fn get(&self, id: Uuid) -> Result<Record, (u16, String)> {
        let mut slot = self.records.lock().unwrap();
        let records = self.load(&mut slot).map_err(|e| (503, e))?;
        records.iter().find(|r| r.id == id).cloned().ok_or((404, "mms_not_found".into()))
    }

    fn update(&self, id: Uuid, change: impl FnOnce(&mut Record)) -> Result<(), String> {
        let mut slot = self.records.lock().unwrap();
        let records = self.load(&mut slot)?;
        let record = records.iter_mut().find(|r| r.id == id).ok_or("mms_not_found")?;
        change(record);
        self.save(records)
    }

    fn start_download(self: &Arc<Self>, id: Uuid, body: &[u8]) -> Result<Value, (u16, String)> {
        let confirmed = serde_json::from_slice::<Value>(body)
            .map_err(|_| (400, "invalid JSON".to_string()))?["roamingConfirmed"]
            .as_bool()
            .unwrap_or(false);
        let record = self.get(id)?;
        if !matches!(record.status.as_str(), "notified" | "failed") {
            return Err((409, format!("mms_{}", record.status)));
        }
        let now = crate::conn_watchdog::unix_now();
        if record.expires_at.is_some_and(|at| at <= now) {
            return Err((410, "mms_expired".into()));
        }
        let roaming = pdn::roaming().map_err(|e| (503, e))?;
        if roaming == pdn::Roaming::NoService {
            return Err((503, "no_cellular_service".into()));
        }
        if roaming == pdn::Roaming::International && !confirmed {
            return Err((409, "roaming_confirmation_required".into()));
        }
        let carrier = pdn::Carrier::current().map_err(|e| (409, e))?;
        if self.downloading.swap(true, Ordering::AcqRel) {
            return Err((409, "mms_download_busy".into()));
        }
        let guard = DownloadingGuard(Arc::clone(self));
        if let Err(e) = self.update(id, |r| {
            r.status = "downloading".into();
            r.error = None;
        }) {
            return Err((503, e));
        }
        let mms = Arc::clone(self);
        crate::system::spawn_named("mms-download", move || {
            let _guard = guard;
            let result = mms.download(&record, &carrier, roaming != pdn::Roaming::Home);
            let outcome = mms.update(id, |r| match result {
                Ok(parts) => {
                    r.status = "downloaded".into();
                    r.parts = parts;
                }
                Err(e) => {
                    eprintln!("[mms] download {id} failed: {e}");
                    r.status = "failed".into();
                    r.error = Some(e);
                }
            });
            if let Err(e) = outcome {
                eprintln!("[mms] {e}");
            }
        });
        Ok(json!({"ok":true,"data":{"status":"downloading"}}))
    }

    fn download(&self, record: &Record, carrier: &pdn::Carrier, roaming: bool) -> Result<Vec<PartMeta>, String> {
        let session = pdn::Session::open(&self.root, carrier, roaming)?;
        let limit = (record.size.saturating_mul(2) + 65536).min(MAX_MESSAGE_BYTES);
        let body = session.get(&record.location, limit)?;
        let retrieved = pdu::parse_retrieve_conf(&body)?;
        if let Err(e) = session.post(&carrier.mmsc, &pdu::acknowledge(&record.transaction_id)) {
            eprintln!("[mms] acknowledgement for {} not delivered: {e}", record.id);
        }
        drop(session);
        let mut parts = Vec::new();
        for (index, part) in retrieved.parts.into_iter().enumerate() {
            private_write_limit(&self.part_path(record.id, index), &part.data, MAX_MESSAGE_BYTES as usize)?;
            let text = (part.content_type == "text/plain").then(|| pdu::decode_text(&part.data, part.charset));
            parts.push(PartMeta { content_type: part.content_type, name: part.name, size: part.data.len() as u64, text });
        }
        Ok(parts)
    }

    fn chunk(&self, id: Uuid, index: usize, offset: u64) -> Result<Value, (u16, String)> {
        let record = self.get(id)?;
        let part = record.parts.get(index).ok_or((404, "mms_part_not_found".to_string()))?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.part_path(id, index))
            .map_err(|_| (404, "mms_part_not_found".to_string()))?;
        let total = file.metadata().map_err(|_| (503, "mms_part_stat".to_string()))?.len();
        if offset > total || total != part.size {
            return Err((400, "invalid_mms_part_offset".into()));
        }
        file.seek(SeekFrom::Start(offset)).map_err(|_| (503, "mms_part_seek".to_string()))?;
        let mut bytes = vec![0; ((total - offset) as usize).min(CHUNK)];
        file.read_exact(&mut bytes).map_err(|_| (503, "mms_part_read".to_string()))?;
        Ok(json!({"ok":true,"data":{"offset":offset,"totalBytes":total,"contentType":part.content_type,
            "data":base64::engine::general_purpose::STANDARD.encode(bytes)}}))
    }
}

/// GET /api/mms/{id}, POST /api/mms/{id}/download, GET /api/mms/{id}/parts/{index}/{offset}
pub fn route(mms: &Arc<Mms>, method: &Method, path: &str, body: &[u8]) -> Option<(u16, Value)> {
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    if parts.get(..2) != Some(&["api", "mms"][..]) {
        return None;
    }
    let id = match parts.get(2).map(|id| Uuid::parse_str(id)) {
        Some(Ok(id)) => id,
        _ => return Some((404, json!({"ok":false,"error":"not_found"}))),
    };
    let result = match (method, &parts[3..]) {
        (&Method::Get, []) => mms.get(id).map(|r| json!({"ok":true,"data":r.view()})),
        (&Method::Post, ["download"]) => mms.start_download(id, body),
        (&Method::Get, ["parts", index, offset]) => match (index.parse(), offset.parse()) {
            (Ok(index), Ok(offset)) => mms.chunk(id, index, offset),
            _ => Err((400, "invalid_mms_part".into())),
        },
        _ => Err((404, "not_found".into())),
    };
    Some(match result {
        Ok(value) => (if method == &Method::Post { 202 } else { 200 }, value),
        Err((status, error)) => (status, json!({"ok":false,"error":error})),
    })
}

/// Pairs placeholder rows (id, hex number, time stamp fields) with captured notifications;
/// every placeholder row is present, `None` when nothing was captured for it.
fn pair<'a>(rows: &str, records: &'a [Record]) -> Result<HashMap<u64, Option<&'a Record>>, String> {
    let mut paired = HashMap::new();
    for row in rows.lines() {
        let fields: Vec<_> = row.split('\t').collect();
        if fields.len() != 9 {
            return Err("invalid_mms_placeholder_row".into());
        }
        let id: u64 = fields[0].parse().map_err(|_| "invalid_mms_placeholder_row")?;
        let number = crate::sms::decode_database_text(fields[1])?;
        let mut timestamp = [0i32; 7];
        for (slot, field) in timestamp.iter_mut().zip(&fields[2..]) {
            *slot = field.trim_start_matches('+').parse().map_err(|_| "invalid_mms_placeholder_row")?;
        }
        let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
        let found = records.iter().rev().find(|r| {
            let (a, b) = (digits(&r.sender), digits(&number));
            r.timestamp == timestamp && !a.is_empty() && (a.ends_with(&b) || b.ends_with(&a))
        });
        paired.insert(id, found);
    }
    Ok(paired)
}

/// Concatenated WAP pushes, by sender and reference, until every part has arrived.
#[derive(Default)]
struct Assembly {
    pending: HashMap<(String, u16, u8), (Instant, [i32; 7], BTreeMap<u8, Vec<u8>>)>,
}

impl Assembly {
    fn add(&mut self, d: pdu::Deliver) -> Option<(String, [i32; 7], Vec<u8>)> {
        self.pending.retain(|_, (at, _, _)| at.elapsed() < Duration::from_secs(600));
        let Some((reference, total, sequence)) = d.concat.filter(|(_, total, _)| *total > 1) else {
            return Some((d.sender, d.timestamp, d.data));
        };
        let key = (d.sender.clone(), reference, total);
        let entry = self.pending.entry(key.clone()).or_insert_with(|| (Instant::now(), d.timestamp, BTreeMap::new()));
        if sequence == 1 {
            entry.1 = d.timestamp;
        }
        entry.2.insert(sequence, d.data);
        if entry.2.len() < usize::from(total) {
            return None;
        }
        let (_, timestamp, parts) = self.pending.remove(&key)?;
        Some((d.sender, timestamp, parts.into_values().flatten().collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notification(transaction: &str) -> pdu::Notification {
        pdu::Notification {
            transaction_id: transaction.into(),
            from: Some("+8613800138000".into()),
            subject: Some("Bill".into()),
            message_class: Some("personal".into()),
            size: 1200,
            expiry: Some(pdu::Expiry::After(3600)),
            location: "http://mmsc/1".into(),
        }
    }

    fn temp() -> (Mms, PathBuf) {
        let root = std::env::temp_dir().join(format!("openu60-mms-{}", Uuid::new_v4()));
        (Mms::at(&root), root)
    }

    #[test]
    fn a_notification_is_kept_once_and_survives_a_restart() {
        let (mms, root) = temp();
        mms.record_notification("10010".into(), [26, 10, 27, 15, 1, 8, 32], notification("T1"), 1000).unwrap();
        mms.record_notification("10010".into(), [26, 10, 27, 15, 1, 8, 32], notification("T1"), 1001).unwrap();
        let again = Mms::at(&root);
        let mut slot = again.records.lock().unwrap();
        let records = again.load(&mut slot).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].expires_at, Some(4600));
        assert_eq!(records[0].status, "notified");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn placeholder_rows_pair_by_sender_and_time_stamp() {
        let record = |sender: &str, minute| Record {
            id: Uuid::new_v4(), sender: sender.into(), timestamp: [26, 10, 27, 15, minute, 8, 32], received_at: 0,
            transaction_id: "T".into(), from: None, subject: None, message_class: None, size: 1, expires_at: None,
            location: "l".into(), status: "notified".into(), error: None, parts: vec![],
        };
        let records = vec![record("+861068865523", 1), record("10010", 2)];
        let hex = |s: &str| s.encode_utf16().map(|u| format!("{u:04X}")).collect::<String>()
            .bytes().map(|b| format!("{b:02X}")).collect::<String>();
        let rows = format!(
            "22\t{}\t26\t10\t27\t15\t01\t08\t+32\n23\t{}\t26\t10\t27\t15\t03\t08\t+32\n24\t{}\t26\t10\t27\t15\t02\t08\t+32\n",
            hex("1068865523"), hex("10010"), hex("10010"));
        let paired = pair(&rows, &records).unwrap();
        assert_eq!(paired[&22].unwrap().id, records[0].id);
        assert!(paired[&23].is_none());
        assert_eq!(paired[&24].unwrap().id, records[1].id);
        assert!(pair("1\t2\n", &records).is_err());
    }

    #[test]
    fn a_split_notification_is_joined_in_order_once_complete() {
        let part = |sequence, data: &[u8], minute| pdu::Deliver {
            sender: "10010".into(), timestamp: [26, 1, 1, 0, minute, 0, 32], destination_port: Some(2948),
            concat: Some((9, 2, sequence)), data: data.to_vec(),
        };
        let mut assembly = Assembly::default();
        assert!(assembly.add(part(2, b"world", 2)).is_none());
        let (sender, timestamp, data) = assembly.add(part(1, b"hello ", 1)).unwrap();
        assert_eq!((sender.as_str(), timestamp[4], data.as_slice()), ("10010", 1, &b"hello world"[..]));
        assert!(assembly.pending.is_empty());
    }

    #[test]
    fn downloads_are_refused_for_unknown_ids_and_finished_states() {
        let (mms, root) = temp();
        let mms = Arc::new(mms);
        mms.record_notification("10010".into(), [26, 10, 27, 15, 1, 8, 32], notification("T1"), 1000).unwrap();
        let id = { mms.records.lock().unwrap().as_ref().unwrap()[0].id };
        mms.update(id, |r| r.status = "downloaded".into()).unwrap();
        assert_eq!(route(&mms, &Method::Post, &format!("/api/mms/{id}/download"), b"{}").unwrap().0, 409);
        assert_eq!(route(&mms, &Method::Get, &format!("/api/mms/{}", Uuid::new_v4()), b"").unwrap().0, 404);
        assert_eq!(route(&mms, &Method::Get, &format!("/api/mms/{id}/parts/0/0"), b"").unwrap().0, 404);
        let view = route(&mms, &Method::Get, &format!("/api/mms/{id}"), b"").unwrap();
        assert_eq!(view.1["data"]["subject"], "Bill");
        assert!(view.1["data"].get("location").is_none());
        assert!(route(&mms, &Method::Get, "/api/sms/list", b"").is_none());
        fs::remove_dir_all(root).unwrap();
    }
}
