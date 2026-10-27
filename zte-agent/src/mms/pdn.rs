//! A short-lived data connection on the carrier's MMS APN (firmware context 2), used only to
//! reach the MMS proxy. While it is up, a firewall chain lets nothing else out of a new cellular
//! interface, so the router's own traffic and LAN clients never fall onto it (abroad that would
//! be billed roaming data).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::ubus;

const CID: u32 = 2;
const CHAIN: &str = "openu60_mms";
const MARKER: &str = "connection-active";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Roaming {
    Home,
    /// Roaming inside the SIM's own country.
    Domestic,
    International,
    NoService,
}

pub fn roaming() -> Result<Roaming, String> {
    let info = ubus::call("zte_nwinfo_api", "nwinfo_get_netinfo", Some("{}"))?;
    match info["simcard_roam"].as_str() {
        Some("Home") => Ok(Roaming::Home),
        Some("Internal") => Ok(Roaming::Domestic),
        Some("International") => Ok(Roaming::International),
        Some("None") => Ok(Roaming::NoService),
        other => Err(format!("unknown_roaming_state: {other:?}")),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Carrier {
    pub apn: &'static str,
    pub proxy_host: &'static str,
    pub proxy_port: u16,
    pub mmsc: String,
}

impl Carrier {
    /// MMS settings of the active SIM's home network.
    pub fn current() -> Result<Carrier, String> {
        let mcc = ubus::uci_get("zwrt_zte_mdm.sim_info.mdm_mcc")?;
        let mnc = ubus::uci_get("zwrt_zte_mdm.sim_info.mdm_mnc")?;
        Self::for_network(mcc.trim(), mnc.trim()).ok_or_else(|| "mms_carrier_unsupported".into())
    }

    fn for_network(mcc: &str, mnc: &str) -> Option<Carrier> {
        match (mcc, mnc) {
            // China Unicom
            ("460", "01" | "06" | "09") => Some(Carrier {
                apn: "3gwap",
                proxy_host: "10.0.0.172",
                proxy_port: 80,
                mmsc: "http://mmsc.myuni.com.cn".into(),
            }),
            _ => None,
        }
    }
}

pub struct Session {
    root: PathBuf,
    device: String,
    carrier: Carrier,
}

impl Session {
    pub fn open(root: &Path, carrier: &Carrier, roaming: bool) -> Result<Session, String> {
        let active = active_cellular_devices()?;
        std::fs::create_dir_all(root).map_err(|e| format!("mms_root: {e}"))?;
        std::fs::write(root.join(MARKER), b"").map_err(|e| format!("mms_marker: {e}"))?;
        let mut session = Session { root: root.to_path_buf(), device: String::new(), carrier: carrier.clone() };
        fence(&active, carrier)?;
        call("set_wwanapn", json!({"cid":CID,"apn_num":1,"apn_name":carrier.apn,"apn_iptype":0,
            "apn_authtype":0,"apn_username":"","apn_passwd":""}))?;
        call("set_wwaniface", json!({"cid":CID,"enable":1,"roam_enable":u8::from(roaming)}))?;
        let deadline = Instant::now() + Duration::from_secs(45);
        session.device = loop {
            let state = ubus::call("zwrt_data", "get_wwaniface", Some(&json!({"cid":CID}).to_string()))?;
            let device = state["ipv4_dev_name"].as_str().unwrap_or("null");
            if state["connect_status"] == "connected" && device != "null" {
                break device.to_string();
            }
            if Instant::now() >= deadline {
                return Err(format!("mms_connection_timeout: {}", state["connect_status"]));
            }
            std::thread::sleep(Duration::from_secs(1));
        };
        if !session.device.starts_with("rmnet_data") || active.contains(&session.device) {
            return Err(format!("mms_connection_unexpected_device: {}", session.device));
        }
        run("ip", &["route", "replace", &format!("{}/32", carrier.proxy_host), "dev", &session.device])?;
        Ok(session)
    }

    pub fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, String> {
        self.curl(url, limit, None)
    }

    pub fn post(&self, url: &str, body: &[u8]) -> Result<Vec<u8>, String> {
        self.curl(url, 65536, Some(body))
    }

    fn curl(&self, url: &str, limit: u64, body: Option<&[u8]>) -> Result<Vec<u8>, String> {
        let out = self.root.join(format!(".http-{}", uuid::Uuid::new_v4()));
        let input = self.root.join(format!(".body-{}", uuid::Uuid::new_v4()));
        let proxy = format!("http://{}:{}", self.carrier.proxy_host, self.carrier.proxy_port);
        let limit = limit.to_string();
        let mut args = vec![
            "-sS", "--interface", &self.device, "--proxy", &proxy, "--noproxy", "", "--max-time", "90",
            "--max-filesize", &limit, "-A", "Android-Mms/2.0",
            "-H", "Accept: */*, application/vnd.wap.mms-message, application/vnd.wap.sic",
            "-o", out.to_str().unwrap(), "-w", "%{http_code}",
        ];
        let data_arg;
        if let Some(body) = body {
            std::fs::write(&input, body).map_err(|e| format!("mms_http_body: {e}"))?;
            data_arg = format!("@{}", input.display());
            args.extend(["-H", "Content-Type: application/vnd.wap.mms-message", "--data-binary", &data_arg]);
        }
        args.push(url);
        let result = Command::new("curl").args(&args).output();
        let _ = std::fs::remove_file(&input);
        let bytes = std::fs::read(&out);
        let _ = std::fs::remove_file(&out);
        let output = result.map_err(|e| format!("curl: {e}"))?;
        let status = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !output.status.success() {
            return Err(format!("mms_http_failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
        }
        if status != "200" {
            return Err(format!("mms_http_status_{status}"));
        }
        bytes.map_err(|e| format!("mms_http_body: {e}"))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Err(e) = teardown(&self.root, &self.carrier) {
            eprintln!("[mms] closing the MMS connection: {e}");
        }
    }
}

/// Closes a connection a previous process left open.
pub fn recover(root: &Path) -> Result<(), String> {
    if !root.join(MARKER).exists() {
        return Ok(());
    }
    let carrier = Carrier::current().unwrap_or(Carrier {
        apn: "",
        proxy_host: "10.0.0.172",
        proxy_port: 80,
        mmsc: String::new(),
    });
    teardown(root, &carrier)
}

fn teardown(root: &Path, carrier: &Carrier) -> Result<(), String> {
    let mut errors = Vec::new();
    if let Err(e) = call("set_wwaniface", json!({"cid":CID,"enable":0,"roam_enable":0})) {
        errors.push(e);
    }
    let _ = run("ip", &["route", "del", &format!("{}/32", carrier.proxy_host)]);
    if let Err(e) = unfence() {
        errors.push(e);
    }
    if errors.is_empty() {
        let _ = std::fs::remove_file(root.join(MARKER));
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// Cellular interfaces that already carry an address: the firewall leaves these alone.
fn active_cellular_devices() -> Result<Vec<String>, String> {
    let output = run("ip", &["-o", "addr", "show"])?;
    let mut devices: Vec<String> = output
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .map(|d| d.split('@').next().unwrap_or(d).to_string())
        .filter(|d| d.starts_with("rmnet_data"))
        .collect();
    devices.dedup();
    Ok(devices)
}

fn fence(active: &[String], carrier: &Carrier) -> Result<(), String> {
    unfence()?;
    for ipt in ["iptables", "ip6tables"] {
        run(ipt, &["-N", CHAIN])?;
        for device in active {
            run(ipt, &["-A", CHAIN, "-o", device, "-j", "RETURN"])?;
        }
        if ipt == "iptables" {
            run(ipt, &["-A", CHAIN, "-d", carrier.proxy_host, "-p", "tcp", "--dport", &carrier.proxy_port.to_string(), "-j", "RETURN"])?;
        }
        run(ipt, &["-A", CHAIN, "-j", "DROP"])?;
        for hook in ["OUTPUT", "FORWARD"] {
            run(ipt, &["-I", hook, "1", "-o", "rmnet_data+", "-j", CHAIN])?;
        }
    }
    Ok(())
}

fn unfence() -> Result<(), String> {
    for ipt in ["iptables", "ip6tables"] {
        for hook in ["OUTPUT", "FORWARD"] {
            while run(ipt, &["-D", hook, "-o", "rmnet_data+", "-j", CHAIN]).is_ok() {}
        }
        if run(ipt, &["-S", CHAIN]).is_ok() {
            run(ipt, &["-F", CHAIN])?;
            run(ipt, &["-X", CHAIN])?;
        }
    }
    Ok(())
}

fn call(method: &str, params: Value) -> Result<Value, String> {
    ubus::call("zwrt_data", method, Some(&params.to_string())).map_err(|e| format!("zwrt_data {method}: {e}"))
}

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program).args(args).output().map_err(|e| format!("{program}: {e}"))?;
    if !output.status.success() {
        return Err(format!("{program} {}: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_carriers_with_known_settings_are_used() {
        assert_eq!(Carrier::for_network("460", "01").unwrap().apn, "3gwap");
        assert_eq!(Carrier::for_network("460", "09").unwrap().proxy_host, "10.0.0.172");
        assert!(Carrier::for_network("460", "00").is_none());
        assert!(Carrier::for_network("515", "03").is_none());
    }
}
