#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod engine;

use engine::{hivenet_root, load_config, run_sync, save_config, Config};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};

#[derive(Clone, Default)]
struct AppState {
    running: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    dirty: Arc<Mutex<Option<Instant>>>,
}

#[tauri::command]
fn get_config(app: AppHandle) -> Config {
    load_config(&app)
}

#[tauri::command]
fn set_config(app: AppHandle, cfg: Config) -> Result<(), String> {
    save_config(&app, &cfg)
}

#[tauri::command]
fn hivenet_status() -> Option<String> {
    hivenet_root().map(|p| p.to_string_lossy().to_string())
}

#[tauri::command]
fn cancel_sync(state: State<AppState>) {
    state.cancel.store(true, Ordering::Relaxed);
}

#[tauri::command]
fn is_running(state: State<AppState>) -> bool {
    state.running.load(Ordering::Relaxed)
}

fn spawn_sync(app: AppHandle, state: AppState) {
    if state.running.swap(true, Ordering::SeqCst) {
        return; // ya hay una en curso
    }
    state.cancel.store(false, Ordering::Relaxed);
    std::thread::spawn(move || {
        let cfg = load_config(&app);
        let _ = app.emit("sync-state", "running");
        let res = run_sync(&app, &cfg, &state.cancel);
        match res {
            Ok(msg) => {
                let _ = app.emit("sync-finished", serde_json::json!({ "ok": true, "message": msg }));
            }
            Err(e) => {
                let _ = app.emit("sync-finished", serde_json::json!({ "ok": false, "message": e }));
            }
        }
        state.running.store(false, Ordering::SeqCst);
        let _ = app.emit("sync-state", "idle");
    });
}

#[tauri::command]
fn start_sync(app: AppHandle, state: State<AppState>) {
    spawn_sync(app, state.inner().clone());
}

/// Vigila la carpeta de origen y lanza una sincronización tras 30 s sin cambios.
fn start_watcher(app: AppHandle, state: AppState) {
    std::thread::spawn(move || {
        use notify::{RecursiveMode, Watcher};
        let mut watched = String::new();
        let mut watcher: Option<notify::RecommendedWatcher> = None;
        loop {
            let cfg = load_config(&app);
            let want = if cfg.auto { cfg.source.clone() } else { String::new() };
            if want != watched {
                watcher = None;
                watched = want.clone();
                if !want.is_empty() && std::path::Path::new(&want).is_dir() {
                    let dirty = state.dirty.clone();
                    if let Ok(mut w) = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
                        if ev.is_ok() {
                            *dirty.lock().unwrap() = Some(Instant::now());
                        }
                    }) {
                        if w.watch(std::path::Path::new(&want), RecursiveMode::Recursive).is_ok() {
                            watcher = Some(w);
                        }
                    }
                }
            }
            if watcher.is_some() && !state.running.load(Ordering::Relaxed) {
                let fire = matches!(*state.dirty.lock().unwrap(), Some(t) if t.elapsed() >= Duration::from_secs(30));
                if fire {
                    *state.dirty.lock().unwrap() = None;
                    spawn_sync(app.clone(), state.clone());
                }
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    });
}

fn main() {
    let state = AppState::default();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(state.clone())
        .setup(move |app| {
            start_watcher(app.handle().clone(), state.clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![get_config, set_config, hivenet_status, start_sync, cancel_sync, is_running])
        .run(tauri::generate_context!())
        .expect("error al iniciar HiveSync");
}
