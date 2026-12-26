#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod dwm;
mod monitor;
mod win32;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, State};

use crate::monitor::{MonitorCommand, MonitorHandle, MonitorSnapshot, RefreshSpeed};
use crate::win32::{ProcessPriority, ServiceAction};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppSettings {
    pub tray_enabled: bool,
    pub last_larp_ms: f64,
    pub last_larp_mode: String,
    pub larp_cold_ms: Option<f64>,
    pub larp_tray_ms: Option<f64>,
    pub taskmgr_ms: Option<f64>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            tray_enabled: true,
            last_larp_ms: 0.0,
            last_larp_mode: "Inicialização a frio".to_string(),
            larp_cold_ms: None,
            larp_tray_ms: None,
            taskmgr_ms: None,
        }
    }
}

fn settings_file_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("LarpManager").join("settings.json"))
}

fn load_settings() -> AppSettings {
    let Some(path) = settings_file_path() else {
        return AppSettings::default();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return AppSettings::default();
    };
    serde_json::from_str::<AppSettings>(&raw).unwrap_or_default()
}

fn save_settings(settings: &AppSettings) {
    let Some(path) = settings_file_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(settings) {
        let _ = std::fs::write(path, json);
    }
}

struct TimingTracker {
    boot_instant: Instant,
    cold_recorded: bool,
    wake_instant: Option<Instant>,
    configured_speed: RefreshSpeed,
}

struct AppState {
    monitor: MonitorHandle,
    icon_cache: Mutex<HashMap<String, Option<String>>>,
    settings: Arc<Mutex<AppSettings>>,
    timing: Mutex<TimingTracker>,
}

fn wake_main_window(app: &tauri::AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        let restore_speed = if let Ok(mut t) = state.timing.lock() {
            t.wake_instant = Some(Instant::now());
            t.configured_speed
        } else {
            RefreshSpeed::Normal
        };
        state.monitor.send(MonitorCommand::SetSpeed(restore_speed));
        state.monitor.send(MonitorCommand::RefreshNow);
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
    let _ = app.emit("app-woken", ());
}

fn hide_main_to_tray(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.hide();
    }
    if let Some(state) = app.try_state::<AppState>() {
        // Sleep at 0% CPU while hidden in the System Tray
        state
            .monitor
            .send(MonitorCommand::SetSpeed(RefreshSpeed::Paused));
    }
}

#[tauri::command]
fn get_snapshot(state: State<'_, AppState>) -> MonitorSnapshot {
    (*state.monitor.snapshot()).clone()
}

#[tauri::command]
fn refresh_now(state: State<'_, AppState>) {
    state.monitor.send(MonitorCommand::RefreshNow);
    state.monitor.send(MonitorCommand::RefreshServices);
}

#[tauri::command]
fn set_refresh_speed(state: State<'_, AppState>, speed: String) {
    let parsed = match speed.as_str() {
        "high" => RefreshSpeed::High,
        "low" => RefreshSpeed::Low,
        "paused" => RefreshSpeed::Paused,
        _ => RefreshSpeed::Normal,
    };
    if let Ok(mut t) = state.timing.lock() {
        t.configured_speed = parsed;
    }
    state.monitor.send(MonitorCommand::SetSpeed(parsed));
}

#[tauri::command]
fn set_polling_flags(state: State<'_, AppState>, collect_gpu: bool, collect_per_core: bool) {
    state.monitor.send(MonitorCommand::SetPollingFlags {
        collect_gpu,
        collect_per_core,
    });
}

#[tauri::command]
fn clear_app_history(state: State<'_, AppState>) {
    state.monitor.send(MonitorCommand::ClearAppHistory);
}

#[tauri::command]
fn kill_process(state: State<'_, AppState>, pid: u32) {
    state.monitor.send(MonitorCommand::KillProcess(pid));
}

#[tauri::command]
fn kill_process_tree(state: State<'_, AppState>, pid: u32) {
    state.monitor.send(MonitorCommand::KillProcessTree(pid));
}

#[tauri::command]
fn restart_explorer_cmd() {
    win32::restart_explorer();
}

#[tauri::command]
fn set_priority(state: State<'_, AppState>, pid: u32, priority: String) {
    let parsed = match priority.as_str() {
        "realtime" => ProcessPriority::Realtime,
        "high" => ProcessPriority::High,
        "above_normal" => ProcessPriority::AboveNormal,
        "below_normal" => ProcessPriority::BelowNormal,
        "idle" => ProcessPriority::Idle,
        _ => ProcessPriority::Normal,
    };
    state.monitor.send(MonitorCommand::SetPriority(pid, parsed));
}

#[tauri::command]
fn get_affinity(pid: u32) -> Option<(usize, usize)> {
    win32::get_process_affinity(pid)
}

#[tauri::command]
fn set_affinity(state: State<'_, AppState>, pid: u32, mask: usize) {
    state.monitor.send(MonitorCommand::SetAffinity(pid, mask));
}

#[tauri::command]
fn control_service_cmd(state: State<'_, AppState>, name: String, action: String) {
    let parsed = match action.as_str() {
        "start" => ServiceAction::Start,
        "stop" => ServiceAction::Stop,
        _ => ServiceAction::Restart,
    };
    state
        .monitor
        .send(MonitorCommand::ControlService(name, parsed));
}

#[tauri::command]
fn set_startup_enabled_cmd(
    state: State<'_, AppState>,
    name: String,
    is_system: bool,
    enabled: bool,
) {
    state.monitor.send(MonitorCommand::SetStartupEnabled {
        name,
        is_system,
        enabled,
    });
}

#[tauri::command]
fn open_file_location_cmd(path: String) {
    win32::open_file_location(&path);
}

#[tauri::command]
fn show_file_properties_cmd(path: String) {
    win32::show_file_properties(&path);
}

#[tauri::command]
fn run_new_task_cmd(command_line: String, as_admin: bool) {
    win32::run_new_task_elevated(&command_line, as_admin);
}

#[tauri::command]
fn launch_resource_monitor_cmd() {
    win32::launch_resource_monitor();
}

#[tauri::command]
fn launch_services_msc_cmd() {
    win32::launch_services_msc();
}

#[tauri::command]
fn get_ctrl_shift_esc_cmd() -> bool {
    win32::get_ctrl_shift_esc_replaced()
}

#[tauri::command]
fn set_ctrl_shift_esc_cmd(enabled: bool) -> Result<bool, String> {
    win32::set_ctrl_shift_esc_replaced(enabled)
}

#[tauri::command]
fn get_app_settings(state: State<'_, AppState>) -> AppSettings {
    state
        .settings
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default()
}

#[tauri::command]
fn set_tray_enabled_cmd(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> AppSettings {
    if let Some(tray) = app.tray_by_id("main-tray") {
        let _ = tray.set_visible(enabled);
    }
    if let Ok(mut s) = state.settings.lock() {
        s.tray_enabled = enabled;
        save_settings(&s);
        return s.clone();
    }
    AppSettings::default()
}

#[tauri::command]
fn request_close_main(app: tauri::AppHandle, state: State<'_, AppState>) {
    let tray_on = state
        .settings
        .lock()
        .map(|s| s.tray_enabled)
        .unwrap_or(true);
    if tray_on {
        hide_main_to_tray(&app);
    } else {
        app.exit(0);
    }
}

#[tauri::command]
fn notify_ui_ready(app: tauri::AppHandle, state: State<'_, AppState>) -> AppSettings {
    let mut measured: Option<(f64, &'static str, bool)> = None;
    if let Ok(mut t) = state.timing.lock() {
        if let Some(wake_t) = t.wake_instant.take() {
            let ms = (wake_t.elapsed().as_secs_f64() * 1000.0).max(0.4);
            measured = Some((ms, "Bandeja (Instantâneo)", true));
        } else if !t.cold_recorded {
            t.cold_recorded = true;
            let ms = (t.boot_instant.elapsed().as_secs_f64() * 1000.0).max(1.0);
            measured = Some((ms, "Inicialização a frio", false));
        }
    }

    if let Ok(mut s) = state.settings.lock() {
        if let Some((ms, mode, is_tray)) = measured {
            s.last_larp_ms = ms;
            s.last_larp_mode = mode.to_string();
            if is_tray {
                s.larp_tray_ms = Some(ms);
            } else {
                s.larp_cold_ms = Some(ms);
            }
            save_settings(&s);
        }
        let cloned = s.clone();
        let _ = app.emit("settings-updated", &cloned);
        return cloned;
    }
    AppSettings::default()
}

#[tauri::command]
async fn open_metric_window(app: tauri::AppHandle, metric: String) -> Result<(), String> {
    let clean = match metric.as_str() {
        "cpu" | "mem" | "disk" | "net" | "gpu" => metric.as_str(),
        _ => "cpu",
    };
    let label = format!("metric-{clean}");
    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.unminimize();
        let _ = existing.set_focus();
        return Ok(());
    }
    let title = match clean {
        "cpu" => "LarpManager · CPU",
        "mem" => "LarpManager · Memória",
        "disk" => "LarpManager · Disco",
        "net" => "LarpManager · Rede",
        "gpu" => "LarpManager · GPU",
        _ => "LarpManager",
    };
    let url = tauri::WebviewUrl::App("index.html".into());
    let win = tauri::WebviewWindowBuilder::new(&app, &label, url)
        .title(title)
        .inner_size(360.0, 225.0)
        .min_inner_size(260.0, 170.0)
        .decorations(false)
        .transparent(true)
        .background_color(tauri::window::Color(14, 15, 24, 0))
        .resizable(true)
        .always_on_top(true)
        .center()
        .build()
        .map_err(|e| format!("Falha ao abrir janela: {e}"))?;

    dwm::apply_window_blur(&win);
    Ok(())
}

#[tauri::command]
async fn get_exe_icon_data_url(
    state: State<'_, AppState>,
    exe_path: String,
) -> Result<Option<String>, String> {
    if exe_path.is_empty() {
        return Ok(None);
    }
    if let Ok(guard) = state.icon_cache.lock() {
        if let Some(cached) = guard.get(&exe_path) {
            return Ok(cached.clone());
        }
    }
    let path_clone = exe_path.clone();
    let encoded = tauri::async_runtime::spawn_blocking(move || {
        win32::extract_exe_icon_rgba(&path_clone)
            .map(|(w, h, rgba)| encode_rgba_as_png_data_url(w as u32, h as u32, &rgba))
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Ok(mut guard) = state.icon_cache.lock() {
        guard.insert(exe_path, encoded.clone());
    }
    Ok(encoded)
}

fn encode_rgba_as_png_data_url(w: u32, h: u32, rgba: &[u8]) -> String {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn adler32(data: &[u8]) -> u32 {
        let (mut s1, mut s2) = (1u32, 0u32);
        for &b in data {
            s1 = (s1 + b as u32) % 65521;
            s2 = (s2 + s1) % 65521;
        }
        (s2 << 16) | s1
    }
    fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(tag);
        out.extend_from_slice(payload);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let stride = (w * 4) as usize;
    let mut raw = Vec::with_capacity((stride + 1) * h as usize);
    for row in 0..h as usize {
        raw.push(0u8);
        let off = row * stride;
        raw.extend_from_slice(&rgba[off..off + stride]);
    }

    let mut zlib = Vec::with_capacity(raw.len() + 16);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut pos = 0;
    while pos < raw.len() {
        let end = (pos + 65535).min(raw.len());
        let len = (end - pos) as u16;
        let is_last = u8::from(end == raw.len());
        zlib.push(is_last);
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw[pos..end]);
        pos = end;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &zlib);
    push_chunk(&mut png, b"IEND", &[]);
    format!("data:image/png;base64,{}", base64_encode(&png))
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn setup_system_tray(app: &tauri::App, initially_visible: bool) -> Result<(), tauri::Error> {
    let open_item = MenuItemBuilder::with_id("open", "Abrir LarpManager").build(app)?;
    let quit_item = MenuItemBuilder::with_id("quit", "Sair completamente").build(app)?;
    let menu = MenuBuilder::new(app)
        .items(&[&open_item, &quit_item])
        .build()?;

    let mut builder = TrayIconBuilder::with_id("main-tray")
        .tooltip("LarpManager")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app_handle, event| match event.id().as_ref() {
            "open" => wake_main_window(app_handle),
            "quit" => app_handle.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                wake_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    let tray = builder.build(app)?;
    if !initially_visible {
        let _ = tray.set_visible(false);
    }
    Ok(())
}

#[cfg(windows)]
const EMBEDDED_WEBVIEW2_LOADER: &[u8] = include_bytes!("../assets/WebView2Loader.dll");

fn main() {
    let boot_instant = Instant::now();

    // Single-instance fast wake: if LarpManager is already running in the tray (or open),
    // wake it in <1ms and exit this launcher process immediately.
    let Some(wake_event_raw) = win32::try_acquire_single_instance() else {
        return;
    };

    #[cfg(windows)]
    win32::ensure_embedded_webview2_loader(EMBEDDED_WEBVIEW2_LOADER);

    let result = tauri::Builder::default()
        .setup(move |app| {
            let initial_settings = load_settings();
            let tray_visible = initial_settings.tray_enabled;
            let settings_arc = Arc::new(Mutex::new(initial_settings));

            let settings_for_cb = Arc::clone(&settings_arc);
            let app_for_cb = app.handle().clone();
            let on_taskmgr = Arc::new(move |ms: f64| {
                if let Ok(mut s) = settings_for_cb.lock() {
                    s.taskmgr_ms = Some(ms);
                    save_settings(&s);
                    let _ = app_for_cb.emit("settings-updated", &*s);
                }
            });

            let monitor = MonitorHandle::start(app.handle().clone(), on_taskmgr)
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;

            app.manage(AppState {
                monitor,
                icon_cache: Mutex::new(HashMap::new()),
                settings: Arc::clone(&settings_arc),
                timing: Mutex::new(TimingTracker {
                    boot_instant,
                    cold_recorded: false,
                    wake_instant: None,
                    configured_speed: RefreshSpeed::Normal,
                }),
            });

            let _ = setup_system_tray(app, tray_visible);

            // Spawn background listener for instant wake signals from secondary `.exe` / `Ctrl+Shift+Esc` launches
            if wake_event_raw != 0 {
                let app_wake = app.handle().clone();
                std::thread::spawn(move || {
                    while win32::wait_for_wake_signal(wake_event_raw) {
                        wake_main_window(&app_wake);
                    }
                });
            }

            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_background_color(Some(tauri::window::Color(14, 15, 24, 0)));
                dwm::apply_window_blur(&window);

                let app_close = app.handle().clone();
                let settings_close = Arc::clone(&settings_arc);
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        let keep_in_tray = settings_close
                            .lock()
                            .map(|s| s.tray_enabled)
                            .unwrap_or(true);
                        if keep_in_tray {
                            api.prevent_close();
                            hide_main_to_tray(&app_close);
                        }
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            refresh_now,
            set_refresh_speed,
            set_polling_flags,
            clear_app_history,
            kill_process,
            kill_process_tree,
            restart_explorer_cmd,
            set_priority,
            get_affinity,
            set_affinity,
            control_service_cmd,
            set_startup_enabled_cmd,
            open_file_location_cmd,
            show_file_properties_cmd,
            run_new_task_cmd,
            launch_resource_monitor_cmd,
            launch_services_msc_cmd,
            get_exe_icon_data_url,
            get_ctrl_shift_esc_cmd,
            set_ctrl_shift_esc_cmd,
            get_app_settings,
            set_tray_enabled_cmd,
            request_close_main,
            notify_ui_ready,
            open_metric_window,
        ])
        .run(tauri::generate_context!());

    if let Err(err) = result {
        eprintln!("LarpManager Tauri error: {err}");
    }
}
