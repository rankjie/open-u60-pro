//! Automatic SMS archiving from the firmware's 100-slot `sms.db` into a SQLite (WAL)
//! archive database under `/data/openu60-sms/archive.db`.
//!
//! ZTE's `zte_topsw_wms` hardcodes a 100-message NV limit (`ZTE_CFG_9X15_WEB_SMS_MAX_COUNT_ID`)
//! and signals `memory_full` to the carrier network once full, causing new SMS to be rejected.
//! When NV rows reach `ARCHIVE_TRIGGER_COUNT` (50), this module transactionally archives the
//! oldest rows down to `ARCHIVE_KEEP_COUNT` (30) into `/data/openu60-sms/archive.db`
//! (`PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;`), and ONLY after the SQLite commit
//! succeeds deletes those exact rows from firmware via `zwrt_wms_delete_sms`.
//!
//! `/api/sms/list`, `/api/sms/delete`, and `/api/sms/read` merge live firmware rows with the
//! SQLite archive seamlessly with O(log N + page_size) indexed pagination and O(1) single-row
//! updates/deletes (zero full-file write amplification).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::cellular_line::CellularLine;
use crate::handlers::AppState;
use crate::mms::Mms;
use crate::remote_calling::storage::private_read_limit;
use crate::sms::{decode_database_text, encode_utf16_hex, message_text, MMS_PLACEHOLDER, SMS_DB_PATH};
use crate::sms_history::SMSHistory;
use crate::ubus;

const ARCHIVE_DB_FILE: &str = "/data/openu60-sms/archive.db";
const LEGACY_JSON_FILENAME: &str = "archive.json";
const MAX_LEGACY_JSON_BYTES: usize = 32 * 1048576;

/// Conservative trigger: start archiving once firmware NV reaches 50 / 100.
pub const ARCHIVE_TRIGGER_COUNT: usize = 50;
/// Keep the newest 30 rows in firmware so 70 slots remain free and recent SMS
/// are untouched while notifications/forwarding run.
pub const ARCHIVE_KEEP_COUNT: usize = 30;
/// Below this count, leave drafts (tag 4) in firmware. Above it, archive drafts too
/// so they can never lock out incoming SMS.
const EMERGENCY_DRAFT_THRESHOLD: usize = 85;
/// Batch size for `zwrt_wms_delete_sms` ubus calls.
const DELETE_BATCH_SIZE: usize = 20;
/// Debounce after `new_sms_received` so `sms_notifications` and `sms_forward`
/// finish reading the firmware row first.
const EVENT_DEBOUNCE: Duration = Duration::from_secs(15);
/// Shorter debounce if firmware is getting close to full during a burst.
const BURST_DEBOUNCE: Duration = Duration::from_secs(3);
const BURST_THRESHOLD: usize = 80;
/// Initial sweep shortly after boot.
const BOOT_DELAY: Duration = Duration::from_secs(15);
/// Safety-net periodic sweep in case an event was missed.
const PERIODIC_INTERVAL: Duration = Duration::from_secs(600);
/// Fallback ID base if a future factory reset ever resets firmware `sqlite_sequence`.
const COLLISION_ID_BASE: u64 = 1_000_000_000;

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS archived_sms (
    id                 INTEGER PRIMARY KEY,
    msg_key            TEXT    NOT NULL UNIQUE,
    number             TEXT    NOT NULL,
    content            TEXT    NOT NULL,
    date               TEXT    NOT NULL,
    tag                TEXT    NOT NULL,
    draft_group_id     TEXT    NOT NULL DEFAULT '',
    mem_store          TEXT    NOT NULL DEFAULT 'nv',
    line_iccid         TEXT,
    line_number        TEXT,
    line_source        TEXT,
    is_mms_placeholder INTEGER NOT NULL DEFAULT 0,
    archived_at        INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_archived_sms_tag_id ON archived_sms(tag, id DESC);
CREATE INDEX IF NOT EXISTS idx_archived_sms_number_id ON archived_sms(number, id DESC);
";

const CANDIDATE_SQL: &str = "SELECT \
    id,\
    COALESCE(Mem_Store,'nv'),\
    COALESCE(Tag,'0'),\
    hex(COALESCE(Number,'')),\
    hex(COALESCE(Content,'')),\
    COALESCE(Draft_Group_Id,''),\
    COALESCE(Year,''),\
    COALESCE(Month,''),\
    COALESCE(Day,''),\
    COALESCE(Hour,''),\
    COALESCE(Minute,''),\
    COALESCE(Second,''),\
    COALESCE(TimeZone,''),\
    COALESCE(Cc_Sms,''),\
    COALESCE(Cc_Num,'0'),\
    COALESCE(Cc_Total,'0'),\
    hex(COALESCE(Mem_Store,'')||'/'||COALESCE(Year,'')||'/'||COALESCE(Month,'')||'/'||COALESCE(Day,'')||'/'||COALESCE(Hour,'')||'/'||COALESCE(Minute,'')||'/'||COALESCE(Second,'')||'/'||COALESCE(TimeZone,'')) \
    FROM sms WHERE LOWER(COALESCE(Mem_Store,'nv'))='nv' ORDER BY id ASC;";

const COUNT_NV_SQL: &str = "SELECT COUNT(*) FROM sms WHERE LOWER(COALESCE(Mem_Store,'nv'))='nv';";

fn default_mem_store() -> String {
    "nv".into()
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchivedSms {
    pub id: u64,
    pub key: String,
    pub number: String,
    pub content: String,
    pub date: String,
    pub tag: String,
    #[serde(default)]
    pub draft_group_id: String,
    #[serde(default = "default_mem_store")]
    pub mem_store: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<CellularLine>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_mms_placeholder: bool,
}

impl ArchivedSms {
    /// Convert into the exact JSON object shape returned by `/api/sms/list`.
    pub fn to_list_value(&self, mms: &Mms) -> Value {
        let mut obj = json!({
            "id": self.id,
            "number": self.number,
            "content": encode_utf16_hex(&self.content),
            "date": self.date,
            "draft_group_id": self.draft_group_id,
            "tag": self.tag,
            "mem_store": self.mem_store,
            "line": self.line,
        });
        if self.is_mms_placeholder {
            obj["mms"] = mms.lookup_placeholder(&self.number, &self.date);
        }
        obj
    }
}

/// Legacy JSON format used before switching to SQLite; kept only for automatic one-time migration.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyArchiveJson {
    #[serde(default)]
    #[allow(dead_code)]
    version: u32,
    #[serde(default)]
    messages: Vec<ArchivedSms>,
}

#[derive(Clone, Debug, PartialEq)]
struct DbRow {
    id: u64,
    mem_store: String,
    tag: String,
    number: String,
    raw_content: String,
    draft_group_id: String,
    date: String,
    incomplete_multipart: bool,
    history_metadata_hex: String,
}

impl DbRow {
    fn archive_key(&self) -> String {
        let mut hash = Sha256::new();
        for part in [
            self.id.to_string().as_str(),
            self.mem_store.as_str(),
            self.date.as_str(),
            self.number.as_str(),
            self.raw_content.as_str(),
            self.draft_group_id.as_str(),
        ] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part.as_bytes());
        }
        format!("{:x}", hash.finalize())
    }

    fn into_archived(self, id: u64, key: String, line: Option<CellularLine>) -> ArchivedSms {
        let is_mms_placeholder = self.raw_content == MMS_PLACEHOLDER;
        let content = message_text(self.raw_content);
        ArchivedSms {
            id,
            key,
            number: self.number,
            content,
            date: self.date,
            tag: self.tag,
            draft_group_id: self.draft_group_id,
            mem_store: self.mem_store,
            line,
            is_mms_placeholder,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportStats {
    pub scanned: usize,
    pub imported: usize,
    pub skipped_live: usize,
    pub skipped_duplicate: usize,
    pub archive_total: usize,
}

#[derive(Default)]
struct ArchiveMetrics {
    last_archive_at: Option<u64>,
    last_archived_batch: usize,
    total_archived_runs: u64,
    last_error: Option<String>,
}

pub struct SMSArchive {
    db_path: PathBuf,
    /// Coordinates firmware SMS reads (`read_lock`) against archive+delete / user delete / mark-read (`write_lock`).
    io_lock: RwLock<()>,
    /// Serializes background archival runs.
    op_lock: Mutex<()>,
    /// Persistent WAL SQLite connection (`Err` if database open/init failed -> fail closed).
    conn: Mutex<Result<Connection, String>>,
    metrics: Mutex<ArchiveMetrics>,
}

impl SMSArchive {
    pub fn new() -> Self {
        Self::at(Path::new(ARCHIVE_DB_FILE))
    }

    pub fn at(db_path: &Path) -> Self {
        let opened = open_archive_db(db_path).and_then(|mut conn| {
            migrate_legacy_json_if_present(&mut conn, db_path)?;
            Ok(conn)
        });
        let initial_error = opened.as_ref().err().cloned();
        if let Some(err) = &initial_error {
            eprintln!("[sms-archive] init failed: {err}");
        }
        Self {
            db_path: db_path.into(),
            io_lock: RwLock::new(()),
            op_lock: Mutex::new(()),
            conn: Mutex::new(opened),
            metrics: Mutex::new(ArchiveMetrics {
                last_error: initial_error,
                ..ArchiveMetrics::default()
            }),
        }
    }

    pub fn read_lock(&self) -> RwLockReadGuard<'_, ()> {
        self.io_lock.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn write_lock(&self) -> RwLockWriteGuard<'_, ()> {
        self.io_lock.write().unwrap_or_else(|e| e.into_inner())
    }

    pub fn count(&self) -> usize {
        let guard = self.conn.lock().unwrap();
        let Ok(conn) = guard.as_ref() else {
            return 0;
        };
        conn.query_row("SELECT COUNT(*) FROM archived_sms", [], |row| {
            row.get::<_, i64>(0)
        })
        .ok()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0)
    }

    pub fn last_error(&self) -> Option<String> {
        self.metrics.lock().unwrap().last_error.clone()
    }

    pub fn status(&self) -> Value {
        let guard = self.conn.lock().unwrap();
        let metrics = self.metrics.lock().unwrap();
        let db_bytes = file_size_with_wal(&self.db_path);
        match guard.as_ref() {
            Ok(conn) => {
                let count = conn
                    .query_row("SELECT COUNT(*) FROM archived_sms", [], |row| {
                        row.get::<_, i64>(0)
                    })
                    .unwrap_or(0)
                    .max(0) as usize;
                json!({
                    "ok": true,
                    "data": {
                        "backend": "sqlite",
                        "archivedCount": count,
                        "triggerThreshold": ARCHIVE_TRIGGER_COUNT,
                        "keepCount": ARCHIVE_KEEP_COUNT,
                        "archiveBytes": db_bytes,
                        "lastArchiveAt": metrics.last_archive_at,
                        "lastArchivedBatch": metrics.last_archived_batch,
                        "totalArchiveRuns": metrics.total_archived_runs,
                        "lastError": metrics.last_error,
                    }
                })
            }
            Err(err) => json!({
                "ok": false,
                "error": err,
                "data": {
                    "backend": "sqlite",
                    "triggerThreshold": ARCHIVE_TRIGGER_COUNT,
                    "keepCount": ARCHIVE_KEEP_COUNT,
                    "archiveBytes": db_bytes,
                }
            }),
        }
    }

    /// Merge live firmware messages with indexed SQLite archived messages, applying
    /// `mem_store`, `tags`, `order_by`, `page`, `data_per_page`, and `max_response_bytes`.
    ///
    /// Uses O(log N + page_size) SQLite B-tree pagination in the common case (all live IDs >
    /// max archived ID) and an exact bounded fallback if live and archived IDs ever interleave.
    /// Caller should hold `read_lock()`.
    pub fn merge_list(
        &self,
        live: Vec<Value>,
        mem_store: Option<i64>,
        tags: Option<i64>,
        page: usize,
        data_per_page: usize,
        ascending: bool,
        max_response_bytes: usize,
        mms: &Mms,
    ) -> Vec<Value> {
        // mem_store: 0 = SIM only, 1 = NV only, 2 = unified (both).
        // Archived messages are always NV messages.
        if mem_store == Some(0) {
            return paginate_with_budget(live, page, data_per_page, ascending, max_response_bytes);
        }

        let guard = self.conn.lock().unwrap();
        let Ok(conn) = guard.as_ref() else {
            return paginate_with_budget(live, page, data_per_page, ascending, max_response_bytes);
        };

        let mut live_by_id: BTreeMap<u64, Value> = BTreeMap::new();
        for msg in live {
            if let Some(id) = extract_msg_id(&msg) {
                live_by_id.insert(id, msg);
            }
        }

        let max_archived_id: Option<u64> = conn
            .query_row("SELECT MAX(id) FROM archived_sms", [], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .ok()
            .flatten()
            .and_then(|v| u64::try_from(v).ok());

        let min_live_id = live_by_id.keys().next().copied();
        let strictly_newer_live = match (min_live_id, max_archived_id) {
            (Some(min_live), Some(max_arch)) => min_live > max_arch,
            (None, _) | (_, None) => true,
        };

        let start = page.saturating_mul(data_per_page);

        if strictly_newer_live {
            // Fast O(log N + data_per_page) path: live and archived ID ranges are disjoint.
            if !ascending {
                // Combined stream = [live DESC] ++ [archived DESC]
                let live_desc: Vec<Value> = live_by_id.into_values().rev().collect();
                let live_len = live_desc.len();
                let mut page_items: Vec<Value> = if start < live_len {
                    live_desc
                        .into_iter()
                        .skip(start)
                        .take(data_per_page)
                        .collect()
                } else {
                    Vec::new()
                };
                let need = data_per_page.saturating_sub(page_items.len());
                if need > 0 {
                    let arch_offset = start.saturating_sub(live_len);
                    if let Ok(rows) = query_archived_window(conn, tags, false, need, arch_offset) {
                        page_items.extend(rows.into_iter().map(|m| m.to_list_value(mms)));
                    }
                }
                return apply_byte_budget(page_items, max_response_bytes);
            } else {
                // Combined stream = [archived ASC] ++ [live ASC]
                let arch_total = count_archived_matching(conn, tags).unwrap_or(0);
                let mut page_items = Vec::new();
                if start < arch_total {
                    if let Ok(rows) =
                        query_archived_window(conn, tags, true, data_per_page, start)
                    {
                        page_items.extend(rows.into_iter().map(|m| m.to_list_value(mms)));
                    }
                }
                let need = data_per_page.saturating_sub(page_items.len());
                if need > 0 {
                    let live_offset = start.saturating_sub(arch_total);
                    page_items.extend(live_by_id.into_values().skip(live_offset).take(need));
                }
                return apply_byte_budget(page_items, max_response_bytes);
            }
        }

        // Exact fallback when live and archived IDs overlap or interleave (e.g. post-factory-reset
        // or retry window after partial firmware deletion): pull only the bounded prefix needed.
        let fetch_limit = start
            .saturating_add(data_per_page)
            .saturating_add(live_by_id.len());
        let archived_vals: Vec<Value> = query_archived_window(conn, tags, ascending, fetch_limit, 0)
            .unwrap_or_default()
            .into_iter()
            .map(|m| m.to_list_value(mms))
            .collect();

        merge_and_paginate_messages(
            live_by_id.into_values().collect(),
            archived_vals,
            page,
            data_per_page,
            ascending,
            max_response_bytes,
        )
    }

    /// Delete any archived messages matching `ids` in a single transaction (O(K log N)).
    /// Returns the IDs that were removed from the archive.
    pub fn delete_ids(&self, ids: &[u64]) -> Result<Vec<u64>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut guard = self.conn.lock().unwrap();
        let conn = match guard.as_mut() {
            Ok(conn) => conn,
            Err(err) => return Err(err.clone()),
        };
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("sms_archive_tx: {e}"))?;
        let mut removed = Vec::new();
        {
            let mut stmt = tx
                .prepare("DELETE FROM archived_sms WHERE id = ?1")
                .map_err(|e| format!("sms_archive_delete_prep: {e}"))?;
            let unique: BTreeSet<u64> = ids.iter().copied().collect();
            for id in unique {
                let changed = stmt
                    .execute(params![id as i64])
                    .map_err(|e| format!("sms_archive_delete_exec: {e}"))?;
                if changed > 0 {
                    removed.push(id);
                }
            }
        }
        tx.commit().map_err(|e| format!("sms_archive_commit: {e}"))?;
        Ok(removed)
    }

    /// Update `tag` (e.g. `"0"` for read) on any archived messages matching `ids`.
    /// Returns the IDs that exist in the archive (even if already at `tag`).
    pub fn set_tag_for_ids(&self, ids: &[u64], new_tag: &str) -> Result<Vec<u64>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut guard = self.conn.lock().unwrap();
        let conn = match guard.as_mut() {
            Ok(conn) => conn,
            Err(err) => return Err(err.clone()),
        };
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("sms_archive_tx: {e}"))?;
        let mut matched = Vec::new();
        {
            let mut check = tx
                .prepare("SELECT tag FROM archived_sms WHERE id = ?1")
                .map_err(|e| format!("sms_archive_tag_prep: {e}"))?;
            let mut update = tx
                .prepare("UPDATE archived_sms SET tag = ?2 WHERE id = ?1")
                .map_err(|e| format!("sms_archive_tag_upd_prep: {e}"))?;
            let unique: BTreeSet<u64> = ids.iter().copied().collect();
            for id in unique {
                let current: Option<String> = check
                    .query_row(params![id as i64], |r| r.get(0))
                    .optional()
                    .map_err(|e| format!("sms_archive_tag_query: {e}"))?;
                if let Some(tag) = current {
                    matched.push(id);
                    if tag != new_tag {
                        update
                            .execute(params![id as i64, new_tag])
                            .map_err(|e| format!("sms_archive_tag_exec: {e}"))?;
                    }
                }
            }
        }
        tx.commit().map_err(|e| format!("sms_archive_commit: {e}"))?;
        Ok(matched)
    }

    /// Background watcher: runs a boot sweep, reacts to `new_sms_received` after a short
    /// debounce (so notifications & forwarding run first), and sweeps periodically as a safety net.
    pub fn start(self: &Arc<Self>, events: mpsc::Receiver<Value>, app: Arc<AppState>) {
        let archive = Arc::clone(self);
        crate::system::spawn_named("sms-archive", move || {
            std::thread::sleep(BOOT_DELAY);
            archive.run_sweep(&app);

            loop {
                match events.recv_timeout(PERIODIC_INTERVAL) {
                    Ok(event) => {
                        if event["wms_status"].as_str() != Some("new_sms_received") {
                            continue;
                        }
                        let delay = match query_nv_count(SMS_DB_PATH) {
                            Ok(n) if n >= BURST_THRESHOLD => BURST_DEBOUNCE,
                            _ => EVENT_DEBOUNCE,
                        };
                        let deadline = Instant::now() + delay;
                        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                            match events.recv_timeout(remaining) {
                                Ok(_) => continue,
                                Err(mpsc::RecvTimeoutError::Timeout) => break,
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            }
                        }
                        archive.run_sweep(&app);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        archive.run_sweep(&app);
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        std::thread::sleep(PERIODIC_INTERVAL);
                        archive.run_sweep(&app);
                    }
                }
            }
        });
    }

    fn run_sweep(&self, app: &AppState) {
        match self.archive_if_needed(app) {
            Ok(0) => {
                self.metrics.lock().unwrap().last_error = None;
            }
            Ok(archived) => {
                let total = self.count();
                let remaining = query_nv_count(SMS_DB_PATH).unwrap_or(0);
                eprintln!(
                    "[sms-archive] archived {archived} message(s) to SQLite archive.db (firmware NV now {remaining}/100, archive total {total})"
                );
                let mut m = self.metrics.lock().unwrap();
                m.last_archive_at = unix_now();
                m.last_archived_batch = archived;
                m.total_archived_runs += 1;
                m.last_error = None;
            }
            Err(err) => {
                eprintln!("[sms-archive] sweep failed: {err}");
                self.metrics.lock().unwrap().last_error = Some(err);
            }
        }
    }

    /// Check firmware NV SMS count; if `>= ARCHIVE_TRIGGER_COUNT` (50), transactionally archive
    /// the oldest eligible messages down to `ARCHIVE_KEEP_COUNT` (30) and delete them from firmware.
    pub fn archive_if_needed(&self, app: &AppState) -> Result<usize, String> {
        let _op = self.op_lock.lock().unwrap();

        if let Err(err) = self.conn.lock().unwrap().as_ref() {
            return Err(err.clone());
        }

        let nv_count = query_nv_count(SMS_DB_PATH)?;
        if nv_count < ARCHIVE_TRIGGER_COUNT {
            return Ok(0);
        }

        if let Err(err) = app.sms_history.synchronize(app) {
            eprintln!("[sms-archive] line sync warning: {err}");
        }

        let _io = self.write_lock();

        let rows = read_firmware_nv_rows(SMS_DB_PATH)?;
        let candidates = select_candidates(rows, ARCHIVE_TRIGGER_COUNT, ARCHIVE_KEEP_COUNT);
        if candidates.is_empty() {
            return Ok(0);
        }

        self.archive_candidates_with_deleter(
            candidates,
            |row| {
                app.sms_history.line_for_row(
                    row.id,
                    &row.history_metadata_hex,
                    &row.number,
                    &row.raw_content,
                    &row.tag,
                )
            },
            delete_firmware_sms_batches,
        )
    }

    /// Commit candidates into SQLite (`synchronous = FULL`) FIRST; ONLY after commit succeeds
    /// does it invoke `delete_firmware` with those exact firmware IDs.
    fn archive_candidates_with_deleter<FLine, FDelete>(
        &self,
        candidates: Vec<DbRow>,
        resolve_line: FLine,
        delete_firmware: FDelete,
    ) -> Result<usize, String>
    where
        FLine: Fn(&DbRow) -> Option<CellularLine>,
        FDelete: FnOnce(&[u64]) -> Result<(), String>,
    {
        if candidates.is_empty() {
            return Ok(0);
        }
        let firmware_ids: Vec<u64> = candidates.iter().map(|r| r.id).collect();
        let count = firmware_ids.len();
        let now = unix_now().unwrap_or(0) as i64;

        {
            let mut guard = self.conn.lock().unwrap();
            let conn = match guard.as_mut() {
                Ok(conn) => conn,
                Err(err) => return Err(err.clone()),
            };
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| format!("sms_archive_tx: {e}"))?;
            for row in candidates {
                let line = resolve_line(&row);
                upsert_row_tx(&tx, row, line, now)?;
            }
            // Durability barrier: WAL commit + fsync MUST succeed before deleting firmware rows.
            tx.commit().map_err(|e| format!("sms_archive_commit: {e}"))?;
        }
        tighten_db_permissions(&self.db_path);

        delete_firmware(&firmware_ids)?;
        Ok(count)
    }

    /// Import historical NV SMS from a SQLite backup DB (e.g. pre-cleanup backup) into
    /// `archive.db`, skipping rows still present in `live_db_path` and deduplicating by key.
    pub fn import_sqlite_backup(
        &self,
        backup_db_path: &str,
        live_db_path: Option<&str>,
        sms_history: &SMSHistory,
    ) -> Result<ImportStats, String> {
        let _op = self.op_lock.lock().unwrap();
        let _io = self.write_lock();

        let live_keys: BTreeSet<String> = if let Some(live_path) = live_db_path {
            read_firmware_nv_rows(live_path)
                .map_err(|e| format!("read live sms db failed: {e}"))?
                .into_iter()
                .map(|r| r.archive_key())
                .collect()
        } else {
            BTreeSet::new()
        };

        let backup_rows = read_firmware_nv_rows(backup_db_path)
            .map_err(|e| format!("read backup db failed: {e}"))?;

        let mut stats = ImportStats {
            scanned: backup_rows.len(),
            ..ImportStats::default()
        };
        let now = unix_now().unwrap_or(0) as i64;

        let mut guard = self.conn.lock().unwrap();
        let conn = match guard.as_mut() {
            Ok(conn) => conn,
            Err(err) => return Err(err.clone()),
        };

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("sms_archive_tx: {e}"))?;

        for row in backup_rows {
            let key = row.archive_key();
            if live_keys.contains(&key) {
                stats.skipped_live += 1;
                continue;
            }
            let exists: bool = tx
                .query_row(
                    "SELECT 1 FROM archived_sms WHERE msg_key = ?1",
                    params![key],
                    |_| Ok(true),
                )
                .optional()
                .map_err(|e| format!("sms_archive_exists: {e}"))?
                .unwrap_or(false);
            if exists {
                stats.skipped_duplicate += 1;
                continue;
            }
            let line = sms_history.line_for_row(
                row.id,
                &row.history_metadata_hex,
                &row.number,
                &row.raw_content,
                &row.tag,
            );
            if upsert_row_tx(&tx, row, line, now)? {
                stats.imported += 1;
            } else {
                stats.skipped_duplicate += 1;
            }
        }

        tx.commit().map_err(|e| format!("sms_archive_commit: {e}"))?;
        tighten_db_permissions(&self.db_path);

        stats.archive_total = conn
            .query_row("SELECT COUNT(*) FROM archived_sms", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(0)
            .max(0) as usize;
        Ok(stats)
    }
}

/// CLI entrypoint: `zte-agent import-sms-backup <backup.db>`
pub fn cli_import_backup(args: &[String]) -> i32 {
    let Some(backup_path) = args.first() else {
        eprintln!("usage: zte-agent import-sms-backup <backup-sms.db>");
        return 2;
    };
    let archive = SMSArchive::new();
    let history = SMSHistory::new();
    let live = Path::new(SMS_DB_PATH).exists().then_some(SMS_DB_PATH);
    match archive.import_sqlite_backup(backup_path, live, &history) {
        Ok(stats) => {
            println!(
                "{}",
                json!({
                    "ok": true,
                    "backend": "sqlite",
                    "scanned": stats.scanned,
                    "imported": stats.imported,
                    "skippedLive": stats.skipped_live,
                    "skippedDuplicate": stats.skipped_duplicate,
                    "archiveTotal": stats.archive_total,
                })
            );
            0
        }
        Err(err) => {
            eprintln!("import-sms-backup failed: {err}");
            1
        }
    }
}

fn ensure_private_parent_dir(path: &Path) -> Result<(), String> {
    let parent = path.parent().ok_or("sms_archive_parent")?;
    match fs::create_dir(parent) {
        Ok(()) => fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .map_err(|_| "private_directory_permissions")?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err("private_directory_create".into()),
    }
    let meta = fs::symlink_metadata(parent).map_err(|_| "private_directory_metadata")?;
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
        return Err("private_directory_permissions".into());
    }
    Ok(())
}

fn tighten_db_permissions(db_path: &Path) {
    let base = db_path.as_os_str().to_string_lossy();
    for candidate in [
        db_path.to_path_buf(),
        PathBuf::from(format!("{base}-wal")),
        PathBuf::from(format!("{base}-shm")),
    ] {
        if let Ok(meta) = fs::symlink_metadata(&candidate) {
            if meta.is_file() && meta.mode() & 0o077 != 0 {
                let _ = fs::set_permissions(&candidate, fs::Permissions::from_mode(0o600));
            }
        }
    }
}

fn file_size_with_wal(db_path: &Path) -> u64 {
    let base = db_path.as_os_str().to_string_lossy();
    let main = fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
    let wal = fs::metadata(format!("{base}-wal"))
        .map(|m| m.len())
        .unwrap_or(0);
    main.saturating_add(wal)
}

fn open_archive_db(db_path: &Path) -> Result<Connection, String> {
    ensure_private_parent_dir(db_path)?;
    if let Ok(meta) = fs::symlink_metadata(db_path) {
        if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } {
            return Err("sms_archive_file_permissions".into());
        }
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("sms_archive_open: {e}"))?;

    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("sms_archive_timeout: {e}"))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA auto_vacuum = INCREMENTAL;",
    )
    .map_err(|e| format!("sms_archive_pragma: {e}"))?;
    conn.execute_batch(SCHEMA_SQL)
        .map_err(|e| format!("sms_archive_schema: {e}"))?;
    // Quick integrity sanity check on open so corrupted databases fail closed instead of deleting live SMS.
    let integrity: String = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(|e| format!("sms_archive_check: {e}"))?;
    if integrity != "ok" {
        return Err(format!("sms_archive_corrupt: {integrity}"));
    }
    tighten_db_permissions(db_path);
    Ok(conn)
}

/// Automatically migrate a legacy `archive.json` sibling into `archive.db` once, non-destructively
/// renaming `archive.json` -> `archive.json.migrated` only after a verified SQLite commit.
fn migrate_legacy_json_if_present(conn: &mut Connection, db_path: &Path) -> Result<(), String> {
    let Some(parent) = db_path.parent() else {
        return Ok(());
    };
    let legacy_path = parent.join(LEGACY_JSON_FILENAME);
    match fs::symlink_metadata(&legacy_path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("legacy_archive_stat: {e}")),
    }

    let bytes = private_read_limit(&legacy_path, MAX_LEGACY_JSON_BYTES)
        .map_err(|e| format!("legacy_archive_read: {e}"))?;
    let legacy: LegacyArchiveJson = serde_json::from_slice(&bytes)
        .map_err(|e| format!("legacy_archive_parse: {e}"))?;

    let now = unix_now().unwrap_or(0) as i64;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("legacy_archive_tx: {e}"))?;
    let mut imported = 0usize;
    for msg in &legacy.messages {
        if insert_archived_tx(&tx, msg, now)? {
            imported += 1;
        }
    }
    tx.commit().map_err(|e| format!("legacy_archive_commit: {e}"))?;
    tighten_db_permissions(db_path);

    let migrated_path = parent.join("archive.json.migrated");
    fs::rename(&legacy_path, &migrated_path)
        .map_err(|e| format!("legacy_archive_rename: {e}"))?;
    eprintln!(
        "[sms-archive] migrated {imported}/{} message(s) from archive.json into SQLite archive.db",
        legacy.messages.len()
    );
    Ok(())
}

fn insert_archived_tx(
    tx: &rusqlite::Transaction<'_>,
    msg: &ArchivedSms,
    archived_at: i64,
) -> Result<bool, String> {
    let existing: Option<(i64, String, Option<String>)> = tx
        .query_row(
            "SELECT id, tag, line_iccid FROM archived_sms WHERE msg_key = ?1",
            params![&msg.key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| format!("sms_archive_lookup: {e}"))?;

    if let Some((existing_id, existing_tag, existing_iccid)) = existing {
        let mut updated = false;
        if existing_tag != msg.tag {
            tx.execute(
                "UPDATE archived_sms SET tag = ?2 WHERE id = ?1",
                params![existing_id, &msg.tag],
            )
            .map_err(|e| format!("sms_archive_update_tag: {e}"))?;
            updated = true;
        }
        if existing_iccid.is_none() {
            if let Some(line) = &msg.line {
                tx.execute(
                    "UPDATE archived_sms SET line_iccid = ?2, line_number = ?3, line_source = ?4 WHERE id = ?1",
                    params![existing_id, &line.iccid, &line.number, &line.source],
                )
                .map_err(|e| format!("sms_archive_update_line: {e}"))?;
                updated = true;
            }
        }
        return Ok(updated);
    }

    let id_taken: bool = tx
        .query_row(
            "SELECT 1 FROM archived_sms WHERE id = ?1",
            params![msg.id as i64],
            |_| Ok(true),
        )
        .optional()
        .map_err(|e| format!("sms_archive_id_check: {e}"))?
        .unwrap_or(false);

    let assigned_id: u64 = if id_taken {
        let max_id: i64 = tx
            .query_row("SELECT COALESCE(MAX(id), 0) FROM archived_sms", [], |r| {
                r.get(0)
            })
            .map_err(|e| format!("sms_archive_max_id: {e}"))?;
        (max_id.max(0) as u64).max(COLLISION_ID_BASE - 1) + 1
    } else {
        msg.id
    };

    let (line_iccid, line_number, line_source) = match &msg.line {
        Some(line) => (
            Some(line.iccid.as_str()),
            line.number.as_deref(),
            Some(line.source.as_str()),
        ),
        None => (None, None, None),
    };

    tx.execute(
        "INSERT INTO archived_sms (
            id, msg_key, number, content, date, tag, draft_group_id, mem_store,
            line_iccid, line_number, line_source, is_mms_placeholder, archived_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            assigned_id as i64,
            &msg.key,
            &msg.number,
            &msg.content,
            &msg.date,
            &msg.tag,
            &msg.draft_group_id,
            &msg.mem_store,
            line_iccid,
            line_number,
            line_source,
            if msg.is_mms_placeholder { 1i64 } else { 0i64 },
            archived_at,
        ],
    )
    .map_err(|e| format!("sms_archive_insert: {e}"))?;
    Ok(true)
}

fn upsert_row_tx(
    tx: &rusqlite::Transaction<'_>,
    row: DbRow,
    line: Option<CellularLine>,
    archived_at: i64,
) -> Result<bool, String> {
    let key = row.archive_key();
    let id = row.id;
    let archived = row.into_archived(id, key, line);
    insert_archived_tx(tx, &archived, archived_at)
}

fn tag_sql_clause(tags: Option<i64>) -> (&'static str, Option<String>) {
    match tags {
        None | Some(10) => ("1 = 1", None),
        Some(11) => ("tag IN ('0', '1')", None),
        Some(12) => ("tag IN ('2', '3')", None),
        Some(n) if (0..=4).contains(&n) => ("tag = ?1", Some(n.to_string())),
        _ => ("1 = 1", None),
    }
}

fn count_archived_matching(conn: &Connection, tags: Option<i64>) -> Result<usize, String> {
    let (where_sql, tag_param) = tag_sql_clause(tags);
    let sql = format!("SELECT COUNT(*) FROM archived_sms WHERE {where_sql}");
    let n: i64 = match tag_param {
        Some(t) => conn.query_row(&sql, params![t], |r| r.get(0)),
        None => conn.query_row(&sql, [], |r| r.get(0)),
    }
    .map_err(|e| format!("sms_archive_count: {e}"))?;
    Ok(n.max(0) as usize)
}

fn query_archived_window(
    conn: &Connection,
    tags: Option<i64>,
    ascending: bool,
    limit: usize,
    offset: usize,
) -> Result<Vec<ArchivedSms>, String> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let (where_sql, tag_param) = tag_sql_clause(tags);
    let dir = if ascending { "ASC" } else { "DESC" };
    let sql = if tag_param.is_some() {
        format!(
            "SELECT id, msg_key, number, content, date, tag, draft_group_id, mem_store, \
             line_iccid, line_number, line_source, is_mms_placeholder \
             FROM archived_sms WHERE {where_sql} ORDER BY id {dir} LIMIT ?2 OFFSET ?3"
        )
    } else {
        format!(
            "SELECT id, msg_key, number, content, date, tag, draft_group_id, mem_store, \
             line_iccid, line_number, line_source, is_mms_placeholder \
             FROM archived_sms WHERE {where_sql} ORDER BY id {dir} LIMIT ?1 OFFSET ?2"
        )
    };
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("sms_archive_list_prep: {e}"))?;
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<ArchivedSms> {
        let id: i64 = r.get(0)?;
        let line_iccid: Option<String> = r.get(8)?;
        let line_number: Option<String> = r.get(9)?;
        let line_source: Option<String> = r.get(10)?;
        let line = match (line_iccid, line_source) {
            (Some(iccid), Some(source)) => Some(CellularLine {
                iccid,
                number: line_number,
                source,
            }),
            _ => None,
        };
        let is_mms: i64 = r.get(11)?;
        Ok(ArchivedSms {
            id: id.max(0) as u64,
            key: r.get(1)?,
            number: r.get(2)?,
            content: r.get(3)?,
            date: r.get(4)?,
            tag: r.get(5)?,
            draft_group_id: r.get(6)?,
            mem_store: r.get(7)?,
            line,
            is_mms_placeholder: is_mms != 0,
        })
    };

    let rows = match tag_param {
        Some(t) => stmt.query_map(params![t, limit as i64, offset as i64], map_row),
        None => stmt.query_map(params![limit as i64, offset as i64], map_row),
    }
    .map_err(|e| format!("sms_archive_list_query: {e}"))?;

    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|e| format!("sms_archive_list_row: {e}"))?);
    }
    Ok(out)
}

fn open_readonly_sqlite(db_path: &str) -> Result<Connection, String> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open sms db failed: {e}"))?;
    conn.busy_timeout(Duration::from_secs(2))
        .map_err(|e| format!("sms db timeout failed: {e}"))?;
    Ok(conn)
}

fn query_nv_count(db_path: &str) -> Result<usize, String> {
    let conn = open_readonly_sqlite(db_path)?;
    let n: i64 = conn
        .query_row(COUNT_NV_SQL, [], |r| r.get(0))
        .map_err(|e| format!("sms nv count failed: {e}"))?;
    Ok(n.max(0) as usize)
}

fn read_firmware_nv_rows(db_path: &str) -> Result<Vec<DbRow>, String> {
    let conn = open_readonly_sqlite(db_path)?;
    let mut stmt = conn
        .prepare(CANDIDATE_SQL)
        .map_err(|e| format!("sms candidate prep failed: {e}"))?;
    let rows = stmt
        .query_map([], |r| {
            let id: i64 = r.get(0)?;
            let mem_store: String = r.get(1)?;
            let tag: String = r.get(2)?;
            let number_hex: String = r.get(3)?;
            let content_hex: String = r.get(4)?;
            let draft_group_id: String = r.get(5)?;
            let year: String = r.get(6)?;
            let month: String = r.get(7)?;
            let day: String = r.get(8)?;
            let hour: String = r.get(9)?;
            let minute: String = r.get(10)?;
            let second: String = r.get(11)?;
            let tz: String = r.get(12)?;
            let cc_sms: String = r.get(13)?;
            let cc_num: String = r.get(14)?;
            let cc_total: String = r.get(15)?;
            let history_metadata_hex: String = r.get(16)?;
            Ok((
                id,
                mem_store,
                tag,
                number_hex,
                content_hex,
                draft_group_id,
                year,
                month,
                day,
                hour,
                minute,
                second,
                tz,
                cc_sms,
                cc_num,
                cc_total,
                history_metadata_hex,
            ))
        })
        .map_err(|e| format!("sms candidate query failed: {e}"))?;

    let mut out = Vec::new();
    for item in rows {
        let (
            id,
            mem_store,
            tag,
            number_hex,
            content_hex,
            draft_group_id,
            year,
            month,
            day,
            hour,
            minute,
            second,
            tz,
            cc_sms,
            cc_num,
            cc_total,
            history_metadata_hex,
        ) = item.map_err(|e| format!("sms candidate row failed: {e}"))?;
        let id = u64::try_from(id)
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| "invalid_sms_archive_id".to_string())?;
        let number = decode_database_text(&number_hex).map_err(str::to_string)?;
        let raw_content = decode_database_text(&content_hex).map_err(str::to_string)?;
        let date = format_sms_date(&year, &month, &day, &hour, &minute, &second, &tz)
            .map_err(str::to_string)?;
        let cc_num_i: i64 = cc_num.trim().parse().unwrap_or(0);
        let cc_total_i: i64 = cc_total.trim().parse().unwrap_or(0);
        let incomplete_multipart = cc_sms.trim() == "1" && cc_num_i < cc_total_i;

        out.push(DbRow {
            id,
            mem_store: if mem_store.is_empty() {
                "nv".into()
            } else {
                mem_store
            },
            tag: if tag.is_empty() { "0".into() } else { tag },
            number,
            raw_content,
            draft_group_id,
            date,
            incomplete_multipart,
            history_metadata_hex,
        });
    }
    Ok(out)
}

fn unix_now() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

fn format_sms_date(
    year: &str,
    month: &str,
    day: &str,
    hour: &str,
    minute: &str,
    second: &str,
    tz: &str,
) -> Result<String, &'static str> {
    let y_num: u32 = year.trim().parse().map_err(|_| "invalid_sms_date")?;
    let m_num: u32 = month.trim().parse().map_err(|_| "invalid_sms_date")?;
    let d_num: u32 = day.trim().parse().map_err(|_| "invalid_sms_date")?;
    let h_num: u32 = hour.trim().parse().map_err(|_| "invalid_sms_date")?;
    let min_num: u32 = minute.trim().parse().map_err(|_| "invalid_sms_date")?;
    let s_num: u32 = second.trim().parse().map_err(|_| "invalid_sms_date")?;
    let tz_trimmed = tz.trim();
    let tz_norm = if tz_trimmed.is_empty() {
        "+0".to_string()
    } else if tz_trimmed.starts_with('+') || tz_trimmed.starts_with('-') {
        tz_trimmed.to_string()
    } else {
        format!("+{tz_trimmed}")
    };
    let tz_val: i32 = tz_norm.parse().map_err(|_| "invalid_sms_date")?;
    if !(1..=12).contains(&m_num)
        || !(1..=31).contains(&d_num)
        || h_num > 23
        || min_num > 59
        || s_num > 59
        || !(-48..=56).contains(&tz_val)
    {
        return Err("invalid_sms_date");
    }
    Ok(format!(
        "{:02},{:02},{:02},{:02},{:02},{:02},{}",
        y_num % 100,
        m_num,
        d_num,
        h_num,
        min_num,
        s_num,
        tz_norm
    ))
}

/// Select the oldest NV rows to archive so firmware drops from `>= trigger` down to `keep`.
/// Never touches the newest `keep` rows, skips incomplete multi-part SMS, and avoids archiving
/// drafts unless firmware is near emergency capacity.
fn select_candidates(rows: Vec<DbRow>, trigger: usize, keep: usize) -> Vec<DbRow> {
    let total = rows.len();
    if total < trigger || total <= keep {
        return Vec::new();
    }
    let allow_drafts = total >= EMERGENCY_DRAFT_THRESHOLD;
    let eligible_prefix = total - keep;
    rows.into_iter()
        .take(eligible_prefix)
        .filter(|row| !row.incomplete_multipart)
        .filter(|row| allow_drafts || row.tag != "4")
        .collect()
}

fn delete_firmware_sms_batches(ids: &[u64]) -> Result<(), String> {
    for chunk in ids.chunks(DELETE_BATCH_SIZE) {
        let mut id_str = String::new();
        for id in chunk {
            id_str.push_str(&id.to_string());
            id_str.push(';');
        }
        ubus::call(
            "zwrt_wms",
            "zwrt_wms_delete_sms",
            Some(&json!({"id": id_str}).to_string()),
        )
        .map_err(|e| format!("zwrt_wms_delete_sms failed: {e}"))?;

        let conn = open_readonly_sqlite(SMS_DB_PATH)?;
        let in_clause = chunk
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let survivors: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM sms WHERE id IN ({in_clause})"),
                [],
                |r| r.get(0),
            )
            .map_err(|e| format!("verify firmware delete failed: {e}"))?;
        if survivors > 0 {
            return Err(format!(
                "zwrt_wms_delete_sms left {survivors} row(s) in firmware db"
            ));
        }
    }
    Ok(())
}

fn extract_msg_id(msg: &Value) -> Option<u64> {
    msg["id"]
        .as_u64()
        .or_else(|| msg["id"].as_str().and_then(|s| s.parse().ok()))
}

fn apply_byte_budget(items: Vec<Value>, max_response_bytes: usize) -> Vec<Value> {
    let mut result = Vec::with_capacity(items.len());
    let mut used_bytes: usize = 64;
    for msg in items {
        let item_bytes = serde_json::to_vec(&msg).map(|v| v.len() + 1).unwrap_or(0);
        if !result.is_empty() && used_bytes.saturating_add(item_bytes) > max_response_bytes {
            break;
        }
        used_bytes = used_bytes.saturating_add(item_bytes);
        result.push(msg);
    }
    result
}

fn paginate_with_budget(
    live: Vec<Value>,
    page: usize,
    data_per_page: usize,
    ascending: bool,
    max_response_bytes: usize,
) -> Vec<Value> {
    merge_and_paginate_messages(live, Vec::new(), page, data_per_page, ascending, max_response_bytes)
}

pub(crate) fn merge_and_paginate_messages(
    live: Vec<Value>,
    archived: Vec<Value>,
    page: usize,
    data_per_page: usize,
    ascending: bool,
    max_response_bytes: usize,
) -> Vec<Value> {
    let mut by_id: BTreeMap<u64, Value> = BTreeMap::new();
    for msg in archived {
        if let Some(id) = extract_msg_id(&msg) {
            by_id.insert(id, msg);
        }
    }
    for msg in live {
        if let Some(id) = extract_msg_id(&msg) {
            by_id.insert(id, msg);
        }
    }

    let ordered: Vec<Value> = if ascending {
        by_id.into_values().collect()
    } else {
        by_id.into_values().rev().collect()
    };

    let start = page.saturating_mul(data_per_page);
    if start >= ordered.len() {
        return Vec::new();
    }

    let page_slice: Vec<Value> = ordered.into_iter().skip(start).take(data_per_page).collect();
    apply_byte_budget(page_slice, max_response_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_calling::storage::private_write_limit;
    use uuid::Uuid;

    fn make_row(id: u64, tag: &str, number: &str, content: &str, incomplete: bool) -> DbRow {
        DbRow {
            id,
            mem_store: "nv".into(),
            tag: tag.into(),
            number: number.into(),
            raw_content: content.into(),
            draft_group_id: String::new(),
            date: format!("26,12,09,12,{:02},{:02},+32", (id / 60) % 60, id % 60),
            incomplete_multipart: incomplete,
            history_metadata_hex: String::new(),
        }
    }

    #[test]
    fn threshold_triggers_at_50_and_keeps_newest_30() {
        let rows_49: Vec<_> = (1..=49)
            .map(|id| make_row(id, "0", "10086", &format!("msg {id}"), false))
            .collect();
        assert!(select_candidates(rows_49, ARCHIVE_TRIGGER_COUNT, ARCHIVE_KEEP_COUNT).is_empty());

        let rows_50: Vec<_> = (1..=50)
            .map(|id| make_row(id, "0", "10086", &format!("msg {id}"), false))
            .collect();
        let selected = select_candidates(rows_50, ARCHIVE_TRIGGER_COUNT, ARCHIVE_KEEP_COUNT);
        let ids: Vec<u64> = selected.iter().map(|r| r.id).collect();
        assert_eq!(ids, (1..=20).collect::<Vec<u64>>());

        let rows_78: Vec<_> = (31..=108)
            .map(|id| make_row(id, "0", "10086", &format!("msg {id}"), false))
            .collect();
        let selected = select_candidates(rows_78, ARCHIVE_TRIGGER_COUNT, ARCHIVE_KEEP_COUNT);
        assert_eq!(selected.len(), 48);
        assert_eq!(selected.first().unwrap().id, 31);
        assert_eq!(selected.last().unwrap().id, 78);
    }

    #[test]
    fn skips_incomplete_multipart_and_normal_drafts_unless_emergency() {
        let mut rows: Vec<_> = (1..=55)
            .map(|id| make_row(id, "0", "10086", &format!("msg {id}"), false))
            .collect();
        rows[2].incomplete_multipart = true;
        rows[4].tag = "4".into();
        let selected = select_candidates(rows, ARCHIVE_TRIGGER_COUNT, ARCHIVE_KEEP_COUNT);
        let ids: Vec<u64> = selected.iter().map(|r| r.id).collect();
        assert!(!ids.contains(&3));
        assert!(!ids.contains(&5));
        assert_eq!(ids.len(), 23);

        let mut emergency_rows: Vec<_> = (1..=86)
            .map(|id| make_row(id, "4", "10086", &format!("draft {id}"), false))
            .collect();
        emergency_rows[0].incomplete_multipart = true;
        let selected = select_candidates(emergency_rows, ARCHIVE_TRIGGER_COUNT, ARCHIVE_KEEP_COUNT);
        assert_eq!(selected.len(), 55);
        assert_eq!(selected[0].id, 2);
    }

    #[test]
    fn date_formatter_handles_4_digit_years_single_digits_and_timezones() {
        assert_eq!(
            format_sms_date("2026", "9", "5", "8", "3", "1", "32").unwrap(),
            "26,09,05,08,03,01,+32"
        );
        assert_eq!(
            format_sms_date("26", "12", "09", "17", "47", "14", "-16").unwrap(),
            "26,12,09,17,47,14,-16"
        );
        assert_eq!(
            format_sms_date("26", "1", "1", "0", "0", "0", "").unwrap(),
            "26,01,01,00,00,00,+0"
        );
        assert!(format_sms_date("26", "13", "01", "00", "00", "00", "+0").is_err());
    }

    #[test]
    fn sqlite_archive_persists_wal_is_idempotent_handles_collisions_and_fast_pagination() {
        let dir = std::env::temp_dir().join(format!("openu60-sms-sql-{}", Uuid::new_v4()));
        let db_path = dir.join("archive.db");
        let archive = SMSArchive::at(&db_path);
        let line = CellularLine {
            iccid: "8900000000000001".into(),
            number: Some("+8613800138000".into()),
            source: "manual".into(),
        };

        let mut deleted = Vec::new();
        let rows = vec![
            make_row(1, "1", "10086", "验证码 123456 中文 🐼", false),
            make_row(2, "0", "10010", MMS_PLACEHOLDER, false),
            make_row(3, "2", "+8613800138000", "Sent reply", false),
        ];
        let count = archive
            .archive_candidates_with_deleter(
                rows.clone(),
                |r| if r.id == 1 { Some(line.clone()) } else { None },
                |ids| {
                    deleted.extend_from_slice(ids);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(count, 3);
        assert_eq!(deleted, vec![1, 2, 3]);
        drop(archive);

        // Reload from SQLite WAL on disk.
        let reloaded = SMSArchive::at(&db_path);
        assert_eq!(reloaded.count(), 3);
        let mms = Mms::default();

        // Fast-path pagination with live rows strictly newer than archived rows.
        let live = vec![
            json!({"id": 5, "number": "A", "content": "0041", "tag": "0", "date": "26,12,09,12,00,05,+32", "mem_store": "nv"}),
            json!({"id": 4, "number": "B", "content": "0042", "tag": "0", "date": "26,12,09,12,00,04,+32", "mem_store": "nv"}),
        ];
        let page0 = reloaded.merge_list(live.clone(), Some(2), Some(10), 0, 500, false, 460 * 1024, &mms);
        let ids: Vec<u64> = page0.iter().map(|m| m["id"].as_u64().unwrap()).collect();
        assert_eq!(ids, vec![5, 4, 3, 2, 1]);
        assert_eq!(page0[4]["line"]["iccid"], "8900000000000001");
        assert_eq!(page0[3]["content"], encode_utf16_hex("MMS message"));
        assert_eq!(page0[3]["mms"]["status"], "unavailable");

        // Page 1, 2 per page -> [3, 2]
        let page1 = reloaded.merge_list(live.clone(), Some(2), Some(10), 1, 2, false, 460 * 1024, &mms);
        let p1_ids: Vec<u64> = page1.iter().map(|m| m["id"].as_u64().unwrap()).collect();
        assert_eq!(p1_ids, vec![3, 2]);

        // Ascending order -> [1, 2, 3, 4, 5]
        let asc = reloaded.merge_list(live.clone(), Some(2), Some(10), 0, 10, true, 460 * 1024, &mms);
        let asc_ids: Vec<u64> = asc.iter().map(|m| m["id"].as_u64().unwrap()).collect();
        assert_eq!(asc_ids, vec![1, 2, 3, 4, 5]);

        // Tag filter: outgoing (12) -> only id=3 from archive
        let sent_only = reloaded.merge_list(Vec::new(), Some(2), Some(12), 0, 10, false, 460 * 1024, &mms);
        assert_eq!(sent_only.len(), 1);
        assert_eq!(sent_only[0]["id"], 3);

        // SIM-only excludes NV archive
        let sim_only = reloaded.merge_list(Vec::new(), Some(0), Some(10), 0, 10, false, 460 * 1024, &mms);
        assert!(sim_only.is_empty());

        // Re-archiving identical row updates tag without duplicating.
        let mut updated_row = rows[0].clone();
        updated_row.tag = "0".into();
        reloaded
            .archive_candidates_with_deleter(vec![updated_row], |_| None, |_| Ok(()))
            .unwrap();
        assert_eq!(reloaded.count(), 3);

        // Factory-reset ID collision allocates COLLISION_ID_BASE instead of overwriting.
        let collided = make_row(1, "0", "95555", "Post-reset SMS", false);
        reloaded
            .archive_candidates_with_deleter(vec![collided], |_| None, |_| Ok(()))
            .unwrap();
        assert_eq!(reloaded.count(), 4);
        let all = reloaded.merge_list(Vec::new(), Some(2), Some(10), 0, 10, false, 460 * 1024, &mms);
        assert!(all.iter().any(|m| m["id"] == COLLISION_ID_BASE));

        // Mark read and delete on archived IDs persist transactionally.
        assert_eq!(reloaded.set_tag_for_ids(&[1, 999], "0").unwrap(), vec![1]);
        assert_eq!(reloaded.delete_ids(&[2, 999]).unwrap(), vec![2]);
        drop(reloaded);

        let after_restart = SMSArchive::at(&db_path);
        assert_eq!(after_restart.count(), 3);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_sqlite_db_fails_closed_before_firmware_delete() {
        let dir = std::env::temp_dir().join(format!("openu60-sms-corrupt-{}", Uuid::new_v4()));
        let store_dir = dir.join("store");
        fs::create_dir_all(&store_dir).unwrap();
        fs::set_permissions(&store_dir, fs::Permissions::from_mode(0o700)).unwrap();
        let db_path = store_dir.join("archive.db");
        fs::write(&db_path, b"not a valid sqlite database file").unwrap();
        fs::set_permissions(&db_path, fs::Permissions::from_mode(0o600)).unwrap();

        let archive = SMSArchive::at(&db_path);
        let mut deleter_called = false;
        let res = archive.archive_candidates_with_deleter(
            vec![make_row(1, "0", "10086", "Never lose", false)],
            |_| None,
            |_| {
                deleter_called = true;
                Ok(())
            },
        );
        assert!(res.is_err());
        assert!(!deleter_called, "firmware delete must NEVER run when archive.db is corrupt");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn migrates_legacy_archive_json_automatically_and_non_destructively() {
        let dir = std::env::temp_dir().join(format!("openu60-sms-mig-{}", Uuid::new_v4()));
        let store_dir = dir.clone();
        let legacy_json = store_dir.join("archive.json");
        let payload = json!({
            "version": 1,
            "messages": [
                {
                    "id": 10,
                    "key": "legacy-key-10",
                    "number": "10086",
                    "content": "Legacy SMS 10",
                    "date": "26,10,25,09,30,00,+32",
                    "tag": "0",
                    "draft_group_id": "",
                    "mem_store": "nv",
                    "line": {"iccid": "898600001", "number": "+8613800", "source": "manual"}
                },
                {
                    "id": 11,
                    "key": "legacy-key-11",
                    "number": "10010",
                    "content": "MMS message",
                    "date": "26,10,26,10,00,00,+32",
                    "tag": "1",
                    "draft_group_id": "",
                    "mem_store": "nv",
                    "is_mms_placeholder": true
                }
            ]
        });
        private_write_limit(&legacy_json, &serde_json::to_vec(&payload).unwrap(), 1024 * 1024)
            .unwrap();

        let db_path = store_dir.join("archive.db");
        let archive = SMSArchive::at(&db_path);
        assert_eq!(archive.count(), 2);
        assert!(!legacy_json.exists());
        assert!(store_dir.join("archive.json.migrated").exists());

        let mms = Mms::default();
        let listed = archive.merge_list(Vec::new(), Some(2), Some(10), 0, 10, false, 460 * 1024, &mms);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0]["id"], 11);
        assert_eq!(listed[0]["mms"]["status"], "unavailable");
        assert_eq!(listed[1]["id"], 10);
        assert_eq!(listed[1]["line"]["iccid"], "898600001");

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sqlite_backup_import_reads_directly_skips_live_and_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("openu60-sms-imp-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let backup_db = dir.join("backup.db");
        let live_db = dir.join("live.db");
        let schema = "CREATE TABLE sms(\
            id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, Mem_Store TEXT, Tag TEXT, Number TEXT,\
            Cc_Sms TEXT, Cc_Total TEXT, Cc_Num TEXT, Content TEXT, Draft_Group_Id TEXT,\
            Year TEXT, Month TEXT, Day TEXT, Hour TEXT, Minute TEXT, Second TEXT, TimeZone TEXT);";

        {
            let c = Connection::open(&backup_db).unwrap();
            c.execute_batch(&format!(
                "{schema}\
                INSERT INTO sms VALUES (1,'nv','0','10086','0','0','0','00480069','','26','10','21','10','00','01','+32');\
                INSERT INTO sms VALUES (2,'nv','0','10010','0','0','0','004F004B','','26','10','22','11','00','02','+32');\
                INSERT INTO sms VALUES (3,'nv','0','95555','0','0','0','0059004F','','26','10','23','12','00','03','+32');"
            ))
            .unwrap();
        }
        {
            let c = Connection::open(&live_db).unwrap();
            c.execute_batch(&format!(
                "{schema}\
                INSERT INTO sms VALUES (3,'nv','0','95555','0','0','0','0059004F','','26','10','23','12','00','03','+32');"
            ))
            .unwrap();
        }

        let archive = SMSArchive::at(&dir.join("store").join("archive.db"));
        let history = SMSHistory::new();
        let stats = archive
            .import_sqlite_backup(
                backup_db.to_str().unwrap(),
                Some(live_db.to_str().unwrap()),
                &history,
            )
            .unwrap();
        assert_eq!(stats.scanned, 3);
        assert_eq!(stats.imported, 2);
        assert_eq!(stats.skipped_live, 1);
        assert_eq!(stats.archive_total, 2);

        let stats2 = archive
            .import_sqlite_backup(
                backup_db.to_str().unwrap(),
                Some(live_db.to_str().unwrap()),
                &history,
            )
            .unwrap();
        assert_eq!(stats2.imported, 0);
        assert_eq!(stats2.skipped_duplicate, 2);
        assert_eq!(stats2.skipped_live, 1);
        assert_eq!(stats2.archive_total, 2);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn merge_dedupes_interleaved_ids_and_enforces_response_byte_budget() {
        let dir = std::env::temp_dir().join(format!("openu60-sms-interleave-{}", Uuid::new_v4()));
        let archive = SMSArchive::at(&dir.join("archive.db"));
        archive
            .archive_candidates_with_deleter(
                vec![
                    make_row(1, "0", "E", "msg1", false),
                    make_row(2, "0", "D", "msg2", false),
                    make_row(3, "0", "C", "msg3", false),
                    make_row(4, "1", "OLD", "msg4", false),
                ],
                |_| None,
                |_| Ok(()),
            )
            .unwrap();
        let live = vec![
            json!({"id": 5, "number": "A", "content": "0041", "tag": "0", "date": "26,12,09,12,00,05,+32", "mem_store": "nv"}),
            json!({"id": 4, "number": "LIVE", "content": "0042", "tag": "0", "date": "26,12,09,12,00,04,+32", "mem_store": "nv"}),
        ];
        let mms = Mms::default();
        let desc = archive.merge_list(live.clone(), Some(2), Some(10), 0, 10, false, 65536, &mms);
        let ids: Vec<u64> = desc.iter().map(|m| m["id"].as_u64().unwrap()).collect();
        assert_eq!(ids, vec![5, 4, 3, 2, 1]);
        assert_eq!(desc[1]["number"], "LIVE");

        let capped = archive.merge_list(live, Some(2), Some(10), 0, 10, false, 280, &mms);
        assert!(!capped.is_empty() && capped.len() < 5);
        assert_eq!(capped[0]["id"], 5);
        fs::remove_dir_all(dir).unwrap();
    }
}
