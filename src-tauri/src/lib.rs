pub mod commands;
pub mod mcp_bridge;
pub mod models;
pub mod plugins;
use plugins::{plugin_configure, plugin_invoke, plugin_list};
#[cfg(target_os = "windows")]
mod single_instance;
#[cfg(target_os = "windows")]
pub mod win_frame;
pub mod window_state;

use commands::{
    attachments::{herdr_stage_attachment, herdr_read_attachment, herdr_save_attachment, herdr_put_attachment},
    herdr::{
        herdr_agent_catalog, herdr_agent_create, herdr_agent_delete, herdr_agent_list,
        herdr_list_agents, herdr_set_agent_enabled, herdr_add_custom_agent, herdr_remove_custom_agent,
        herdr_agent_rename, herdr_agent_send, herdr_agent_slash_commands, herdr_agent_mentions, herdr_create_project, herdr_ensure_temp_chat_dir,
        herdr_agent_history_delete,
        herdr_agent_fork,
        herdr_activity_scan, herdr_continue_agent_session, herdr_get_agent_session, herdr_get_chat_transcript, herdr_get_conversation,
        herdr_get_transcript, herdr_interrupt, herdr_kill, herdr_list_agent_sessions, herdr_list_terminals,
        herdr_message_pages,
        herdr_open_agent_native, herdr_open_native, herdr_run_agent, herdr_rpc,
        herdr_send_prompt, herdr_status, herdr_subscribe_stream, herdr_unsubscribe_stream,
        hub_pick_folder,
    },
    approvals::{herdr_approval_resolve, herdr_approvals_pending},
    hub_copy_text, hub_load_config, hub_save_config,
    nexus::hive::{hive_start, hive_message},
    nexus::{
        nexus_add_memory, nexus_ask_brain, nexus_cancel_plan, nexus_clear_chat,
        nexus_delete_memory, nexus_delete_schedule, nexus_dispatch_plan, nexus_load_state, nexus_read_docs,
        nexus_run_schedule_now, nexus_set_brain, nexus_toggle_memory_pin, nexus_toggle_schedule,
        nexus_update_profile, nexus_upsert_schedule, nexus_write_doc, swarm_add_member,
        swarm_clear_room, swarm_create_room, swarm_delete_room, swarm_post_message,
        swarm_proactive_ping, swarm_remove_member, swarm_set_goal, swarm_set_member_model,
        swarm_set_member_reasoning, swarm_set_project_dir, swarm_toggle_relay,
    },
};
use models::{AppState, HubConfig, WindowStatePayload};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static RESIZE_SAVE_SEQ: AtomicU64 = AtomicU64::new(0);
use tauri::{
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, WindowEvent,
};
use tokio::sync::RwLock;

fn load_persisted_config(path: &PathBuf) -> HubConfig {
    if let Ok(content) = std::fs::read_to_string(path) {
        if let Ok(cfg) = serde_json::from_str::<HubConfig>(&content) {
            return cfg;
        }
    }
    HubConfig::default()
}

use std::sync::atomic::AtomicU8;

// 0 = acrylic, 1 = acrylic-light, 2 = acrylic-strong, 3 = mica, 4 = off
static CURRENT_VIBRANCY_MODE: AtomicU8 = AtomicU8::new(0);

fn parse_vibrancy_mode(mode: &str) -> u8 {
    match mode.trim().to_ascii_lowercase().as_str() {
        "acrylic-light" | "light" => 1,
        "acrylic-strong" | "strong" => 2,
        "mica" => 3,
        "off" | "none" | "solid" => 4,
        _ => 0,
    }
}

fn current_theme_dark(app: &AppHandle) -> bool {
    app.try_state::<AppState>()
        .and_then(|s| s.config.try_read().ok().map(|cfg| cfg.theme == "dark"))
        .unwrap_or(false)
}

fn reapply_window_vibrancy(app: &AppHandle) {
    let app_handle = app.clone();
    let dark = current_theme_dark(app);
    let _ = app.run_on_main_thread(move || {
        if let Some(window) = app_handle.get_webview_window("main") {
            let _ = apply_window_theme_vibrancy(&window, dark);
        }
    });
}

fn toggle_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let visible = window.is_visible().unwrap_or(false);
        if visible {
            let _ = window.hide();
            let _ = app.emit("hub-window-visibility", false);
        } else {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
            let _ = apply_window_theme_vibrancy(&window, current_theme_dark(app));
            let _ = app.emit("hub-window-visibility", true);
        }
    }
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        let _ = apply_window_theme_vibrancy(&window, current_theme_dark(app));
        let _ = app.emit("hub-window-visibility", true);
    }
}

fn apply_window_theme_vibrancy(window: &tauri::WebviewWindow, dark: bool) -> bool {
    #[cfg(target_os = "windows")]
    {
        win_frame::set_immersive_dark_mode(window, dark);
        let mode = CURRENT_VIBRANCY_MODE.load(Ordering::Acquire);
        if mode == 4 {
            let _ = window_vibrancy::clear_acrylic(window);
            let _ = window_vibrancy::clear_mica(window);
            return false;
        }
        if mode == 3 {
            let _ = window_vibrancy::clear_acrylic(window);
            if window_vibrancy::apply_mica(window, Some(dark)).is_ok() {
                return true;
            }
        }
        let tint = match (mode, dark) {
            (1, true) => Some((18, 22, 32, 92)),
            (1, false) => Some((246, 249, 255, 96)),
            (2, true) => Some((18, 22, 32, 198)),
            (2, false) => Some((246, 249, 255, 208)),
            (_, true) => Some((18, 22, 32, 138)),
            (_, false) => Some((246, 249, 255, 148)),
        };
        let _ = window_vibrancy::clear_mica(window);
        if window_vibrancy::apply_acrylic(window, tint).is_ok() {
            return true;
        }
        if window_vibrancy::apply_mica(window, Some(dark)).is_ok() {
            return true;
        }
        false
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, dark);
        false
    }
}

#[tauri::command]
fn hub_focus_window(app: AppHandle) {
    show_main_window(&app);
}

#[tauri::command]
fn hub_get_window_state(window: tauri::WebviewWindow) -> WindowStatePayload {
    WindowStatePayload {
        maximized: window.is_maximized().unwrap_or(false),
        focused: window.is_focused().unwrap_or(true),
    }
}

#[tauri::command]
fn hub_set_theme(app: AppHandle, dark: bool, vibrancy: Option<String>) {
    if let Some(v) = vibrancy {
        CURRENT_VIBRANCY_MODE.store(parse_vibrancy_mode(&v), Ordering::Release);
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = apply_window_theme_vibrancy(&window, dark);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(target_os = "windows")]
    let Some(instance) = single_instance::claim().expect("无法初始化单实例事件") else {
        return;
    };
    let http = plugins::http_client();

    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(move |app| {
            let config_dir = app
                .path()
                .app_config_dir()
                .unwrap_or_else(|_| PathBuf::from("."));
            let config_path = config_dir.join("config.json");
            let window_state_path = config_dir.join("window-state.json");
            let nexus_state_path = config_dir.join("nexus_state.json");
            let agent_sessions_path = config_dir.join("agent_sessions.json");
            let herdr_dir = config_dir.join("herdr");
            let subagent_ext_path = herdr_dir.join("herdr-subagent.ts");
            let _ = std::fs::create_dir_all(&herdr_dir);
            let _ = commands::herdr::ensure_subagent_extension(&subagent_ext_path);
            let initial_cfg = load_persisted_config(&config_path);
            let initial_nexus = commands::nexus::load_persisted_nexus_state(&nexus_state_path);
            let saved_win = window_state::load(&window_state_path);
            let initial_max = saved_win.is_some_and(|s| s.maximized);
            let initial_dark = initial_cfg.theme == "dark";

            let mcp = match tauri::async_runtime::block_on(
                mcp_bridge::McpBridge::start_for_app(app.handle().clone()),
            ) {
                Ok(bridge) => Some(bridge),
                Err(err) => {
                    eprintln!("启动本地 MCP Bridge 失败：{err}");
                    None
                }
            };
            let menu = plugins::menu(app.handle(), &initial_cfg.plugins)?;
            app.manage(AppState {
                http,
                config: RwLock::new(initial_cfg),
                plugin_events: Default::default(),
                config_path,
                window_state_path,
                last_maximized: AtomicBool::new(initial_max),
                herdr: commands::herdr::HerdClient::default(),
                agent_sessions_path: agent_sessions_path.clone(),
                agent_sessions: RwLock::new(commands::herdr::load_agent_sessions(&agent_sessions_path)),
                subagent_ext_path: subagent_ext_path.clone(),
                nexus_state_path,
                nexus_state: RwLock::new(initial_nexus),
                mcp,
            });

            if let Some(window) = app.get_webview_window("main") {
                let monitor = window.current_monitor().ok().flatten();
                let _ = window_state::place(&window, monitor.as_ref(), saved_win);
                #[cfg(target_os = "windows")]
                {
                    let _ = win_frame::install(&window, false);
                }
                let vib_ok = apply_window_theme_vibrancy(&window, initial_dark);
                #[cfg(target_os = "windows")]
                if !vib_ok {
                    let _ = win_frame::install(&window, true);
                }
                #[cfg(target_os = "windows")]
                {
                    let vib_app = app.handle().clone();
                    tauri::async_runtime::spawn(async move {
                        for delay_ms in [180u64, 550u64] {
                            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                            reapply_window_vibrancy(&vib_app);
                        }
                    });
                }
            }

            let mut tray_builder = TrayIconBuilder::with_id("hub-tray")
                .menu(&menu)
                .tooltip("Herdeck")
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_main_window(app),
                    "quit" => {
                        app.exit(0);
                    }
                    action => plugins::menu_action(app, action),
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle_main_window(tray.app_handle());
                    }
                });

            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            tray_builder.build(app)?;
            #[cfg(target_os = "windows")]
            single_instance::listen(instance, app.handle().clone())?;

            plugins::start(app.handle());
            commands::nexus::spawn_nexus_scheduler_loop(app.handle().clone());
            tauri::async_runtime::spawn(commands::herdr::activity_notify_loop(
                app.handle().clone(),
            ));
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                app_handle
                    .state::<AppState>()
                    .herdr
                    .ensure_events_loop(app_handle.clone())
                    .await;
            });
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::Focused(focused) => {
                let maximized = window.is_maximized().unwrap_or(false);
                let _ = window.app_handle().emit(
                    "hub-window-state",
                    WindowStatePayload {
                        maximized,
                        focused: *focused,
                    },
                );
                #[cfg(target_os = "windows")]
                if *focused {
                    if let Some(wv) = window.app_handle().get_webview_window(window.label()) {
                        win_frame::ensure_owner_focus(&wv);
                    }
                }
            }
            WindowEvent::Resized(_) => {
                if !window.is_minimized().unwrap_or(false) {
                    let maximized = window.is_maximized().unwrap_or(false);
                    let focused = window.is_focused().unwrap_or(true);
                    let app = window.app_handle().clone();
                    let label = window.label().to_string();
                    let state = app.state::<AppState>();
                    state.last_maximized.store(maximized, Ordering::Release);
                    let _ = app.emit(
                        "hub-window-state",
                        WindowStatePayload { maximized, focused },
                    );
                    let seq = RESIZE_SAVE_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        if RESIZE_SAVE_SEQ.load(Ordering::Acquire) != seq {
                            return;
                        }
                        if let Some(wv) = app.get_webview_window(&label) {
                            if !wv.is_minimized().unwrap_or(false) {
                                let state = app.state::<AppState>();
                                let is_max = state.last_maximized.load(Ordering::Acquire);
                                if let Ok(saved) = window_state::capture(&wv, is_max) {
                                    let _ = window_state::save(&state.window_state_path, saved);
                                }
                            }
                        }
                    });
                }
            }
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let state = window.app_handle().state::<AppState>();
                let last_max = state.last_maximized.load(Ordering::Acquire);
                if let Some(wv) = window.app_handle().get_webview_window(window.label()) {
                    if let Ok(saved) = window_state::capture(&wv, last_max) {
                        let _ = window_state::save(&state.window_state_path, saved);
                    }
                }
                let _ = window.hide();
                let _ = window.app_handle().emit("hub-window-visibility", false);
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            hub_load_config,
            hub_save_config,
            herdr_approvals_pending,
            herdr_approval_resolve,
            hub_copy_text,
            mcp_bridge::hub_mcp_info,
            hub_focus_window,
            hub_get_window_state,
            commands::project_files::project_files_pick,
            commands::project_files::project_files_list,
            commands::project_files::project_files_preview,
            commands::project_files::project_files_revoke,
            hub_set_theme,
            plugin_list,
            plugin_configure,
            plugin_invoke,
            herdr_agent_list,
            herdr_list_agents,
            herdr_set_agent_enabled,
            herdr_add_custom_agent,
            herdr_remove_custom_agent,
            herdr_agent_create,
            herdr_agent_delete,
            herdr_agent_rename,
            herdr_agent_send,
            herdr_stage_attachment,
            herdr_read_attachment,
            herdr_save_attachment,
            herdr_put_attachment,
            herdr_agent_catalog,
            herdr_agent_slash_commands,
            herdr_agent_mentions,
            herdr_open_agent_native,
            herdr_status,
            herdr_list_terminals,
            herdr_get_conversation,
            herdr_get_transcript,
            herdr_get_agent_session,
            herdr_agent_history_delete,
            herdr_agent_fork,
            herdr_get_chat_transcript,
            herdr_continue_agent_session,
            herdr_activity_scan,
            herdr_list_agent_sessions,
            herdr_message_pages,
            herdr_rpc,
            herdr_send_prompt,
            herdr_run_agent,
            commands::run_control::herdr_running_turns,
            commands::run_control::herdr_cancel_turn,
            commands::run_control::herdr_steer_turn,
            herdr_interrupt,
            herdr_kill,
            herdr_subscribe_stream,
            herdr_unsubscribe_stream,
            herdr_open_native,
            herdr_create_project,
            herdr_ensure_temp_chat_dir,
            hub_pick_folder,
            nexus_load_state,
            nexus_set_brain,
            nexus_clear_chat,
            nexus_ask_brain,
            nexus_dispatch_plan,
            nexus_cancel_plan,
            nexus_add_memory,
            nexus_delete_memory,
            nexus_toggle_memory_pin,
            nexus_upsert_schedule,
            nexus_delete_schedule,
            nexus_toggle_schedule,
            nexus_run_schedule_now,
            nexus_update_profile,
            nexus_read_docs,
            nexus_write_doc,
            hive_start,
            hive_message,
            swarm_create_room,
            swarm_delete_room,
            swarm_add_member,
            swarm_remove_member,
            swarm_set_member_model,
            swarm_set_member_reasoning,
            swarm_set_project_dir,
            swarm_set_goal,
            swarm_toggle_relay,
            swarm_clear_room,
            swarm_post_message,
            swarm_proactive_ping
        ])
        .run(tauri::generate_context!())
        .expect("error while running Herdeck");
}
