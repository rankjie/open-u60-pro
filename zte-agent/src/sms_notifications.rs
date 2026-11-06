use crate::sms::{decode_database_text as decode, message_text, query_database as query};
use crate::remote_calling::storage::{private_read, private_write};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const FILE: &str = "/data/openu60-sms/notifications.json";
/// The firmware stores a long SMS as one row and fills in each segment as it arrives, in any
/// order. After this wait the stored part is notified; the whole text follows when complete.
const SEGMENT_WAIT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy)]
struct Stored {
    id: u64,
    complete: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Event {
    event_id: Uuid,
    message_id: String,
    sender: String,
    content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message: Option<Value>,
}
impl Event {
    pub fn message(&self) -> Value {
        let mut value = json!({"type":"sms_event","eventId":self.event_id,"messageId":self.message_id,
            "sender":self.sender,"content":self.content});
        if let Some(message) = &self.message { value["message"] = message.clone(); }
        value
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    seen: Option<BTreeSet<String>>,
    pending: Vec<Event>,
}
pub struct SMSNotifications {
    file: PathBuf,
    state: Mutex<Result<Journal, &'static str>>,
    error: Mutex<Option<&'static str>>,
    /// Incomplete long SMS not yet notified, by snapshot key, with when they were first seen.
    waiting: Mutex<HashMap<String, Instant>>,
    pub changed: tokio::sync::Notify,
}
impl SMSNotifications {
    pub fn new() -> Self {
        Self::at(Path::new(FILE))
    }
    fn at(file: &Path) -> Self {
        let state = match std::fs::symlink_metadata(file) {
            Ok(_) => private_read(file)
                .map_err(|_| "sms_journal_read_failed")
                .and_then(|data| serde_json::from_slice(&data).map_err(|_| "invalid_sms_journal")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Journal::default()),
            Err(_) => Err("sms_journal_read_failed"),
        };
        Self {
            file: file.into(),
            changed: tokio::sync::Notify::new(),
            error: Mutex::new(state.as_ref().err().copied()),
            waiting: Mutex::new(HashMap::new()),
            state: Mutex::new(state),
        }
    }
    fn save(&self, next: Journal, current: &mut Journal) -> Result<(), &'static str> {
        let data = serde_json::to_vec(&next).map_err(|_| "sms_journal_serialize_failed")?;
        if data.len() > 250000 {
            return Err("sms_notification_capacity");
        }
        private_write(&self.file, &data).map_err(|_| "sms_journal_write_failed")?;
        *current = next;
        Ok(())
    }
    /// Returns whether an incomplete long SMS is still waiting for its other segments.
    fn poll(
        &self,
        snapshot: BTreeMap<String, Stored>,
        now: Instant,
        fetch: impl Fn(u64) -> Result<Event, &'static str>,
    ) -> Result<bool, &'static str> {
        let seen = self
            .state
            .lock()
            .unwrap()
            .as_ref()
            .map_err(|code| *code)?
            .seen
            .clone();
        let mut waiting = self.waiting.lock().unwrap();
        let mut held = BTreeSet::new();
        let mut events = Vec::new();
        if let Some(seen) = &seen {
            for (key, stored) in &snapshot {
                if seen.contains(key) {
                    continue;
                }
                let since = *waiting.entry(key.clone()).or_insert(now);
                if !stored.complete && now.duration_since(since) < SEGMENT_WAIT {
                    held.insert(key.clone());
                    continue;
                }
                events.push(fetch(stored.id)?);
            }
        }
        waiting.retain(|key, _| held.contains(key));
        let mut state = self.state.lock().unwrap();
        let current = state.as_mut().map_err(|code| *code)?;
        // A held row stays unseen so that it notifies once it completes or its wait ends.
        let next_seen = snapshot.into_keys().filter(|key| !held.contains(key)).collect();
        if current.seen.as_ref() == Some(&next_seen) && events.is_empty() {
            return Ok(!held.is_empty());
        }
        let mut next = current.clone();
        let has_new_events = !events.is_empty();
        if next.pending.len() + events.len() > 128 {
            return Err("sms_notification_capacity");
        }
        next.seen = Some(next_seen);
        next.pending.extend(events);
        self.save(next, current)?;
        if has_new_events { self.changed.notify_one(); }
        Ok(!held.is_empty())
    }
    pub fn pending(&self) -> Result<Vec<Event>, &'static str> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .as_ref()
            .map_err(|code| *code)?
            .pending
            .iter()
            .take(16)
            .cloned()
            .collect())
    }
    pub fn test_notification(&self) -> (u16, Value) {
        let mut state = self.state.lock().unwrap();
        let current = match state.as_mut() {
            Ok(state) => state,
            Err(code) => return (503, json!({"ok":false,"error":code})),
        };
        if current.pending.len() >= 128 {
            return (503, json!({"ok":false,"error":"sms_notification_capacity"}));
        }
        let mut next = current.clone();
        next.pending.push(Event {
            event_id: Uuid::new_v4(),
            message_id: "0".into(),
            sender: "OpenU60 test".into(),
            content: base64::engine::general_purpose::STANDARD
                .encode("Test SMS 123456\n中文测试 🐼\nSent from your U60 Pro."),
            message: None,
        });
        match self.save(next, current) {
            Ok(()) => {
                self.changed.notify_one();
                (200, json!({"ok":true,"data":{"queued":true}}))
            },
            Err(code) => (503, json!({"ok":false,"error":code})),
        }
    }
    pub fn acknowledge(&self, id: Uuid) -> Result<(), &'static str> {
        let mut state = self.state.lock().unwrap();
        let current = state.as_mut().map_err(|code| *code)?;
        let mut next = current.clone();
        next.pending.retain(|event| event.event_id != id);
        if next.pending.len() == current.pending.len() {
            return Ok(());
        }
        self.save(next, current)
    }
    pub fn status(&self) -> Value {
        let state = self.state.lock().unwrap();
        match state.as_ref() {
            Ok(state) => {
                json!({"ok":true,"data":{"initialized":state.seen.is_some(),"pending":state.pending.len(),
                "lastError":*self.error.lock().unwrap()}})
            }
            Err(code) => json!({"ok":false,"error":code}),
        }
    }
    pub fn start(self: &Arc<Self>, events: mpsc::Receiver<Value>, recovery: Arc<crate::power::Recovery>, app: Arc<crate::handlers::AppState>) {
        let manager = self.clone();
        crate::system::spawn_named("sms-notifications", move || loop {
            if let Err(error) = app.sms_history.synchronize(&app) { eprintln!("[sms-line] {error}"); }
            let result = snapshot().and_then(|snapshot| manager.poll(snapshot, Instant::now(), |id| fetch(id, &app)));
            // Recheck soon while a long SMS waits for segments the firmware may store without an event.
            let wait = Duration::from_secs(if result == Ok(true) { 5 } else { 60 });
            let next = result.err();
            let mut last = manager.error.lock().unwrap();
            if next != *last {
                if let Some(code) = next {
                    eprintln!("[sms-notifications] {code}");
                }
            }
            *last = next;
            drop(last);
            loop {
                match events.recv_timeout(wait) {
                    Ok(value) if value["wms_status"] == "new_sms_received" => {
                        if let Err(code) = recovery.notification() { eprintln!("[sms-notifications] {code}"); }
                        std::thread::sleep(Duration::from_millis(500));
                        break;
                    }
                    Ok(value) if value["resumed"] == true => break,
                    Ok(value) if matches!(value["phase"].as_str(), Some("leaving" | "changed")) => {
                        app.sms_history.sim_transition();
                        break;
                    }
                    Ok(_) => continue,
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        std::thread::sleep(Duration::from_secs(60));
                        break;
                    }
                }
            }
        });
    }
}

fn snapshot() -> Result<BTreeMap<String, Stored>, &'static str> {
    // Tag changes must not notify again. Date and store distinguish a reused row ID.
    // Cc_Num counts the stored segments of a long SMS (Cc_Sms=1) out of Cc_Total.
    let rows = query("SELECT id,hex(COALESCE(Mem_Store,'')||'/'||COALESCE(Year,'')||'/'||COALESCE(Month,'')||'/'||COALESCE(Day,'')||'/'||COALESCE(Hour,'')||'/'||COALESCE(Minute,'')||'/'||COALESCE(Second,'')),COALESCE(Cc_Sms,'')='1' AND CAST(Cc_Num AS INTEGER)<CAST(Cc_Total AS INTEGER) FROM sms WHERE Tag IN ('0','1') ORDER BY id LIMIT 2049;", 1048576)?;
    parse_snapshot(&rows)
}
fn parse_snapshot(rows: &str) -> Result<BTreeMap<String, Stored>, &'static str> {
    let mut snapshot = BTreeMap::new();
    for row in rows.lines() {
        let row = row.trim_end();
        let (identity, incomplete) = row.rsplit_once('\t').ok_or("invalid_sms_metadata")?;
        let (id, date) = identity.split_once('\t').ok_or("invalid_sms_metadata")?;
        let id: u64 = id.parse().map_err(|_| "invalid_sms_metadata")?;
        if id == 0 || date.len() > 512 || !date.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid_sms_metadata");
        }
        // A complete row keeps the key of agents that did not track segments; the
        // incomplete row's own key lets its stored part notify before the whole text.
        let (key, complete) = match incomplete {
            "0" => (identity, true),
            "1" => (row, false),
            _ => return Err("invalid_sms_metadata"),
        };
        snapshot.insert(format!("{:x}", Sha256::digest(key.as_bytes())), Stored { id, complete });
    }
    if snapshot.len() > 2048 {
        return Err("sms_snapshot_capacity");
    }
    Ok(snapshot)
}
fn fetch(id: u64, app: &crate::handlers::AppState) -> Result<Event, &'static str> {
    let row = query(&format!(
        "SELECT hex(Number),hex(Content),hex(substr('00'||Year,-2,2)||','||Month||','||Day||','||Hour||','||Minute||','||Second||','||TimeZone),Tag,hex(Mem_Store) FROM sms WHERE id={id} AND Tag IN ('0','1');"
    ), 1048576)?;
    let mut annotated = json!({"messages":[{"id":id}]});
    app.sms_history.decorate(app, &mut annotated).map_err(|_| "sms_event_line_unavailable")?;
    event_from_row(id, &row, annotated["messages"][0]["line"].clone())
}
fn event_from_row(id: u64, row: &str, line: Value) -> Result<Event, &'static str> {
    let fields: Vec<_> = row.trim_end_matches('\n').split('\t').collect();
    if fields.len() != 5 { return Err("sms_message_disappeared"); }
    let sender = decode(fields[0])?;
    let content = message_text(decode(fields[1])?);
    let date = decode(fields[2])?;
    let tag: u8 = fields[3].parse().map_err(|_| "invalid_sms_metadata")?;
    let store = decode(fields[4])?;
    if ![0, 1].contains(&tag) || date.len() > 64 || store.len() > 16 { return Err("invalid_sms_metadata"); }
    if sender.is_empty() || sender.len() > 128 || content.len() > 65536 {
        return Err("sms_message_too_large");
    }
    Ok(Event {
        event_id: Uuid::new_v4(),
        message_id: id.to_string(),
        sender,
        content: base64::engine::general_purpose::STANDARD.encode(content),
        message: Some(json!({"date":date,"tag":tag,"memStore":store,"groupId":"","line":line})),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn stored(rows: &[(&str, u64)]) -> BTreeMap<String, Stored> {
        rows.iter().map(|(key, id)| (key.to_string(), Stored { id: *id, complete: true })).collect()
    }
    fn event(id: u64) -> Result<Event, &'static str> {
        Ok(Event {
            event_id: Uuid::new_v4(),
            message_id: id.to_string(),
            sender: "Synthetic".into(),
            content: base64::engine::general_purpose::STANDARD.encode("Test code 123456 中文 🐼"),
            message: None,
        })
    }
    #[tokio::test]
    async fn new_sms_wakes_delivery_only_after_persistence_and_resume_reuses_its_event_id() {
        let directory = std::env::temp_dir().join(format!("openu60-sms-wake-{}", Uuid::new_v4()));
        let file = directory.join("notifications.json");
        let manager = SMSNotifications::at(&file);
        manager.poll(BTreeMap::new(), Instant::now(), event).unwrap();
        manager.poll(stored(&[("new", 2)]), Instant::now(), event).unwrap();
        tokio::time::timeout(Duration::from_millis(100), manager.changed.notified()).await.unwrap();
        let persisted = SMSNotifications::at(&file).pending().unwrap();
        assert_eq!(persisted.len(), 1);
        manager.poll(stored(&[("new", 2)]), Instant::now(), |_| panic!("resume must reuse the event")).unwrap();
        assert_eq!(manager.pending().unwrap()[0].event_id, persisted[0].event_id);
        manager.acknowledge(persisted[0].event_id).unwrap();
        assert!(SMSNotifications::at(&file).pending().unwrap().is_empty());
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn existing_sms_seed_new_sms_survive_restart_and_ack_is_idempotent() {
        let directory = std::env::temp_dir().join(format!("openu60-sms-{}", Uuid::new_v4()));
        let file = directory.join("notifications.json");
        let manager = SMSNotifications::at(&file);
        manager
            .poll(stored(&[("old", 1)]), Instant::now(), |_| {
                panic!("Historical SMS must not notify")
            })
            .unwrap();
        let snapshot = stored(&[("old", 1), ("new", 2)]);
        manager.poll(snapshot.clone(), Instant::now(), event).unwrap();
        let recovered = SMSNotifications::at(&file);
        let pending = recovered.pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].message_id, "2");
        assert!(String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(&pending[0].content)
                .unwrap()
        )
        .unwrap()
        .contains("123456 中文 🐼"));
        recovered
            .poll(snapshot, Instant::now(), |_| panic!("Repeated snapshot"))
            .unwrap();
        recovered.acknowledge(pending[0].event_id).unwrap();
        recovered.acknowledge(pending[0].event_id).unwrap();
        assert!(SMSNotifications::at(&file).pending().unwrap().is_empty());
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn wire_text_preserves_unicode_and_rejects_broken_encoding() {
        assert_eq!(decode("30303431344532444438334444433343").unwrap(), "A中🐼");
        assert_eq!(decode("5465737420313233343536").unwrap(), "Test 123456");
        assert!(decode("0G").is_err());
        assert!(decode("44383030").is_err());
    }
    #[test]
    fn metadata_changes_distinguish_a_reused_id() {
        let old = parse_snapshot("1\t32303235\t0\n").unwrap();
        let next = parse_snapshot("1\t32303236\t0\n").unwrap();
        assert_ne!(old.keys().next(), next.keys().next());
        assert!(parse_snapshot("not-an-id\txx\t0\n").is_err());
    }
    #[test]
    fn a_long_sms_notifies_once_every_segment_is_stored() {
        let directory = std::env::temp_dir().join(format!("openu60-sms-long-{}", Uuid::new_v4()));
        let manager = SMSNotifications::at(&directory.join("notifications.json"));
        let start = Instant::now();
        manager.poll(parse_snapshot("24\t41\t0\n").unwrap(), start, |_| panic!("Historical SMS")).unwrap();
        // The last segment arrived first; the row holds only the end of the text.
        let partial = parse_snapshot("24\t41\t0\n25\t42\t1\n").unwrap();
        assert!(manager.poll(partial.clone(), start, |_| panic!("Incomplete SMS")).unwrap());
        assert!(manager.poll(partial, start + Duration::from_secs(60), |_| panic!("Incomplete SMS")).unwrap());
        let complete = parse_snapshot("24\t41\t0\n25\t42\t0\n").unwrap();
        assert!(!manager.poll(complete.clone(), start + Duration::from_secs(61), event).unwrap());
        assert_eq!(manager.pending().unwrap().iter().map(|e| e.message_id.as_str()).collect::<Vec<_>>(), ["25"]);
        manager.poll(complete, start + Duration::from_secs(62), |_| panic!("Repeated snapshot")).unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn a_missing_segment_notifies_the_stored_part_and_later_the_whole_text() {
        let directory = std::env::temp_dir().join(format!("openu60-sms-segment-{}", Uuid::new_v4()));
        let file = directory.join("notifications.json");
        let manager = SMSNotifications::at(&file);
        let start = Instant::now();
        manager.poll(BTreeMap::new(), start, |_| panic!("Historical SMS")).unwrap();
        let partial = parse_snapshot("25\t42\t1\n").unwrap();
        assert!(manager.poll(partial.clone(), start, |_| panic!("Incomplete SMS")).unwrap());
        assert!(!manager.poll(partial.clone(), start + SEGMENT_WAIT, event).unwrap());
        assert_eq!(manager.pending().unwrap().len(), 1);
        // A restart forgets the wait but not that the stored part was notified.
        let restarted = SMSNotifications::at(&file);
        assert!(!restarted.poll(partial, Instant::now(), |_| panic!("Notified part")).unwrap());
        restarted.poll(parse_snapshot("25\t42\t0\n").unwrap(), Instant::now(), event).unwrap();
        assert_eq!(restarted.pending().unwrap().len(), 2);
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn complete_rows_keep_the_identity_recorded_by_earlier_agents() {
        let earlier = format!("{:x}", Sha256::digest(b"7\t32303235"));
        assert_eq!(parse_snapshot("7\t32303235\t0\n").unwrap().keys().next(), Some(&earlier));
        assert_ne!(parse_snapshot("7\t32303235\t1\n").unwrap().keys().next(), Some(&earlier));
        assert!(parse_snapshot("7\t32303235\t2\n").is_err());
    }
    #[test]
    fn test_notification_uses_the_durable_delivery_queue() {
        let directory = std::env::temp_dir().join(format!("openu60-sms-test-{}", Uuid::new_v4()));
        let file = directory.join("notifications.json");
        let manager = SMSNotifications::at(&file);
        assert_eq!(manager.test_notification().0, 200);
        let pending = SMSNotifications::at(&file).pending().unwrap();
        assert_eq!(pending.len(), 1);
        let message = pending[0].message();
        assert_eq!(message["sender"], "OpenU60 test");
        let content = base64::engine::general_purpose::STANDARD
            .decode(message["content"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            String::from_utf8(content).unwrap(),
            "Test SMS 123456\n中文测试 🐼\nSent from your U60 Pro."
        );
        std::fs::remove_dir_all(directory).unwrap();
    }
}
