//! Herdr JSON-RPC over a direct pipe/socket or a fallback hc connect process.
//! Keep subscriptions, health checks and normal requests on separate connections.
//! Long-running commands own their transport until the result arrives.

use crate::models::{
    now_ms, AppState, HerdrConversationDetail, HerdrLogEvent, HerdrSession, HerdrTurn,
    HerdrTurnBlock,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{oneshot, Mutex as AsyncMutex, mpsc};

type PendingMap = Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

const WATCH_INTERVAL_MS: u64 = 1200;
const WATCH_READ_LINES: u32 = 300;
const DEFAULT_WAIT_SECS: u64 = 180;
const EVENTS_RETRY_MS: u64 = 3000;

/// Methods a frontend may call through the generic passthrough.
const RPC_ALLOWLIST: &[&str] = &[
    "server.status",
    "templates.list",
    "terminal.list",
    "terminal.get",
    "terminal.read",
    "terminal.wait",
    "terminal.keys",
    "terminal.interrupt",
    "terminal.label",
    "terminal.keep",
    "machine.list",
    "machine.connect",
    "doc.get",
    "doc.set",
    "terminal.rm",
];

pub struct HerdClient {
    rpc: AsyncMutex<Option<RpcConn>>,
    heartbeat: AsyncMutex<Option<RpcConn>>,
    events_task: AsyncMutex<Option<tokio::task::JoinHandle<()>>>,
    watch: AsyncMutex<Option<WatchHandle>>,
    watch_target: Arc<StdMutex<Option<String>>>,
    next_id: AtomicU64,
    #[cfg(test)]
    pub(crate) fixture: Option<mpsc::UnboundedSender<(Value, oneshot::Sender<Value>)>>,
}

impl Default for HerdClient {
    fn default() -> Self {
        Self {
            rpc: AsyncMutex::new(None),
            heartbeat: AsyncMutex::new(None),
            events_task: AsyncMutex::new(None),
            watch: AsyncMutex::new(None),
            watch_target: Arc::new(StdMutex::new(None)),
            #[cfg(test)]
            fixture: None,
            next_id: AtomicU64::new(2), // 1 is reserved for hello
        }
    }
}

#[derive(Clone)]
struct RpcConn {
    pending: PendingMap,
    tx: mpsc::UnboundedSender<String>,
    alive: Arc<AtomicBool>,
}

/// One live connection to herdr: either the direct herdr socket/named pipe
/// (preferred, like Alma) or a fallback `hc connect` child's stdio.
struct HerdrIo {
    reader: BufReader<Box<dyn AsyncRead + Unpin + Send>>,
    writer: Box<dyn AsyncWrite + Unpin + Send>,
    child: Option<tokio::process::Child>,
}

struct WatchHandle {
    abort: Arc<AtomicBool>,
    join: tokio::task::JoinHandle<()>,
}

#[cfg(target_os = "windows")]
fn hide_console(cmd: &mut Command) {
    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
}

#[cfg(not(target_os = "windows"))]
fn hide_console(_cmd: &mut Command) {}

#[cfg(target_os = "windows")]
fn normalize_proxy_url(raw: &str, default_scheme: &str) -> Option<String> {
    let v = raw.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    if v.is_empty() {
        return None;
    }
    if v.contains("://") {
        Some(v.to_string())
    } else {
        Some(format!("{default_scheme}://{v}"))
    }
}

#[cfg(target_os = "windows")]
fn query_windows_reg_value(key: &str, value_name: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("reg")
        .args(["query", key, "/v", value_name])
        .creation_flags(0x08000000)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.to_ascii_lowercase().starts_with(&value_name.to_ascii_lowercase()) {
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if parts.len() >= 3 {
                return Some(parts[2..].join(" "));
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn detect_windows_proxy() -> (Option<String>, Option<String>, Option<String>) {
    // 1. Windows System Proxy (WinINET registry: Clash / Mihomo / v2rayN, etc.)
    let reg_key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    let enabled = query_windows_reg_value(reg_key, "ProxyEnable")
        .map(|v| v.trim().eq_ignore_ascii_case("0x1") || v.trim() == "1")
        .unwrap_or(false);
    if enabled {
        if let Some(server) = query_windows_reg_value(reg_key, "ProxyServer") {
            let s = server.trim();
            if s.contains('=') {
                let mut http_p = None;
                let mut https_p = None;
                let mut all_p = None;
                for entry in s.split(';') {
                    if let Some((k, v)) = entry.split_once('=') {
                        match k.trim().to_ascii_lowercase().as_str() {
                            "http" => http_p = normalize_proxy_url(v, "http"),
                            "https" => https_p = normalize_proxy_url(v, "http"),
                            "socks" | "socks5" => all_p = normalize_proxy_url(v, "socks5"),
                            _ => {}
                        }
                    }
                }
                if https_p.is_none() {
                    https_p = http_p.clone();
                }
                if http_p.is_some() || https_p.is_some() || all_p.is_some() {
                    return (http_p, https_p, all_p);
                }
            } else if let Some(url) = normalize_proxy_url(s, "http") {
                return (Some(url.clone()), Some(url), None);
            }
        }
    }

    // 2. Fallback: PowerShell $PROFILE proxy assignments ($env:HTTP_PROXY / HTTPS_PROXY / ALL_PROXY)
    if let Ok(profile_dir) = std::env::var("USERPROFILE") {
        let base = PathBuf::from(profile_dir).join("Documents");
        let candidates = [
            base.join("PowerShell").join("Microsoft.PowerShell_profile.ps1"),
            base.join("WindowsPowerShell").join("Microsoft.PowerShell_profile.ps1"),
        ];
        let mut http_p = None;
        let mut https_p = None;
        let mut all_p = None;
        for path in candidates {
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            for line in content.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                let lower = trimmed.to_ascii_lowercase();
                if let Some((lhs, rhs)) = trimmed.split_once('=') {
                    let key = lhs.trim().to_ascii_lowercase();
                    let val = rhs.split('#').next().unwrap_or(rhs).trim();
                    if key == "$env:http_proxy" {
                        http_p = normalize_proxy_url(val, "http");
                    } else if key == "$env:https_proxy" {
                        https_p = normalize_proxy_url(val, "http");
                    } else if key == "$env:all_proxy" {
                        all_p = normalize_proxy_url(val, "http");
                    }
                } else if lower.contains("set-item") {
                    continue;
                }
            }
            if http_p.is_some() || https_p.is_some() || all_p.is_some() {
                if https_p.is_none() {
                    https_p = http_p.clone();
                }
                return (http_p, https_p, all_p);
            }
        }
    }
    (None, None, None)
}

/// Inherit Windows system proxy or PowerShell profile proxy into child agent CLIs
/// when no explicit proxy env var is already present in the GUI process.
#[cfg(target_os = "windows")]
fn inject_proxy_env(cmd: &mut Command) {
    let has_any = ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .any(|k| std::env::var(k).map(|v| !v.trim().is_empty()).unwrap_or(false));
    if has_any {
        return;
    }
    let (http_p, https_p, all_p) = detect_windows_proxy();
    let mut injected = false;
    if let Some(ref p) = http_p {
        cmd.env("HTTP_PROXY", p).env("http_proxy", p);
        injected = true;
    }
    if let Some(ref p) = https_p {
        cmd.env("HTTPS_PROXY", p).env("https_proxy", p);
        injected = true;
    }
    if let Some(ref p) = all_p {
        cmd.env("ALL_PROXY", p).env("all_proxy", p);
        injected = true;
    }
    if injected
        && std::env::var("NO_PROXY").map(|v| v.trim().is_empty()).unwrap_or(true)
        && std::env::var("no_proxy").map(|v| v.trim().is_empty()).unwrap_or(true)
    {
        cmd.env("NO_PROXY", "127.0.0.1,localhost,::1")
            .env("no_proxy", "127.0.0.1,localhost,::1");
    }
}

#[cfg(not(target_os = "windows"))]
fn inject_proxy_env(_cmd: &mut Command) {}

/// Resolve the `hc` executable: explicit config path → PATH → default install dir.
pub fn resolve_hc_path(configured: &str) -> Result<PathBuf, String> {
    resolve_hc_path_in(
        configured,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
    )
}

fn resolve_hc_path_in(
    configured: &str,
    path: Option<&std::ffi::OsStr>,
    local_app_data: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    let configured = configured.trim();
    if !configured.is_empty() {
        let p = PathBuf::from(configured);
        if p.is_file() {
            return Ok(p);
        }
        let with_exe = p.with_extension("exe");
        if with_exe.is_file() {
            return Ok(with_exe);
        }
        return Err(format!("配置的 hc 路径不存在: {configured}"));
    }
    if let Some(path_var) = path {
        for dir in std::env::split_paths(path_var) {
            let candidate = dir.join(if cfg!(windows) { "hc.exe" } else { "hc" });
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    if cfg!(windows) {
        if let Some(local) = local_app_data {
            let candidate = PathBuf::from(local)
                .join("Programs")
                .join("herdr-core")
                .join("hc.exe");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err("未找到 hc 可执行文件（herdr-core）。请在设置中填写 hc 路径，或将 herdr-core 加入 PATH。".to_string())
}

fn json_line(value: &Value) -> String {
    let mut s = value.to_string();
    s.push('\n');
    s
}

fn spawn_conn(hc_path: &Path) -> Result<tokio::process::Child, String> {
    let mut cmd = Command::new(hc_path);
    cmd.arg("connect")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    hide_console(&mut cmd);
    cmd.spawn().map_err(|e| format!("启动 hc connect 失败: {e}"))
}

async fn write_and_flush(
    writer: &mut Box<dyn AsyncWrite + Unpin + Send>,
    line: &str,
) -> Result<(), String> {
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("写入 herdr 连接失败: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("写入 herdr 连接失败: {e}"))
}

/// Locate herdr's own socket/named pipe the same way a native client would.
fn discover_herdr_socket() -> Option<PathBuf> {
    for key in ["HERDR_SOCKET_PATH", "HERDR_SOCKET"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(PathBuf::from(value));
            }
        }
    }
    let session = std::env::var("HERDR_SESSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_string());

    #[cfg(target_os = "windows")]
    {
        let suffix = format!("-{session}.sock");
        if let Ok(entries) = std::fs::read_dir(r"\\.\pipe\") {
            let mut hits: Vec<String> = Vec::new();
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with("herdr-core-")
                    && name.ends_with(&suffix)
                    && !name.contains(".holder.")
                {
                    hits.push(name);
                }
            }
            hits.sort();
            if let Some(name) = hits.into_iter().next() {
                return Some(PathBuf::from(format!(r"\\.\pipe\{name}")));
            }
        }
        if let Ok(user) = std::env::var("USERNAME") {
            let user = user.trim();
            if !user.is_empty() {
                return Some(PathBuf::from(format!(
                    r"\\.\pipe\herdr-core-{user}-{session}.sock"
                )));
            }
        }
        None
    }
    #[cfg(not(target_os = "windows"))]
    {
        let base = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .ok()
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| PathBuf::from(h).join(".config"))
            })?;
        let dir = base.join("herdr");
        let path = if std::env::var("HERDR_SESSION").is_ok() {
            dir.join("sessions").join(&session).join("herdr.sock")
        } else {
            dir.join("herdr.sock")
        };
        Some(path)
    }
}

async fn open_direct(path: &Path) -> Result<HerdrIo, String> {
    #[cfg(target_os = "windows")]
    {
        use tokio::net::windows::named_pipe::ClientOptions;
        let client = ClientOptions::new()
            .open(path)
            .map_err(|e| format!("连接 herdr 命名管道失败: {e}"))?;
        let (reader, writer) = tokio::io::split(client);
        Ok(HerdrIo {
            reader: BufReader::new(Box::new(reader)),
            writer: Box::new(writer),
            child: None,
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let stream = tokio::net::UnixStream::connect(path)
            .await
            .map_err(|e| format!("连接 herdr socket 失败: {e}"))?;
        let (reader, writer) = stream.into_split();
        Ok(HerdrIo {
            reader: BufReader::new(Box::new(reader)),
            writer: Box::new(writer),
            child: None,
        })
    }
}

async fn read_json_line(io: &mut HerdrIo, timeout_secs: u64) -> Result<Option<Value>, String> {
    let mut line = String::new();
    let read = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        io.reader.read_line(&mut line),
    )
    .await
    .map_err(|_| "herdr 响应超时".to_string())?
    .map_err(|e| format!("读取 herdr 响应失败: {e}"))?;
    if read == 0 {
        return Ok(None);
    }
    Ok(serde_json::from_str::<Value>(line.trim()).ok())
}

async fn handshake(io: &mut HerdrIo) -> Result<(), String> {
    write_and_flush(
        &mut io.writer,
        &json_line(&json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {"generation": 1}})),
    )
    .await?;
    let val = read_json_line(io, 10)
        .await?
        .ok_or_else(|| "herdr 连接已退出".to_string())?;
    if let Some(err) = val.get("error") {
        return Err(format!("herdr hello 被拒绝: {err}"));
    }
    Ok(())
}

/// Direct socket/pipe first; fall back to spawning `hc connect`.
async fn connect_herdr(configured: &str) -> Result<HerdrIo, String> {
    let mut direct_err: Option<String> = None;
    if let Some(path) = discover_herdr_socket() {
        match open_direct(&path).await {
            Ok(mut io) => match handshake(&mut io).await {
                Ok(()) => return Ok(io),
                Err(err) => direct_err = Some(err),
            },
            Err(err) => direct_err = Some(err),
        }
    }
    // A usable native pipe does not require an installed or discoverable CLI.
    let fallback = async {
        let hc_path = resolve_hc_path(configured)?;
        connect_stdio(&hc_path).await
    }.await;
    fallback.map_err(|err| match direct_err {
        Some(direct) => format!("{direct}；hc connect: {err}"),
        None => err,
    })
}

async fn connect_stdio(hc_path: &Path) -> Result<HerdrIo, String> {
    let mut child = spawn_conn(hc_path)?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "hc connect 无标准输入".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "hc connect 无标准输出".to_string())?;
    let mut io = HerdrIo {
        reader: BufReader::new(Box::new(stdout)),
        writer: Box::new(stdin),
        child: Some(child),
    };
    handshake(&mut io).await?;
    Ok(io)
}

async fn spawn_events_conn(configured: &str) -> Result<HerdrIo, String> {
    let mut io = connect_herdr(configured).await?;
    write_and_flush(
        &mut io.writer,
        &json_line(&json!({"jsonrpc": "2.0", "id": 2, "method": "events.subscribe", "params": {}})),
    )
    .await?;
    // Consume the subscribe response (snapshot); notifications follow.
    loop {
        let val = read_json_line(&mut io, 10)
            .await?
            .ok_or_else(|| "herdr 连接已退出".to_string())?;
        if val.get("id").and_then(Value::as_u64) == Some(2) {
            if let Some(err) = val.get("error") {
                return Err(format!("herdr events.subscribe 失败: {err}"));
            }
            break;
        }
    }
    Ok(io)
}

impl HerdClient {
    async fn call(
        &self,
        conn: &RpcConn,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        conn.pending
            .lock()
            .expect("pending map poisoned")
            .insert(id, tx);
        let line = json_line(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }));
        if !conn.alive.load(Ordering::Acquire) || conn.tx.send(line).is_err() {
            conn.alive.store(false, Ordering::Release);
            conn.pending.lock().expect("pending map poisoned").remove(&id);
            return Err("herdr 连接已关闭".to_string());
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("herdr 连接已断开".to_string()),
            Err(_) => {
                conn.pending.lock().expect("pending map poisoned").remove(&id);
                // A stalled transport may never reach EOF. Retire it for new calls
                // without replaying commands or cancelling other in-flight callers.
                conn.alive.store(false, Ordering::Release);
                Err(format!("herdr 请求超时 ({method})"))
            }
        }
    }

    fn start_rpc(io: HerdrIo) -> RpcConn {
        let HerdrIo { reader, mut writer, child } = io;
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let conn = RpcConn {
            tx,
            alive: Arc::new(AtomicBool::new(true)),
            pending: Arc::new(StdMutex::new(HashMap::new())),
        };
        let pending = Arc::clone(&conn.pending);
        let alive = Arc::clone(&conn.alive);
        tokio::spawn(async move {
            let _child = child;
            let write = async {
                while let Some(line) = rx.recv().await {
                    if write_and_flush(&mut writer, &line).await.is_err() {
                        break;
                    }
                }
            };
            let read = async {
                let mut lines = reader.lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(val) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    let Some(id) = val.get("id").and_then(Value::as_u64) else {
                        continue; // rpc conn never subscribes; ignore notifications
                    };
                    let Some(sender) = pending.lock().expect("pending map poisoned").remove(&id)
                    else {
                        continue;
                    };
                    if let Some(err) = val.get("error") {
                        let msg = err["message"].as_str().unwrap_or("herdr 请求被拒绝");
                        let hint = err["data"]["hint"].as_str().unwrap_or("");
                        let _ = sender.send(Err(if hint.is_empty() {
                            msg.to_string()
                        } else {
                            format!("{msg} ({hint})")
                        }));
                    } else {
                        let _ = sender.send(Ok(val.get("result").cloned().unwrap_or(Value::Null)));
                    }
                }
            };
            // Either half closing invalidates only this connection's pending calls.
            tokio::select! {
                _ = read => {},
                _ = write => {},
            }
            alive.store(false, Ordering::Release);
            for (_, sender) in pending.lock().expect("pending map poisoned").drain() {
                let _ = sender.send(Err("herdr 连接已断开".to_string()));
            }
        });
        conn
    }

    async fn request(
        &self,
        configured: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        #[cfg(test)]
        if let Some(tx) = &self.fixture {
            assert_eq!(method, "machine.exec");
            let (reply, rx) = oneshot::channel();
            tx.send((params, reply)).expect("fixture worker");
            return rx.await.map_err(|_| "fixture disconnected".into());
        }
        let dedicated = matches!(method, "machine.exec" | "terminal.wait")
            || (method == "terminal.send" && params["wait"] == true);
        let conn = if dedicated {
            Self::start_rpc(connect_herdr(configured).await?)
        } else {
            let slot = if method == "server.status" { &self.heartbeat } else { &self.rpc };
            let mut guard = slot.lock().await;
            if !guard.as_ref().is_some_and(|c| c.alive.load(Ordering::Acquire)) {
                *guard = None;
                *guard = Some(Self::start_rpc(connect_herdr(configured).await?));
            }
            guard.as_ref().expect("connected above").clone()
        };
        self.call(&conn, method, params, timeout).await
    }

    /// Start the auto-reconnecting events bridge once.
    pub async fn ensure_events_loop(&self, app: AppHandle) {
        let mut guard = self.events_task.lock().await;
        if guard.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let watch_target = Arc::clone(&self.watch_target);
        *guard = Some(tokio::spawn(events_loop(app, watch_target)));
    }

    pub async fn stop_watch(&self) {
        if let Some(handle) = self.watch.lock().await.take() {
            handle.abort.store(true, Ordering::Relaxed);
            let _ = handle.join.abort();
        }
        *self
            .watch_target
            .lock()
            .expect("watch target poisoned") = None;
    }

    pub async fn start_watch(&self, app: AppHandle, terminal: String) {
        self.stop_watch().await;
        let abort = Arc::new(AtomicBool::new(false));
        *self.watch_target.lock().expect("watch target poisoned") = Some(terminal.clone());
        let join = tokio::spawn(watch_loop(
            app,
            terminal,
            Arc::clone(&abort),
            Arc::clone(&self.watch_target),
        ));
        *self.watch.lock().await = Some(WatchHandle { abort, join });
    }
}

async fn events_loop(
    app: AppHandle,
    watch_target: Arc<StdMutex<Option<String>>>,
) {
    loop {
        let state = app.state::<AppState>();
        let configured = state.config.read().await.herdr_hc_path.clone();
        match spawn_events_conn(&configured).await {
                Err(err) => {
                    let _ = app.emit(
                        "herdr-status",
                        json!({"online": false, "error": err}),
                    );
                }
                Ok(io) => {
                    let HerdrIo {
                        reader,
                        writer,
                        child,
                    } = io;
                    let _keep = (writer, child);
                    let _ = app.emit("herdr-status", json!({"online": true, "error": null}));
                    let mut lines = reader.lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let Ok(val) = serde_json::from_str::<Value>(&line) else {
                            continue;
                        };
                        let Some(method) = val.get("method").and_then(Value::as_str) else {
                            continue;
                        };
                        if method != "event" {
                            continue; // heartbeat / missed handled via snapshot refresh
                        }
                        let params = val.get("params").cloned().unwrap_or(Value::Null);
                        let terminal = params["terminal"].as_str().unwrap_or_default().to_string();
                        let etype = params["type"].as_str().unwrap_or_default().to_string();
                        let _ = app.emit("herdr-event", params.clone());
                        if watch_target
                            .lock()
                            .expect("watch target poisoned")
                            .as_deref()
                            == Some(terminal.as_str())
                            && matches!(etype.as_str(), "status" | "turn" | "finished" | "created" | "lost")
                        {
                            let content = match etype.as_str() {
                                "status" => {
                                    let st = &params["data"];
                                    let state_word = st["state"].as_str().unwrap_or("idle");
                                    let msg = st["msg"].as_str().unwrap_or("");
                                    let kind = st["kind"].as_str().unwrap_or("");
                                    if msg.is_empty() {
                                        state_word.to_string()
                                    } else if kind.is_empty() {
                                        format!("{state_word}: {msg}")
                                    } else {
                                        format!("{state_word}: {msg} ({kind})")
                                    }
                                }
                                "turn" => "回复已结束 (turn)".to_string(),
                                "finished" => "程序已退出".to_string(),
                                "created" => "程序已启动".to_string(),
                                _ => "程序丢失".to_string(),
                            };
                            let _ = app.emit(
                                "herdr-log",
                                HerdrLogEvent {
                                    session_id: terminal.clone(),
                                    seq: params["seq"].as_u64(),
                                    kind: "status".to_string(),
                                    content,
                                    timestamp_ms: now_ms(),
                                    raw: Some(params),
                                },
                            );
                        }
                    }
                    let _ = app.emit(
                        "herdr-status",
                        json!({"online": false, "error": "herdr 事件连接已断开"}),
                    );
                }
        }
        tokio::time::sleep(Duration::from_millis(EVENTS_RETRY_MS)).await;
    }
}

async fn watch_loop(
    app: AppHandle,
    terminal: String,
    abort: Arc<AtomicBool>,
    watch_target: Arc<StdMutex<Option<String>>>,
) {
    let state = app.state::<AppState>();
    let read_params = || json!({"terminal": terminal, "lines": WATCH_READ_LINES});
    let mut last: Option<String> = None;
    let mut connected = None;
    loop {
        if abort.load(Ordering::Relaxed)
            || watch_target.lock().expect("watch target poisoned").as_deref() != Some(terminal.as_str())
        {
            break;
        }
        let result = herdr_request(&state, "terminal.read", read_params(), Duration::from_secs(8)).await;
        let event = match &result {
            Ok(_) if connected != Some(true) => Some(("connected", format!("已连接 herdr 终端 {terminal}"))),
            Err(err) if connected != Some(false) => Some(("disconnected", format!("终端监视重连中：{err}"))),
            _ => None,
        };
        if let Some((kind, content)) = event {
            let _ = app.emit(
                "herdr-log",
                HerdrLogEvent {
                    session_id: terminal.clone(),
                    seq: None,
                    kind: kind.to_string(),
                    content,
                    timestamp_ms: now_ms(),
                    raw: None,
                },
            );
        }
        connected = Some(result.is_ok());
        let Ok(res) = result else {
            tokio::time::sleep(Duration::from_millis(EVENTS_RETRY_MS)).await;
            continue;
        };
        let text = res["text"].as_str().unwrap_or_default().to_string();
        let delta = last.as_deref().map(|prev| diff_suffix(prev, &text)).unwrap_or_default();
        if !delta.trim().is_empty() {
            let _ = app.emit(
                "herdr-log",
                HerdrLogEvent {
                    session_id: terminal.clone(),
                    seq: None,
                    kind: "assistant".to_string(),
                    content: delta,
                    timestamp_ms: now_ms(),
                    raw: None,
                },
            );
        }
        last = Some(text);
        tokio::time::sleep(Duration::from_millis(WATCH_INTERVAL_MS)).await;
    }
}

/// Returns the new tail of `next` relative to `prev`; empty when nothing new.
pub fn diff_suffix(prev: &str, next: &str) -> String {
    if next == prev {
        return String::new();
    }
    if next.len() > prev.len() && next.starts_with(prev) {
        return next[prev.len()..].to_string();
    }
    if prev.len() > next.len() && prev.starts_with(next) {
        return String::new(); // screen shrank (redraw in progress)
    }
    // Screens can be redrawn; emit only the changed tail.
    let common = prev
        .chars()
        .zip(next.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.to_string())
        .collect::<String>();
    let common_len = common.len();
    let tail = &next[common_len..];
    // Avoid re-emitting an unchanged screen when only the tail shrank.
    if prev[common_len..].contains(tail) && !tail.is_empty() && prev[common_len..].len() >= tail.len() {
        // Ambiguous redraw; report the whole tail so the pane stays close to truth.
        return tail.to_string();
    }
    tail.to_string()
}

pub fn validate_terminal_id(terminal: &str) -> Result<&str, String> {
    let trimmed = terminal.trim();
    if trimmed.is_empty() {
        return Err("终端标识不能为空".to_string());
    }
    if trimmed.len() > 64
        || trimmed
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | ';' | '|' | '$' | '`'))
    {
        return Err("终端标识包含非法字符".to_string());
    }
    Ok(trimmed)
}

/// Canonical agent key: `custom:omp` → `omp`, `Antigravity` → `antigravity`.
pub use super::agents::normalize_agent_key;


fn terminal_program(term: &Value) -> String {
    term["template"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_lowercase())
        .or_else(|| {
            term["argv"]
                .as_array()
                .and_then(|argv| argv.first())
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .and_then(|p| {
                    p.file_stem()
                        .map(|s| s.to_string_lossy().to_lowercase().to_string())
                })
        })
        .unwrap_or_default()
}

/// Does a terminal's program (template or argv[0] stem) belong to `agent_type`?
pub fn agent_matches_terminal(term: &Value, agent_type: &str) -> bool {
    let program = terminal_program(term);
    if !program.is_empty() && super::agents::agent_matches_terminal(&program, agent_type) {
        return true;
    }
    // Terminals launched by the panel carry an `agent` label.
    term["labels"]["agent"].as_str().map(normalize_agent_key).is_some_and(|label| {
        label == normalize_agent_key(agent_type)
    })
}


/// Launch argv for an agent type; known agents get a model flag when set.

fn format_created_ms(ms: u64) -> String {
    // Local "MM-DD HH:MM" without pulling chrono in.
    let secs = ms / 1000;
    // Days since epoch → y/m/d via civil algorithm (Howard Hinnant).
    let days = (secs / 86_400) as i64;
    let rem = (secs % 86_400) as i64;
    let (h, mi) = (rem / 3600, (rem % 3600) / 60);
    let z = days + 719_468;
    let _era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:02}-{:02} {:02}:{:02}", m, d, h, mi)
}

pub fn session_from_terminal(term: &Value) -> HerdrSession {
    let address = term["address"].as_str().unwrap_or("t0").to_string();
    let state = term["state"].as_str().unwrap_or("finished");
    let program = {
        let p = terminal_program(term);
        if p.is_empty() {
            "shell".to_string()
        } else {
            p
        }
    };
    let agent = normalize_agent_key(&program);
    let title = ["name", "title"]
        .iter()
        .find_map(|k| term[*k].as_str().map(str::to_string).filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| program.clone());
    let status = if state == "finished" {
        let reason = term["reason"].as_str().unwrap_or("exited");
        format!("finished ({reason})")
    } else {
        match term["status"]["state"].as_str() {
            Some(word) if !word.is_empty() => word.to_string(),
            _ => "live".to_string(),
        }
    };
    let labels = term["labels"].clone();
    let model = labels["model"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let created_ms = term["created_ms"].as_u64().unwrap_or_else(now_ms);
    HerdrSession {
        id: address,
        title,
        agent,
        model,
        status,
        project: term["cwd"].as_str().unwrap_or("-").to_string(),
        is_live: state == "live",
        updated_at: Some(format_created_ms(created_ms)),
        labels,
        raw: term.clone(),
    }
}


pub(super) async fn herdr_request(
    state: &AppState,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, String> {
    let configured = state.config.read().await.herdr_hc_path.clone();
    state.herdr.request(&configured, method, params, timeout).await
}

pub(crate) async fn list_terminal_facts(state: &AppState, all: bool) -> Result<Vec<Value>, String> {
    let res = herdr_request(state, "terminal.list", json!({"all": all}), Duration::from_secs(8)).await?;
    res["terminals"].as_array().cloned().ok_or_else(|| "herdr 返回的终端列表格式无效".to_string())
}


/// Start a terminal for an agent; returns its address.
pub(crate) async fn run_agent_terminal(
    state: &AppState,
    agent_type: &str,
    working_dir: Option<&str>,
    model: Option<&str>,
) -> Result<String, String> {
    let custom_cmd = {
        let cfg = state.config.read().await;
        custom_agent_command(&cfg, agent_type)
    };
    let key = normalize_agent_key(agent_type);
    let mut argv = match custom_cmd {
        Some(cmd) => vec![cmd],
        None => super::agents::adapter_for(agent_type).terminal_launch(model),
    };
    if argv.is_empty() {
        argv.push(key.clone());
    }
    let mut params = json!({
        "argv": argv,
        "keep": true,
        "labels": {"panel": "hub", "agent": key},
    });
    if let Some(dir) = working_dir.map(str::trim).filter(|s| !s.is_empty()) {
        params["cwd"] = json!(dir);
    }
    let res = herdr_request(state, "terminal.run", params, Duration::from_secs(20)).await?;
    res["address"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("herdr terminal.run 未返回终端地址: {res}"))
}



// ------------------------------------------------- structured agent turns --

/// One panel-owned agent chat session (one logical conversation per project dir).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgentChatSession {
    pub id: String,
    pub agent: String,
    pub cwd: String,
    /// pi session-id / codex session id / agy conversation id; stable across turns.
    pub agent_session_id: Option<String>,
    /// Pre-binding versions could create a second native file on "continue".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_session_id: Option<String>,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub title: String,
    pub created_ms: u64,
    pub updated_ms: u64,
}

/// Result of one agent turn (structured when the agent supports it).
#[derive(Debug, Clone, Default, Serialize)]
pub struct AgentTurnResult {
    pub reply: String,
    pub actual_model: Option<String>,
    pub actual_thinking: Option<String>,
    pub cost_usd: Option<f64>,
    pub tools: Vec<Value>,
    pub thinking_text: String,
    pub agent_session_id: Option<String>,
    pub mode: String,
}

fn block_text(block: &Value) -> String {
    match block {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| {
                if p["type"].as_str() == Some("text") {
                    p["text"].as_str().map(str::to_string)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join(""),
        Value::Object(_) => block["text"].as_str().map(str::to_string).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Parse `pi -p --mode json` stdout: one JSON event per line.
pub fn parse_pi_json_output(stdout: &str) -> AgentTurnResult {
    super::agents::pi::parse_json_output(stdout)
}

/// Model/thinking flag conventions per agent.

/// Non-interactive argv per agent. The prompt is always the last argument;
/// herdr `machine.exec` runs argv without a shell, so no quoting hazards.
/// `pi_entry` is the resolved node entry of pi (npm ships a .cmd shim that
/// CreateProcess cannot run directly).

/// Resolve pi's node entry (`%APPDATA%\npm\node_modules\...cli.js`). The npm
/// `pi` shim is a .cmd file, which machine.exec's raw spawn cannot execute.
fn pi_cli_entry() -> Option<String> {
    super::agents::pi::cli_entry().map(|p| p.to_string_lossy().into_owned())
}

/// Run one agent turn through herdr `machine.exec` and parse the reply.
/// `machine.exec` caps at 600 s; long tool-heavy turns surface as partial output.
pub(crate) async fn agent_turn(
    state: &AppState,
    agent: &str,
    cwd: Option<&str>,
    agent_session_id: Option<&str>,
    model: Option<&str>,
    thinking: Option<&str>,
    ephemeral: bool,
    prompt: &str,
    timeout_secs: u64,
    subagent_ext_path: Option<&PathBuf>,
) -> Result<AgentTurnResult, String> {
    if prompt.trim().is_empty() {
        return Err("Agent 指令不能为空".to_string());
    }
    let spec = super::agents::TurnSpec {
        agent_session_id,
        model,
        thinking,
        ephemeral,
        prompt: prompt.trim(),
    };
    let (custom_cmd, plugin_cfg, intelligent_ui_enabled) = {
        let cfg = state.config.read().await;
        (
            custom_agent_command(&cfg, agent),
            cfg.plugins.agent_config(agent),
            !cfg.plugins.is_plugin_disabled("intelligent-ui"),
        )
    };
    let pi_entry = if !plugin_cfg.cli_path.trim().is_empty()
        && Path::new(plugin_cfg.cli_path.trim()).is_file()
        && normalize_agent_key(agent) == "pi"
    {
        Some(plugin_cfg.cli_path.trim().to_string())
    } else {
        pi_cli_entry()
    };
    let custom = custom_cmd.is_some();
    let iui_prompt = intelligent_ui_enabled
        .then(|| crate::mcp_bridge::intelligent_ui_system_prompt(false));
    let argv = match custom_cmd {
        Some(cmd) => vec![cmd, prompt.trim().to_string()],
        None => super::agents::turn_argv_for_with_options(
            agent,
            &spec,
            pi_entry.as_deref(),
            subagent_ext_path.map(std::path::Path::new),
            &plugin_cfg,
            iui_prompt,
        )?,
    };
    // npm's Windows .cmd shims cannot be passed to raw machine.exec.
    // Resolve the executable directly, never interpolate a prompt into cmd.exe.
    #[cfg(windows)]
    let argv = {
        let mut argv = argv;
        if !custom && matches!(agent, "claude" | "dsh") {
            if let Some(bin) = find_agent_executable_with_plugin(agent, &plugin_cfg)
                .filter(|p| p.ends_with(".cmd"))
            {
                let modules = Path::new(&bin).parent().unwrap_or(Path::new(".")).join("node_modules");
                let claude = modules.join("@anthropic-ai/claude-code/bin/claude.exe");
                let dsh = modules.join("@deepseek-ai/dsh/lib/bin.js");
                if agent == "claude" && claude.is_file() {
                    argv[0] = claude.to_string_lossy().into_owned();
                } else if agent == "dsh" && dsh.is_file() {
                    argv[0] = "node".to_string();
                    argv.insert(1, dsh.to_string_lossy().into_owned());
                }
            } else if !plugin_cfg.cli_path.trim().is_empty()
                && Path::new(plugin_cfg.cli_path.trim()).is_file()
            {
                argv[0] = plugin_cfg.cli_path.trim().to_string();
            }
        } else if !custom && !plugin_cfg.cli_path.trim().is_empty()
            && Path::new(plugin_cfg.cli_path.trim()).is_file()
            && normalize_agent_key(agent) != "pi"
        {
            argv[0] = plugin_cfg.cli_path.trim().to_string();
        }
        argv
    };
    let mut params = json!({ "argv": argv, "timeout": timeout_secs.min(600) });
    if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        params["cwd"] = json!(dir);
    }
    let res = herdr_request(state, "machine.exec", params, Duration::from_secs(timeout_secs.min(600) + 20)).await?;
    let stdout = String::from_utf8_lossy(
        &base64_decode(res["stdout"].as_str().unwrap_or_default()),
    )
    .into_owned();
    if !custom && agent == "dsh" && stdout.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|ev| ev["type"] == "final" && ev["reason"]["error"].is_object()) {
        return Err("DSH 未完成回复，请检查本机配置与额度".into());
    }
    let mut result = if custom {
        AgentTurnResult { reply: stdout.trim().to_string(), mode: "text".into(), ..Default::default() }
    } else {
        super::agents::adapter_for(agent).parse_turn_output(&stdout, agent_session_id, &AgentTurnResult::default())
    };
    let exit = res["exit_code"].as_i64().or_else(|| res["exitCode"].as_i64()).unwrap_or(0);
    if result.reply.trim().is_empty() || exit != 0 || res["timed_out"] == true {
        let stderr = base64_decode(res["stderr"].as_str().unwrap_or_default());
        let stderr = String::from_utf8_lossy(&stderr);
        let diagnostic = stdout.lines().rev().find_map(|line| {
            let ev = serde_json::from_str::<Value>(line).ok()?;
            match ev["type"].as_str()? {
                "turn.failed" => ev["error"]["message"].as_str(),
                "error" => ev["message"].as_str(),
                "message_end" => ev["message"]["errorMessage"].as_str(),
                _ => None,
            }.map(str::to_owned)
        }).or_else(|| stderr.lines().rev().find(|l| !l.trim().is_empty()).map(str::to_owned))
          .unwrap_or_else(|| if exit != 0 { format!("进程退出码 {exit}") } else { "请检查模型和连接，或稍后重试".into() });
        return Err(format!("{agent} 未完成回复。{}", diagnostic.chars().take(400).collect::<String>()));
    }
    if result.agent_session_id.is_none() {
        result.agent_session_id = agent_session_id.map(str::to_string);
    }
    Ok(result)
}

fn base64_decode(s: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(s.trim())
        .unwrap_or_default()
}

// ------------------------------------------------------------ chat registry --

pub(crate) fn load_agent_sessions(path: &PathBuf) -> Vec<AgentChatSession> {
    let mut sessions: Vec<AgentChatSession> = std::fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default();
    super::transcripts::recover_pending_codex(&mut sessions);
    sessions
}

pub(crate) fn persist_agent_sessions(path: &PathBuf, sessions: &[AgentChatSession]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建会话目录失败: {e}"))?;
    }
    let json = serde_json::to_string_pretty(sessions).map_err(|e| format!("序列化会话失败: {e}"))?;
    std::fs::write(path, json).map_err(|e| format!("写入会话失败: {e}"))
}

async fn update_agent_sessions<T>(
    state: &AppState,
    edit: impl FnOnce(&mut Vec<AgentChatSession>) -> Result<T, String>,
) -> Result<T, String> {
    let mut sessions = state.agent_sessions.write().await;
    let result = edit(&mut sessions)?;
    persist_agent_sessions(&state.agent_sessions_path.clone(), &sessions)?;
    Ok(result)
}

// A new chat starts with a panel-local ID. Keep the UI / queue ID stable
// and only replace the placeholder used to resume the native transcript.
fn attach_native_id(
    sessions: &mut [AgentChatSession],
    launch: &AgentChatSession,
    native_id: &str,
) -> Result<bool, String> {
    if !launch.id.starts_with("chat-") || native_id.trim().is_empty() {
        return Ok(false);
    }
    let Some(row) = sessions.iter_mut().find(|s| s.id == launch.id) else {
        return Ok(false); // Deleted while the CLI was starting.
    };
    if row.agent_session_id.as_deref() == Some(native_id) {
        return Ok(false);
    }
    if row.agent != launch.agent || row.created_ms != launch.created_ms
        || row.agent_session_id != launch.agent_session_id
        || row.agent_session_id.as_deref().is_some_and(|id| !id.is_empty() && !id.starts_with("hub-"))
    {
        return Err("会话编号已变更，无法关联到本轮记录。".into());
    }
    row.agent_session_id = Some(native_id.to_owned());
    Ok(true)
}

pub(super) async fn bind_agent_session(
    app: &AppHandle,
    launch: &AgentChatSession,
    native_id: &str,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mut sessions = state.agent_sessions.write().await;
    if attach_native_id(&mut sessions, launch, native_id)? {
        let saved = persist_agent_sessions(&state.agent_sessions_path, &sessions);
        drop(sessions);
        let _ = app.emit("herdr-session-bound", json!({
            "session_id": launch.id, "agent_session_id": native_id,
        }));
        saved?;
    }
    Ok(())
}

#[tauri::command]
pub async fn herdr_agent_list(state: State<'_, AppState>) -> Result<Vec<AgentChatSession>, String> {
    Ok(state.agent_sessions.read().await.clone())
}

#[tauri::command]
pub async fn herdr_agent_create(
    state: State<'_, AppState>,
    agent: String,
    cwd: String,
    title: Option<String>,
    model: Option<String>,
    thinking: Option<String>,
) -> Result<AgentChatSession, String> {
    let cwd = cwd.trim().to_string();
    if cwd.is_empty() {
        return Err("项目目录不能为空".to_string());
    }
    let now = now_ms();
    let session = AgentChatSession {
        id: format!("chat-{}-{now}", now % 100_000),
        agent: normalize_agent_key(&agent),
        agent_session_id: Some(format!("hub-{}-{now}", now % 1_000_000)),
        prior_session_id: None,
        cwd: cwd.clone(),
        model: model.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        thinking: thinking.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        title: title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{} · {}", normalize_agent_key(&agent), cwd.split(['\\', '/']).last().unwrap_or(&cwd))),
        created_ms: now,
        updated_ms: now,
    };
    update_agent_sessions(&state, |sessions| {
        sessions.insert(0, session.clone());
        Ok(())
    })
    .await?;
    Ok(session)
}

#[tauri::command]
pub async fn herdr_agent_fork(
    state: State<'_, AppState>,
    session_id: String,
    title: String,
) -> Result<AgentChatSession, String> {
    let source = if let Some(history_id) = session_id.strip_prefix("past:") {
        let history_id = history_id.to_owned();
        tauri::async_runtime::spawn_blocking(move || {
            super::transcripts::list_history_sessions(Some("codex"), 0)
                .into_iter().find(|row| row.id == history_id)
                .map(|row| AgentChatSession {
                    agent: row.agent,
                    cwd: row.cwd,
                    agent_session_id: Some(row.session_id),
                    model: row.model,
                    ..Default::default()
                })
        }).await.map_err(|e| e.to_string())?
    } else {
        state.agent_sessions.read().await.iter().find(|s| s.id == session_id).cloned()
    }.ok_or("找不到原会话，请刷新列表")?;
    let native_id = super::approvals::fork::from_session(&source).await?;
    let now = now_ms();
    let session = AgentChatSession {
        id: format!("chat-fork-{native_id}"),
        agent_session_id: Some(native_id),
        title: title.trim().chars().take(200).collect(),
        created_ms: now,
        updated_ms: now,
        ..source
    };
    update_agent_sessions(&state, |sessions| {
        sessions.insert(0, session.clone());
        Ok(())
    }).await.map_err(|e| format!("分支已在 Codex 创建，但面板保存失败。请刷新历史记录。{e}"))?;
    Ok(session)
}

#[tauri::command]
pub async fn herdr_agent_delete(state: State<'_, AppState>, id: String) -> Result<(), String> {
    update_agent_sessions(&state, |sessions| {
        sessions.retain(|s| s.id != id);
        Ok(())
    })
    .await
}

/// Delete a past conversation's transcript file from the agent's session store.
#[tauri::command]
pub async fn herdr_agent_history_delete(path: String) -> Result<(), String> {
    super::transcripts::delete_history_session(Path::new(path.trim()))
}

#[tauri::command]
pub async fn herdr_agent_rename(
    state: State<'_, AppState>,
    id: String,
    title: String,
) -> Result<(), String> {
    let title = title.trim().to_string();
    update_agent_sessions(&state, |sessions| {
        let s = sessions
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| "找不到会话".to_string())?;
        s.title = title;
        Ok(())
    })
    .await
}

/// Run one turn on a registered chat session; persists model/thinking changes
/// and the agent's own session id, emits structured `herdr-log` events.
/// Short human summary of a tool call's arguments, e.g. `读取 a.rs` / `编辑 b.rs` / `命令 ls`.
fn summarize_tool_args(tool_name: &str, args: &Value) -> String {
    let label = match tool_name {
        "read" => "读取",
        "write" | "edit" => "编辑",
        "bash" => "命令",
        "find" => "查找",
        "ls" => "列目录",
        "herdr_delegate" => "委派",
        "hub_delegate_agent" => "委派",
        "hub_handoff_agent" => "移交",
        "hub_ui_render" => "渲染界面",
        "hub_list_agents" => "查看代理",
        other => other,
    };
    let target = args["path"]
        .as_str()
        .or_else(|| args["file_path"].as_str())
        .or_else(|| args["cwd"].as_str())
        .map(str::to_string)
        .or_else(|| args["command"].as_str().map(str::to_string))
        .or_else(|| args["task"].as_str().map(str::to_string))
        .unwrap_or_default();
    if target.is_empty() {
        label.to_string()
    } else {
        format!("{label} {}", target.chars().take(120).collect::<String>())
    }
}

/// Forward herdr_delegate tool activity to the swarm panel (hub-delegate).
fn forward_delegate_event(
    app: &AppHandle,
    session_id: &str,
    tool_name: &str,
    args: &Value,
    phase: &str,
    text: Option<&str>,
) {
    if tool_name != "herdr_delegate" {
        return;
    }
    let _ = app.emit(
        "hub-delegate",
        json!({
            "session_id": session_id,
            "agent": args["agent"].as_str().unwrap_or("codex"),
            "task": args["task"].as_str().unwrap_or(""),
            "phase": phase,
            "text": text.unwrap_or(""),
        }),
    );
}

/// Run a Pi or OMP turn as a direct child process in JSON mode and stream
/// text deltas + token-speed progress to the frontend while it runs.
async fn streaming_agy_turn(
    app: &AppHandle,
    session: &AgentChatSession,
    prompt: &str,
    model: Option<&str>,
    thinking: Option<&str>,
    images: &[PathBuf],
    plugin_cfg: &crate::plugins::agents::AgentPluginConfig,
) -> Result<Value, String> {
    let mut argv = super::agents::turn_argv_for_with_options(
        "agy",
        &super::agents::TurnSpec {
            agent_session_id: session.agent_session_id.as_deref(),
            model,
            thinking,
            ephemeral: false,
            prompt,
        },
        None,
        None,
        plugin_cfg,
        None,
    )?;
    // `agy` uses `--print=<prompt>` and reads staged image/file paths from the
    // `[Panel附件:...]` receipt embedded in `prompt` rather than Pi/OMP `@path` args.
    let _ = images;
    let configured_cli = plugin_cfg.cli_path.trim();
    let executable = if !configured_cli.is_empty() && Path::new(configured_cli).is_file() {
        PathBuf::from(configured_cli)
    } else {
        find_agent_executable("antigravity")
            .map(PathBuf::from)
            .unwrap_or_else(super::agents::agy::resolve_agy_binary)
    };
    let mut cmd = Command::new(executable);
    cmd.args(&argv[1..]);
    if !session.cwd.trim().is_empty() {
        cmd.current_dir(session.cwd.trim());
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    hide_console(&mut cmd);
    inject_proxy_env(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 agy 失败: {e}"))?;
    let started = std::time::Instant::now();
    let sid = session.id.clone();
    let mut reply = String::new();
    let mut deltas = String::new();
    let mut thinking_text = String::new();
    let mut tokens_out: u64 = 0;
    let mut duration_ms: u64 = 0;
    let mut agent_session_id = session.agent_session_id.clone();
    let mut awaiting_session = agent_session_id
        .as_deref()
        .is_none_or(|id| id.is_empty() || id.starts_with("hub-"));
    let mut last_progress = std::time::Instant::now() - Duration::from_secs(10);
    let mut turn_error: Option<String> = None;
    let mut settled = false;
    let stderr = child.stderr.take().ok_or("无法读取错误输出")?;
    let stderr_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut tail = String::new();
        while let Ok(Some(line)) = lines.next_line().await {
            if !line.trim().is_empty() {
                tail = line.chars().take(400).collect();
            }
        }
        tail
    });
    if let Some(stdout) = child.stdout.take() {
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = tokio::time::timeout(Duration::from_secs(600), lines.next_line())
            .await
            .map_err(|_| "agy 已有 10 分钟没有输出，已停止等待".to_string())?
            .map_err(|e| format!("读取 agy 输出失败。{e}"))?
        {
            let Ok(ev) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            match ev["event"].as_str() {
                Some("init") if awaiting_session => {
                    if let Some(id) = ev["conversation_id"]
                        .as_str()
                        .filter(|id| !id.trim().is_empty())
                    {
                        awaiting_session = false;
                        if agent_session_id.as_deref() != Some(id) && sid.starts_with("chat-") {
                            bind_agent_session(app, session, id).await?;
                        }
                        agent_session_id = Some(id.to_string());
                    }
                }
                Some("step_update") => {
                    let su = &ev["step_update"];
                    if awaiting_session {
                        if let Some(id) = su["conversation_id"]
                            .as_str()
                            .filter(|id| !id.trim().is_empty())
                        {
                            awaiting_session = false;
                            if agent_session_id.as_deref() != Some(id) && sid.starts_with("chat-") {
                                bind_agent_session(app, session, id).await?;
                            }
                            agent_session_id = Some(id.to_string());
                        }
                    }
                    if let Some(delta) = su["text_delta"].as_str().filter(|s| !s.is_empty()) {
                        deltas.push_str(delta);
                        let _ = app.emit(
                            "herdr-log",
                            HerdrLogEvent {
                                session_id: sid.clone(),
                                seq: None,
                                kind: "assistant".to_string(),
                                content: delta.to_string(),
                                timestamp_ms: now_ms(),
                                raw: Some(json!({"delta": true})),
                            },
                        );
                    }
                    if let Some(delta) = su["thinking_delta"].as_str().filter(|s| !s.is_empty()) {
                        thinking_text.push_str(delta);
                        let _ = app.emit(
                            "herdr-log",
                            HerdrLogEvent {
                                session_id: sid.clone(),
                                seq: None,
                                kind: "thinking".to_string(),
                                content: delta.to_string(),
                                timestamp_ms: now_ms(),
                                raw: Some(json!({"delta": true})),
                            },
                        );
                    }
                    let out_tok = su["usage"]["output_tokens"].as_u64().unwrap_or(0);
                    if out_tok > 0
                        && started.elapsed().as_millis() as u64 > 400
                        && last_progress.elapsed() >= Duration::from_millis(600)
                    {
                        last_progress = std::time::Instant::now();
                        tokens_out = out_tok;
                        let elapsed_s = started.elapsed().as_secs_f64().max(0.001);
                        let tps = out_tok as f64 / elapsed_s;
                        let _ = app.emit(
                            "herdr-log",
                            HerdrLogEvent {
                                session_id: sid.clone(),
                                seq: None,
                                kind: "progress".to_string(),
                                content: format!("{out_tok} tok · {tps:.1} tok/s"),
                                timestamp_ms: now_ms(),
                                raw: Some(json!({"tokens": out_tok, "tps": tps})),
                            },
                        );
                    }
                    if let Some(secs) = su["duration_seconds"].as_f64() {
                        duration_ms = (secs * 1000.0).round() as u64;
                    }
                }
                Some("result") => {
                    let res = &ev["result"];
                    if awaiting_session {
                        if let Some(id) = res["conversation_id"]
                            .as_str()
                            .filter(|id| !id.trim().is_empty())
                        {
                            if agent_session_id.as_deref() != Some(id) && sid.starts_with("chat-") {
                                bind_agent_session(app, session, id).await?;
                            }
                            agent_session_id = Some(id.to_string());
                        }
                    }
                    if let Some(resp) = res["response"].as_str() {
                        reply = resp.to_string();
                    }
                    if reply.is_empty() {
                        reply = std::mem::take(&mut deltas);
                    }
                    if let Some(secs) = res["duration_seconds"].as_f64() {
                        duration_ms = (secs * 1000.0).round() as u64;
                    }
                    tokens_out = res["usage"]["output_tokens"].as_u64().unwrap_or(tokens_out);
                    if let Some(status) = res["status"].as_str() {
                        if !status.eq_ignore_ascii_case("SUCCESS") {
                            let msg = res["error"]
                                .as_str()
                                .or_else(|| res["message"].as_str())
                                .unwrap_or(status);
                            turn_error = Some(msg.to_string());
                        }
                    }
                    settled = true;
                    break;
                }
                _ => {}
            }
        }
    }
    if reply.trim().is_empty() && !deltas.trim().is_empty() {
        reply = deltas;
    }
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .map_err(|_| "agy 未正常结束".to_string())?
        .map_err(|e| e.to_string())?;
    let stderr = tokio::time::timeout(Duration::from_secs(1), stderr_task)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    if let Some(error) = turn_error {
        return Err(format!(
            "agy 请求失败。{}",
            error.chars().take(400).collect::<String>()
        ));
    }
    if reply.trim().is_empty() || (!settled && !status.success()) {
        return Err(format!(
            "agy 未完成回复。{}",
            if stderr.is_empty() {
                "请检查模型和连接，或稍后重试"
            } else {
                &stderr
            }
        ));
    }
    let tok_per_sec = if duration_ms > 0 {
        tokens_out as f64 / (duration_ms as f64 / 1000.0)
    } else {
        0.0
    };
    Ok(json!({
        "reply": reply.trim(),
        "actual_model": model,
        "actual_thinking": Value::Null,
        "cost_usd": Value::Null,
        "tools": [],
        "thinking_text": thinking_text,
        "agent_session_id": agent_session_id,
        "tokens_out": tokens_out,
        "duration_ms": duration_ms,
        "tok_per_sec": tok_per_sec,
        "mode": "json-stream",
    }))
}

/// Hidden console; the reply/meta is returned when the turn completes.
#[allow(clippy::too_many_arguments)]
async fn streaming_agent_turn(
    app: &AppHandle,
    state: &AppState,
    session: &AgentChatSession,
    prompt: &str,
    model: Option<&str>,
    thinking: Option<&str>,
    images: &[PathBuf],
    plugin_cfg: &crate::plugins::agents::AgentPluginConfig,
    intelligent_ui_enabled: bool,
) -> Result<Value, String> {
    let agent = super::agents::adapter_for(&session.agent).key();
    if agent == "agy" {
        return streaming_agy_turn(app, session, prompt, model, thinking, images, plugin_cfg).await;
    }
    let configured_cli = plugin_cfg.cli_path.trim();
    let configured_cli = (!configured_cli.is_empty() && Path::new(configured_cli).is_file())
        .then_some(configured_cli);
    let pi_entry = if agent == "pi" {
        if let Some(cli) = configured_cli {
            Some(cli.to_string())
        } else {
            Some(pi_cli_entry().ok_or_else(|| "未找到 pi（node 入口缺失）".to_string())?)
        }
    } else {
        None
    };
    let has_mcp = agent == "pi" && state.mcp.is_some();
    let iui_prompt = intelligent_ui_enabled
        .then(|| crate::mcp_bridge::intelligent_ui_system_prompt(has_mcp));
    let mut argv = super::agents::turn_argv_for_with_options(
        agent,
        &super::agents::TurnSpec {
            agent_session_id: session.agent_session_id.as_deref(),
            model,
            thinking,
            ephemeral: false,
            prompt,
        },
        pi_entry.as_deref(),
        Some(state.subagent_ext_path.as_path()),
        plugin_cfg,
        iui_prompt,
    )?;
    super::attachments::add_image_args(&mut argv, images)?;
    let executable = if agent == "omp" {
        configured_cli
            .map(PathBuf::from)
            .unwrap_or_else(super::agents::omp::executable)
    } else if agent == "pi" {
        if let Some(cli) = configured_cli {
            let cli_path = Path::new(cli);
            let is_js = cli_path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("js") || e.eq_ignore_ascii_case("mjs") || e.eq_ignore_ascii_case("cjs"));
            if is_js {
                PathBuf::from(&argv[0])
            } else {
                // Direct native binary override: drop leading "node" wrapper.
                if argv.len() >= 2 && argv[0] == "node" {
                    argv.remove(0);
                }
                PathBuf::from(cli)
            }
        } else {
            PathBuf::from(&argv[0])
        }
    } else {
        PathBuf::from(&argv[0])
    };
    let mut cmd = Command::new(executable);
    cmd.args(&argv[1..]);
    if let Some(mcp) = state.mcp.as_deref() {
        mcp.apply_env(&mut cmd, &session.id);
    }
    if !session.cwd.trim().is_empty() {
        cmd.current_dir(session.cwd.trim());
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    hide_console(&mut cmd);
    inject_proxy_env(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 {agent} 失败: {e}"))?;
    let started = std::time::Instant::now();
    let sid = session.id.clone();
    let mut reply = String::new();
    let mut actual_model: Option<String> = None;
    let mut actual_thinking: Option<String> = None;
    let mut cost_usd: Option<f64> = None;
    let mut tools: Vec<Value> = Vec::new();
    let mut tokens_out: u64 = 0;
    let mut duration_ms: u64 = 0;
    let mut agent_session_id = session.agent_session_id.clone();
    let mut awaiting_session = agent_session_id.as_deref().is_none_or(|id| id.is_empty() || id.starts_with("hub-"));
    let mut last_progress = std::time::Instant::now() - Duration::from_secs(10);
    let mut last_tool_update = std::time::Instant::now() - Duration::from_secs(10);
    let mut thinking_text = String::new();
    let mut turn_error = None;
    let mut deltas = String::new();
    let mut tool_inputs = HashMap::new();
    let mut settled = false;
    let stderr = child.stderr.take().ok_or("无法读取错误输出")?;
    let stderr_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut tail = String::new();
        while let Ok(Some(line)) = lines.next_line().await {
            if !line.trim().is_empty() {
                tail = line.chars().take(400).collect();
            }
        }
        tail
    });
    if let Some(stdout) = child.stdout.take() {
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = tokio::time::timeout(Duration::from_secs(600), lines.next_line())
            .await.map_err(|_| format!("{agent} 已有 10 分钟没有输出，已停止等待"))?
            .map_err(|e| format!("读取 {agent} 输出失败。{e}"))? {
            let Ok(ev) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            match ev["type"].as_str() {
                Some("session") if awaiting_session => {
                    if let Some(id) = ev["id"].as_str().filter(|id| !id.trim().is_empty()) {
                        awaiting_session = false;
                        if agent_session_id.as_deref() != Some(id) && sid.starts_with("chat-") {
                            bind_agent_session(app, session, id).await?;
                        }
                        agent_session_id = Some(id.to_string());
                    }
                }
                Some("tool_execution_start") => {
                    let tool_name = ev["toolName"].as_str().unwrap_or("tool").to_string();
                    let call_id = ev["toolCallId"].as_str().unwrap_or("").to_string();
                    tool_inputs.insert(call_id.clone(), ev["args"].clone());
                    let args_summary = summarize_tool_args(&tool_name, &ev["args"]);
                    let _ = app.emit(
                        "herdr-log",
                        HerdrLogEvent {
                            session_id: sid.clone(),
                            seq: None,
                            kind: "tool".to_string(),
                            content: args_summary.clone(),
                            timestamp_ms: now_ms(),
                            raw: Some(json!({
                                "toolCallId": call_id, "toolName": tool_name,
                                "args": ev["args"], "phase": "start",
                            })),
                        },
                    );
                    forward_delegate_event(app, &sid, &tool_name, &ev["args"], "start", None);
                }
                Some("tool_execution_update") => {
                    if last_tool_update.elapsed() >= Duration::from_millis(600) {
                        last_tool_update = std::time::Instant::now();
                        let tool_name = ev["toolName"].as_str().unwrap_or("tool").to_string();
                        let call_id = ev["toolCallId"].as_str().unwrap_or("").to_string();
                        let text = block_text(&ev["partialResult"]["content"]).chars().rev().take(400).collect::<Vec<_>>().into_iter().rev().collect::<String>();
                        let _ = app.emit(
                            "herdr-log",
                            HerdrLogEvent {
                                session_id: sid.clone(),
                                seq: None,
                                kind: "tool".to_string(),
                                content: text.clone(),
                                timestamp_ms: now_ms(),
                                raw: Some(json!({
                                    "toolCallId": call_id, "toolName": tool_name,
                                    "phase": "update", "text": text,
                                })),
                            },
                        );
                        forward_delegate_event(app, &sid, &tool_name, &ev["args"], "update", Some(&text));
                    }
                }
                Some("tool_execution_end") => {
                    let tool_name = ev["toolName"].as_str().unwrap_or("tool").to_string();
                    let call_id = ev["toolCallId"].as_str().unwrap_or("").to_string();
                    let result_text = block_text(&ev["result"]["content"]);
                    let duration = ev["durationMs"].as_u64().unwrap_or(0);
                    let is_err = ev["isError"].as_bool().unwrap_or(false);
                    tools.push(json!({
                        "name": tool_name,
                        "input": tool_inputs.remove(&call_id).unwrap_or_else(|| ev["args"].clone()),
                        "output": result_text.clone(),
                        "is_error": is_err,
                        "duration_ms": duration,
                    }));
                    let _ = app.emit(
                        "herdr-log",
                        HerdrLogEvent {
                            session_id: sid.clone(),
                            seq: None,
                            kind: "tool".to_string(),
                            content: result_text.clone(),
                            timestamp_ms: now_ms(),
                            raw: Some(json!({
                                "toolCallId": call_id, "toolName": tool_name,
                                "phase": "end", "isError": is_err, "durationMs": duration,
                                "text": result_text.chars().take(2000).collect::<String>(),
                            })),
                        },
                    );
                    forward_delegate_event(app, &sid, &tool_name, &ev["args"], "end", Some(&result_text));
                }
                Some("message_start") if ev["message"]["role"] == "assistant" => {
                    deltas.clear();
                }
                Some("message_update") => {
                    let usev = &ev["usage"];
                    let out_tok = usev["output"].as_u64().unwrap_or(0);
                    if out_tok > 0
                        && started.elapsed().as_millis() as u64 > 400
                        && last_progress.elapsed() >= Duration::from_millis(600)
                    {
                        last_progress = std::time::Instant::now();
                        tokens_out = out_tok;
                        let elapsed_s = started.elapsed().as_secs_f64().max(0.001);
                        let tps = out_tok as f64 / elapsed_s;
                        let _ = app.emit(
                            "herdr-log",
                            HerdrLogEvent {
                                session_id: sid.clone(),
                                seq: None,
                                kind: "progress".to_string(),
                                content: format!("{out_tok} tok · {tps:.1} tok/s"),
                                timestamp_ms: now_ms(),
                                raw: Some(json!({"tokens": out_tok, "tps": tps})),
                            },
                        );
                    }
                    let evt_type = ev["assistantMessageEvent"]["type"].as_str().unwrap_or("");
                    match evt_type {
                        "text_delta" => {
                            if let Some(delta) = ev["assistantMessageEvent"]["delta"].as_str() {
                                if !delta.is_empty() {
                                    deltas.push_str(delta);
                                    let _ = app.emit(
                                        "herdr-log",
                                        HerdrLogEvent {
                                            session_id: sid.clone(),
                                            seq: None,
                                            kind: "assistant".to_string(),
                                            content: delta.to_string(),
                                            timestamp_ms: now_ms(),
                                            raw: Some(json!({"delta": true})),
                                        },
                                    );
                                }
                            }
                        }
                        "thinking_delta" => {
                            if let Some(delta) = ev["assistantMessageEvent"]["delta"].as_str() {
                                if !delta.is_empty() {
                                    thinking_text.push_str(delta);
                                    let _ = app.emit(
                                        "herdr-log",
                                        HerdrLogEvent {
                                            session_id: sid.clone(),
                                            seq: None,
                                            kind: "thinking".to_string(),
                                            content: delta.to_string(),
                                            timestamp_ms: now_ms(),
                                            raw: Some(json!({"delta": true})),
                                        },
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Some("message_end") => {
                    let msg = &ev["message"];
                    if msg["role"].as_str() != Some("assistant") {
                        continue;
                    }
                    turn_error = match msg["stopReason"].as_str() {
                        Some("error" | "aborted") => Some(msg["errorMessage"].as_str()
                            .unwrap_or("模型请求失败或已中断").to_string()),
                        _ => None,
                    };
                    reply = super::agents::pi::text_from_blocks(&msg["content"]);
                    if reply.is_empty() {
                        reply = std::mem::take(&mut deltas);
                    }
                    if !msg["model"].is_null() {
                        actual_model = msg["model"].as_str().map(str::to_string);
                    }
                    actual_thinking = msg["thinkingLevel"].as_str().map(str::to_string);
                    cost_usd = msg["usage"]["cost"]["total"].as_f64();
                    tokens_out = msg["usage"]["output"].as_u64().unwrap_or(tokens_out);
                    duration_ms = msg["durationMs"].as_u64().unwrap_or(0);
                }
                Some("agent_settled") => {
                    settled = true;
                    break;
                }
                _ => {}
            }
        }
    }
    if settled {
        let _ = child.kill().await;
    }
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await.map_err(|_| format!("{agent} 未正常结束"))?
        .map_err(|e| e.to_string())?;
    let stderr = tokio::time::timeout(Duration::from_secs(1), stderr_task).await
        .ok().and_then(Result::ok).unwrap_or_default();
    if let Some(error) = turn_error {
        return Err(format!("{agent} 请求失败。{}", error.chars().take(400).collect::<String>()));
    }
    if reply.trim().is_empty() || (!settled && !status.success()) {
        return Err(format!("{agent} 未完成回复。{}", if stderr.is_empty() {
            "请检查模型和连接，或稍后重试"
        } else { &stderr }));
    }
    let tok_per_sec = if duration_ms > 0 {
        tokens_out as f64 / (duration_ms as f64 / 1000.0)
    } else {
        0.0
    };
    Ok(json!({
        "reply": reply.trim(),
        "actual_model": actual_model,
        "actual_thinking": actual_thinking,
        "cost_usd": cost_usd,
        "tools": tools,
        "thinking_text": thinking_text,
        "agent_session_id": agent_session_id,
        "tokens_out": tokens_out,
        "duration_ms": duration_ms,
        "tok_per_sec": tok_per_sec,
        "mode": "json-stream",
    }))
}

pub(crate) fn check_agent_dispatch_allowed(
    cfg: &crate::models::HubConfig,
    agent: &str,
    custom: bool,
) -> Result<(), String> {
    if custom {
        return Ok(());
    }
    crate::plugins::require_agent(&cfg.plugins, agent)?;
    let canonical = crate::plugins::agents::canonical_key(agent);
    if cfg
        .agent_disabled
        .iter()
        .any(|d| crate::plugins::agents::canonical_key(d) == canonical && canonical.is_some())
    {
        let plugin_id = crate::plugins::agents::plugin_id_for(agent).unwrap_or(agent);
        return Err(format!("插件 {plugin_id} 已停用，请在插件面板启用"));
    }
    Ok(())
}

/// Use the same transport (including approvals and image inputs) for
/// Panel-created sessions and imported transcripts. Never fall through to a
/// text-only adapter after an interactive request fails.
async fn dispatch_chat_turn(
    app: &AppHandle,
    state: &AppState,
    session: &AgentChatSession,
    prompt: &str,
    model: Option<&str>,
    thinking: Option<&str>,
    attachments: Option<Vec<String>>,
    approval_mode: Option<String>,
) -> Result<Value, String> {
    let (custom, plugin_cfg, intelligent_ui_enabled) = {
        let cfg = state.config.read().await;
        let custom = custom_agent_command(&cfg, &session.agent).is_some();
        check_agent_dispatch_allowed(&cfg, &session.agent, custom)?;
        (
            custom,
            cfg.plugins.agent_config(&session.agent),
            !cfg.plugins.is_plugin_disabled("intelligent-ui"),
        )
    };
    let adapter = super::agents::adapter_for(&session.agent);
    let key = if custom { "custom" } else { adapter.key() };
    let input = super::attachments::prepare(app, key, prompt, attachments).await?;
    match key {
        "codex" => super::approvals::codex_turn(app, session, &input.prompt, model, thinking, &input.images, approval_mode.as_deref(), &plugin_cfg, state.mcp.as_deref(), intelligent_ui_enabled).await,
        "claude" => super::approvals::claude_turn(app, session, &input.prompt, model, thinking, &input.images, approval_mode.as_deref(), &plugin_cfg, state.mcp.as_deref(), intelligent_ui_enabled).await,
        _ if !custom && adapter.streams() => {
            let turn = streaming_agent_turn(app, state, session, &input.prompt, model, thinking, &input.images, &plugin_cfg, intelligent_ui_enabled);
            super::run_control::controlled(app, &session.id, turn).await
        },
        _ => {
            let turn = agent_turn(
                state, &session.agent, Some(&session.cwd), session.agent_session_id.as_deref(),
                model, thinking, false, &input.prompt, 560, Some(&state.subagent_ext_path),
            ).await?;
            Ok(json!({
                "reply": turn.reply,
                "actual_model": turn.actual_model,
                "actual_thinking": turn.actual_thinking,
                "thinking_text": turn.thinking_text,
                "cost_usd": turn.cost_usd,
                "tools": turn.tools,
                "agent_session_id": turn.agent_session_id,
                "tokens_out": Value::Null,
                "duration_ms": Value::Null,
                "tok_per_sec": Value::Null,
                "mode": turn.mode,
            }))
        }
    }
}

#[tauri::command]
pub async fn herdr_agent_send(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    prompt: String,
    model: Option<String>,
    thinking: Option<String>,
    attachments: Option<Vec<String>>,
    approval_mode: Option<String>,
) -> Result<Value, String> {
    let session = state
        .agent_sessions
        .read()
        .await
        .iter()
        .find(|s| s.id == session_id)
        .cloned()
        .ok_or_else(|| "找不到会话".to_string())?;
    let effective_model = model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| session.model.clone());
    let effective_thinking = thinking
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        // An explicit model with no level means "use its default". Never
        // carry the previous model's override into the next request.
        .or_else(|| if model.is_none() { session.thinking.clone() } else { None });

    let result = dispatch_chat_turn(
        &app, &state, &session, &prompt, effective_model.as_deref(),
        effective_thinking.as_deref(), attachments, approval_mode,
    ).await;

    if let Err(err) = &result {
        let _ = app.emit(
            "herdr-log",
            HerdrLogEvent {
                session_id: session.id.clone(),
                seq: None,
                kind: "error".to_string(),
                content: err.clone(),
                timestamp_ms: now_ms(),
                raw: None,
            },
        );
    }

    let agent_session_id_from_turn = match &result {
        Ok(v) => v["agent_session_id"].as_str().map(str::to_string),
        Err(_) => None,
    };

    update_agent_sessions(&state, |sessions| {
        let s = sessions
            .iter_mut()
            .find(|s| s.id == session_id)
            .ok_or_else(|| "找不到会话".to_string())?;
        s.updated_ms = now_ms();
        if let Some(m) = effective_model {
            s.model = Some(m);
        }
        s.thinking = effective_thinking;
        if let Some(sid) = agent_session_id_from_turn {
            s.agent_session_id = Some(sid);
        }
        Ok(())
    })
    .await?;

    result
}

fn home_dir_path() -> PathBuf {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn read_json_file(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// pi's own configured default: `~/.pi/agent/settings.json`.
fn pi_configured_default() -> (Option<String>, Option<String>) {
    let path = home_dir_path().join(".pi").join("agent").join("settings.json");
    let Some(settings) = read_json_file(&path) else {
        return (None, None);
    };
    let provider = settings["defaultProvider"].as_str().unwrap_or("").trim();
    let model = settings["defaultModel"].as_str().unwrap_or("").trim();
    if model.is_empty() {
        return (None, None);
    }
    let full = if provider.is_empty() {
        model.to_string()
    } else {
        format!("{provider}/{model}")
    };
    let thinking = settings["modelThinkingLevels"][&full]
        .as_str()
        .or_else(|| settings["defaultThinkingLevel"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (Some(full), thinking)
}

/// omp's own configured default: `~/.omp/agent/config.yml` `modelRoles.default`.
fn omp_configured_default() -> (Option<String>, Option<String>) {
    let path = home_dir_path()
        .join(".omp")
        .join("agent")
        .join("config.yml");
    let content = std::fs::read_to_string(path).unwrap_or_default();
    let mut in_roles = false;
    for line in content.lines() {
        if !line.starts_with(char::is_whitespace) {
            in_roles = line.trim_end().ends_with("modelRoles:");
            continue;
        }
        if !in_roles {
            continue;
        }
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("default:") else {
            continue;
        };
        let value = rest.trim().trim_matches('"').trim_matches('\'');
        if value.is_empty() {
            continue;
        }
        if let Some((model, level)) = value.rsplit_once(':') {
            if ["off", "minimal", "low", "medium", "high", "xhigh", "max"].contains(&level) {
                return (Some(model.to_string()), Some(level.to_string()));
            }
        }
        return (Some(value.to_string()), None);
    }
    (None, None)
}

/// Codex's own configured default: top-level `model` / `model_reasoning_effort`.
fn codex_configured_default(content: &str) -> (Option<String>, Option<String>) {
    let mut model = None;
    let mut effort = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            break;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let value = v.trim().trim_matches('"').trim().to_string();
        match k.trim() {
            "model" if model.is_none() && !value.is_empty() => model = Some(value),
            "model_reasoning_effort" if effort.is_none() && !value.is_empty() => effort = Some(value),
            _ => {}
        }
    }
    (model, effort)
}

fn claude_settings() -> Value {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from).unwrap_or_else(|| home_dir_path().join(".claude"));
    read_json_file(&dir.join("settings.json")).unwrap_or_default()
}

fn claude_default(settings: &Value) -> Option<&str> {
    [&settings["model"], &settings["env"]["ANTHROPIC_MODEL"]].into_iter()
        .filter_map(Value::as_str).map(str::trim).find(|s| !s.is_empty())
}

fn claude_configured_thinking(settings: &Value) -> Option<String> {
    settings["effortLevel"]
        .as_str()
        .map(str::trim)
        .filter(|s| crate::plugins::agents::claude::THINKING_LEVELS.contains(s))
        .map(str::to_string)
}

fn claude_catalog(settings: &Value) -> Value {
    let mut models = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let options = settings["modelPicker"]["options"].as_array().filter(|a| !a.is_empty())
        .or_else(|| settings["availableModels"].as_array());
    let env = &settings["env"];
    let fallback = ["ANTHROPIC_MODEL", "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL", "ANTHROPIC_DEFAULT_HAIKU_MODEL", "ANTHROPIC_SMALL_FAST_MODEL"]
        .map(|key| &env[key]);
    let rows: Vec<_> = options.map(|a| a.iter().collect()).unwrap_or_else(|| fallback.to_vec());
    let thinking_levels = crate::plugins::agents::claude::THINKING_LEVELS;
    let configured_thinking = claude_configured_thinking(settings);
    for row in rows {
        let Some(id) = row.as_str().or_else(|| row["model"].as_str()).map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('-') && !s.contains(char::is_control)) else { continue };
        if !seen.insert(id) { continue; }
        let label = row["label"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or(id);
        let mut model = json!({
            "id": id,
            "label": label,
            "sub": row["description"].as_str().unwrap_or(""),
            "thinking": thinking_levels,
        });
        if let Some(level) = configured_thinking.as_deref() {
            model["default_thinking"] = json!(level);
        }
        models.push(model);
    }
    json!({
        "source": "Claude Code settings.json",
        "configured_model": claude_default(settings),
        "configured_thinking": configured_thinking,
        "thinking_embedded": false,
        "thinking_levels": thinking_levels,
        "warning": models.is_empty().then_some("Claude Code 配置中没有模型列表"),
        "models": models,
    })
}

#[test]
fn claude_model_picker() {
    let cfg = json!({"model":"vendor/a[1m]", "effortLevel":"high", "modelPicker":{"options":[
        {"model":"vendor/a[1m]", "label":"A"}, {"model":"vendor/a[1m]"}, "other/a", {}]}});
    let result = claude_catalog(&cfg);
    assert_eq!(result["models"].as_array().unwrap().len(), 2);
    assert_eq!(result["models"][0]["id"], result["configured_model"]);
    assert_eq!(result["models"][0]["label"], "A");
    assert_eq!(result["models"][0]["thinking"], json!(["low", "medium", "high", "max"]));
    assert_eq!(result["models"][0]["default_thinking"], "high");
    assert_eq!(result["configured_thinking"], "high");
    assert_eq!(result["thinking_embedded"], false);
}

#[test]
#[ignore = "uses local CLI settings"]
fn local_claude_picker() {
    let settings = claude_settings();
    let result = claude_catalog(&settings);
    let rows = result["models"].as_array().unwrap();
    assert_eq!(rows.len(), settings["modelPicker"]["options"].as_array().unwrap().len());
    assert!(rows.iter().any(|m| m["id"] == result["configured_model"]));
    println!("Claude Code models: {}", rows.len());
}

/// Resolve the catalog from the same local agent used to run chat turns.
#[tauri::command]
pub async fn herdr_agent_catalog(state: State<'_, AppState>, agent: String) -> Result<Value, String> {
    let key = normalize_agent_key(&agent);
    match key.as_str() {
        "pi" => {
            let adapter = super::agents::adapter_for("pi");
            let argv = adapter.catalog_argv().ok_or("Pi 未提供模型目录命令")?;
            let mut cmd = Command::new(&argv[0]);
            cmd.args(&argv[1..]).stdin(std::process::Stdio::null()).kill_on_drop(true);
            hide_console(&mut cmd);
            inject_proxy_env(&mut cmd);
            let root = home_dir_path().join(".pi/agent");
            let config = read_json_file(&root.join("models.json")).unwrap_or_default();
            let settings = read_json_file(&root.join("settings.json")).unwrap_or_default();
            let output = tokio::time::timeout(Duration::from_secs(8),cmd.output()).await;
            let listing = match output {
                Ok(Ok(out)) if out.status.success() => adapter.parse_catalog(&String::from_utf8_lossy(&out.stdout)),
                _ => Default::default(),
            };
            let source = if listing.models.is_empty() { "pi models.json" } else { "pi --list-models" };
            let models = super::agents::pi::picker_models(listing, &config, &settings);
            if models.is_empty() { return Err("未读取到 Pi 模型目录".into()); }
            let (configured_model, configured_thinking) = pi_configured_default();
            Ok(json!({
                "models": models, "thinking_embedded": false,
                "configured_model": configured_model, "configured_thinking": configured_thinking,
                "source": source,
            }))
        }
        "omp" => {
            // Use the same local executable and profile as the chat itself.
            let adapter = super::agents::adapter_for("omp");
            let mut cmd = Command::new(super::agents::omp::executable());
            let argv = adapter.catalog_argv().ok_or("OMP 未提供模型列表命令")?;
            cmd.args(&argv[1..]).stdin(std::process::Stdio::null()).kill_on_drop(true);
            hide_console(&mut cmd);
            inject_proxy_env(&mut cmd);
            let output = tokio::time::timeout(Duration::from_secs(20), cmd.output())
                .await.map_err(|_| "读取 OMP 模型列表超时")?
                .map_err(|e| format!("无法启动 OMP。{e}"))?;
            if !output.status.success() {
                return Err("读取 OMP 模型列表失败，请检查本地 OMP 配置".into());
            }
            let stdout = String::from_utf8_lossy(&output.stdout);
            let catalog = adapter.parse_catalog(&stdout);
            if catalog.models.is_empty() {
                return Err("OMP 没有返回可用的聊天模型".into());
            }
            let (model, thinking) = omp_configured_default();
            let mut data = catalog.to_json();
            data["configured_model"] = json!(model);
            data["configured_thinking"] = json!(thinking);
            Ok(data)
        }
        "claude" | "claude-code" => Ok(claude_catalog(&claude_settings())),
        "antigravity" | "agy" => {
            let adapter = super::agents::adapter_for("agy");
            let mut cmd = Command::new(find_agent_executable("antigravity").unwrap_or_else(|| "agy".into()));
            cmd.arg("models").stdin(std::process::Stdio::null()).kill_on_drop(true);
            hide_console(&mut cmd);
            inject_proxy_env(&mut cmd);
            let mut sign_in = false;
            let mut catalog = adapter.parse_catalog("");
            if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(12), cmd.output()).await {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                sign_in = stderr.contains("Please sign in") || stdout.contains("Please sign in");
                if out.status.success() {
                    catalog = adapter.parse_catalog(&stdout);
                    if catalog.models.is_empty() { catalog = adapter.parse_catalog(&stderr); }
                }
            }
            if catalog.models.is_empty() {
                if let Ok(res) = herdr_request(&state, "machine.exec", json!({"argv":["agy","models"],"timeout":12}), Duration::from_secs(14)).await {
                    let bytes = base64_decode(res["stdout"].as_str().unwrap_or_default());
                    catalog = adapter.parse_catalog(&String::from_utf8_lossy(&bytes));
                    sign_in |= String::from_utf8_lossy(&base64_decode(res["stderr"].as_str().unwrap_or_default())).contains("Please sign in");
                }
            }
            let (configured, _) = agent_configured_model("antigravity");
            let selected = configured.as_ref().and_then(|v| catalog.models.iter()
                .find(|m| m.id == *v || m.label.eq_ignore_ascii_case(v.trim())));
            let mut data = catalog.to_json();
            data["configured_model"] = json!(selected.map(|m| &m.id));
            data["configured_label"] = json!(configured);
            if catalog.models.is_empty() {
                data["warning"] = json!(if sign_in { "agy models 提示需要登录，请登录 agy 后刷新" }
                    else { "未能读取 agy models，请检查 CLI 后刷新" });
            }
            Ok(data)
        }
        "codex" => {
            use super::agents::codex;
            let home = codex::home().ok_or("未找到 Codex 主目录")?;
            let content = std::fs::read_to_string(home.join("config.toml")).unwrap_or_default();
            let (configured, effort) = codex_configured_default(&content);
            let rows = super::approvals::codex_models().await.unwrap_or_default();
            let mut models = codex::picker_models(&rows);
            let mut source = "codex model/list";
            if models.is_empty() {
                source = "codex models_cache.json";
                let cache = read_json_file(&home.join("models_cache.json")).unwrap_or_default();
                if let Some(rows) = cache["models"].as_array() {
                    models = codex::picker_models(rows);
                }
            }
            if models.is_empty() {
                source = "codex config.toml";
                models = codex::parse_config_catalog(&content).models.iter().map(|m| m.to_json()).collect();
            }
            if models.is_empty() { return Err("未读取到 Codex 模型目录".into()); }
            let fallback_levels = json!(crate::plugins::agents::codex::THINKING_LEVELS);
            for model in &mut models {
                if model["thinking"].as_array().is_none_or(|a| a.is_empty()) {
                    model["thinking"] = fallback_levels.clone();
                }
            }
            let selected = configured.or_else(|| models.iter().find(|m| m["is_default"] == true)
                .and_then(|m| m["id"].as_str().map(str::to_owned)));
            Ok(json!({
                "models": models, "thinking_embedded": false,
                "configured_model": selected, "configured_thinking": effort, "source": source,
            }))
        }
        _ => Ok(json!({
            "models": [],
            "thinking_embedded": false,
            "configured_model": null,
            "configured_thinking": null,
            "source": "none",
        })),
    }
}

pub(crate) const MANAGED_AGENTS: &[(&str, &str)] = &[
    ("codex", "Codex"),
    ("antigravity", "Antigravity"),
];

fn command_on_path(name: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for ext in ["exe", "cmd", "bat"] {
            let candidate = dir.join(format!("{name}.{ext}"));
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
        let bare = dir.join(name);
        if bare.is_file() {
            return Some(bare.to_string_lossy().into_owned());
        }
    }
    None
}

pub(crate) fn find_agent_executable(agent: &str) -> Option<String> {
    match agent {
        "pi" => pi_cli_entry().or_else(|| command_on_path("pi")),
        "codex" => command_on_path("codex"),
        "omp" => command_on_path("omp"),
        "antigravity" => command_on_path("agy").or_else(|| {
            let bin = super::agents::agy::resolve_agy_binary();
            bin.is_file().then(|| bin.to_string_lossy().into_owned())
        }).or_else(|| command_on_path("antigravity")),
        "claude" => command_on_path("claude"),
        "dsh" => command_on_path("dsh"),
        _ => command_on_path(agent),
    }
}

pub(crate) fn find_agent_executable_with_plugin(
    agent: &str,
    plugin_cfg: &crate::plugins::agents::AgentPluginConfig,
) -> Option<String> {
    let custom = plugin_cfg.cli_path.trim();
    if !custom.is_empty() && Path::new(custom).is_file() {
        return Some(custom.to_string());
    }
    find_agent_executable(agent)
}

fn agent_configured_model(agent: &str) -> (Option<String>, Option<String>) {
    match agent {
        "claude" | "claude-code" => {
            let settings = claude_settings();
            (
                claude_default(&settings).map(str::to_owned),
                claude_configured_thinking(&settings),
            )
        }
        "pi" => pi_configured_default(),
        "omp" => omp_configured_default(),
        "codex" => {
            let Some(path) = super::agents::codex::config_path() else { return (None, None) };
            let content = std::fs::read_to_string(path).unwrap_or_default();
            codex_configured_default(&content)
        }
        "antigravity" => {
            let path = home_dir_path()
                .join(".gemini")
                .join("antigravity-cli")
                .join("settings.json");
            let label = read_json_file(&path)
                .and_then(|v| v["model"].as_str().map(str::trim).map(str::to_string));
            (label, None)
        }
        _ => (None, None),
    }
}

pub(crate) fn build_managed_agent_row(id: &str, label: &str, cfg: &crate::models::HubConfig) -> Value {
    let plugin_id = crate::plugins::agents::plugin_id_for(id);
    let plugin_cfg = cfg.plugins.agent_config(id);
    let executable = find_agent_executable_with_plugin(id, &plugin_cfg);
    let available = executable.is_some();
    let legacy_disabled = cfg
        .agent_disabled
        .iter()
        .any(|d| normalize_agent_key(d) == normalize_agent_key(id));
    let plugin_disabled = cfg.plugins.is_agent_plugin_disabled(id);
    let (configured_model, configured_thinking) = agent_configured_model(id);
    let capabilities = crate::plugins::agents::capabilities_for(id, &cfg.plugins);
    json!({
        "agent_type": id,
        "plugin_id": plugin_id,
        "name": label,
        "available": available,
        "enabled": !legacy_disabled && !plugin_disabled,
        "executable": executable,
        "configured_model": configured_model,
        "configured_thinking": configured_thinking,
        "capabilities": capabilities,
        "custom": false,
    })
}

/// List every manageable agent with availability, enabled flag, plugin capabilities and configured model.
#[tauri::command]
pub async fn herdr_list_agents(state: State<'_, AppState>) -> Result<Value, String> {
    let cfg = state.config.read().await.clone();
    let mut rows = Vec::new();
    for (id, label) in MANAGED_AGENTS {
        rows.push(build_managed_agent_row(id, label, &cfg));
    }
    let disabled = &cfg.agent_disabled;
    for custom in &cfg.custom_agents {
        let is_disabled = disabled
            .iter()
            .any(|d| normalize_agent_key(d) == custom.id);
        let direct = PathBuf::from(&custom.command);
        let executable = if direct.is_file() {
            Some(custom.command.clone())
        } else {
            command_on_path(&custom.command)
        };
        rows.push(json!({
            "agent_type": custom.id,
            "plugin_id": Value::Null,
            "name": custom.name,
            "available": executable.is_some(),
            "enabled": !is_disabled,
            "executable": executable.or_else(|| Some(custom.command.clone())),
            "configured_model": null,
            "configured_thinking": null,
            "capabilities": Value::Null,
            "custom": true,
        }));
    }
    Ok(json!(rows))
}

fn slugify_agent_id(name: &str) -> String {
    let mut slug = String::new();
    for ch in name.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            slug.push(ch);
        } else if ch.is_whitespace() || ch == '.' {
            if !slug.ends_with('-') {
                slug.push('-');
            }
        }
    }
    slug.trim_matches('-').to_string()
}

#[tauri::command]
pub async fn herdr_add_custom_agent(
    state: State<'_, AppState>,
    name: String,
    command: String,
) -> Result<Value, String> {
    let name = name.trim().to_string();
    let command = command.trim().to_string();
    if name.is_empty() || command.is_empty() {
        return Err("名称和命令不能为空".to_string());
    }
    let mut id = slugify_agent_id(&name);
    if id.is_empty() {
        id = format!("agent-{}", now_ms() % 100_000);
    }
    {
        let mut cfg = state.config.write().await;
        if MANAGED_AGENTS.iter().any(|(known, _)| *known == id) {
            id = format!("{id}-custom");
        }
        if cfg.custom_agents.iter().any(|c| c.id == id) {
            return Err("同名 Agent 已存在".to_string());
        }
        cfg.custom_agents.push(crate::models::CustomAgent {
            id: id.clone(),
            name,
            command,
        });
        super::persist_config(&state, &cfg)?;
    }
    Ok(json!({ "ok": true, "id": id }))
}

#[tauri::command]
pub async fn herdr_remove_custom_agent(
    state: State<'_, AppState>,
    agent: String,
) -> Result<Value, String> {
    let id = normalize_agent_key(&agent);
    {
        let mut cfg = state.config.write().await;
        cfg.custom_agents.retain(|c| c.id != id);
        cfg.agent_disabled.retain(|d| normalize_agent_key(d) != id);
        super::persist_config(&state, &cfg)?;
    }
    Ok(json!({ "ok": true }))
}

fn custom_agent_command(cfg: &crate::models::HubConfig, agent: &str) -> Option<String> {
    let key = normalize_agent_key(agent);
    cfg.custom_agents
        .iter()
        .find(|c| c.id == key)
        .map(|c| c.command.clone())
}

/// Enable or disable one agent and persist the choice in config.json.
#[tauri::command]
pub async fn herdr_set_agent_enabled(
    state: State<'_, AppState>,
    agent: String,
    enabled: bool,
) -> Result<Value, String> {
    let key = normalize_agent_key(&agent);
    {
        let mut cfg = state.config.write().await;
        let canonical = crate::plugins::agents::canonical_key(&key);
        cfg.agent_disabled.retain(|d| {
            let dk = normalize_agent_key(d);
            dk != key && !(canonical.is_some() && crate::plugins::agents::canonical_key(&dk) == canonical)
        });
        if !enabled {
            cfg.agent_disabled.push(key.clone());
        }
        cfg.plugins.set_agent_plugin_enabled(&key, enabled);
        super::persist_config(&state, &cfg)?;
    }
    Ok(json!({ "ok": true, "agent": key, "enabled": enabled }))
}

fn validate_native_cli_token<'a>(value: &'a str, label: &str) -> Result<&'a str, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err(format!("{label} 无效"));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '@'))
    {
        return Err(format!("{label} 包含非法字符"));
    }
    Ok(trimmed)
}

fn validate_native_cwd(cwd: &str) -> Result<PathBuf, String> {
    let trimmed = cwd.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err("工作目录无效".to_string());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_dir() {
        return Err(format!("工作目录不存在: {trimmed}"));
    }
    Ok(path)
}

fn build_native_agent_argv(session: &AgentChatSession) -> Result<Vec<String>, String> {
    let key = normalize_agent_key(&session.agent);
    let agent = validate_native_cli_token(&key, "代理名称")?;
    let argv = match agent {
        "pi" => {
            let mut v = vec!["pi".to_string()];
            if let Some(sid) = session.agent_session_id.as_deref().filter(|s| !s.trim().is_empty()) {
                v.push("--session-id".to_string());
                v.push(validate_native_cli_token(sid, "会话 ID")?.to_string());
            }
            if let Some(m) = session.model.as_deref().filter(|s| !s.trim().is_empty()) {
                v.push("--model".to_string());
                v.push(validate_native_cli_token(m, "模型名称")?.to_string());
            }
            v
        }
        other => vec![other.to_string()],
    };
    Ok(argv)
}

/// Open the chat session's agent in a real console (pi resumes the same session).
#[tauri::command]
pub fn herdr_open_agent_native(session: AgentChatSession, _hc_path: Option<String>) -> Result<(), String> {
    let cwd = validate_native_cwd(&session.cwd)?;
    let argv = build_native_agent_argv(&session)?;
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("cmd");
        cmd.current_dir(&cwd);
        cmd.args(["/c", "start", "herdr chat", "cmd", "/k"]);
        cmd.args(&argv);
        cmd.spawn()
            .map_err(|e| format!("无法打开终端窗口: {e}"))?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (cwd, argv);
        Err("当前平台暂不支持".to_string())
    }
}

/// Stable per-room-per-member pi session id, so relay members keep context.
pub(crate) fn agent_turn_session_id_for_room(room_id: &str, agent_type: &str) -> String {
    format!("swarm-{}-{}", room_id, normalize_agent_key(agent_type))
}


/// The pi extension that bridges every pi session directly into Astrism's
/// local loopback MCP server (no direct `hc exec` bypass). Exposes all 4 tools:
/// `hub_ui_render`, `hub_list_agents`, `hub_delegate_agent`, `hub_handoff_agent`.
pub const SUBAGENT_EXTENSION_TS: &str = r#"// hub-panel MCP bridge extension (auto-generated; do not edit by hand)
import { Type } from "typebox";

export default function (pi) {
  let nextRpcId = 1;

  async function callHubMcp(toolName, args, signal) {
    const url = (process.env.HUB_PANEL_MCP_URL || "").trim();
    const token = (process.env.HUB_PANEL_MCP_TOKEN || "").trim();
    const sessionId = (process.env.HUB_PANEL_SESSION_ID || "").trim();
    if (!url || !token) {
      throw new Error("Astrism 本地 MCP 服务未注入（缺少 HUB_PANEL_MCP_URL 或 HUB_PANEL_MCP_TOKEN）");
    }
    const headers = {
      "Content-Type": "application/json",
      Authorization: `Bearer ${token}`,
    };
    if (sessionId) {
      headers["X-Hub-Session-Id"] = sessionId;
    }
    const resp = await fetch(url, {
      method: "POST",
      headers,
      body: JSON.stringify({
        jsonrpc: "2.0",
        id: nextRpcId++,
        method: "tools/call",
        params: {
          name: toolName,
          arguments: args || {},
        },
      }),
      signal,
    });
    const rawText = await resp.text();
    let payload;
    try {
      payload = rawText ? JSON.parse(rawText) : {};
    } catch {
      throw new Error(`Astrism MCP 返回了无效 JSON（HTTP ${resp.status}）`);
    }
    if (!resp.ok) {
      const msg = payload?.error?.message || `HTTP ${resp.status}`;
      throw new Error(`Astrism MCP 请求失败：${msg}`);
    }
    if (payload.error) {
      throw new Error(`Astrism MCP 错误：${payload.error.message || payload.error.code}`);
    }
    const result = payload.result || {};
    const text = Array.isArray(result.content)
      ? result.content
          .filter((item) => item && item.type === "text")
          .map((item) => String(item.text || ""))
          .join("\n")
      : "";
    if (result.isError) {
      throw new Error(text || `${toolName} 调用失败`);
    }
    return {
      content: [{ type: "text", text: text || JSON.stringify(result.structuredContent ?? { ok: true }) }],
      details: result.structuredContent ?? {},
    };
  }

  pi.registerTool({
    name: "hub_ui_render",
    label: "Hub UI Render",
    description:
      "Render an interactive native Intelligent UI component (card, metrics, table, collapse, progress, SVG bar/sparkline chart, local-state form/buttons) directly into the current Astrism chat stream. Pass either `spec` (ui-spec JSON object) or `markup` (allowlisted <ui-*> tags). Max 64 KiB.",
    parameters: Type.Object({
      title: Type.Optional(Type.String({ description: "Optional title shown above the rendered component" })),
      spec: Type.Optional(Type.Any({ description: "ui-spec JSON AST/component tree matching intelligent-ui plugin" })),
      markup: Type.Optional(Type.String({ description: "Allowlisted <ui-*> declarative markup string" })),
      session_id: Type.Optional(Type.String({ description: "Optional target session id (defaults to current session)" })),
    }),
    async execute(_toolCallId, params, signal) {
      return await callHubMcp("hub_ui_render", params, signal);
    },
  });

  pi.registerTool({
    name: "hub_list_agents",
    label: "Hub List Agents",
    description:
      "List currently enabled Astrism local agent plugins with installation status and capability declarations (permissions, thinking levels, streaming/approval support).",
    parameters: Type.Object({}),
    async execute(_toolCallId, _params, signal) {
      return await callHubMcp("hub_list_agents", {}, signal);
    },
  });

  pi.registerTool({
    name: "hub_delegate_agent",
    label: "Hub Delegate Agent",
    description:
      "Delegate one or more self-contained subtasks in parallel to enabled Astrism local agent plugins. Automatically tracked in the Swarm live panel with pause/steer/cancel intervention, returning structured JSON results.",
    parameters: Type.Object({
      goal: Type.Optional(Type.String({ description: "Optional overall collaboration goal" })),
      session_id: Type.Optional(Type.String({ description: "Optional session id (defaults to current session)" })),
      cwd: Type.Optional(Type.String({ description: "Optional absolute working directory" })),
      tasks: Type.Array(
        Type.Object({
          id: Type.Optional(Type.String({ description: "Optional short task id (e.g. t1)" })),
          agent: Type.String({ description: "Target agent key: codex | claude | pi | omp | agy | dsh" }),
          role: Type.Optional(Type.String({ description: "Role description for the subtask" })),
          task: Type.String({ description: "Complete self-contained task instruction" }),
          thinking: Type.Optional(Type.String({ description: "Optional thinking level override" })),
          permission_mode: Type.Optional(Type.String({ description: "Optional permission mode override" })),
          cwd: Type.Optional(Type.String({ description: "Optional per-task working directory" })),
        }),
        { minItems: 1, maxItems: 12 },
      ),
    }),
    async execute(_toolCallId, params, signal, onUpdate) {
      const count = Array.isArray(params?.tasks) ? params.tasks.length : 0;
      onUpdate?.({
        content: [{ type: "text", text: `已通过 Astrism MCP 发起 ${count} 个并行委派任务…` }],
        details: { count },
      });
      return await callHubMcp("hub_delegate_agent", params, signal);
    },
  });

  pi.registerTool({
    name: "hub_handoff_agent",
    label: "Hub Handoff Agent",
    description:
      "Hand off the current task and context to another specialist Astrism agent plugin. Automatically appended to the Swarm live panel handoff chain with pause/cancel controls.",
    parameters: Type.Object({
      target_agent: Type.String({ description: "Target agent key: claude | codex | pi | omp | agy | dsh" }),
      role: Type.Optional(Type.String({ description: "Specialist role for the receiving agent" })),
      reason: Type.Optional(Type.String({ description: "Reason for handing off" })),
      context: Type.String({ description: "Complete self-contained handoff context and task" }),
      thinking: Type.Optional(Type.String({ description: "Optional thinking level override" })),
      permission_mode: Type.Optional(Type.String({ description: "Optional permission mode override" })),
      session_id: Type.Optional(Type.String({ description: "Optional session id (defaults to current session)" })),
      cwd: Type.Optional(Type.String({ description: "Optional absolute working directory" })),
    }),
    async execute(_toolCallId, params, signal, onUpdate) {
      onUpdate?.({
        content: [{ type: "text", text: `已通过 Astrism MCP 移交给 ${params?.target_agent || "agent"}…` }],
        details: { target_agent: params?.target_agent },
      });
      return await callHubMcp("hub_handoff_agent", params, signal);
    },
  });
}
"#;

/// Write the subagent extension next to the app config unless already current.
pub fn ensure_subagent_extension(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建扩展目录失败: {e}"))?;
    }
    let needs_write = match std::fs::read_to_string(path) {
        Ok(existing) => existing != SUBAGENT_EXTENSION_TS,
        Err(_) => true,
    };
    if needs_write {
        std::fs::write(path, SUBAGENT_EXTENSION_TS)
            .map_err(|e| format!("写入 subagent 扩展失败: {e}"))?;
    }
    Ok(())
}

const MAX_SLASH_SCAN_FILES: usize = 128;
const MAX_SLASH_FILE_BYTES: u64 = 4 * 1024;
const MAX_SLASH_DEPTH: usize = 4;
const MAX_SLASH_DESC_CHARS: usize = 120;
const MAX_SLASH_CMD_CHARS: usize = 64;

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars > 1 {
        let clipped: String = text.chars().take(max_chars - 1).collect();
        format!("{}…", clipped.trim_end())
    } else {
        head
    }
}

fn clean_slash_token(raw: &str) -> Option<String> {
    let token = raw.trim().trim_start_matches('/').trim();
    if token.is_empty() || token.len() > MAX_SLASH_CMD_CHARS {
        return None;
    }
    if token
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '"' | '\''))
        || token.contains("..")
    {
        return None;
    }
    Some(token.to_string())
}

fn push_slash_cmd(
    commands: &mut Vec<Value>,
    seen: &mut std::collections::HashSet<String>,
    cmd: &str,
    desc: &str,
    panel: bool,
    source: &str,
    usage: Option<&str>,
) {
    let Some(token) = clean_slash_token(cmd) else {
        return;
    };
    let key = token.to_ascii_lowercase();
    if !seen.insert(key) {
        return;
    }
    let full = format!("/{token}");
    let desc = desc.split_whitespace().collect::<Vec<_>>().join(" ");
    let desc = truncate_chars(&desc, MAX_SLASH_DESC_CHARS);
    let mut entry = json!({
        "cmd": full,
        "desc": desc,
        "panel": panel,
        "source": source,
    });
    if let Some(u) = usage.filter(|s| !s.trim().is_empty()) {
        entry["usage"] = json!(u.trim());
    }
    commands.push(entry);
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        if (bytes[0] == b'"' && bytes[trimmed.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[trimmed.len() - 1] == b'\'')
        {
            return trimmed[1..trimmed.len() - 1].trim().to_string();
        }
    }
    trimmed.to_string()
}

/// Extract YAML frontmatter `name`/`description` (bounded 4 KiB text) or fall back
/// to the first non-empty body line.
fn parse_markdown_command_meta(raw: &str) -> (Option<String>, Option<String>) {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut name: Option<String> = None;
    let mut desc: Option<String> = None;
    let mut lines = text.lines().peekable();
    let mut body_lines: Vec<&str> = Vec::new();

    if matches!(lines.peek().map(|l| l.trim()), Some("---")) {
        lines.next();
        let mut block_desc: Option<Vec<String>> = None;
        let mut closed = false;
        for line in lines.by_ref() {
            let trimmed = line.trim();
            if trimmed == "---" || trimmed == "..." {
                closed = true;
                break;
            }
            if let Some(ref mut parts) = block_desc {
                if line.starts_with(' ') || line.starts_with('\t') {
                    if !trimmed.is_empty() {
                        parts.push(trimmed.to_string());
                    }
                    continue;
                }
                let joined = parts.join(" ");
                if !joined.is_empty() {
                    desc = Some(joined);
                }
                block_desc = None;
            }
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once(':') else {
                continue;
            };
            match k.trim() {
                "name" if name.is_none() => {
                    let val = unquote_yaml_scalar(v);
                    if !val.is_empty() {
                        name = Some(val);
                    }
                }
                "description" if desc.is_none() => {
                    let val = v.trim();
                    if matches!(val, ">" | ">-" | ">+" | "|" | "|-" | "|+") {
                        block_desc = Some(Vec::new());
                    } else {
                        let cleaned = unquote_yaml_scalar(val);
                        if !cleaned.is_empty() {
                            desc = Some(cleaned);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(parts) = block_desc {
            let joined = parts.join(" ");
            if desc.is_none() && !joined.is_empty() {
                desc = Some(joined);
            }
        }
        if closed {
            body_lines.extend(lines);
        }
    } else {
        body_lines.extend(lines);
    }

    if desc.is_none() {
        desc = body_lines
            .into_iter()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| l.trim_start_matches('#').trim())
            .find(|l| !l.is_empty())
            .map(str::to_string);
    }

    (name, desc)
}

fn read_bounded_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn is_within_root(root_canon: &Path, candidate: &Path) -> bool {
    candidate
        .canonicalize()
        .is_ok_and(|resolved| resolved.starts_with(root_canon))
}

fn scan_markdown_commands(
    root: &Path,
    budget: &mut usize,
    commands: &mut Vec<Value>,
    seen: &mut std::collections::HashSet<String>,
) {
    if *budget == 0 || !root.is_dir() {
        return;
    }
    let Ok(root_meta) = std::fs::symlink_metadata(root) else {
        return;
    };
    if root_meta.file_type().is_symlink() {
        return;
    }
    let Ok(root_canon) = root.canonicalize() else {
        return;
    };

    fn walk(
        dir: &Path,
        root_canon: &Path,
        rel_parts: &mut Vec<String>,
        depth: usize,
        budget: &mut usize,
        commands: &mut Vec<Value>,
        seen: &mut std::collections::HashSet<String>,
    ) {
        if *budget == 0 || depth > MAX_SLASH_DEPTH {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if *budget == 0 {
                break;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if let Some(seg) = path.file_name().and_then(|s| s.to_str()) {
                    rel_parts.push(seg.to_string());
                    walk(&path, root_canon, rel_parts, depth + 1, budget, commands, seen);
                    rel_parts.pop();
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let is_md = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"));
            if !is_md || !is_within_root(root_canon, &path) {
                continue;
            }
            *budget = budget.saturating_sub(1);
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let mut parts = rel_parts.clone();
            parts.push(stem.to_string());
            let fallback_name = parts.join(":");
            let (fm_name, fm_desc) = read_bounded_utf8(&path, MAX_SLASH_FILE_BYTES)
                .map(|text| parse_markdown_command_meta(&text))
                .unwrap_or((None, None));
            let cmd = if rel_parts.is_empty() {
                fm_name
                    .as_deref()
                    .and_then(clean_slash_token)
                    .unwrap_or(fallback_name)
            } else {
                fallback_name
            };
            let desc = fm_desc.unwrap_or_else(|| "自定义命令".to_string());
            push_slash_cmd(commands, seen, &cmd, &desc, false, "command", None);
        }
    }

    let mut rel_parts = Vec::new();
    walk(root, &root_canon, &mut rel_parts, 0, budget, commands, seen);
}

fn scan_skill_dirs(
    root: &Path,
    budget: &mut usize,
    commands: &mut Vec<Value>,
    seen: &mut std::collections::HashSet<String>,
) {
    if *budget == 0 || !root.is_dir() {
        return;
    }
    let Ok(root_meta) = std::fs::symlink_metadata(root) else {
        return;
    };
    if root_meta.file_type().is_symlink() {
        return;
    }
    let Ok(root_canon) = root.canonicalize() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for dir in paths {
        if *budget == 0 {
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            continue;
        }
        let skill_file = dir.join("SKILL.md");
        let Ok(skill_meta) = std::fs::symlink_metadata(&skill_file) else {
            continue;
        };
        if skill_meta.file_type().is_symlink() || !skill_meta.file_type().is_file() {
            continue;
        }
        if !is_within_root(&root_canon, &skill_file) {
            continue;
        }
        *budget = budget.saturating_sub(1);
        let Some(dir_name) = dir.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let (fm_name, fm_desc) = read_bounded_utf8(&skill_file, MAX_SLASH_FILE_BYTES)
            .map(|text| parse_markdown_command_meta(&text))
            .unwrap_or((None, None));
        let cmd = fm_name
            .as_deref()
            .and_then(clean_slash_token)
            .unwrap_or_else(|| dir_name.to_string());
        let desc = fm_desc.unwrap_or_else(|| "技能".to_string());
        push_slash_cmd(commands, seen, &cmd, &desc, false, "skill", None);
    }
}

fn validate_slash_cwd(cwd: Option<&str>) -> Option<PathBuf> {
    let raw = cwd?.trim();
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    let path = PathBuf::from(raw);
    path.is_dir().then_some(path)
}

fn collect_agent_slash_commands(
    key: &str,
    home: &Path,
    claude_dir: Option<&Path>,
    codex_dir: Option<&Path>,
    pi_doc: Option<&str>,
    cwd: Option<&Path>,
) -> Vec<Value> {
    let mut commands = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for (cmd, desc) in [
        ("/model", "切换模型（面板处理）"),
        ("/thinking", "设置思考强度（面板处理）"),
        ("/new", "新建会话（面板处理）"),
    ] {
        push_slash_cmd(&mut commands, &mut seen, cmd, desc, true, "panel", None);
    }

    let mut budget = MAX_SLASH_SCAN_FILES;
    match key {
        "claude" => {
            for (cmd, desc) in [
                ("/compact", "压缩当前对话上下文"),
                ("/clear", "清空当前对话历史"),
                ("/cost", "查看当前会话 Token 与费用"),
                ("/doctor", "诊断 Claude Code 环境与安装状态"),
                ("/init", "为项目生成 CLAUDE.md"),
                ("/memory", "编辑项目或用户记忆文件"),
                ("/review", "审查当前 PR 或代码变更"),
                ("/status", "查看会话、账户与连接状态"),
                ("/permissions", "查看或管理权限规则"),
                ("/mcp", "管理 MCP 服务器与连接状态"),
                ("/plan", "进入或切换规划模式"),
            ] {
                push_slash_cmd(&mut commands, &mut seen, cmd, desc, false, "builtin", None);
            }
            let base = claude_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join(".claude"));
            scan_markdown_commands(&base.join("commands"), &mut budget, &mut commands, &mut seen);
            scan_skill_dirs(&base.join("skills"), &mut budget, &mut commands, &mut seen);
            if let Some(project) = cwd {
                let local = project.join(".claude");
                scan_markdown_commands(&local.join("commands"), &mut budget, &mut commands, &mut seen);
                scan_skill_dirs(&local.join("skills"), &mut budget, &mut commands, &mut seen);
            }
        }
        "codex" => {
            for (cmd, desc) in [
                ("/compact", "压缩当前对话上下文"),
                ("/diff", "查看当前 Git 变更差异"),
                ("/review", "审查代码变更"),
                ("/init", "为项目生成 AGENTS.md"),
                ("/status", "查看会话与模型状态"),
                ("/mention", "引用文件或目录"),
                ("/approvals", "管理命令审批策略"),
                ("/mcp", "查看已配置的 MCP 服务器"),
            ] {
                push_slash_cmd(&mut commands, &mut seen, cmd, desc, false, "builtin", None);
            }
            let base = codex_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join(".codex"));
            scan_markdown_commands(&base.join("prompts"), &mut budget, &mut commands, &mut seen);
            scan_skill_dirs(&base.join("skills"), &mut budget, &mut commands, &mut seen);
            if let Some(project) = cwd {
                scan_skill_dirs(&project.join(".codex").join("skills"), &mut budget, &mut commands, &mut seen);
            }
        }
        "omp" => {
            for (cmd, desc) in [
                ("/compact", "压缩当前对话上下文"),
                ("/plan", "进入或切换规划模式"),
                ("/prewalk", "执行变更前检查"),
                ("/review", "审查当前代码变更"),
                ("/status", "查看会话与模型状态"),
                ("/clear", "清空当前对话历史"),
                ("/checkpoint", "创建会话检查点"),
                ("/rewind", "回退到先前检查点"),
            ] {
                push_slash_cmd(&mut commands, &mut seen, cmd, desc, false, "builtin", None);
            }
            let base = home.join(".omp").join("agent");
            scan_markdown_commands(&base.join("commands"), &mut budget, &mut commands, &mut seen);
            scan_skill_dirs(&base.join("skills"), &mut budget, &mut commands, &mut seen);
            if let Some(project) = cwd {
                scan_skill_dirs(&project.join(".omp").join("skills"), &mut budget, &mut commands, &mut seen);
            }
        }
        "pi" => {
            if let Some(doc) = pi_doc {
                for line in doc.lines() {
                    let trimmed = line.trim();
                    if !trimmed.starts_with("| `/") {
                        continue;
                    }
                    let cells: Vec<&str> = trimmed.split('|').map(str::trim).collect();
                    if cells.len() < 3 {
                        continue;
                    }
                    let cmd = cells[1].trim_matches('`');
                    let desc = cells[2];
                    if cmd.is_empty() || desc.is_empty() || desc.starts_with('-') {
                        continue;
                    }
                    let cmd_name = cmd.split(' ').next().unwrap_or(cmd);
                    push_slash_cmd(&mut commands, &mut seen, cmd_name, desc, false, "builtin", Some(cmd));
                }
            }
            let base = home.join(".pi").join("agent");
            scan_markdown_commands(&base.join("commands"), &mut budget, &mut commands, &mut seen);
            scan_skill_dirs(&base.join("skills"), &mut budget, &mut commands, &mut seen);
        }
        "agy" | "antigravity" => {
            for (cmd, desc) in [
                ("/compact", "压缩当前对话上下文"),
                ("/status", "查看会话与模型状态"),
                ("/clear", "清空当前对话历史"),
                ("/review", "审查代码变更"),
                ("/plan", "进入或切换规划模式"),
            ] {
                push_slash_cmd(&mut commands, &mut seen, cmd, desc, false, "builtin", None);
            }
            scan_skill_dirs(
                &home.join(".gemini").join("config").join("skills"),
                &mut budget,
                &mut commands,
                &mut seen,
            );
        }
        "dsh" => {
            for (cmd, desc) in [
                ("/compact", "压缩当前对话上下文"),
                ("/status", "查看会话与模型状态"),
                ("/clear", "清空当前对话历史"),
                ("/review", "审查代码变更"),
                ("/plan", "进入或切换规划模式"),
            ] {
                push_slash_cmd(&mut commands, &mut seen, cmd, desc, false, "builtin", None);
            }
            scan_markdown_commands(
                &home.join(".dsh").join("commands"),
                &mut budget,
                &mut commands,
                &mut seen,
            );
        }
        _ => {}
    }

    commands
}

/// Slash commands and skills for each agent, plus the commands handled locally
/// by the panel. `cwd` is optional for backward compatibility.
#[tauri::command]
pub async fn herdr_agent_slash_commands(
    _state: State<'_, AppState>,
    agent: String,
    cwd: Option<String>,
) -> Result<Value, String> {
    let key = normalize_agent_key(&agent);
    let commands = tokio::task::spawn_blocking(move || {
        let home = home_dir_path();
        let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let codex_dir = super::agents::codex::home();
        let pi_doc = if key == "pi" {
            pi_cli_entry().and_then(|entry| {
                // The npm package ships the reference next to cli.js
                // (dist/bundle/slash-commands.md); fall back to pkg-root docs/.
                let bundle_dir = Path::new(&entry).parent()?.to_path_buf();
                let beside = bundle_dir.join("slash-commands.md");
                if beside.is_file() {
                    return std::fs::read_to_string(beside).ok();
                }
                let pkg = bundle_dir.parent()?.parent()?.to_path_buf();
                std::fs::read_to_string(pkg.join("docs").join("slash-commands.md")).ok()
            })
        } else {
            None
        };
        let cwd_path = validate_slash_cwd(cwd.as_deref());
        collect_agent_slash_commands(
            &key,
            &home,
            claude_dir.as_deref(),
            codex_dir.as_deref(),
            pi_doc.as_deref(),
            cwd_path.as_deref(),
        )
    })
    .await
    .map_err(|e| format!("读取斜杠命令失败: {e}"))?;
    Ok(json!(commands))
}

const MAX_MENTION_FILE_BYTES: u64 = 256 * 1024;

fn clean_mention_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 80 {
        return None;
    }
    if trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_string())
}

fn push_mention(
    items: &mut Vec<Value>,
    seen: &mut std::collections::HashSet<String>,
    id: &str,
    label: &str,
    kind: &str,
    desc: &str,
    source: &str,
) {
    let Some(clean_id) = clean_mention_id(id) else {
        return;
    };
    let dedup = clean_id.to_ascii_lowercase();
    if !seen.insert(dedup) {
        return;
    }
    let clean_label = if label.trim().is_empty() {
        clean_id.clone()
    } else {
        label.trim().to_string()
    };
    let clean_desc = desc.split_whitespace().collect::<Vec<_>>().join(" ");
    items.push(json!({
        "id": clean_id,
        "label": clean_label,
        "kind": kind,
        "desc": truncate_chars(&clean_desc, MAX_SLASH_DESC_CHARS),
        "source": source,
    }));
}

fn read_bounded_json(path: &Path) -> Option<Value> {
    let text = read_bounded_utf8(path, MAX_MENTION_FILE_BYTES)?;
    serde_json::from_str(&text).ok()
}

fn add_json_object_keys(
    val: Option<&Value>,
    kind: &str,
    desc: &str,
    source: &str,
    only_truthy: bool,
    budget: &mut usize,
    items: &mut Vec<Value>,
    seen: &mut std::collections::HashSet<String>,
) {
    let Some(obj) = val.and_then(Value::as_object) else {
        return;
    };
    let mut keys: Vec<&String> = obj.keys().collect();
    keys.sort();
    for k in keys {
        if *budget == 0 {
            break;
        }
        let v = &obj[k];
        if only_truthy && v.as_bool() == Some(false) {
            continue;
        }
        let label = k.split('@').next().unwrap_or(k).trim();
        let entry_desc = v
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(desc);
        *budget = budget.saturating_sub(1);
        push_mention(items, seen, k, label, kind, entry_desc, source);
    }
}

fn package_display_name(raw: &str) -> String {
    let stripped = raw
        .trim()
        .trim_start_matches("npm:")
        .trim_start_matches("git:")
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let no_frag = stripped.split('#').next().unwrap_or(stripped);
    let trimmed = no_frag.trim_end_matches('/').trim_end_matches(".git");
    if trimmed.starts_with('@') {
        // Scoped npm package like @scope/pkg or @scope/pkg@1.2.3
        let parts: Vec<&str> = trimmed.split('/').collect();
        if parts.len() >= 2 {
            let pkg = parts[1].split('@').next().unwrap_or(parts[1]);
            return format!("{}/{}", parts[0], pkg);
        }
    }
    if let Some(last) = trimmed.rsplit(['/', '\\']).next() {
        let base = last.split('@').next().unwrap_or(last);
        if !base.is_empty() {
            return Path::new(base)
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty() && (base.ends_with(".js") || base.ends_with(".ts") || base.ends_with(".mjs") || base.ends_with(".cjs")))
                .unwrap_or(base)
                .to_string();
        }
    }
    trimmed.to_string()
}

fn scan_mention_entries(
    root: &Path,
    kind: &str,
    default_desc: &str,
    source: &str,
    include_files: bool,
    skip_dirs: &[&str],
    budget: &mut usize,
    items: &mut Vec<Value>,
    seen: &mut std::collections::HashSet<String>,
) {
    if *budget == 0 || !root.is_dir() {
        return;
    }
    let Ok(root_meta) = std::fs::symlink_metadata(root) else {
        return;
    };
    if root_meta.file_type().is_symlink() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if *budget == 0 {
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if fname.starts_with('.') {
            continue;
        }
        if ft.is_dir() {
            if skip_dirs.iter().any(|s| s.eq_ignore_ascii_case(fname)) {
                continue;
            }
            *budget = budget.saturating_sub(1);
            push_mention(items, seen, fname, fname, kind, default_desc, source);
        } else if include_files && ft.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(ext.as_str(), "ts" | "js" | "mjs" | "cjs" | "json") {
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(fname);
                *budget = budget.saturating_sub(1);
                push_mention(items, seen, stem, stem, kind, default_desc, source);
            }
        }
    }
}

fn scan_mention_skills(
    root: &Path,
    source: &str,
    budget: &mut usize,
    items: &mut Vec<Value>,
    seen: &mut std::collections::HashSet<String>,
) {
    let mut tmp = Vec::new();
    let mut local_seen = std::collections::HashSet::new();
    scan_skill_dirs(root, budget, &mut tmp, &mut local_seen);
    for entry in tmp {
        let Some(raw_cmd) = entry["cmd"].as_str() else {
            continue;
        };
        let id = raw_cmd.trim_start_matches('/');
        let desc = entry["desc"].as_str().unwrap_or("技能");
        push_mention(items, seen, id, id, "skill", desc, source);
    }
}

fn parse_toml_section_name(header: &str, prefix: &str) -> Option<(String, bool)> {
    let inner = header
        .strip_prefix('[')?
        .strip_suffix(']')?
        .trim();
    let rest = inner.strip_prefix(prefix)?;
    let (name, is_subtable) = if let Some(quoted) = rest.strip_prefix('"') {
        let end = quoted.find('"')?;
        let name = quoted[..end].trim();
        let after = quoted[end + 1..].trim();
        (name, !after.is_empty())
    } else if let Some(quoted) = rest.strip_prefix('\'') {
        let end = quoted.find('\'')?;
        let name = quoted[..end].trim();
        let after = quoted[end + 1..].trim();
        (name, !after.is_empty())
    } else {
        match rest.split_once('.') {
            Some((name, _)) => (name.trim(), true),
            None => (rest.trim(), false),
        }
    };
    (!name.is_empty()).then_some((name.to_string(), is_subtable))
}

fn parse_codex_toml_mentions(
    content: &str,
    budget: &mut usize,
    items: &mut Vec<Value>,
    seen: &mut std::collections::HashSet<String>,
) {
    let mut pending: Option<(String, &'static str, bool)> = None; // (name, kind, enabled)
    let flush = |pending: &mut Option<(String, &'static str, bool)>,
                 budget: &mut usize,
                 items: &mut Vec<Value>,
                 seen: &mut std::collections::HashSet<String>| {
        if let Some((name, kind, enabled)) = pending.take() {
            if enabled && *budget > 0 {
                let desc = if kind == "mcp" {
                    "Codex MCP 服务"
                } else {
                    "Codex 插件"
                };
                *budget = budget.saturating_sub(1);
                push_mention(items, seen, &name, &name, kind, desc, "codex:config");
            }
        }
    };

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            flush(&mut pending, budget, items, seen);
            if let Some((name, is_sub)) = parse_toml_section_name(trimmed, "mcp_servers.") {
                if !is_sub {
                    pending = Some((name, "mcp", true));
                }
            } else if let Some((name, is_sub)) = parse_toml_section_name(trimmed, "plugins.") {
                if !is_sub {
                    pending = Some((name, "plugin", true));
                }
            }
            continue;
        }
        if let Some((_, _, ref mut enabled)) = pending {
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim() == "enabled" {
                    let val = v.split('#').next().unwrap_or(v).trim();
                    if val == "false" {
                        *enabled = false;
                    }
                }
            }
        }
    }
    flush(&mut pending, budget, items, seen);
}

fn parse_omp_yaml_mentions(
    content: &str,
    budget: &mut usize,
    items: &mut Vec<Value>,
    seen: &mut std::collections::HashSet<String>,
) {
    let mut section: Option<(&'static str, usize)> = None;
    for line in content.lines() {
        if *budget == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        if let Some((_, base_indent)) = section {
            if indent <= base_indent {
                section = None;
            }
        }
        if section.is_none() {
            if let Some((k, _)) = trimmed.split_once(':') {
                let kind = match k.trim() {
                    "mcp" | "mcpServers" | "mcp_servers" => Some("mcp"),
                    "plugins" => Some("plugin"),
                    "extensions" => Some("extension"),
                    _ => None,
                };
                if let Some(k) = kind {
                    section = Some((k, indent));
                }
            }
            continue;
        }
        if let Some((kind, base_indent)) = section {
            // Only read direct children of the section (not nested env/args keys).
            let entry = if let Some(rest) = trimmed.strip_prefix('-') {
                let val = unquote_yaml_scalar(rest);
                (!val.is_empty()).then_some(val)
            } else if indent == base_indent + 2 || indent == base_indent + 4 {
                trimmed
                    .split_once(':')
                    .map(|(k, _)| unquote_yaml_scalar(k))
                    .filter(|k| !k.is_empty() && !k.contains(' '))
            } else {
                None
            };
            if let Some(name) = entry {
                let desc = match kind {
                    "mcp" => "OMP MCP 服务",
                    "extension" => "OMP 扩展",
                    _ => "OMP 插件",
                };
                *budget = budget.saturating_sub(1);
                push_mention(items, seen, &name, &name, kind, desc, "omp:config");
            }
        }
    }
}

fn collect_agent_mentions(
    key: &str,
    home: &Path,
    claude_dir: Option<&Path>,
    codex_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Value {
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut budget = MAX_SLASH_SCAN_FILES;

    match key {
        "claude" => {
            let base = claude_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join(".claude"));
            if let Some(settings) = read_bounded_json(&base.join("settings.json")) {
                add_json_object_keys(
                    settings.get("enabledPlugins"),
                    "plugin",
                    "Claude 插件",
                    "claude:settings",
                    true,
                    &mut budget,
                    &mut items,
                    &mut seen,
                );
                add_json_object_keys(
                    settings.get("mcpServers"),
                    "mcp",
                    "Claude MCP 服务",
                    "claude:settings",
                    false,
                    &mut budget,
                    &mut items,
                    &mut seen,
                );
            }
            if let Some(cfg) = read_bounded_json(&home.join(".claude.json")) {
                add_json_object_keys(
                    cfg.get("mcpServers"),
                    "mcp",
                    "Claude MCP 服务",
                    "claude:config",
                    false,
                    &mut budget,
                    &mut items,
                    &mut seen,
                );
            }
            if let Some(project) = cwd {
                if let Some(mcp) = read_bounded_json(&project.join(".mcp.json")) {
                    add_json_object_keys(
                        mcp.get("mcpServers"),
                        "mcp",
                        "项目 MCP 服务",
                        "project:.mcp.json",
                        false,
                        &mut budget,
                        &mut items,
                        &mut seen,
                    );
                }
            }
            let plugins_dir = base.join("plugins");
            if let Some(installed) = read_bounded_json(&plugins_dir.join("installed_plugins.json")) {
                let target = installed.get("plugins").unwrap_or(&installed);
                match target {
                    Value::Object(_) => add_json_object_keys(
                        Some(target),
                        "plugin",
                        "Claude 已装插件",
                        "claude:plugins",
                        false,
                        &mut budget,
                        &mut items,
                        &mut seen,
                    ),
                    Value::Array(arr) => {
                        for entry in arr {
                            if budget == 0 {
                                break;
                            }
                            let id = entry
                                .as_str()
                                .or_else(|| entry["id"].as_str())
                                .or_else(|| entry["name"].as_str());
                            if let Some(name) = id {
                                let label = name.split('@').next().unwrap_or(name);
                                budget = budget.saturating_sub(1);
                                push_mention(&mut items, &mut seen, name, label, "plugin", "Claude 已装插件", "claude:plugins");
                            }
                        }
                    }
                    _ => {}
                }
            }
            scan_mention_entries(
                &plugins_dir,
                "plugin",
                "Claude 插件",
                "claude:plugins",
                false,
                &["cache", "marketplaces", "node_modules"],
                &mut budget,
                &mut items,
                &mut seen,
            );
            scan_mention_skills(&base.join("skills"), "claude:skills", &mut budget, &mut items, &mut seen);
            if let Some(project) = cwd {
                scan_mention_skills(
                    &project.join(".claude").join("skills"),
                    "project:claude",
                    &mut budget,
                    &mut items,
                    &mut seen,
                );
            }
        }
        "codex" => {
            let base = codex_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join(".codex"));
            if let Some(toml) = read_bounded_utf8(&base.join("config.toml"), MAX_MENTION_FILE_BYTES) {
                parse_codex_toml_mentions(&toml, &mut budget, &mut items, &mut seen);
            }
            scan_mention_skills(&base.join("skills"), "codex:skills", &mut budget, &mut items, &mut seen);
            if let Some(project) = cwd {
                scan_mention_skills(
                    &project.join(".codex").join("skills"),
                    "project:codex",
                    &mut budget,
                    &mut items,
                    &mut seen,
                );
            }
        }
        "omp" => {
            let base = home.join(".omp").join("agent");
            scan_mention_entries(
                &base.join("plugins"),
                "plugin",
                "OMP 插件",
                "omp:plugins",
                true,
                &["node_modules"],
                &mut budget,
                &mut items,
                &mut seen,
            );
            scan_mention_entries(
                &base.join("extensions"),
                "extension",
                "OMP 扩展",
                "omp:extensions",
                true,
                &["node_modules"],
                &mut budget,
                &mut items,
                &mut seen,
            );
            if let Some(mcp) = read_bounded_json(&base.join("mcp.json")) {
                let target = mcp.get("mcpServers").unwrap_or(&mcp);
                add_json_object_keys(
                    Some(target),
                    "mcp",
                    "OMP MCP 服务",
                    "omp:mcp",
                    false,
                    &mut budget,
                    &mut items,
                    &mut seen,
                );
            }
            for name in ["config.yml", "config.yaml"] {
                if let Some(yml) = read_bounded_utf8(&base.join(name), MAX_MENTION_FILE_BYTES) {
                    parse_omp_yaml_mentions(&yml, &mut budget, &mut items, &mut seen);
                }
            }
            scan_mention_skills(&base.join("skills"), "omp:skills", &mut budget, &mut items, &mut seen);
            if let Some(project) = cwd {
                scan_mention_skills(
                    &project.join(".omp").join("skills"),
                    "project:omp",
                    &mut budget,
                    &mut items,
                    &mut seen,
                );
            }
        }
        "pi" => {
            let base = home.join(".pi").join("agent");
            if let Some(settings) = read_bounded_json(&base.join("settings.json")) {
                for (field, kind, desc) in [
                    ("packages", "plugin", "Pi 插件包"),
                    ("extensions", "extension", "Pi 扩展"),
                ] {
                    if let Some(arr) = settings.get(field).and_then(Value::as_array) {
                        for entry in arr {
                            if budget == 0 {
                                break;
                            }
                            let raw = entry
                                .as_str()
                                .or_else(|| entry["source"].as_str())
                                .or_else(|| entry["name"].as_str());
                            if let Some(spec) = raw {
                                let name = package_display_name(spec);
                                if !name.is_empty() {
                                    budget = budget.saturating_sub(1);
                                    push_mention(&mut items, &mut seen, &name, &name, kind, desc, "pi:settings");
                                }
                            }
                        }
                    }
                }
            }
            scan_mention_entries(
                &base.join("extensions"),
                "extension",
                "Pi 扩展",
                "pi:extensions",
                true,
                &["node_modules"],
                &mut budget,
                &mut items,
                &mut seen,
            );
            scan_mention_skills(&base.join("skills"), "pi:skills", &mut budget, &mut items, &mut seen);
        }
        "agy" | "antigravity" => {
            let base = home.join(".gemini").join("config");
            scan_mention_entries(
                &base.join("plugins"),
                "plugin",
                "AGY 插件",
                "agy:plugins",
                false,
                &["node_modules"],
                &mut budget,
                &mut items,
                &mut seen,
            );
            scan_mention_skills(&base.join("skills"), "agy:skills", &mut budget, &mut items, &mut seen);
        }
        "dsh" => {
            let base = home.join(".dsh");
            scan_mention_entries(
                &base.join("plugins"),
                "plugin",
                "DSH 插件",
                "dsh:plugins",
                true,
                &["node_modules"],
                &mut budget,
                &mut items,
                &mut seen,
            );
            for fname in ["config.json", "settings.json"] {
                if let Some(cfg) = read_bounded_json(&base.join(fname)) {
                    match cfg.get("plugins") {
                        Some(Value::Object(_)) => add_json_object_keys(
                            cfg.get("plugins"),
                            "plugin",
                            "DSH 插件",
                            "dsh:config",
                            true,
                            &mut budget,
                            &mut items,
                            &mut seen,
                        ),
                        Some(Value::Array(arr)) => {
                            for entry in arr {
                                if budget == 0 {
                                    break;
                                }
                                let raw = entry.as_str().or_else(|| entry["name"].as_str());
                                if let Some(name) = raw {
                                    budget = budget.saturating_sub(1);
                                    push_mention(&mut items, &mut seen, name, name, "plugin", "DSH 插件", "dsh:config");
                                }
                            }
                        }
                        _ => {}
                    }
                    add_json_object_keys(
                        cfg.get("mcpServers"),
                        "mcp",
                        "DSH MCP 服务",
                        "dsh:config",
                        false,
                        &mut budget,
                        &mut items,
                        &mut seen,
                    );
                }
            }
        }
        _ => {}
    }

    json!({
        "agent": key,
        "items": items,
    })
}

/// Read-only list of real installed plugins, MCP servers, extensions and skills
/// for the given agent, used to populate the `@` mention menu.
#[tauri::command]
pub async fn herdr_agent_mentions(
    _state: State<'_, AppState>,
    agent: String,
    cwd: Option<String>,
) -> Result<Value, String> {
    let key = normalize_agent_key(&agent);
    tokio::task::spawn_blocking(move || {
        let home = home_dir_path();
        let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let codex_dir = super::agents::codex::home();
        let cwd_path = validate_slash_cwd(cwd.as_deref());
        collect_agent_mentions(
            &key,
            &home,
            claude_dir.as_deref(),
            codex_dir.as_deref(),
            cwd_path.as_deref(),
        )
    })
    .await
    .map_err(|e| format!("读取提及列表失败: {e}"))
}

// ---------------------------------------------------------------- commands --

#[tauri::command]
pub async fn herdr_status(state: State<'_, AppState>) -> Result<Value, String> {
    let res = herdr_request(&state, "server.status", json!({}), Duration::from_secs(4)).await?;
    if !res.is_object() {
        return Err("herdr 心跳响应格式无效".to_string());
    }
    Ok(json!({
        "online": true,
        "version": res["version"],
        "core_name": res["core"]["name"],
        "live": res["live"],
        "finished": res["finished"],
    }))
}

#[tauri::command]
pub async fn herdr_list_terminals(
    state: State<'_, AppState>,
    all: Option<bool>,
) -> Result<Vec<HerdrSession>, String> {
    let include_finished = all.unwrap_or(false);
    let facts = list_terminal_facts(&state, include_finished).await?;
    Ok(facts.iter().map(session_from_terminal).collect())
}

#[tauri::command]
pub async fn herdr_get_conversation(
    state: State<'_, AppState>,
    terminal: String,
) -> Result<HerdrConversationDetail, String> {
    let tid = validate_terminal_id(&terminal)?;
    let res = herdr_request(
        &state,
        "terminal.read",
        json!({"terminal": tid, "lines": 500}),
        Duration::from_secs(15),
    )
    .await?;
    let text = res["text"].as_str().unwrap_or_default().to_string();
    let terminals = list_terminal_facts(&state, true).await?;
    let term = terminals
        .iter()
        .find(|t| t["address"].as_str() == Some(tid))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let session = session_from_terminal(&term);
    Ok(HerdrConversationDetail {
        id: session.id.clone(),
        title: session.title.clone(),
        agent_type: session.agent.clone(),
        model: session.model.clone(),
        total_turns: 1,
        turns: vec![HerdrTurn {
            id: format!("turn-{}", now_ms()),
            role: "assistant".to_string(),
            timestamp: session.updated_at.clone(),
            blocks: vec![HerdrTurnBlock {
                block_type: "text".to_string(),
                text: Some(if text.trim().is_empty() {
                    "（终端暂无输出）".to_string()
                } else {
                    text
                }),
                tool_use_id: None,
                tool_name: None,
                input_preview: None,
                output_preview: None,
                is_error: false,
            }],
        }],
    })
}

#[tauri::command]
pub async fn herdr_get_transcript(
    state: State<'_, AppState>,
    terminal: String,
) -> Result<Value, String> {
    let tid = validate_terminal_id(&terminal)?;
    let term = herdr_request(
        &state,
        "terminal.get",
        json!({"terminal": tid}),
        Duration::from_secs(10),
    )
    .await?;
    let session = session_from_terminal(&term);
    let agent = super::transcripts::agent_key_for_terminal(&term);
    let created_ms = term["created_ms"].as_u64().unwrap_or_else(now_ms);
    let state_word = term["status"]["state"].as_str();
    match super::transcripts::load_detail(
        &agent,
        &session.project,
        created_ms,
        &session.title,
        state_word,
    ) {
        Some(transcript) => Ok(json!({
            "available": true,
            "source": transcript.source,
            "session_id": transcript.session_id,
            "path": transcript.path.to_string_lossy(),
            "activity": transcript.activity,
            "detail": transcript.detail,
        })),
        None => Ok(json!({
            "available": false,
            "agent": agent,
            "activity": "",
            "reason": if agent.is_empty() {
                "该终端不是可识别的 agent"
            } else {
                "未找到该 agent 的转录文件"
            },
        })),
    }
}

/// Activity for every live agent pane: needs_input / working / done.
#[tauri::command]
pub async fn herdr_activity_scan(state: State<'_, AppState>) -> Result<Value, String> {
    let facts = list_terminal_facts(&state, false).await?;
    let mut rows = Vec::new();
    for term in facts {
        let agent = super::transcripts::agent_key_for_terminal(&term);
        if agent.is_empty() {
            continue;
        }
        let session = session_from_terminal(&term);
        let created_ms = term["created_ms"].as_u64().unwrap_or_else(now_ms);
        let state_word = term["status"]["state"].as_str();
        if let Some((activity, session_id)) = super::transcripts::load_activity(
            &agent,
            &session.project,
            created_ms,
            state_word,
        ) {
            rows.push(json!({
                "terminal": session.id,
                "agent": agent,
                "activity": activity,
                "session_id": session_id,
                "model": session.model,
            }));
        }
    }
    Ok(json!(rows))
}

/// Alma-style notifications: poll pane transcripts and announce the
/// transitions that need a human (blocked on a question, turn finished).
pub async fn activity_notify_loop(app: AppHandle) {
    use tauri_plugin_notification::NotificationExt;
    let mut last: HashMap<String, String> = HashMap::new();
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let state = app.state::<AppState>();
        let Ok(facts) = list_terminal_facts(&state, false).await else {
            continue;
        };
        for term in facts {
            let agent = super::transcripts::agent_key_for_terminal(&term);
            if agent.is_empty() {
                continue;
            }
            let session = session_from_terminal(&term);
            let created_ms = term["created_ms"].as_u64().unwrap_or_else(now_ms);
            let state_word = term["status"]["state"].as_str();
            let Some((activity, _)) = super::transcripts::load_activity(
                &agent,
                &session.project,
                created_ms,
                state_word,
            ) else {
                continue;
            };
            let previous = last.insert(session.id.clone(), activity.clone());
            if previous.as_deref() == Some(activity.as_str()) {
                continue;
            }
            let title = match activity.as_str() {
                "needs_input" => "Agent 等待你的输入",
                "done" => "Agent 已完成",
                _ => continue,
            };
            let body = format!("{} · {}", session.title, session.project);
            let _ = app.notification().builder().title(title).body(body).show();
            let _ = app.emit(
                "herdr-activity",
                json!({"terminal": session.id, "activity": activity}),
            );
        }
    }
}

/// Every past conversation found in the installed agents' session stores.
#[tauri::command]
pub async fn herdr_list_agent_sessions(
    app: AppHandle,
    agent: Option<String>,
    limit: Option<u32>,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let rows = super::transcripts::list_managed_history(agent.as_deref(), limit.unwrap_or(0) as usize, |rows| {
            let state = app.state::<AppState>();
            let mut chats = state.agent_sessions.blocking_write();
            super::transcripts::link_managed(rows, &mut chats);
        });
        serde_json::to_value(rows).map_err(|e| format!("序列化历史会话失败: {e}"))
    }).await.map_err(|e|format!("读取历史失败：{e}"))?
}

#[tauri::command]
pub async fn herdr_message_pages(
    requests: Vec<super::transcripts::message_pages::Request>,
    query: Option<String>,
) -> Result<Vec<super::transcripts::message_pages::Page>, String> {
    tauri::async_runtime::spawn_blocking(move || super::transcripts::message_pages::load(requests, query))
        .await.map_err(|e| format!("读取对话正文失败：{e}"))?
}

fn history_response(
    result: Option<(super::transcripts::PaneTranscript, super::transcripts::HistoryPage)>,
) -> Value {
    let Some((transcript, page)) = result else {
        return json!({"available": false, "reason": "未找到匹配的历史转录或记录已发生变化"});
    };
    json!({
        "available": true,
        "source": transcript.source,
        "session_id": transcript.session_id,
        "path": transcript.path.to_string_lossy(),
        "activity": transcript.activity,
        "detail": transcript.detail,
        "page": page,
    })
}

#[tauri::command]
pub async fn herdr_get_agent_session(
    path: String,
    limit: Option<usize>,
    snapshot_end: Option<u64>,
) -> Result<Value, String> {
    let path_buf = PathBuf::from(&path);
    if super::transcripts::session_agent_for_path(&path_buf).is_none() {
        return Err("只能读取 agent 会话目录下的转录文件".to_string());
    }
    tauri::async_runtime::spawn_blocking(move || {
        history_response(super::transcripts::load_session_path(&path_buf, limit, snapshot_end))
    }).await.map_err(|e| format!("读取历史失败：{e}"))
}

/// Continue a stored agent session from its transcript file (past-conversation chat).
#[tauri::command]
pub async fn herdr_continue_agent_session(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    prompt: String,
    model: Option<String>,
    thinking: Option<String>,
    attachments: Option<Vec<String>>,
    approval_mode: Option<String>,
) -> Result<Value, String> {
    let path_buf = PathBuf::from(&path);
    let target = super::transcripts::session_target(&path_buf)
        .ok_or_else(|| "找不到该会话的 agent 信息".to_string())?;
    if target.session_id.trim().is_empty() || target.cwd.trim().is_empty() {
        return Err("该会话缺少 session id 或工作目录，无法续聊".to_string());
    }
    if !matches!(target.agent.as_str(), "pi" | "omp" | "codex" | "claude") {
        return Err(format!("该 agent 暂不支持续聊: {}", target.agent));
    }
    let effective_model = model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let effective_thinking = thinking
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let session = AgentChatSession {
        id: format!("past:{}:{path}", target.agent),
        agent: target.agent,
        agent_session_id: Some(target.session_id),
        prior_session_id: None,
        cwd: target.cwd,
        title: target.title,
        model: effective_model,
        thinking: effective_thinking,
        created_ms: 0,
        updated_ms: 0,
    };
    dispatch_chat_turn(
        &app, &state, &session, &prompt, session.model.as_deref(),
        session.thinking.as_deref(), attachments, approval_mode,
    ).await
}

/// Past transcript behind a panel-owned chat session (loaded after restart).
#[tauri::command]
pub async fn herdr_get_chat_transcript(
    state: State<'_, AppState>,
    session_id: String,
    limit: Option<usize>,
    snapshot_end: Option<u64>,
) -> Result<Value, String> {
    let session = state
        .agent_sessions
        .read()
        .await
        .iter()
        .find(|s| s.id == session_id)
        .cloned();
    let Some(session) = session else {
        return Ok(json!({"available": false, "reason": "会话不存在"}));
    };
    let agent = normalize_agent_key(&session.agent);
    tauri::async_runtime::spawn_blocking(move || {
        history_response(super::transcripts::load_chat_session_history(
            &agent, &session.cwd, session.agent_session_id.as_deref(), session.created_ms,
            limit, snapshot_end,
        ))
    }).await.map_err(|e| format!("读取历史失败：{e}"))
}

#[tauri::command]
pub async fn herdr_send_prompt(
    state: State<'_, AppState>,
    terminal: String,
    prompt: String,
    wait: Option<bool>,
    timeout_secs: Option<u64>,
) -> Result<Value, String> {
    let tid = validate_terminal_id(&terminal)?;
    let text = prompt.trim();
    if text.is_empty() {
        return Err("指令内容不能为空".to_string());
    }
    let mut params = json!({"terminal": tid, "text": text, "caller": "hub-panel"});
    if wait.unwrap_or(false) {
        params["wait"] = json!(true);
        params["timeout"] = json!(timeout_secs.unwrap_or(DEFAULT_WAIT_SECS));
    }
    herdr_request(&state, "terminal.send", params, Duration::from_secs(timeout_secs.unwrap_or(DEFAULT_WAIT_SECS) + 15)).await
}

#[tauri::command]
pub async fn herdr_run_agent(
    state: State<'_, AppState>,
    agent_type: String,
    working_dir: Option<String>,
    model: Option<String>,
    wait: Option<bool>,
) -> Result<Value, String> {
    let address = run_agent_terminal(&state, &agent_type, working_dir.as_deref(), model.as_deref()).await?;
    if wait.unwrap_or(false) {
        let _ = herdr_request(
            &state,
            "terminal.wait",
            json!({"terminal": address, "timeout": 60}),
            Duration::from_secs(70),
        )
        .await;
    }
    Ok(json!({"address": address}))
}

#[tauri::command]
pub async fn herdr_interrupt(state: State<'_, AppState>, terminal: String) -> Result<Value, String> {
    let tid = validate_terminal_id(&terminal)?;
    herdr_request(&state, "terminal.interrupt", json!({"terminal": tid}), Duration::from_secs(10)).await
}

#[tauri::command]
pub async fn herdr_kill(state: State<'_, AppState>, terminal: String) -> Result<Value, String> {
    let tid = validate_terminal_id(&terminal)?;
    herdr_request(&state, "terminal.kill", json!({"terminal": tid}), Duration::from_secs(10)).await
}

#[tauri::command]
pub async fn herdr_rpc(
    state: State<'_, AppState>,
    method: String,
    params: Option<Value>,
) -> Result<Value, String> {
    let method = method.trim();
    if !RPC_ALLOWLIST.contains(&method) {
        return Err(format!("herdr 不允许调用方法: {method}"));
    }
    if !method
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.')
    {
        return Err("herdr 方法名包含非法字符".to_string());
    }
    herdr_request(&state, method, params.unwrap_or_else(|| json!({})), Duration::from_secs(20)).await
}

/// Open the terminal in a real console window via `hc attach`.
#[tauri::command]
pub async fn herdr_open_native(
    state: State<'_, AppState>,
    terminal: String,
    hc_path: Option<String>,
) -> Result<(), String> {
    let tid = validate_terminal_id(&terminal)?;
    let configured = match hc_path.filter(|s| !s.trim().is_empty()) {
        Some(path) => path,
        None => state.config.read().await.herdr_hc_path.clone(),
    };
    let hc = resolve_hc_path(&configured)?;
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args([
                "/c",
                "start",
                "herdr attach",
                hc.to_string_lossy().as_ref(),
                "attach",
                tid,
            ])
            .spawn()
            .map_err(|e| format!("无法打开终端窗口: {e}"))?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::process::Command::new(&hc)
            .args(["attach", tid])
            .spawn()
            .map_err(|e| format!("无法打开终端窗口: {e}"))?;
        Ok(())
    }
}

#[tauri::command]
pub async fn herdr_subscribe_stream(
    app: AppHandle,
    state: State<'_, AppState>,
    terminal: String,
) -> Result<(), String> {
    let tid = validate_terminal_id(&terminal)?.to_string();
    state.herdr.ensure_events_loop(app.clone()).await;
    state.herdr.start_watch(app, tid).await;
    Ok(())
}

#[tauri::command]
pub async fn herdr_unsubscribe_stream(state: State<'_, AppState>) -> Result<(), String> {
    state.herdr.stop_watch().await;
    Ok(())
}

#[tauri::command]
pub async fn herdr_create_project(
    parent_dir: String,
    name: String,
    init_git: Option<bool>,
    create_readme: Option<bool>,
) -> Result<Value, String> {
    // git init + fs work must not block the UI thread.
    tokio::task::spawn_blocking(move || {
        create_project_dir(
            &parent_dir,
            &name,
            init_git.unwrap_or(true),
            create_readme.unwrap_or(true),
        )
    })
    .await
    .map_err(|e| format!("创建项目任务失败: {e}"))?
}

#[tauri::command]
pub fn herdr_ensure_temp_chat_dir(app: AppHandle) -> Result<String, String> {
    let base = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("hub-panel"));
    let dir = base.join("chat-sessions");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建临时聊天目录失败: {e}"))?;
    Ok(dir.to_string_lossy().to_string())
}

pub fn validate_project_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("项目名称不能为空".to_string());
    }
    if trimmed == "." || trimmed == ".." {
        return Err("项目名称不能为 . 或 ..".to_string());
    }
    if trimmed.ends_with('.') || trimmed.ends_with(' ') {
        return Err("项目名称不能以点或空格结尾".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return Err("项目名称包含非法路径字符".to_string());
    }
    Ok(trimmed)
}

pub fn create_project_dir(
    parent_dir: &str,
    name: &str,
    init_git: bool,
    create_readme: bool,
) -> Result<Value, String> {
    let clean_parent = parent_dir.trim();
    if clean_parent.is_empty() {
        return Err("父目录路径不能为空".to_string());
    }
    if !Path::new(clean_parent).is_absolute() {
        return Err("父目录路径必须为绝对路径".to_string());
    }
    let clean_name = validate_project_name(name)?;
    let target = PathBuf::from(clean_parent).join(clean_name);
    if target.exists() {
        return Err(format!("目标目录已存在: {}", target.display()));
    }
    std::fs::create_dir_all(&target).map_err(|e| format!("创建项目目录失败: {e}"))?;

    if create_readme {
        let readme_path = target.join("README.md");
        if let Err(e) = std::fs::write(&readme_path, format!("# {clean_name}\n")) {
            let _ = std::fs::remove_dir_all(&target);
            return Err(format!("写入 README.md 失败: {e}"));
        }
    }

    let mut git_initialized = false;
    let mut git_branch: Option<String> = None;
    if init_git {
        let mut cmd = std::process::Command::new("git");
        cmd.args(["init"]).current_dir(&target);
        #[cfg(target_os = "windows")]
        cmd.creation_flags(0x08000000);
        if let Ok(output) = cmd.output() {
            if output.status.success() {
                git_initialized = true;
                let mut branch_cmd = std::process::Command::new("git");
                branch_cmd
                    .args(["symbolic-ref", "--short", "HEAD"])
                    .current_dir(&target);
                #[cfg(target_os = "windows")]
                branch_cmd.creation_flags(0x08000000);
                git_branch = branch_cmd
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| Some("main".to_string()));
            }
        }
    }

    Ok(json!({
        "path": target.to_string_lossy(),
        "name": clean_name,
        "git_initialized": git_initialized,
        "git_branch": git_branch,
    }))
}

#[cfg(target_os = "windows")]
pub(super) fn pick_folder_windows(default_dir: Option<String>, title: &'static str) -> Result<Option<String>, String> {
    use windows::{
        core::{HSTRING, PWSTR},
        Win32::{
            Foundation::ERROR_CANCELLED,
            System::Com::{
                CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
            },
            UI::Shell::{
                FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
                FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
            },
        },
    };

    std::thread::spawn(move || unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok()
            .map_err(|e| format!("初始化系统文件选择器失败: {e}"))?;

        let result = (|| -> Result<Option<String>, String> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("打开系统文件夹对话框失败: {e}"))?;

            let opts = dialog
                .GetOptions()
                .map_err(|e| format!("读取对话框选项失败: {e}"))?;
            dialog
                .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
                .map_err(|e| format!("设置文件夹选择模式失败: {e}"))?;
            dialog
                .SetTitle(&HSTRING::from(title))
                .ok();

            if let Some(dir) = default_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if Path::new(dir).exists() {
                    if let Ok(item) =
                        SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(dir), None)
                    {
                        let _ = dialog.SetFolder(&item);
                    }
                }
            }

            match dialog.Show(None) {
                Ok(()) => {}
                Err(err) if err.code() == ERROR_CANCELLED.into() => return Ok(None),
                Err(err) => return Err(format!("文件夹选择失败: {err}")),
            }

            let item = dialog
                .GetResult()
                .map_err(|e| format!("获取选中目录失败: {e}"))?;
            let pwstr: PWSTR = item
                .GetDisplayName(SIGDN_FILESYSPATH)
                .map_err(|e| format!("读取目录路径失败: {e}"))?;
            let path = pwstr
                .to_string()
                .map_err(|e| format!("解析目录路径失败: {e}"))?;
            CoTaskMemFree(Some(pwstr.0 as *const _));
            Ok(Some(path))
        })();

        CoUninitialize();
        result
    })
    .join()
    .map_err(|_| "文件选择器线程异常退出".to_string())?
}

#[tauri::command]
pub async fn hub_pick_folder(default_dir: Option<String>) -> Result<Option<String>, String> {
    #[cfg(target_os = "windows")]
    {
        tokio::task::spawn_blocking(move || pick_folder_windows(default_dir, "选择项目父目录"))
            .await
            .map_err(|e| format!("执行文件选择器失败: {e}"))?
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = default_dir;
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        diff_suffix, normalize_agent_key,
        resolve_hc_path, session_from_terminal, validate_terminal_id,
    };
    use serde_json::json;

    #[test]
    fn bind_once_without_replacing_live_chat_or_resurrecting_deleted_rows() {
        let launch = super::AgentChatSession {
            id: "chat-one".into(), agent: "codex".into(), agent_session_id: Some("hub-local".into()),
            title: "original".into(), ..Default::default()
        };
        let mut sessions = vec![launch.clone()];
        sessions[0].title = "renamed".into();
        assert!(super::attach_native_id(&mut sessions,&launch,"thread-a").unwrap());
        assert_eq!(sessions[0].id, "chat-one");
        assert_eq!(sessions[0].title, "renamed");
        assert!(!super::attach_native_id(&mut sessions,&launch,"thread-a").unwrap());
        assert!(super::attach_native_id(&mut sessions,&launch,"thread-b").is_err());
        assert_eq!(sessions[0].agent_session_id.as_deref(), Some("thread-a"));
        assert!(!super::attach_native_id(&mut [],&launch,"thread-a").unwrap());
    }

    fn rpc_pair() -> (super::RpcConn, tokio::io::DuplexStream) {
        let (client, server) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client);
        let conn = super::HerdClient::start_rpc(super::HerdrIo {
            reader: tokio::io::BufReader::new(Box::new(reader)),
            writer: Box::new(writer),
            child: None,
        });
        (conn, server)
    }

    #[tokio::test]
    async fn herdr_heartbeat_survives_rpc_timeout_and_late_disconnect() {
        use std::sync::atomic::Ordering;
        use std::time::Duration;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let client = super::HerdClient::default();
        let (rpc, stalled) = rpc_pair();
        let (heartbeat, server) = rpc_pair();
        *client.rpc.lock().await = Some(rpc.clone());
        *client.heartbeat.lock().await = Some(heartbeat);
        let failed = client.request("", "terminal.list", json!({}), Duration::from_millis(30)).await;
        assert!(failed.unwrap_err().contains("超时"));
        assert!(!rpc.alive.load(Ordering::Acquire));
        assert!(rpc.pending.lock().unwrap().is_empty());

        let health = client.request("", "server.status", json!({}), Duration::from_secs(2));
        let respond = async {
            let mut server = BufReader::new(server);
            let mut line = String::new();
            server.read_line(&mut line).await.unwrap();
            let call: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(call["method"], "server.status");
            drop(stalled);
            tokio::task::yield_now().await;
            let reply = json!({"id":call["id"],"result":{"live":1}});
            server.write_all(super::json_line(&reply).as_bytes()).await.unwrap();
        };
        let (result, ()) = tokio::join!(health, respond);
        assert_eq!(result.unwrap()["live"], 1);
    }

    #[tokio::test]
    async fn herdr_disconnect_fails_pending_without_replaying() {
        use std::time::Duration;
        use tokio::io::{AsyncBufReadExt, BufReader};
        let client = super::HerdClient::default();
        let (conn, server) = rpc_pair();
        let send = client.call(&conn, "terminal.send", json!({}), Duration::from_secs(1));
        let disconnect = async {
            let mut line = String::new();
            BufReader::new(server).read_line(&mut line).await.unwrap();
            assert!(line.contains("terminal.send"));
        };
        let (result, ()) = tokio::join!(send, disconnect);
        assert!(result.unwrap_err().contains("断开"));
        assert!(conn.pending.lock().unwrap().is_empty());
    }

    #[test]
    fn validates_terminal_ids() {
        assert!(validate_terminal_id("t7").is_ok());
        assert!(validate_terminal_id("machine/t3").is_ok());
        assert!(validate_terminal_id("my-agent.01").is_ok());
        assert!(validate_terminal_id("").is_err());
        assert!(validate_terminal_id("t7 calc").is_err());
        assert!(validate_terminal_id("t7;rm").is_err());
    }

    #[test]
    fn normalizes_agent_keys() {
        assert_eq!(normalize_agent_key("custom:omp"), "omp");
        assert_eq!(normalize_agent_key(" Antigravity "), "antigravity");
        assert_eq!(normalize_agent_key("AGY"), "agy");
    }

    #[test]
    fn builds_launch_argv_via_registry() {
        use crate::commands::agents::adapter_for;
        assert_eq!(adapter_for("codex").terminal_launch(None), ["codex"]);
        assert_eq!(adapter_for("codex").terminal_launch(Some("gpt-6.2-sol")), ["codex", "-m", "gpt-6.2-sol"]);
        assert_eq!(adapter_for("pi").terminal_launch(Some("opencode-zen-free/seaglass")), ["pi", "--model", "opencode-zen-free/seaglass"]);
        assert_eq!(adapter_for("custom:omp").terminal_launch(Some("x")), ["omp", "--model", "x"]);
    }

    #[test]
    fn matches_terminals_by_template_argv_and_label() {
        let codex_term = json!({"address": "t1", "argv": ["codex"], "template": null, "labels": {}});
        assert!(super::agent_matches_terminal(&codex_term, "codex"));
        assert!(!super::agent_matches_terminal(&codex_term, "pi"));

        let exe_term = json!({"address": "t2", "argv": ["C:\\bin\\agy.exe"], "template": null, "labels": {}});
        assert!(super::agent_matches_terminal(&exe_term, "antigravity"));

        let labeled = json!({"address": "t3", "argv": ["pwsh"], "template": null, "labels": {"agent": "codex"}});
        assert!(super::agent_matches_terminal(&labeled, "codex"));
    }

    #[test]
    fn maps_terminal_facts_to_sessions() {
        let term = json!({
            "address": "t9",
            "argv": ["C:\\bin\\codex.exe"],
            "state": "live",
            "status": {"state": "working"},
            "cwd": "D:\\code\\panel",
            "created_ms": 1_797_056_328_480u64,
            "labels": {"agent": "codex"},
            "title": "",
            "name": null,
            "template": null,
        });
        let s = session_from_terminal(&term);
        assert_eq!(s.id, "t9");
        assert_eq!(s.agent, "codex");
        assert_eq!(s.status, "working");
        assert!(s.is_live);
        assert_eq!(s.project, "D:\\code\\panel");

        let fin = json!({"address": "t8", "argv": ["pi"], "state": "finished", "reason": "exited", "labels": {}, "cwd": "", "title": "job"});
        let s = session_from_terminal(&fin);
        assert!(!s.is_live);
        assert_eq!(s.status, "finished (exited)");
        assert_eq!(s.title, "job");
    }

    #[test]
    fn diffs_read_text_suffixes() {
        assert_eq!(diff_suffix("abc", "abc"), "");
        assert_eq!(diff_suffix("abc", "abcd"), "d");
        assert_eq!(diff_suffix("abcdef", "abc"), ""); // shrank
        assert_eq!(diff_suffix("", "hello"), "hello");
    }


    #[cfg(windows)]
    #[tokio::test]
    async fn herdr_native_pipe_handshake_and_status() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::windows::named_pipe::ServerOptions;
        use std::time::Duration;
        let name = format!(r"\\.\pipe\hub-panel-test-{}-{}", std::process::id(), super::now_ms());
        let server = ServerOptions::new().first_pipe_instance(true).create(&name).unwrap();
        let responder = async {
            server.connect().await.unwrap();
            let mut reader = BufReader::new(server);
            for method in ["hello", "server.status"] {
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                let call: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(call["method"], method);
                let reply = json!({"jsonrpc":"2.0", "id":call["id"], "result":{"live":2}});
                reader.write_all(super::json_line(&reply).as_bytes()).await.unwrap();
            }
            // Keep the pipe open until the client has consumed the last reply.
            let mut eof = String::new();
            assert_eq!(reader.read_line(&mut eof).await.unwrap_or(0), 0);
        };
        let request = async {
            let mut io = super::open_direct(std::path::Path::new(&name)).await.unwrap();
            super::handshake(&mut io).await.unwrap();
            let client = super::HerdClient::default();
            *client.heartbeat.lock().await = Some(super::HerdClient::start_rpc(io));
            let reply = client.request("", "server.status", json!({}), Duration::from_secs(2)).await.unwrap();
            assert_eq!(reply["live"], 2);
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(responder, request);
        }).await.unwrap();
    }

    #[test]
    fn resolves_hc_path_from_default_install_dir() {
        // Do not require the developer's real hc installation in unit tests.
        #[cfg(windows)]
        {
            let root = std::env::temp_dir().join(format!("hub-hc-{}-{}", std::process::id(), super::now_ms()));
            let dir = root.join("Programs").join("herdr-core");
            let hc = dir.join("hc.exe");
            std::fs::create_dir_all(&dir).unwrap();
            assert!(super::resolve_hc_path_in("", None, Some(root.as_os_str())).is_err());
            std::fs::write(&hc, []).unwrap();
            assert_eq!(super::resolve_hc_path_in("", None, Some(root.as_os_str())).unwrap(), hc);
            assert_eq!(super::resolve_hc_path_in("", Some(dir.as_os_str()), None).unwrap(), hc);
            assert_eq!(resolve_hc_path(hc.to_str().unwrap()).unwrap(), hc);
            std::fs::remove_file(hc).unwrap();
            std::fs::remove_dir(&dir).unwrap();
            std::fs::remove_dir(root.join("Programs")).unwrap();
            std::fs::remove_dir(root).unwrap();
        }
        assert!(resolve_hc_path("Z:\\definitely\\missing\\hc.exe").is_err());
    }

    #[test]
    fn validates_native_agent_launch_arguments() {
        let mut s = super::AgentChatSession {
            agent: "pi".to_string(),
            agent_session_id: Some("sess_01-ab".to_string()),
            model: Some("magpie/codex/gpt-6.2-sol".to_string()),
            ..Default::default()
        };
        assert_eq!(
            super::build_native_agent_argv(&s).unwrap(),
            vec!["pi", "--session-id", "sess_01-ab", "--model", "magpie/codex/gpt-6.2-sol"]
        );
        s.agent_session_id = Some("bad & calc.exe".to_string());
        assert!(super::build_native_agent_argv(&s).is_err());
        s.agent_session_id = None;
        s.model = Some("m|whoami".to_string());
        assert!(super::build_native_agent_argv(&s).is_err());
        s.model = None;
        s.agent = "codex;dir".to_string();
        assert!(super::build_native_agent_argv(&s).is_err());
        assert!(super::validate_native_cwd("Z:\\definitely\\missing\\dir").is_err());
        assert!(super::validate_native_cwd("C:\\Windows\ncalc").is_err());
    }

    #[test]
    fn managed_agent_rows_expose_plugin_contract_and_block_disabled_dispatch() {
        let mut cfg = crate::models::HubConfig::default();
        let row = super::build_managed_agent_row("claude", "Claude", &cfg);
        assert_eq!(row["plugin_id"], "agent-claude");
        assert_eq!(row["enabled"], true);
        assert_eq!(row["capabilities"]["thinking_levels"], json!(["low", "medium", "high", "max"]));
        assert_eq!(row["capabilities"]["supports_approvals"], true);
        assert!(super::check_agent_dispatch_allowed(&cfg, "claude", false).is_ok());

        // Disable via plugin config
        cfg.plugins.set_agent_plugin_enabled("claude", false);
        let row_disabled = super::build_managed_agent_row("claude", "Claude", &cfg);
        assert_eq!(row_disabled["enabled"], false);
        let err = super::check_agent_dispatch_allowed(&cfg, "claude", false).unwrap_err();
        assert!(err.contains("agent-claude") && err.contains("停用") && err.contains("插件面板"));

        // Disable alias (antigravity -> agent-agy) via legacy agent_disabled
        cfg.agent_disabled.push("antigravity".into());
        let agy_row = super::build_managed_agent_row("antigravity", "Antigravity", &cfg);
        assert_eq!(agy_row["plugin_id"], "agent-agy");
        assert_eq!(agy_row["enabled"], false);
        assert_eq!(agy_row["capabilities"]["thinking_embedded"], true);
        assert!(super::check_agent_dispatch_allowed(&cfg, "agy", false)
            .unwrap_err()
            .contains("agent-agy"));

        // Custom agents bypass built-in plugin disable gate
        assert!(super::check_agent_dispatch_allowed(&cfg, "my-custom", true).is_ok());
    }

    #[test]
    fn pi_readonly_plugin_passes_tools_flag_and_default_thinking() {
        let plugin_cfg = crate::plugins::agents::AgentPluginConfig {
            permission_mode: "readonly".into(),
            default_thinking: "low".into(),
            extra_args: "--verbose".into(),
            ..Default::default()
        };
        let argv = crate::commands::agents::turn_argv_for_with_config(
            "pi",
            &crate::commands::agents::TurnSpec {
                agent_session_id: Some("hub-1"),
                model: Some("p/m"),
                thinking: None,
                ephemeral: false,
                prompt: "inspect",
            },
            Some("C:/pi/cli.js"),
            None,
            &plugin_cfg,
        )
        .unwrap();
        assert!(argv.windows(2).any(|w| w == ["--tools", "read,grep,find,ls"]));
        assert!(argv.windows(2).any(|w| w == ["--thinking", "low"]));
        assert!(argv.iter().any(|s| s == "--verbose"));
        assert_eq!(argv.last().map(String::as_str), Some("inspect"));
    }

    #[test]
    fn agent_slash_commands_scan_real_dirs_and_deduplicate() {
        let root = std::env::temp_dir().join(format!("hub-slash-{}-{}", std::process::id(), super::now_ms()));
        let home = root.join("home");
        let cwd = root.join("project");

        // Claude user + project commands/skills (including nested command and duplicate /review)
        let c_cmd = home.join(".claude").join("commands");
        std::fs::create_dir_all(c_cmd.join("git")).unwrap();
        std::fs::write(c_cmd.join("review.md"), "---\ndescription: 自定义审查覆盖\n---\nignored").unwrap();
        std::fs::write(c_cmd.join("git").join("ship.md"), "# 打包并推送\n\nbody").unwrap();
        let c_skill = home.join(".claude").join("skills").join("wf");
        std::fs::create_dir_all(&c_skill).unwrap();
        std::fs::write(c_skill.join("SKILL.md"), "---\nname: workflow-authoring\ndescription: >-\n  编写与校验\n  工作流\n---\n").unwrap();
        let p_skill = cwd.join(".claude").join("skills").join("local-qa");
        std::fs::create_dir_all(&p_skill).unwrap();
        std::fs::write(p_skill.join("SKILL.md"), "# 项目 QA 检查\n").unwrap();

        let claude = super::collect_agent_slash_commands("claude", &home, None, None, None, Some(&cwd));
        let find = |rows: &[serde_json::Value], cmd: &str| rows.iter().find(|r| r["cmd"] == cmd).cloned();
        assert_eq!(find(&claude, "/model").unwrap()["panel"], true);
        assert_eq!(find(&claude, "/compact").unwrap()["source"], "builtin");
        assert_eq!(find(&claude, "/permissions").unwrap()["source"], "builtin");
        // Builtin /review wins deduplication over commands/review.md
        assert_eq!(claude.iter().filter(|r| r["cmd"] == "/review").count(), 1);
        assert_eq!(find(&claude, "/review").unwrap()["source"], "builtin");
        assert_eq!(find(&claude, "/git:ship").unwrap()["desc"], "打包并推送");
        assert_eq!(find(&claude, "/workflow-authoring").unwrap()["source"], "skill");
        assert_eq!(find(&claude, "/workflow-authoring").unwrap()["desc"], "编写与校验 工作流");
        assert_eq!(find(&claude, "/local-qa").unwrap()["source"], "skill");
        assert_eq!(find(&claude, "/local-qa").unwrap()["desc"], "项目 QA 检查");

        // Codex prompts + global/project skills
        let cx_prompt = home.join(".codex").join("prompts");
        std::fs::create_dir_all(&cx_prompt).unwrap();
        std::fs::write(cx_prompt.join("audit.md"), "---\ndescription: 安全审计\n---\n").unwrap();
        let cx_skill = cwd.join(".codex").join("skills").join("bench");
        std::fs::create_dir_all(&cx_skill).unwrap();
        std::fs::write(cx_skill.join("SKILL.md"), "---\nname: bench\ndescription: 基准测试\n---\n").unwrap();
        let codex = super::collect_agent_slash_commands("codex", &home, None, None, None, Some(&cwd));
        assert_eq!(find(&codex, "/approvals").unwrap()["source"], "builtin");
        assert_eq!(find(&codex, "/audit").unwrap()["source"], "command");
        assert_eq!(find(&codex, "/bench").unwrap()["source"], "skill");

        // OMP builtins + commands + project skills
        let omp_cmd = home.join(".omp").join("agent").join("commands");
        std::fs::create_dir_all(&omp_cmd).unwrap();
        std::fs::write(omp_cmd.join("lint.md"), "检查格式\n").unwrap();
        let omp_skill = cwd.join(".omp").join("skills").join("trace");
        std::fs::create_dir_all(&omp_skill).unwrap();
        std::fs::write(omp_skill.join("SKILL.md"), "---\ndescription: 追踪日志\n---\n").unwrap();
        let omp = super::collect_agent_slash_commands("omp", &home, None, None, None, Some(&cwd));
        assert_eq!(find(&omp, "/prewalk").unwrap()["source"], "builtin");
        assert_eq!(find(&omp, "/checkpoint").unwrap()["source"], "builtin");
        assert_eq!(find(&omp, "/lint").unwrap()["source"], "command");
        assert_eq!(find(&omp, "/trace").unwrap()["source"], "skill");

        // Pi retains slash-commands.md parsing + scans ~/.pi/agent/{commands,skills}
        let pi_skill = home.join(".pi").join("agent").join("skills").join("helper");
        std::fs::create_dir_all(&pi_skill).unwrap();
        std::fs::write(pi_skill.join("SKILL.md"), "---\ndescription: 辅助技能\n---\n").unwrap();
        let pi = super::collect_agent_slash_commands(
            "pi",
            &home,
            None,
            None,
            Some("| `/export <file>` | 导出会话 |\n| `/model` | 覆盖面板 |\n"),
            None,
        );
        assert_eq!(find(&pi, "/export").unwrap()["usage"], "/export <file>");
        assert_eq!(find(&pi, "/export").unwrap()["source"], "builtin");
        assert_eq!(find(&pi, "/model").unwrap()["panel"], true);
        assert_eq!(find(&pi, "/helper").unwrap()["source"], "skill");

        // AGY (alias antigravity) and DSH
        let agy_skill = home.join(".gemini").join("config").join("skills").join("diagram");
        std::fs::create_dir_all(&agy_skill).unwrap();
        std::fs::write(agy_skill.join("SKILL.md"), "---\ndescription: 架构图\n---\n").unwrap();
        let agy = super::collect_agent_slash_commands("antigravity", &home, None, None, None, None);
        assert_eq!(find(&agy, "/compact").unwrap()["source"], "builtin");
        assert_eq!(find(&agy, "/diagram").unwrap()["source"], "skill");

        let dsh_cmd = home.join(".dsh").join("commands");
        std::fs::create_dir_all(&dsh_cmd).unwrap();
        std::fs::write(dsh_cmd.join("deploy.md"), "部署服务\n").unwrap();
        let dsh = super::collect_agent_slash_commands("dsh", &home, None, None, None, None);
        assert_eq!(find(&dsh, "/deploy").unwrap()["source"], "command");

        // Bounded scan rejects path-traversal names
        let (bad_name, bad_desc) = super::parse_markdown_command_meta("\u{feff}---\nname: \"../evil\"\ndescription: \"说明\"\n---\n");
        assert_eq!(bad_name.as_deref(), Some("../evil"));
        assert!(super::clean_slash_token("../evil").is_none());
        assert_eq!(bad_desc.as_deref(), Some("说明"));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn agent_slash_commands_enforces_file_budget() {
        let root = std::env::temp_dir().join(format!("hub-slash-cap-{}-{}", std::process::id(), super::now_ms()));
        let cmds = root.join(".dsh").join("commands");
        std::fs::create_dir_all(&cmds).unwrap();
        for i in 0..(super::MAX_SLASH_SCAN_FILES + 20) {
            std::fs::write(cmds.join(format!("cmd-{i:03}.md")), "desc\n").unwrap();
        }
        let rows = super::collect_agent_slash_commands("dsh", &root, None, None, None, None);
        let scanned = rows.iter().filter(|r| r["source"] == "command").count();
        assert_eq!(scanned, super::MAX_SLASH_SCAN_FILES);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn agent_mentions_scan_real_plugins_mcps_extensions_and_skills() {
        let root = std::env::temp_dir().join(format!("hub-mentions-{}-{}", std::process::id(), super::now_ms()));
        let home = root.join("home");
        let cwd = root.join("project");
        let find = |res: &serde_json::Value, id: &str| {
            res["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .cloned()
        };

        // Claude: settings.json, ~/.claude.json, <cwd>/.mcp.json, installed_plugins.json, plugins/, skills/
        let claude_dir = home.join(".claude");
        std::fs::create_dir_all(claude_dir.join("plugins").join("cache")).unwrap();
        std::fs::create_dir_all(claude_dir.join("plugins").join("my-plugin")).unwrap();
        std::fs::create_dir_all(claude_dir.join("skills").join("wf")).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(
            claude_dir.join("settings.json"),
            r#"{"enabledPlugins":{"alpha@mkt":true,"disabled@mkt":false},"mcpServers":{"gh":{}}}"#,
        ).unwrap();
        std::fs::write(home.join(".claude.json"), r#"{"mcpServers":{"fetch":{},"gh":{}}}"#).unwrap();
        std::fs::write(cwd.join(".mcp.json"), r#"{"mcpServers":{"proj-db":{}}}"#).unwrap();
        std::fs::write(
            claude_dir.join("plugins").join("installed_plugins.json"),
            r#"{"plugins":{"beta@mkt":{"description":"Beta 插件"}}}"#,
        ).unwrap();
        std::fs::write(
            claude_dir.join("skills").join("wf").join("SKILL.md"),
            "---\nname: workflow-authoring\ndescription: 编写工作流\n---\n",
        ).unwrap();
        let claude = super::collect_agent_mentions("claude", &home, None, None, Some(&cwd));
        assert_eq!(claude["agent"], "claude");
        assert_eq!(find(&claude, "alpha@mkt").unwrap()["kind"], "plugin");
        assert!(find(&claude, "disabled@mkt").is_none());
        assert_eq!(find(&claude, "beta@mkt").unwrap()["desc"], "Beta 插件");
        assert_eq!(find(&claude, "my-plugin").unwrap()["kind"], "plugin");
        assert!(find(&claude, "cache").is_none());
        assert_eq!(find(&claude, "gh").unwrap()["kind"], "mcp");
        assert_eq!(find(&claude, "fetch").unwrap()["kind"], "mcp");
        assert_eq!(find(&claude, "proj-db").unwrap()["kind"], "mcp");
        assert_eq!(find(&claude, "workflow-authoring").unwrap()["kind"], "skill");

        // Codex: config.toml [mcp_servers.*] & [plugins.*], ignoring subtables & enabled=false
        let codex_dir = home.join(".codex");
        std::fs::create_dir_all(cwd.join(".codex").join("skills").join("perf")).unwrap();
        std::fs::write(
            codex_dir_create(&codex_dir).join("config.toml"),
            r#"
[mcp_servers.hub_panel]
url = "http://127.0.0.1:9999/mcp"

[mcp_servers.hub_panel.env]
FOO = "bar"

[mcp_servers."my-fs"]
command = "npx"

[plugins.reviewer]
enabled = true

[plugins.off_plugin]
enabled = false
"#,
        ).unwrap();
        std::fs::write(
            cwd.join(".codex").join("skills").join("perf").join("SKILL.md"),
            "---\ndescription: 性能分析\n---\n",
        ).unwrap();
        let codex = super::collect_agent_mentions("codex", &home, None, None, Some(&cwd));
        assert_eq!(find(&codex, "hub_panel").unwrap()["kind"], "mcp");
        assert_eq!(find(&codex, "my-fs").unwrap()["kind"], "mcp");
        assert_eq!(find(&codex, "reviewer").unwrap()["kind"], "plugin");
        assert!(find(&codex, "off_plugin").is_none());
        assert_eq!(find(&codex, "perf").unwrap()["kind"], "skill");

        // OMP: plugins/, extensions/, mcp.json, config.yml, skills/
        let omp_dir = home.join(".omp").join("agent");
        std::fs::create_dir_all(omp_dir.join("plugins").join("omp-kit")).unwrap();
        std::fs::create_dir_all(omp_dir.join("extensions")).unwrap();
        std::fs::write(omp_dir.join("extensions").join("subagent.ts"), "").unwrap();
        std::fs::write(omp_dir.join("mcp.json"), r#"{"mcpServers":{"omp-mcp":{}}}"#).unwrap();
        std::fs::write(omp_dir.join("config.yml"), "mcp:\n  yaml-mcp:\n    url: x\n").unwrap();
        let omp = super::collect_agent_mentions("omp", &home, None, None, None);
        assert_eq!(find(&omp, "omp-kit").unwrap()["kind"], "plugin");
        assert_eq!(find(&omp, "subagent").unwrap()["kind"], "extension");
        assert_eq!(find(&omp, "omp-mcp").unwrap()["kind"], "mcp");
        assert_eq!(find(&omp, "yaml-mcp").unwrap()["kind"], "mcp");

        // Pi: settings.json packages/extensions + extensions/ + skills/
        let pi_dir = home.join(".pi").join("agent");
        std::fs::create_dir_all(pi_dir.join("extensions")).unwrap();
        std::fs::write(
            pi_dir.join("settings.json"),
            r#"{"packages":["npm:@scope/pi-tools@1.2.0"],"extensions":["/tmp/custom-ext.ts"]}"#,
        ).unwrap();
        std::fs::write(pi_dir.join("extensions").join("local-ext.js"), "").unwrap();
        let pi = super::collect_agent_mentions("pi", &home, None, None, None);
        assert_eq!(find(&pi, "@scope/pi-tools").unwrap()["kind"], "plugin");
        assert_eq!(find(&pi, "custom-ext").unwrap()["kind"], "extension");
        assert_eq!(find(&pi, "local-ext").unwrap()["kind"], "extension");

        // AGY & DSH
        let agy_plugin = home.join(".gemini").join("config").join("plugins").join("canvas");
        std::fs::create_dir_all(&agy_plugin).unwrap();
        let agy = super::collect_agent_mentions("antigravity", &home, None, None, None);
        assert_eq!(find(&agy, "canvas").unwrap()["kind"], "plugin");

        let dsh_dir = home.join(".dsh");
        std::fs::create_dir_all(dsh_dir.join("plugins").join("dsh-git")).unwrap();
        std::fs::write(dsh_dir.join("config.json"), r#"{"plugins":["dsh-extra"]}"#).unwrap();
        let dsh = super::collect_agent_mentions("dsh", &home, None, None, None);
        assert_eq!(find(&dsh, "dsh-git").unwrap()["kind"], "plugin");
        assert_eq!(find(&dsh, "dsh-extra").unwrap()["kind"], "plugin");

        let _ = std::fs::remove_dir_all(root);
    }

    fn codex_dir_create(dir: &std::path::Path) -> &std::path::Path {
        std::fs::create_dir_all(dir).unwrap();
        dir
    }
}
