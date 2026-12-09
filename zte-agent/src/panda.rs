//! Authenticated RouterPanda bridge. The daemon listens only on loopback.

use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};
use std::time::Duration;

const BASE: &str = "http://127.0.0.1:8780";
const TOKEN_PATH: &str = "/tmp/openu60-panda/local-token";
const MAX_REPLY: u64 = 524288;

pub struct PandaRouter {
    session: Mutex<Option<String>>,
    native_busy: AtomicBool,
    native_error: Mutex<Option<&'static str>>,
    http: OnceLock<Client>,
}

struct NativeBusyGuard(Arc<PandaRouter>);
impl Drop for NativeBusyGuard {
    fn drop(&mut self) {
        self.0.native_busy.store(false, Ordering::Release);
    }
}

fn fail(code: &str) -> (u16, Value) {
    (503, json!({"ok":false,"error":code}))
}

fn validate_rpc(value: &Value) -> Result<(), &'static str> {
    let params = value["params"].as_array().ok_or("invalid_panda_rpc")?;
    if value["jsonrpc"] != "2.0"
        || value["method"] != "call"
        || params.len() != 4
        || params[1] != "pandafan"
        || !params[2].is_string()
        || !params[3].is_object()
        || !(value["id"].is_string() || value["id"].is_number())
    {
        return Err("invalid_panda_rpc");
    }
    Ok(())
}

pub fn read_only_rpc(bytes: &[u8]) -> bool {
    let Ok(request) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    if validate_rpc(&request).is_err() {
        return false;
    }
    matches!(
        request["params"][2].as_str(),
        Some(
            "bootstrap"
                | "status"
                | "poll"
                | "store_get_all"
                | "store_changes"
                | "reply_part"
                | "traffic"
                | "metrics"
                | "u60_snapshot"
        )
    )
}

fn read_response(response: reqwest::blocking::Response) -> Result<Value, &'static str> {
    use std::io::Read;
    if !response.status().is_success() {
        return Err("panda_daemon_http_failed");
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_REPLY + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "panda_daemon_read_failed")?;
    if bytes.len() as u64 > MAX_REPLY {
        return Err("panda_daemon_reply_too_large");
    }
    serde_json::from_slice(&bytes).map_err(|_| "invalid_panda_daemon_reply")
}

fn client() -> Result<Client, &'static str> {
    Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(65))
        .build()
        .map_err(|_| "panda_client_failed")
}

fn rpc_data(reply: Value) -> Result<Value, &'static str> {
    if reply["error"].is_object() || reply["result"][0] != 0 {
        return Err("panda_rpc_failed");
    }
    let data = reply["result"][1].clone();
    if data["error"].is_string() {
        return Err("panda_operation_failed");
    }
    if data["large"] == true {
        return Err("panda_native_snapshot_too_large");
    }
    Ok(data)
}

fn identifier(value: &Value) -> Result<String, &'static str> {
    if let Some(s) = value.as_str() {
        return Ok(s.to_owned());
    }
    if let Some(n) = value.as_i64() {
        return Ok(n.to_string());
    }
    Err("invalid_panda_line_id")
}

fn current_lines(store: &Value) -> Result<Vec<Value>, &'static str> {
    let Some(cate) = store["runTimeState"]["current_service_cate"].as_str() else {
        return Ok(vec![]);
    };
    let key = format!("{cate}_lines");
    match store["servers"].get(&key).or_else(|| store.get(&key)) {
        Some(Value::Array(lines)) => Ok(lines.clone()),
        None => Ok(vec![]),
        _ => Err("invalid_panda_lines"),
    }
}

fn native_projection(status: &Value, store: &Value) -> Result<Value, &'static str> {
    let phase = status["phase"].as_str().ok_or("invalid_panda_status")?;
    let running = status["core_running"]
        .as_bool()
        .ok_or("invalid_panda_status")?;
    let logged_in = status["logged_in"]
        .as_bool()
        .ok_or("invalid_panda_status")?;
    let available = current_lines(store)?;
    let mut lines = vec![];
    if logged_in && !available.is_empty() {
        lines.push(json!({"id":"-1","name":"AUTO"}));
        for line in available {
            let id = identifier(&line["id"])?;
            if id == "-1" {
                continue;
            }
            let name = line["name"].as_str().ok_or("invalid_panda_line_name")?;
            lines.push(json!({"id":id,"name":name}));
        }
    }
    let selected = &store["runTimeState"]["selected_line"]["id"];
    Ok(
        json!({"loggedIn":logged_in,"connected":phase == "connected" && running,
        "phase":phase,"selected":if selected.is_null() { "-1".to_owned() } else { identifier(selected)? },
        "lines":lines}),
    )
}

impl PandaRouter {
    pub fn new() -> Self {
        Self {
            session: Mutex::new(None),
            native_busy: AtomicBool::new(false),
            native_error: Mutex::new(None),
            http: OnceLock::new(),
        }
    }

    fn http_client(&self) -> Result<&Client, &'static str> {
        if let Some(c) = self.http.get() {
            return Ok(c);
        }
        let built = client()?;
        Ok(self.http.get_or_init(|| built))
    }

    fn session(&self, http: &Client) -> Result<String, &'static str> {
        let mut cached = self
            .session
            .lock()
            .map_err(|_| "panda_session_lock_failed")?;
        if let Some(sid) = cached.as_ref() {
            return Ok(sid.clone());
        }
        // Use the daemon's normal private local client credential. Never return
        // this capability or a daemon session to either user interface.
        let token = std::fs::read_to_string(TOKEN_PATH).map_err(|_| "panda_not_running")?;
        let code = read_response(
            http.post(format!("{BASE}/local/code"))
                .header("X-Pandafan-Local", token.trim())
                .json(&json!({}))
                .send()
                .map_err(|_| "panda_not_running")?,
        )?;
        let code = code["code"].as_str().ok_or("panda_session_failed")?;
        let login = read_response(http.post(format!("{BASE}/ubus")).json(&json!({"jsonrpc":"2.0","id":1,
            "method":"call","params":["00000000000000000000000000000000","session","login_code",{"code":code}]}))
            .send().map_err(|_| "panda_not_running")?)?;
        let data = rpc_data(login)?;
        let sid = data["ubus_rpc_session"]
            .as_str()
            .ok_or("panda_session_failed")?
            .to_owned();
        *cached = Some(sid.clone());
        Ok(sid)
    }

    fn send(&self, mut request: Value) -> Result<Value, &'static str> {
        validate_rpc(&request)?;
        let http = self.http_client()?;
        for attempt in 0..2 {
            request["params"][0] = json!(self.session(http)?);
            let response = read_response(
                http.post(format!("{BASE}/ubus"))
                    .json(&request)
                    .send()
                    .map_err(|_| "panda_not_running")?,
            )?;
            if response["error"]["code"] == -32002 || response["result"][0] == 6 {
                *self
                    .session
                    .lock()
                    .map_err(|_| "panda_session_lock_failed")? = None;
                if attempt == 0 {
                    continue;
                }
            }
            return Ok(response);
        }
        Err("panda_session_failed")
    }

    fn call(&self, method: &str, args: Value) -> Result<Value, &'static str> {
        rpc_data(self.send(json!({"jsonrpc":"2.0","id":1,"method":"call","params":["native","pandafan",method,args]}))?)
    }

    pub fn rpc(&self, bytes: &[u8]) -> (u16, Value) {
        let request = match serde_json::from_slice::<Value>(bytes) {
            Ok(v) if validate_rpc(&v).is_ok() => v,
            _ => return (400, json!({"ok":false,"error":"invalid_panda_rpc"})),
        };
        match self.send(request) {
            Ok(data) => (200, json!({"ok":true,"data":data})),
            Err(code) => fail(code),
        }
    }

    pub fn native_status(&self) -> (u16, Value) {
        let result = (|| {
            let snapshot = self.call("u60_snapshot", json!({}))?;
            let mut data = native_projection(&snapshot["status"], &snapshot["store"])?;
            data["busy"] = json!(self.native_busy.load(Ordering::Acquire));
            data["error"] = json!(*self
                .native_error
                .lock()
                .map_err(|_| "panda_state_lock_failed")?);
            Ok::<_, &'static str>(data)
        })();
        match result {
            Ok(data) => (200, json!({"ok":true,"data":data})),
            Err(code) => fail(code),
        }
    }

    pub fn native_action(self: &Arc<Self>, bytes: &[u8]) -> (u16, Value) {
        let body: Value = match serde_json::from_slice(bytes) {
            Ok(v) => v,
            Err(_) => return (400, json!({"ok":false,"error":"invalid_panda_action"})),
        };
        let (method, args) = match body["action"].as_str() {
            Some("connect" | "disconnect") => (
                "ipc_invoke",
                json!({"channel":body["action"],"json":"null"}),
            ),
            Some("select") if identifier(&body["id"]).is_ok() => {
                ("u60_select", json!({"id":identifier(&body["id"]).unwrap()}))
            }
            _ => return (400, json!({"ok":false,"error":"invalid_panda_action"})),
        };
        if self
            .native_busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return (409, json!({"ok":false,"error":"panda_busy"}));
        }
        let guard = NativeBusyGuard(self.clone());
        let service = self.clone();
        let worker = std::thread::Builder::new()
            .name("panda-control".into())
            .spawn(move || {
                let _guard = guard;
                let result = service.call(method, args).and_then(|reply| {
                    if method == "ipc_invoke" {
                        let inner: Value = serde_json::from_str(
                            reply["json"].as_str().ok_or("invalid_panda_action_reply")?,
                        )
                        .map_err(|_| "invalid_panda_action_reply")?;
                        if inner["success"] != true {
                            return Err("panda_operation_failed");
                        }
                    }
                    Ok(())
                });
                *service
                    .native_error
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = result.err();
            });
        if worker.is_err() {
            return fail("panda_worker_failed");
        }
        (202, json!({"ok":true,"data":{"accepted":true}}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_accepts_only_the_router_object_and_preserves_request_identity() {
        let valid = json!({"jsonrpc":"2.0","id":42,"method":"call","params":["embedded","pandafan","poll",{}]});
        assert!(validate_rpc(&valid).is_ok());
        assert!(read_only_rpc(&serde_json::to_vec(&valid).unwrap()));
        let mut write = valid.clone();
        write["params"][2] = json!("store_set");
        assert!(!read_only_rpc(&serde_json::to_vec(&write).unwrap()));
        for params in [
            json!(["x", "session", "login", {}]),
            json!(["x", "system", "exec", {}]),
            json!(["x", "pandafan", "poll"]),
            json!(["x", "pandafan", "poll", null]),
        ] {
            let mut bad = valid.clone();
            bad["params"] = params;
            assert!(validate_rpc(&bad).is_err());
        }
        let mut bad = valid;
        bad["method"] = json!("list");
        assert!(validate_rpc(&bad).is_err());
    }

    #[test]
    fn native_snapshot_projects_current_service_without_account_or_node_secrets() {
        let store = json!({"session":{"jwt_token":"synthetic-token"},"userService":{"serviceArray":[
            {"cate":"home","id":1},{"cate":"allplatform","id":2,"extra":{"password":"synthetic"}}]},
            "runTimeState":{"current_service_cate":"allplatform","selected_line":{"id":9}},
            "servers":{"home_lines":[{"id":3,"name":"Home"}],"allplatform_lines":[
                {"id":9,"name":"Tokyo","server":"example.invalid","password":"synthetic"},
                {"id":10,"name":"Amsterdam"}]}});
        let view = native_projection(
            &json!({"logged_in":true,"phase":"connected","core_running":true}),
            &store,
        )
        .unwrap();
        assert_eq!(
            view["lines"],
            json!([{"id":"-1","name":"AUTO"},{"id":"9","name":"Tokyo"},{"id":"10","name":"Amsterdam"}])
        );
        assert_eq!(view["selected"], "9");
        assert_eq!(view["connected"], true);
        assert!(!view.to_string().contains("synthetic"));
        assert!(!view.to_string().contains("example.invalid"));
        assert_eq!(
            native_projection(
                &json!({"logged_in":false,"phase":"idle","core_running":false}),
                &json!({})
            )
            .unwrap()["lines"],
            json!([])
        );
        assert!(native_projection(&json!({"logged_in":true}), &store).is_err());
    }
}
