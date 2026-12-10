//! Motor de sincronización local → Hivenet (carpeta montada por File Provider).
//!
//! Flujo por lotes: copiar → esperar a que la extensión suba → expulsar la copia local.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub source: String,
    /// Subcarpeta dentro de "My Disk" donde se copia.
    pub dest_sub: String,
    /// Tamaño máximo de cada lote, en MB.
    pub batch_mb: u64,
    /// Expulsar la copia local cuando termine de subir.
    pub evict: bool,
    /// Sincronizar automáticamente tras detectar cambios.
    pub auto: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { source: String::new(), dest_sub: "Backup".into(), batch_mb: 500, evict: true, auto: false }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Entry {
    size: u64,
    mtime: i64,
}

#[derive(Serialize, Deserialize, Default)]
struct Manifest {
    source: String,
    dest_sub: String,
    files: HashMap<String, Entry>,
}

#[derive(Serialize, Clone, Default)]
pub struct Progress {
    pub phase: String,
    pub message: String,
    pub done_files: usize,
    pub total_files: usize,
    pub done_bytes: u64,
    pub total_bytes: u64,
}

struct FileItem {
    rel: String,
    abs: PathBuf,
    size: u64,
    mtime: i64,
}

// ---------- rutas y configuración ----------

pub fn config_path(app: &AppHandle) -> PathBuf {
    let dir = app.path().app_config_dir().unwrap_or_else(|_| PathBuf::from("."));
    let _ = fs::create_dir_all(&dir);
    dir.join("config.json")
}

fn manifest_path(app: &AppHandle) -> PathBuf {
    config_path(app).with_file_name("manifest.json")
}

pub fn load_config(app: &AppHandle) -> Config {
    fs::read_to_string(config_path(app)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save_config(app: &AppHandle, cfg: &Config) -> Result<(), String> {
    let s = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    fs::write(config_path(app), s).map_err(|e| e.to_string())
}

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

// ---------- sincronización ----------

pub fn run_sync(app: &AppHandle, cfg: &Config, cancel: &AtomicBool) -> Result<String, String> {
    let src = PathBuf::from(&cfg.source);
    if !src.is_dir() {
        return Err("La carpeta de origen no existe.".into());
    }
    let sub = cfg.dest_sub.trim().trim_matches('/');
    if sub.contains("..") {
        return Err("La subcarpeta de destino no es válida.".into());
    }
    let root = hivenet_root().ok_or("No encuentro la carpeta de Hivenet. ¿Está abierta la app de Hivenet?")?;
    let dest = if sub.is_empty() { root } else { root.join(sub) };
    let helper = helper_path(app).ok_or("Falta el ayudante hvhelper.")?;

    let mut manifest: Manifest = fs::read_to_string(manifest_path(app)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if manifest.source != cfg.source || manifest.dest_sub != cfg.dest_sub {
        manifest = Manifest { source: cfg.source.clone(), dest_sub: cfg.dest_sub.clone(), files: HashMap::new() };
    }

    let mut prog = Progress { phase: "scan".into(), message: "Buscando cambios…".into(), ..Default::default() };
    emit(app, &prog);
    let mut all = vec![];
    scan(&src, &src, &mut all).map_err(|e| format!("Error leyendo el origen: {e}"))?;
    let todo: Vec<FileItem> = all
        .into_iter()
        .filter(|f| manifest.files.get(&f.rel).map_or(true, |m| m.size != f.size || m.mtime != f.mtime))
        .collect();

    prog.total_files = todo.len();
    prog.total_bytes = todo.iter().map(|f| f.size).sum();
    if todo.is_empty() {
        prog.phase = "done".into();
        prog.message = "Todo al día.".into();
        emit(app, &prog);
        return Ok("Todo al día.".into());
    }
    log(app, format!("{} archivos nuevos o modificados ({} MB)", todo.len(), prog.total_bytes / 1_000_000));

    let batch_max = cfg.batch_mb.max(1) * 1_000_000;
    let mut it = todo.into_iter().peekable();
    let mut copied_total = 0usize;

    while it.peek().is_some() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(format!("Cancelado. {copied_total} archivos sincronizados."));
        }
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
        while !pending.is_empty() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let before = pending.len();
            pending.retain(|&i| match helper_status(&helper, &copied[i].1) {
                Some(s) if s.uploaded && !s.uploading => false,
                _ => true,
            });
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
        let uploaded: Vec<usize> = (0..copied.len()).filter(|i| !pending.contains(i)).collect();

        // 4) expulsar y registrar
        prog.phase = "evict".into();
        for i in uploaded {
            let (f, target) = &copied[i];
            if cfg.evict {
                if let Some(s) = helper_status(&helper, target) {
                    if s.downloaded && !helper_evict(&helper, target) {
                        log(app, format!("⚠ No se pudo liberar espacio de {}", f.rel));
                    }
                }
            }
            manifest.files.insert(f.rel.clone(), Entry { size: f.size, mtime: f.mtime });
            prog.done_files += 1;
            prog.done_bytes += f.size;
            copied_total += 1;
        }
        prog.message = "Lote completado".into();
        emit(app, &prog);
        let s = serde_json::to_string(&manifest).map_err(|e| e.to_string())?;
        fs::write(manifest_path(app), s).map_err(|e| e.to_string())?;
    }

    prog.phase = "done".into();
    prog.message = format!("Sincronizados {copied_total} archivos.");
    emit(app, &prog);
    Ok(prog.message.clone())
}
