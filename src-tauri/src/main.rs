#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod db;
mod engine;
mod scheduler;

use db::{Db, Folder, FolderEdit, Run, Settings};
use scheduler::{JobQueue, QueueState};
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State};

struct AppState {
    db: Db,
    queue: Arc<JobQueue>,
}

type Res<T> = Result<T, String>;

#[tauri::command]
fn list_folders(s: State<AppState>) -> Res<Vec<Folder>> {
    s.db.list_folders()
}

#[tauri::command]
fn add_folder(s: State<AppState>, source: String) -> Res<Folder> {
    let hint = source.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
    s.db.add_folder(&source, &hint)
}

#[tauri::command]
fn update_folder(s: State<AppState>, id: String, edit: FolderEdit) -> Res<Folder> {
    s.db.update_folder(&id, &edit)
}

#[tauri::command]
fn delete_folder(s: State<AppState>, id: String) -> Res<()> {
    s.db.delete_folder(&id)
}

#[tauri::command]
fn folder_history(s: State<AppState>, id: String) -> Res<Vec<Run>> {
    s.db.history(&id, 20)
}

#[tauri::command]
fn get_settings(s: State<AppState>) -> Settings {
    s.db.get_settings()
}

#[tauri::command]
fn set_settings(s: State<AppState>, settings: Settings) -> Res<()> {
    s.db.set_settings(&settings)
}

#[tauri::command]
fn hivenet_status() -> Option<String> {
    engine::hivenet_root().map(|p| p.to_string_lossy().to_string())
}

#[tauri::command]
fn queue_state(s: State<AppState>) -> QueueState {
    s.queue.snapshot()
}

fn enqueue(app: &AppHandle, s: &AppState, ids: &[String]) {
    let mut changed = false;
    for id in ids {
        changed |= s.queue.push(id);
    }
    if changed {
        let _ = app.emit("queue-state", s.queue.snapshot());
    }
}

/// Sincroniza ya una carpeta (aunque esté desactivada o sin intervalo).
#[tauri::command]
fn sync_folder(app: AppHandle, s: State<AppState>, id: String) {
    enqueue(&app, &s, &[id]);
}

#[tauri::command]
fn sync_all(app: AppHandle, s: State<AppState>) {
    let ids = s.db.enabled_ids();
    enqueue(&app, &s, &ids);
}

#[tauri::command]
fn cancel_sync(app: AppHandle, s: State<AppState>) {
    s.queue.cancel_all();
    let _ = app.emit("queue-state", s.queue.snapshot());
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--hidden"])))
        .setup(|app| {
            let dir = app.path().app_config_dir()?;
            std::fs::create_dir_all(&dir)?;
            let db = Db::open(&dir.join("hivesync.db"))?;
            let queue = Arc::new(JobQueue::default());
            scheduler::start(app.handle().clone(), db.clone(), queue.clone());
            app.manage(AppState { db, queue });

            // Icono en la barra de menú.
            let show = MenuItem::with_id(app, "show", "Mostrar HiveSync", true, None::<&str>)?;
            let all = MenuItem::with_id(app, "all", "Sincronizar todo", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Salir", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &all, &quit])?;
            TrayIconBuilder::new()
                .icon(app.default_window_icon().cloned().ok_or("sin icono")?)
                .tooltip("HiveSync")
                .menu(&menu)
                .on_menu_event(|app, ev| match ev.id.as_ref() {
                    "show" => show_main(app),
                    "all" => {
                        let s = app.state::<AppState>();
                        let ids = s.db.enabled_ids();
                        enqueue(app, &s, &ids);
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;

            // Al arrancar con el sistema, la ventana empieza oculta.
            if std::env::args().any(|a| a == "--hidden") {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
            }
            Ok(())
        })
        // Cerrar la ventana la oculta: la app sigue sincronizando en segundo plano.
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_folders,
            add_folder,
            update_folder,
            delete_folder,
            folder_history,
            get_settings,
            set_settings,
            hivenet_status,
            queue_state,
            sync_folder,
            sync_all,
            cancel_sync
        ])
        .build(tauri::generate_context!())
        .expect("error al iniciar HiveSync");

    app.run(|app, event| {
        // Pulsar el icono del Dock con la ventana oculta la vuelve a mostrar.
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen { .. } = event {
            show_main(app);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (app, event);
    });
}
