//! Host for compiled plugins. These are the only plugin commands exposed to the
//! webview. The same capability check also covers tray actions and Nexus jobs.
pub mod agents;
mod aria2;
mod magpie;
#[cfg(all(test, target_os = "windows"))]
mod webview_test;

use crate::models::AppState;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use tauri::{
    menu::{Menu, MenuItem},
    AppHandle, Manager, State, Wry,
};
use tokio::sync::watch;

const API_VERSION: u32 = 1;
const PLUGINS: &[Plugin] = &[
    magpie::PLUGIN,
    aria2::PLUGIN,
    agents::claude::PLUGIN,
    agents::codex::PLUGIN,
    agents::pi::PLUGIN,
    agents::omp::PLUGIN,
    agents::agy::PLUGIN,
    agents::dsh::PLUGIN,
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginConfig {
    // Preserve the original on-disk fields. A general config save cannot
    // overwrite these, even if made from a stale webview.
    #[serde(flatten)]
    magpie: magpie::Config,
    #[serde(flatten)]
    aria2: aria2::Config,
    #[serde(default)]
    pub agents: agents::AgentsConfig,
    disabled_plugins: BTreeSet<String>,
}

impl PluginConfig {
    pub(crate) fn agent_config(&self, agent: &str) -> agents::AgentPluginConfig {
        self.agents.get(agent).cloned().unwrap_or_default()
    }

    pub(crate) fn is_plugin_disabled(&self, id: &str) -> bool {
        self.disabled_plugins.contains(id)
    }

    #[cfg(test)]
    pub(crate) fn set_plugin_disabled_for_test(&mut self, id: &str) {
        self.disabled_plugins.insert(id.to_string());
    }

    pub(crate) fn is_agent_plugin_disabled(&self, agent: &str) -> bool {
        agents::plugin_id_for(agent)
            .is_some_and(|plugin_id| self.disabled_plugins.contains(plugin_id))
    }

    pub(crate) fn set_agent_plugin_enabled(&mut self, agent: &str, enabled: bool) {
        if let Some(plugin_id) = agents::plugin_id_for(agent) {
            if enabled {
                self.disabled_plugins.remove(plugin_id);
            } else {
                self.disabled_plugins.insert(plugin_id.to_string());
            }
        }
    }
}

type NativeCommand = for<'a> fn(
    &'a AppState,
    &'a PluginConfig,
    &'a str,
    Value,
) -> BoxFuture<'a, Result<Value, String>>;

struct Plugin {
    id: &'static str,
    commands: &'static [&'static str],
    menu: &'static [(&'static str, &'static str)],
    settings: fn(&PluginConfig) -> Value,
    configure: fn(&mut PluginConfig, Value) -> Result<(), String>,
    invoke: NativeCommand,
    background: fn(AppHandle, PluginConfig) -> BoxFuture<'static, ()>,
}

impl Plugin {
    fn enabled(&self, cfg: &PluginConfig) -> bool {
        !cfg.disabled_plugins.contains(self.id)
    }
    fn info(&self, cfg: &PluginConfig) -> Value {
        json!({"id":self.id, "apiVersion":API_VERSION,"enabled":self.enabled(cfg),
               "settings":(self.settings)(cfg), "commands":self.commands})
    }
    fn update(
        &self,
        cfg: &mut PluginConfig,
        enabled: Option<bool>,
        patch: Option<Value>,
    ) -> Result<(), String> {
        if let Some(patch) = patch {
            (self.configure)(cfg, patch)?;
        }
        match enabled {
            Some(false) => {
                cfg.disabled_plugins.insert(self.id.to_string());
            }
            Some(true) => {
                cfg.disabled_plugins.remove(self.id);
            }
            None => {}
        }
        Ok(())
    }
    fn check(&self, cfg: &PluginConfig, command: Option<&str>) -> Result<(), String> {
        if !self.enabled(cfg) {
            return Err(format!("插件 {} 已停用，请在插件面板启用", self.id));
        }
        if command.is_some_and(|name| !self.commands.contains(&name)) {
            return Err(format!("插件 {} 没有此命令", self.id));
        }
        Ok(())
    }
}

fn registered(id: &str) -> Result<&'static Plugin, String> {
    PLUGINS
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| format!("未注册的插件 {id}"))
}

pub struct PluginEvents {
    revisions: BTreeMap<&'static str, watch::Sender<()>>,
    tips: Mutex<BTreeMap<&'static str, String>>,
}
impl Default for PluginEvents {
    fn default() -> Self {
        Self {
            revisions: PLUGINS
                .iter()
                .map(|p| (p.id, watch::channel(()).0))
                .collect(),
            tips: Mutex::default(),
        }
    }
}

// Subscribe while holding the read lock: no disable or reconfiguration can
// slip between validating a permission and installing its cancellation hook.
async fn permit(
    state: &AppState,
    plugin: &Plugin,
    command: Option<&str>,
) -> Result<(PluginConfig, watch::Receiver<()>), String> {
    let cfg = state.config.read().await;
    plugin.check(&cfg.plugins, command)?;
    Ok((
        cfg.plugins.clone(),
        state.plugin_events.revisions[plugin.id].subscribe(),
    ))
}

#[tauri::command]
pub async fn plugin_list(state: State<'_, AppState>) -> Result<Vec<Value>, String> {
    let cfg = state.config.read().await;
    Ok(PLUGINS.iter().map(|p| p.info(&cfg.plugins)).collect())
}

#[tauri::command]
pub async fn plugin_configure(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    enabled: Option<bool>,
    settings: Option<Value>,
) -> Result<Value, String> {
    let plugin = registered(&id)?;
    let mut current = state.config.write().await;
    let mut next = current.clone();
    plugin.update(&mut next.plugins, enabled, settings)?;
    if let Some(is_enabled) = enabled {
        if let Some(spec) = agents::ALL_SPECS.iter().find(|s| s.plugin_id == plugin.id) {
            next.agent_disabled.retain(|d| {
                agents::canonical_key(d) != Some(spec.agent_key)
            });
            if !is_enabled {
                next.agent_disabled.push(spec.agent_key.to_string());
            }
        }
    }
    crate::commands::persist_config(&state, &next)?;
    *current = next;
    let cfg = current.plugins.clone();
    state.plugin_events.revisions[plugin.id].send_replace(());
    drop(current);
    tooltip(&app, plugin.id, None);
    if let (Some(_), Some(tray), Ok(menu)) = (enabled, app.tray_by_id("hub-tray"), menu(&app, &cfg))
    {
        let _ = tray.set_menu(Some(menu));
    }
    Ok(plugin.info(&cfg))
}

async fn invoke(state: &AppState, id: &str, command: &str, params: Value) -> Result<Value, String> {
    let plugin = registered(id)?;
    let (cfg, mut changed) = permit(state, plugin, Some(command)).await?;
    tokio::select! {
        biased;
        _=changed.changed()=>Err(format!("插件 {id} 已停用或配置已更新")),
        response=(plugin.invoke)(state,&cfg,command,params)=>response,
    }
}

#[tauri::command]
pub async fn plugin_invoke(
    state: State<'_, AppState>,
    id: String,
    command: String,
    params: Option<Value>,
) -> Result<Value, String> {
    invoke(&state, &id, &command, params.unwrap_or_else(|| json!({}))).await
}

pub(crate) async fn require_gateway(state: &AppState) -> Result<(), String> {
    magpie::PLUGIN.check(&state.config.read().await.plugins, None)
}
pub(crate) async fn require_downloads(state: &AppState) -> Result<(), String> {
    aria2::PLUGIN.check(&state.config.read().await.plugins, None)
}
pub(crate) fn require_agent(cfg: &PluginConfig, agent: &str) -> Result<(), String> {
    let Some(plugin_id) = agents::plugin_id_for(agent) else {
        return Ok(());
    };
    if cfg.disabled_plugins.contains(plugin_id) {
        return Err(format!("插件 {plugin_id} 已停用，请在插件面板启用"));
    }
    Ok(())
}

pub(crate) async fn download(state: &AppState, url: &str) -> Result<String, String> {
    let result = invoke(state, aria2::PLUGIN.id, "addUri", json!({"uri":url})).await?;
    result
        .as_str()
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .ok_or("下载插件未返回任务编号".to_string())
}

pub(crate) trait DeltaSink: Sync {
    fn emit<'a>(&'a self, delta: &'a str, accumulated: &'a str) -> BoxFuture<'a, ()>;
}

pub(crate) async fn chat(
    state: &AppState,
    model: &str,
    effort: Option<&str>,
    messages: Vec<Value>,
    sink: &dyn DeltaSink,
) -> Result<String, String> {
    let (cfg, mut changed) = permit(state, &magpie::PLUGIN, None).await?;
    tokio::select! {
        biased;
        _=changed.changed()=>Err("模型网关已停用或配置已更新".into()),
        response=magpie::stream_chat(&state.http,&cfg.magpie,model,effort,messages,180,sink)=>response,
    }
}

pub(crate) fn http_client() -> reqwest::Client {
    // A 307/308 can replay the entire JSON-RPC body (including its secret).
    // Follow redirects only within the service the user configured.
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() < 10
                && attempt
                    .previous()
                    .first()
                    .is_some_and(|first| first.origin() == attempt.url().origin())
            {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .expect("failed to build plugin HTTP client")
}

fn service_message(message: &str, secret: &str) -> String {
    let secret = secret.trim();
    let clean = if secret.is_empty() {
        message.to_string()
    } else {
        message.replace(secret, "[已隐藏]")
    };
    clean.chars().take(480).collect()
}

fn validate_endpoint(url: &str) -> Result<(), String> {
    if let Ok(parsed) = url::Url::parse(url) {
        if matches!(parsed.scheme(), "http" | "https")
            && parsed.has_host()
            && parsed.username().is_empty()
            && parsed.password().is_none()
        {
            return Ok(());
        }
    }
    Err("服务地址应为 http 或 https 地址，请在密钥字段中填写认证信息".to_string())
}

fn decode<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, String> {
    serde_json::from_value(params).map_err(|_| "插件参数或设置格式不正确".into())
}

pub(crate) fn menu(app: &AppHandle, cfg: &PluginConfig) -> tauri::Result<Menu<Wry>> {
    let menu = Menu::new(app)?;
    menu.append(&MenuItem::with_id(
        app,
        "show",
        "显示主窗口",
        true,
        None::<&str>,
    )?)?;
    for plugin in PLUGINS.iter().filter(|p| p.enabled(cfg)) {
        for &(key, label) in plugin.menu {
            menu.append(&MenuItem::with_id(
                app,
                format!("plugin:{}:{key}", plugin.id),
                label,
                true,
                None::<&str>,
            )?)?;
        }
    }
    menu.append(&MenuItem::with_id(
        app,
        "quit",
        "彻底退出",
        true,
        None::<&str>,
    )?)?;
    Ok(menu)
}

pub(crate) fn menu_action(app: &AppHandle, action: &str) {
    let Some((id, command)) = action
        .strip_prefix("plugin:")
        .and_then(|s| s.split_once(':'))
    else {
        return;
    };
    let Ok(plugin) = registered(id) else { return };
    let Some(&(key, _)) = plugin.menu.iter().find(|(key, _)| *key == command) else {
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = invoke(&app.state::<AppState>(), plugin.id, key, json!({})).await;
    });
}

fn tooltip(app: &AppHandle, id: &'static str, text: Option<String>) {
    let state = app.state::<AppState>();
    let Ok(mut tips) = state.plugin_events.tips.lock() else {
        return;
    };
    if let Some(text) = text {
        tips.insert(id, text);
    } else {
        tips.remove(id);
    }
    let tip = std::iter::once("Herdeck")
        .chain(tips.values().map(String::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    drop(tips);
    if let Some(tray) = app.tray_by_id("hub-tray") {
        let _ = tray.set_tooltip(Some(tip));
    }
}

// A single supervisor owns each plugin's long-lived futures. Dropping the
// worker on a revision closes WebSockets, stops timers and cancels child I/O.
pub(crate) fn start(app: &AppHandle) {
    for plugin in PLUGINS {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let state = app.state::<AppState>();
            let mut revisions = state.plugin_events.revisions[plugin.id].subscribe();
            loop {
                let cfg = {
                    let cfg = state.config.read().await;
                    revisions.borrow_and_update();
                    cfg.plugins.clone()
                };
                if plugin.enabled(&cfg) {
                    tokio::select! {
                        biased;
                        _=revisions.changed()=>{},
                        _=(plugin.background)(app.clone(),cfg)=>{if revisions.changed().await.is_err(){return;}},
                    }
                } else if revisions.changed().await.is_err() {
                    return;
                }
                tooltip(&app, plugin.id, None);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::HubConfig;

    #[test]
    fn default_config_matches_spec_ports() {
        let cfg = PluginConfig::default();
        assert_eq!(cfg.magpie.magpie_url, "http://127.0.0.1:3425");
        assert_eq!(cfg.magpie.magpie_token, "magpie");
        assert_eq!(cfg.aria2.aria2_rpc_url, "http://127.0.0.1:6800/jsonrpc");
    }

    #[test]
    fn legacy_settings_survive_disabling_and_never_expose_credentials() {
        let mut cfg: HubConfig = serde_json::from_value(json!({
            "magpie_url":"http://localhost:8111","magpie_token":"test-token",
            "aria2_secret":"test-rpc","aria2_split":7,"aria2_download_dir":"D:/demo",
            "theme":"dark"}))
        .unwrap();
        let p = registered("aria2").unwrap();
        let gateway = registered("magpie").unwrap();
        assert!(p.enabled(&cfg.plugins) && gateway.enabled(&cfg.plugins));
        assert_eq!(p.info(&cfg.plugins)["settings"]["split"], 7);
        assert_eq!(
            gateway.info(&cfg.plugins)["settings"]["url"],
            "http://localhost:8111"
        );
        assert!(!p.info(&cfg.plugins).to_string().contains("test-rpc"));
        assert!(!gateway
            .info(&cfg.plugins)
            .to_string()
            .contains("test-token"));
        p.update(&mut cfg.plugins, Some(false), Some(json!({"dir":"D:/new"})))
            .unwrap();
        let saved = serde_json::to_string(&cfg).unwrap();
        let next: HubConfig = serde_json::from_str(&saved).unwrap();
        assert_eq!(next.plugins.aria2.aria2_secret, "test-rpc");
        assert_eq!(next.plugins.aria2.aria2_download_dir, "D:/new");
        assert_eq!(
            next.plugins.aria2.aria2_rpc_url,
            "http://127.0.0.1:6800/jsonrpc"
        );
        assert_eq!(next.plugins.magpie.magpie_token, "test-token");
        assert_eq!(next.theme, "dark");
        assert!(p.check(&next.plugins, Some("control")).is_err());
        assert!(gateway.check(&next.plugins, Some("models")).is_ok());
    }

    #[test]
    fn scoped_commands_and_settings_are_validated() {
        let mut cfg = PluginConfig::default();
        assert!(registered("unknown").is_err());
        assert!(aria2::PLUGIN.check(&cfg, Some("models")).is_err());
        assert!(magpie::PLUGIN.check(&cfg, Some("open")).is_err());
        for patch in [
            json!({"split":0}),
            json!({"token":"x"}),
            json!({"url":"file:///a"}),
        ] {
            assert!(aria2::PLUGIN.update(&mut cfg, None, Some(patch)).is_err());
        }
        magpie::PLUGIN
            .update(&mut cfg, None, Some(json!({"url":"http://localhost:3434"})))
            .unwrap();
        assert!(cfg.magpie.magpie_token.is_empty());
    }

    pub(super) fn state() -> AppState {
        AppState {
            config: Default::default(),
            config_path: Default::default(),
            plugin_events: Default::default(),
            window_state_path: Default::default(),
            http: http_client(),
            herdr: Default::default(),
            last_maximized: Default::default(),
            agent_sessions_path: Default::default(),
            agent_sessions: Default::default(),
            subagent_ext_path: Default::default(),
            mcp: None,
            nexus_state_path: Default::default(),
            nexus_state: Default::default(),
        }
    }

    // Exercise the actual HTTP transport and command dispatcher, with no
    // installed provider or download daemon. The listener only accepts loopback.
    pub(super) async fn server(body: Value) -> (String, tokio::task::JoinHandle<String>) {
        server_status("200 OK".into(), body).await
    }

    async fn server_status(
        status: String,
        body: Value,
    ) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut buf = [0; 4096];
                let n = conn.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                bytes.extend_from_slice(&buf[..n]);
                let request = String::from_utf8_lossy(&bytes);
                if let Some((headers, data)) = request.split_once("\r\n\r\n") {
                    let size = headers
                        .lines()
                        .filter_map(|s| s.split_once(':'))
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if data.len() >= size {
                        break;
                    }
                }
            }
            let body = body.to_string();
            let response=format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",body.len(),body);
            conn.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8(bytes).unwrap()
        });
        (url, task)
    }

    #[tokio::test]
    async fn running_native_plugins_send_scoped_settings_and_return_typed_data() {
        let state = state();
        let (url, request) = server(json!({"jsonrpc":"2.0","result":"gid-1"})).await;
        aria2::PLUGIN.update(&mut state.config.write().await.plugins,None,Some(json!({
            "url":format!("{url}/jsonrpc"),"secret":"demo-rpc","dir":"D:/downloads","split":8
        }))).unwrap();
        assert_eq!(
            download(&state, "https://example.org/demo").await.unwrap(),
            "gid-1"
        );
        let raw = request.await.unwrap();
        assert!(raw.starts_with("POST /jsonrpc "));
        let call: Value = serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(call["method"], "aria2.addUri");
        assert_eq!(call["params"][0], "token:demo-rpc");
        assert_eq!(call["params"][2]["split"], "8");
        assert_eq!(call["params"][2]["dir"], "D:/downloads");
        let (url, request) = server(json!({"data":[{"id":"demo/panel","owned_by":"demo"}]})).await;
        magpie::PLUGIN
            .update(
                &mut state.config.write().await.plugins,
                None,
                Some(json!({
                    "url":url,"token":"demo-test-token"
                })),
            )
            .unwrap();
        let models = invoke(&state, "magpie", "models", json!({})).await.unwrap();
        let raw = request.await.unwrap();
        assert!(raw.starts_with("GET /v1/models "));
        assert!(raw
            .to_ascii_lowercase()
            .contains("authorization: bearer demo-test-token"));
        assert_eq!(models[0]["id"], "demo/panel");
        let (test_url, test_request) = server(json!({"data":[]})).await;
        invoke(&state, "magpie", "test", json!({"url":test_url}))
            .await
            .unwrap();
        assert!(!test_request
            .await
            .unwrap()
            .to_ascii_lowercase()
            .contains("authorization:"));
        assert_eq!(state.config.read().await.plugins.magpie.magpie_url, url);
    }

    #[tokio::test]
    async fn plugin_transport_keeps_auth_on_the_selected_origin_and_out_of_errors() {
        let state = state();
        let destination = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect = format!(
            "307 Temporary Redirect\r\nLocation: http://{}/other",
            destination.local_addr().unwrap()
        );
        let (url, first) = server_status(redirect, json!({})).await;
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            invoke(
                &state,
                "aria2",
                "test",
                json!({"url":url,"secret":"demo-redirection"}),
            ),
        )
        .await
        .unwrap();
        assert!(result.unwrap_err().contains("307"));
        assert!(first.await.unwrap().contains("demo-redirection"));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(60), destination.accept())
                .await
                .is_err()
        );

        let (url, request) =
            server(json!({"error":{"message":"invalid token:demo-rpc-key"}})).await;
        let err = invoke(
            &state,
            "aria2",
            "test",
            json!({"url":url,"secret":"token:demo-rpc-key"}),
        )
        .await
        .unwrap_err();
        request.await.unwrap();
        assert!(!err.contains("demo-rpc-key") && err.contains("invalid"));

        let (url, request) = server_status(
            "401 Unauthorized".into(),
            json!({"error":{"message":"invalid demo-gateway-key"}}),
        )
        .await;
        let err = invoke(
            &state,
            "magpie",
            "test",
            json!({"url":url,"token":"demo-gateway-key"}),
        )
        .await
        .unwrap_err();
        request.await.unwrap();
        assert!(!err.contains("demo-gateway-key") && err.contains("401"));
    }

    #[tokio::test]
    async fn disable_cancels_inflight_rpc_and_blocks_tray_and_scheduled_calls() {
        use tokio::net::TcpListener;
        let state = state();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        state.config.write().await.plugins.aria2.aria2_rpc_url =
            format!("http://{}/jsonrpc", listener.local_addr().unwrap());
        let mut call = Box::pin(invoke(&state, "aria2", "overview", json!({})));
        let _conn = tokio::select! {
            c=listener.accept()=>c.unwrap(),
            r=&mut call=>panic!("Unexpected response {r:?}"),
            _=tokio::time::sleep(std::time::Duration::from_secs(4))=>panic!("No loopback connection"),
        };
        let (_, gateway) = permit(&state, &magpie::PLUGIN, None).await.unwrap();
        aria2::PLUGIN
            .update(&mut state.config.write().await.plugins, Some(false), None)
            .unwrap();
        state.plugin_events.revisions["aria2"].send_replace(());
        assert!(call.await.unwrap_err().contains("停用"));
        assert!(!gateway.has_changed().unwrap());
        assert!(download(&state, "https://example.org/file")
            .await
            .unwrap_err()
            .contains("停用"));
        assert!(invoke(&state, "aria2", "pauseAll", json!({}))
            .await
            .unwrap_err()
            .contains("停用"));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), listener.accept())
                .await
                .is_err()
        );
    }
}
