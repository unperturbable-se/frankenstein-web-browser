use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use base64::Engine;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use servo::{EventLoopWaker, WebResourceLoad, WebResourceResponse};
use url::Url;

#[derive(Serialize)]
struct IpcRequest {
    id: u64,
    method: String,
    url: String,
    headers: Vec<[String; 2]>,
}

#[derive(Deserialize)]
struct IpcResponse {
    id: u64,
    ok: bool,
    #[serde(default)]
    status: u16,
    #[serde(default)]
    status_message: String,
    #[serde(default)]
    headers: Vec<[String; 2]>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    error: String,
}

pub struct NetClient {
    tx: mpsc::Sender<IpcRequest>,
    pending: RefCell<HashMap<u64, WebResourceLoad>>,
    completed: Arc<Mutex<Vec<IpcResponse>>>,
    next_id: Cell<u64>,
    child: Mutex<Option<Child>>,
}

impl NetClient {
    pub fn spawn(waker: Box<dyn EventLoopWaker>) -> Result<Self, String> {
        eprintln!("[NetClient] spawning network-stack...");
        let mut child = spawn_network_stack()?;
        eprintln!("[NetClient] network-stack spawned PID: {:?}", child.id());
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "failed to open network-stack stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "failed to open network-stack stdout".to_string())?;

        let (tx, rx) = mpsc::channel::<IpcRequest>();
        thread::spawn(move || {
            let mut writer = BufWriter::new(stdin);
            for req in rx {
                if let Ok(line) = serde_json::to_string(&req) {
                    if writer.write_all(line.as_bytes()).is_err()
                        || writer.write_all(b"\n").is_err()
                        || writer.flush().is_err()
                    {
                        break;
                    }
                }
            }
        });

        let completed: Arc<Mutex<Vec<IpcResponse>>> = Arc::new(Mutex::new(Vec::new()));
        let completed_reader = Arc::clone(&completed);
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if line.is_empty() {
                    continue;
                }
                match serde_json::from_str::<IpcResponse>(&line) {
                    Ok(resp) => {
                        if !resp.ok {
                            eprintln!(
                                "[NetClient] received error response {}: {}",
                                resp.id, resp.error
                            );
                        } else {
                            eprintln!(
                                "[NetClient] received response {}: {} {} ({})",
                                resp.id,
                                resp.status,
                                resp.status_message,
                                resp.body.len()
                            );
                        }
                        if let Ok(mut guard) = completed_reader.lock() {
                            guard.push(resp);
                        }
                        waker.wake();
                    }
                    Err(err) => {
                        eprintln!("[ipc] failed to parse response from network-stack: {err}");
                    }
                }
            }
        });

        Ok(Self {
            tx,
            pending: RefCell::new(HashMap::new()),
            completed,
            next_id: Cell::new(1),
            child: Mutex::new(Some(child)),
        })
    }

    pub fn handle_load(&self, load: WebResourceLoad) {
        let scheme = load.request().url.scheme();
        if scheme != "http" && scheme != "https" {
            // Drop `load` so Servo handles non-HTTP schemes (about:, data:, etc.) natively.
            return;
        }

        let id = self.next_id.get();
        self.next_id.set(id + 1);

        let headers = load
            .request()
            .headers
            .iter()
            .filter_map(|(name, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|v| [name.as_str().to_string(), v.to_string()])
            })
            .collect();

        let req = IpcRequest {
            id,
            method: load.request().method.to_string(),
            url: load.request().url.as_str().to_string(),
            headers,
        };

        eprintln!(
            "[NetClient] sending request {} {} {}",
            id, req.method, req.url
        );
        self.pending.borrow_mut().insert(id, load);
        if let Err(err) = self.tx.send(req) {
            eprintln!("[NetClient] failed to send request {id} to network-stack: {err}");
            if let Some(load) = self.pending.borrow_mut().remove(&id) {
                let url = load.request().url.clone().into_url();
                load.intercept(WebResourceResponse::new(url)).cancel();
            }
        }
    }

    pub fn process_completed(&self) {
        let responses: Vec<IpcResponse> = {
            let Ok(mut guard) = self.completed.lock() else {
                return;
            };
            std::mem::take(&mut *guard)
        };

        for resp in responses {
            let Some(load) = self.pending.borrow_mut().remove(&resp.id) else {
                continue;
            };
            let req_url: Url = load.request().url.clone().into_url();

            if !resp.ok {
                eprintln!(
                    "[ipc] request {} ({}) failed: {}",
                    resp.id, req_url, resp.error
                );
                load.intercept(WebResourceResponse::new(req_url)).cancel();
                continue;
            }

            let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::OK);
            let mut header_map = HeaderMap::new();
            for [k, v] in resp.headers {
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_bytes(v.as_bytes()),
                ) {
                    header_map.append(name, val);
                }
            }

            let status_msg = if resp.status_message.is_empty() {
                status
                    .canonical_reason()
                    .unwrap_or("OK")
                    .as_bytes()
                    .to_vec()
            } else {
                resp.status_message.into_bytes()
            };

            let web_resp = WebResourceResponse::new(req_url)
                .status_code(status)
                .status_message(status_msg)
                .headers(header_map);

            eprintln!(
                "[NetClient] processing response {}: intercepting...",
                resp.id
            );
            let mut intercepted = load.intercept(web_resp);
            if !resp.body.is_empty() {
                eprintln!(
                    "[NetClient] {}: sending {} bytes body",
                    resp.id,
                    resp.body.len()
                );
                match base64::engine::general_purpose::STANDARD.decode(&resp.body) {
                    Ok(bytes) => {
                        if !bytes.is_empty() {
                            intercepted.send_body_data(bytes);
                        }
                    }
                    Err(err) => {
                        eprintln!("[ipc] base64 decode failed for {}: {err}", resp.id);
                    }
                }
            }
            intercepted.finish();
        }
    }
}

impl Drop for NetClient {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

fn spawn_network_stack() -> Result<Child, String> {
    if let Ok(bin) = std::env::var("NETWORK_STACK_BIN") {
        eprintln!("[NetClient] using NETWORK_STACK_BIN={bin}");
        return Command::new(&bin)
            .arg("--ipc")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("failed to spawn {bin}: {e}"));
    }

    let mut candidates = vec![
        PathBuf::from("../network-stack/network-stack"),
        PathBuf::from("./network-stack/network-stack"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("network-stack"));
            candidates.push(dir.join("../../network-stack/network-stack"));
            candidates.push(dir.join("../../../network-stack/network-stack"));
        }
    }

    for path in candidates {
        if path.is_file() {
            eprintln!("[NetClient] found network-stack at: {:?}", path);
            return Command::new(&path)
                .arg("--ipc")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .map_err(|e| format!("failed to spawn {}: {e}", path.display()));
        }
    }

    for dir in ["../network-stack", "./network-stack"] {
        let dir_path = PathBuf::from(dir);
        if dir_path.join("go.mod").is_file() {
            eprintln!(
                "[NetClient] found Go module, spawning `go run` in {dir}: {:?}",
                dir_path
            );
            return Command::new("go")
                .args(["run", ".", "--ipc"])
                .current_dir(&dir_path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .map_err(|e| format!("failed to spawn `go run . --ipc` in {dir}: {e}"));
        }
    }

    Err("could not locate network-stack binary or Go module".to_string())
}
