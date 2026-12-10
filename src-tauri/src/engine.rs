//! Motor de sincronización local → Hivenet (carpeta montada por File Provider).
//!
//! Flujo por lotes: copiar → esperar a que la extensión suba → expulsar la copia local.

use crate::db::{valid_dest_name, Db, Folder, Settings};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

#[derive(Serialize, Clone, Default)]
pub struct Progress {
    pub id: String,
    pub name: String,
    pub phase: String,
    pub message: String,
    pub done_files: usize,
    pub total_files: usize,
    pub done_bytes: u64,
    pub total_bytes: u64,
}

/// Resultado de procesar una carpeta.
pub struct Outcome {
    /// Archivos sincronizados en esta ejecución.
    pub files: usize,
    pub bytes: u64,
    /// Archivos nuevos o modificados que había al empezar.
    pub total: usize,
    pub cancelled: bool,
}

struct FileItem {
    rel: String,
    abs: PathBuf,
    size: u64,
    mtime: i64,
}

// ---------- rutas ----------

/// Localiza `~/Library/CloudStorage/Hivenet*/My Disk`.
pub fn hivenet_root() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let cs = Path::new(&home).join("Library/CloudStorage");
    for e in fs::read_dir(cs).ok()?.flatten() {
        if e.file_name().to_string_lossy().starts_with("Hivenet") {
            let p = e.path().join("My Disk");
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    None
}

fn helper_path(app: &AppHandle) -> Option<PathBuf> {
    let mut cands = vec![];
    if let Ok(r) = app.path().resource_dir() {
        cands.push(r.join("hvhelper"));
    }
    cands.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../helper/hvhelper"));
    cands.into_iter().find(|p| p.is_file())
}

// ---------- ayudante Swift ----------

#[derive(Deserialize, Default)]
struct HStatus {
    uploaded: bool,
    uploading: bool,
    downloaded: bool,
    #[allow(dead_code)]
    error: bool,
}

fn helper_status(helper: &Path, p: &Path) -> Option<HStatus> {
    let out = Command::new(helper).arg("status").arg(p).output().ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

fn helper_evict(helper: &Path, p: &Path) -> bool {
    Command::new(helper).arg("evict").arg(p).output().map(|o| o.status.success()).unwrap_or(false)
}

// ---------- escaneo ----------

fn scan(root: &Path, dir: &Path, out: &mut Vec<FileItem>) -> std::io::Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        if name == ".DS_Store" || name.starts_with("._") {
            continue;
        }
        let ft = e.file_type()?;
        let path = e.path();
        if ft.is_symlink() {
            continue;
        } else if ft.is_dir() {
            scan(root, &path, out)?;
        } else if ft.is_file() {
            let md = e.metadata()?;
            let mtime = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().to_string();
            out.push(FileItem { rel, abs: path, size: md.len(), mtime });
        }
    }
    Ok(())
}

fn emit(app: &AppHandle, p: &Progress) {
    let _ = app.emit("sync-progress", p);
}

fn log(app: &AppHandle, msg: impl Into<String>) {
    let _ = app.emit("sync-log", msg.into());
}

// ---------- sincronización de una carpeta ----------

pub fn run_folder(app: &AppHandle, db: &Db, settings: &Settings, folder: &Folder, cancel: &AtomicBool) -> Result<Outcome, String> {
    let src = PathBuf::from(&folder.source);
    if !src.is_dir() {
        return Err("La carpeta de origen no existe.".into());
    }
    if !valid_dest_name(&folder.name) {
        return Err("Falta un nombre válido para la carpeta en Hivenet.".into());
    }
    let root = hivenet_root().ok_or("No encuentro la carpeta de Hivenet. ¿Está abierta la app de Hivenet?")?;
    let helper = helper_path(app).ok_or("Falta el ayudante hvhelper.")?;
    let dest = root.join(&folder.name);

    let mut prog = Progress { id: folder.id.clone(), name: folder.name.clone(), phase: "scan".into(), message: "Buscando cambios…".into(), ..Default::default() };
    emit(app, &prog);

    let known = db.known_files(&folder.id)?;
    let mut all = vec![];
    scan(&src, &src, &mut all).map_err(|e| format!("Error leyendo el origen: {e}"))?;
    let todo: Vec<FileItem> = all.into_iter().filter(|f| known.get(&f.rel).map_or(true, |&(size, mtime)| size != f.size || mtime != f.mtime)).collect();

    prog.total_files = todo.len();
    prog.total_bytes = todo.iter().map(|f| f.size).sum();
    let total = todo.len();
    if todo.is_empty() {
        prog.phase = "done".into();
        prog.message = "Todo al día.".into();
        emit(app, &prog);
        return Ok(Outcome { files: 0, bytes: 0, total: 0, cancelled: false });
    }
    log(app, format!("{} archivos nuevos o modificados ({} MB)", todo.len(), prog.total_bytes / 1_000_000));

    let batch_max = settings.batch_mb.max(1) * 1_000_000;
    let mut it = todo.into_iter().peekable();

    while it.peek().is_some() && !cancel.load(Ordering::Relaxed) {
        // 1) componer lote
        let mut batch: Vec<FileItem> = vec![];
        let mut bytes = 0u64;
        while let Some(f) = it.peek() {
            if !batch.is_empty() && bytes + f.size > batch_max {
                break;
            }
            bytes += f.size;
            batch.push(it.next().unwrap());
        }

        // 2) copiar
        prog.phase = "copy".into();
        let mut copied: Vec<(FileItem, PathBuf)> = vec![];
        for f in batch {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            prog.message = format!("Copiando {}", f.rel);
            emit(app, &prog);
            let target = dest.join(&f.rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("No puedo crear {}: {e}", parent.display()))?;
            }
            match fs::copy(&f.abs, &target) {
                Ok(_) => copied.push((f, target)),
                Err(e) => log(app, format!("⚠ No se pudo copiar {}: {e}", f.rel)),
            }
        }

        // 3) esperar a que suban
        prog.phase = "upload".into();
        let mut pending: Vec<usize> = (0..copied.len()).collect();
        let mut last_progress = Instant::now();
        while !pending.is_empty() && !cancel.load(Ordering::Relaxed) {
            let before = pending.len();
            pending.retain(|&i| !matches!(helper_status(&helper, &copied[i].1), Some(s) if s.uploaded && !s.uploading));
            if pending.len() < before {
                last_progress = Instant::now();
            }
            prog.message = format!("Esperando a que Hivenet suba {} archivo(s)…", pending.len());
            emit(app, &prog);
            if pending.is_empty() {
                break;
            }
            if last_progress.elapsed() > Duration::from_secs(30 * 60) {
                return Err("Hivenet lleva 30 minutos sin subir archivos. Revisa la app de Hivenet.".into());
            }
            std::thread::sleep(Duration::from_secs(2));
        }

        // 4) expulsar y registrar lo que ya está subido
        prog.phase = "evict".into();
        let mut done: Vec<(String, u64, i64)> = vec![];
        for (i, (f, target)) in copied.iter().enumerate() {
            if pending.contains(&i) {
                continue;
            }
            if settings.evict {
                if let Some(s) = helper_status(&helper, target) {
                    if s.downloaded && !helper_evict(&helper, target) {
                        log(app, format!("⚠ No se pudo liberar espacio de {}", f.rel));
                    }
                }
            }
            done.push((f.rel.clone(), f.size, f.mtime));
            prog.done_files += 1;
            prog.done_bytes += f.size;
        }
        db.upsert_files(&folder.id, &done)?;
        prog.message = "Lote completado".into();
        emit(app, &prog);
    }

    let cancelled = cancel.load(Ordering::Relaxed);
    prog.phase = "done".into();
    prog.message = if cancelled { "Cancelado.".into() } else { format!("{} archivos sincronizados.", prog.done_files) };
    emit(app, &prog);
    Ok(Outcome { files: prog.done_files, bytes: prog.done_bytes, total, cancelled })
}
