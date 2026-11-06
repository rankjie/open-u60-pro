//! Incoming SMS read straight from the modem's QMI WMS service. The firmware stores every MT
//! message, replaces an MMS notification with a placeholder and deletes the modem's copy, so
//! the notification's PDU is only available here, between arrival and that deletion.

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use crate::qrtr_uim::{check_result, decode, encode, le32, open_service, recv_from, send_to, QMI_REQUEST, QMI_RESPONSE, QRTR_PORT_CTRL, QRTR_TYPE_DEL_SERVER};

const MODEM_NODE: u32 = 3;
const QMI_SERVICE_WMS: u32 = 0x05;
const QMI_INDICATION: u8 = 0x04;
const WMS_EVENT_REPORT: u16 = 0x0001;
const WMS_RAW_READ: u16 = 0x0022;
const MESSAGE_MODE_GW: u8 = 1;
const FORMAT_GW_PP: u8 = 6;
const IDLE_WAIT: Duration = if cfg!(test) { Duration::from_millis(20) } else { Duration::from_secs(3600) };

type Tlvs = Vec<(u8, Vec<u8>)>;

pub struct Wms {
    fd: OwnedFd,
    port: u32,
    txn: u16,
    pending: VecDeque<Tlvs>,
}

impl Wms {
    /// Connects and asks the modem to report new MT messages to this client.
    pub fn connect() -> Result<Self, String> {
        let (fd, port) = open_service(QMI_SERVICE_WMS, MODEM_NODE, Instant::now() + Duration::from_secs(5))?;
        let mut wms = Wms { fd, port, txn: 0, pending: VecDeque::new() };
        wms.request(WMS_EVENT_REPORT, &[(0x10, &[1])])?;
        Ok(wms)
    }

    /// Waits for the next new GSM point-to-point message and returns its raw PDU
    /// (SMSC address followed by the TPDU).
    pub fn next_message(&mut self) -> Result<Vec<u8>, String> {
        loop {
            let tlvs = match self.pending.pop_front() {
                Some(tlvs) => tlvs,
                None => self.receive(None)?.ok_or("WMS indication stream ended")?,
            };
            if tlvs.iter().any(|(t, v)| *t == 0x12 && v.first() != Some(&MESSAGE_MODE_GW)) {
                continue;
            }
            // Transfer route: the PDU travels in the indication itself.
            if let Some((_, v)) = tlvs.iter().find(|(t, _)| *t == 0x11) {
                if v.len() >= 8 && v[5] == FORMAT_GW_PP {
                    let len = usize::from(u16::from_le_bytes([v[6], v[7]]));
                    if let Some(data) = v.get(8..8 + len) {
                        return Ok(data.to_vec());
                    }
                }
                continue;
            }
            let Some((_, at)) = tlvs.iter().find(|(t, v)| *t == 0x10 && v.len() == 5) else { continue };
            let response = self.request(WMS_RAW_READ, &[(0x01, at), (0x10, &[MESSAGE_MODE_GW])])
                .map_err(|e| format!("raw read of stored message {}: {e}", le32(at, 1)))?;
            let raw = response.iter().find(|(t, _)| *t == 0x01).map(|(_, v)| v).ok_or("raw read without message")?;
            if raw.len() < 4 || raw[1] != FORMAT_GW_PP {
                continue;
            }
            let len = usize::from(u16::from_le_bytes([raw[2], raw[3]]));
            return raw.get(4..4 + len).map(<[u8]>::to_vec).ok_or_else(|| "truncated raw message".into());
        }
    }

    fn request(&mut self, msg_id: u16, tlvs: &[(u8, &[u8])]) -> Result<Tlvs, String> {
        self.txn = self.txn.wrapping_add(1).max(1);
        send_to(&self.fd, MODEM_NODE, self.port, &encode(QMI_REQUEST, self.txn, msg_id, tlvs))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(response) = self.receive(Some((msg_id, deadline)))? {
                return Ok(response);
            }
        }
    }

    /// One datagram. With `expect`, returns the matching response and queues indications;
    /// without, returns the next event report.
    fn receive(&mut self, expect: Option<(u16, Instant)>) -> Result<Option<Tlvs>, String> {
        let mut buf = vec![0u8; 65536];
        loop {
            // Waiting for an indication has no deadline; a fixed one would expire and spin.
            let deadline = expect.map(|(_, d)| d).unwrap_or_else(|| Instant::now() + IDLE_WAIT);
            let (n, node, port) = match recv_from(&self.fd, &mut buf, deadline) {
                Err(e) if expect.is_none() && e.contains("did not answer") => continue,
                other => other?,
            };
            let data = &buf[..n];
            if port == QRTR_PORT_CTRL {
                if n >= 20 && le32(data, 0) == QRTR_TYPE_DEL_SERVER && le32(data, 12) == MODEM_NODE && le32(data, 16) == self.port {
                    return Err("WMS service went away".into());
                }
                continue;
            }
            if node != MODEM_NODE || port != self.port {
                continue;
            }
            let Some(m) = decode(data) else { continue };
            let tlvs: Tlvs = m.tlvs.iter().map(|(t, v)| (*t, v.to_vec())).collect();
            match (m.kind, expect) {
                (QMI_INDICATION, _) if m.msg_id == WMS_EVENT_REPORT => {
                    if expect.is_none() {
                        return Ok(Some(tlvs));
                    }
                    self.pending.push_back(tlvs);
                }
                (QMI_RESPONSE, Some((msg_id, _))) if m.msg_id == msg_id && m.txn == self.txn => {
                    check_result(&m.tlvs)?;
                    return Ok(Some(tlvs));
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    const CHILD: &str = "OPENU60_WMS_IDLE_CHILD";

    /// Runs in a separate process so the parent can read its CPU time.
    #[test]
    #[ignore]
    fn idle_wait_child() {
        if std::env::var_os(CHILD).is_none() {
            return;
        }
        let mut fds = [0; 2];
        // SAFETY: valid array for the two descriptors.
        assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_DGRAM, 0, fds.as_mut_ptr()) }, 0);
        // SAFETY: both descriptors were just created and are owned here.
        let (fd, peer) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let mut wms = Wms { fd, port: 1, txn: 0, pending: VecDeque::new() };
        let _ = wms.receive(None);
        drop(peer);
    }

    #[test]
    fn waiting_for_messages_stays_idle_past_the_idle_wait() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mms::wms::tests::idle_wait_child", "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(IDLE_WAIT * 50);
        let pid = child.id() as libc::pid_t;
        // SAFETY: the child is ours and not yet reaped; rusage is plain data.
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            assert_eq!(libc::wait4(pid, std::ptr::null_mut(), 0, &mut usage), pid);
        }
        let cpu = |t: libc::timeval| Duration::from_micros(t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64);
        let used = cpu(usage.ru_utime) + cpu(usage.ru_stime);
        // Process start-up takes some CPU; a spinning wait takes far more over 50 waits.
        assert!(used < IDLE_WAIT * 5, "idle wait used {used:?} of CPU");
    }
}
