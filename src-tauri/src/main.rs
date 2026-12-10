#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod engine;

use engine::{hivenet_root, load_config, run_sync, save_config, Config};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};

#[derive(Clone, Default)]
struct AppState {
    running: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    /// Último cambio detectado por carpeta (id del par → instante).
    dirty: Arc<Mutex<HashMap<String, Instant>>>,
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

/// `only`: ids de las carpetas a sincronizar; `None` = todas las activas.
fn spawn_sync(app: AppHandle, state: AppState, only: Option<Vec<String>>) {
    if state.running.swap(true, Ordering::SeqCst) {
        return; // ya hay una en curso
    }
    state.cancel.store(false, Ordering::Relaxed);
    std::thread::spawn(move || {
        let cfg = load_config(&app);
        let _ = app.emit("sync-state", "running");
        let res = run_sync(&app, &cfg, only.as_deref(), &state.cancel);
        let payload = match res {
            Ok(msg) => serde_json::json!({ "ok": true, "message": msg }),
            Err(e) => serde_json::json!({ "ok": false, "message": e }),
        };
        let _ = app.emit("sync-finished", payload);
        state.running.store(false, Ordering::SeqCst);
        let _ = app.emit("sync-state", "idle");
    });
}

#[tauri::command]
fn start_sync(app: AppHandle, state: State<AppState>, ids: Option<Vec<String>>) {
    spawn_sync(app, state.inner().clone(), ids);
}

/// Vigila las carpetas de origen activas y sincroniza cada una 30 s después de su último cambio.
fn start_watcher(app: AppHandle, state: AppState) {
    std::thread::spawn(move || {
        use notify::{RecursiveMode, Watcher};
        let mut watched = String::new();
        let mut watchers: Vec<notify::RecommendedWatcher> = vec![];
        loop {
            let cfg = load_config(&app);
            let wanted: Vec<(String, String)> = if cfg.auto {
                cfg.pairs.iter().filter(|p| p.enabled && !p.source.is_empty()).map(|p| (p.id.clone(), p.source.clone())).collect()
            } else {
                vec![]
            };
            let key = wanted.iter().map(|(i, s)| format!("{i}={s}")).collect::<Vec<_>>().join("|");
            if key != watched {
                watchers.clear();
                state.dirty.lock().unwrap().clear();
                watched = key;
                for (id, source) in wanted {
                    if !std::path::Path::new(&source).is_dir() {
                        continue;
                    }
                    let dirty = state.dirty.clone();
                    let pid = id.clone();
                    if let Ok(mut w) = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
                        if ev.is_ok() {
                            dirty.lock().unwrap().insert(pid.clone(), Instant::now());
                        }
                    }) {
                        if w.watch(std::path::Path::new(&source), RecursiveMode::Recursive).is_ok() {
                            watchers.push(w);
                        }
                    }
                }
            }
            if !watchers.is_empty() && !state.running.load(Ordering::Relaxed) {
                let ready: Vec<String> = {
                    let mut d = state.dirty.lock().unwrap();
                    let ids: Vec<String> = d.iter().filter(|(_, t)| t.elapsed() >= Duration::from_secs(30)).map(|(k, _)| k.clone()).collect();
                    for id in &ids {
                        d.remove(id);
                    }
                    ids
                };
                if !ready.is_empty() {
                    spawn_sync(app.clone(), state.clone(), Some(ready));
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
