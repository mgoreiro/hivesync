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
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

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

// ---------- espacio en disco ----------

/// Espacio libre (bytes) en el volumen que contiene `p`.
pub fn free_space(p: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

/// Bytes que se pueden copiar sin tocar la reserva.
pub fn budget(free: u64, reserve_mb: u64) -> u64 {
    free.saturating_sub(reserve_mb * 1_000_000)
}

/// Cuántos archivos (por orden) caben en un lote: máximo `batch_max` y `budget` bytes.
/// Devuelve 0 si ni el primero cabe en el presupuesto.
pub fn pick_batch(sizes: &[u64], budget: u64, batch_max: u64) -> usize {
    let limit = batch_max.min(budget);
    let mut bytes = 0u64;
    let mut n = 0;
    for &s in sizes {
        if n == 0 {
            if s > budget {
                return 0;
            }
        } else if bytes + s > limit {
            break;
        }
        bytes += s;
        n += 1;
    }
    n
}

/// ¿El archivo que ya está en Hivenet es el mismo que el de origen? Mismo tamaño y copiado
/// después de la última modificación del origen.
pub fn can_adopt(dest_size: u64, dest_mtime: i64, size: u64, mtime: i64) -> bool {
    dest_size == size && dest_mtime >= mtime
}

fn mb(b: u64) -> u64 {
    b / 1_000_000
}

/// Pausa hasta que haya `need` bytes de presupuesto. Devuelve false si se cancela.
fn wait_for_space(app: &AppHandle, root: &Path, reserve_mb: u64, need: u64, cancel: &AtomicBool, prog: &mut Progress) -> bool {
    prog.phase = "paused".into();
    let free = free_space(root).unwrap_or(0);
    let msg = format!(
        "Sin espacio en disco: quedan {} MB libres, se necesitan {} MB más {} MB de reserva. Libera espacio y la sincronización continuará sola.",
        mb(free), mb(need), reserve_mb
    );
    prog.message = msg.clone();
    emit(app, prog);
    log(app, format!("⏸ {msg}"));
    let _ = app.dialog().message(format!("HiveSync ha pausado «{}».\n\n{msg}", prog.name)).title("HiveSync: poco espacio en disco").kind(MessageDialogKind::Warning).show(|_| {});
    loop {
        for _ in 0..5 {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        if let Some(f) = free_space(root) {
            if budget(f, reserve_mb) >= need {
                log(app, "▶ Hay espacio de nuevo, continúo.");
                return true;
            }
        }
    }
}

// ---------- escaneo ----------

/// Archivos y carpetas basura de macOS/Windows que no se copian (Hivenet puede atascarse con ellos).
pub fn is_junk(name: &str) -> bool {
    name.starts_with("._")
        || matches!(
            name,
            ".DS_Store" | ".localized" | "Icon\r" | ".VolumeIcon.icns" | ".apdisk" | ".Spotlight-V100" | ".Trashes" | ".fseventsd" | ".TemporaryItems"
                | ".DocumentRevisions-V100" | "Thumbs.db" | "desktop.ini"
        )
}

fn scan(root: &Path, dir: &Path, out: &mut Vec<FileItem>) -> std::io::Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        if is_junk(&name) {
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
    let mut queue: std::collections::VecDeque<FileItem> = todo.into();

    while !queue.is_empty() && !cancel.load(Ordering::Relaxed) {
        // 1) componer lote
        // (el lote se reduce si hay poco espacio; si ni un archivo cabe, se pausa)
        let batch: Vec<FileItem> = loop {
            let sizes: Vec<u64> = queue.iter().take(10_000).map(|f| f.size).collect();
            let bud = match free_space(&root) {
                Some(f) => budget(f, settings.reserve_mb),
                None => u64::MAX,
            };
            let n = pick_batch(&sizes, bud, batch_max);
            if n > 0 {
                break queue.drain(..n).collect();
            }
            let need = sizes[0];
            if !wait_for_space(app, &root, settings.reserve_mb, need, cancel, &mut prog) {
                break vec![];
            }
        };
        if batch.is_empty() {
            break;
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
            // Si ya está en Hivenet (de una ejecución anterior que no llegó a registrarse), no se
            // vuelve a copiar: sobrescribir un archivo liberado ("dataless") falla con EDEADLK.
            if let Ok(md) = fs::metadata(&target) {
                let dmtime = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
                if md.is_file() && can_adopt(md.len(), dmtime, f.size, f.mtime) {
                    copied.push((f, target));
                    continue;
                }
                // Distinto (por ejemplo, una copia a medias de una ejecución cancelada): se borra el destino y se copia de nuevo.
                if let Err(e) = fs::remove_file(&target) {
                    log(app, format!("⚠ No se pudo reemplazar {}: {e}", f.rel));
                    continue;
                }
            }
            let mut res = fs::copy(&f.abs, &target);
            if matches!(&res, Err(e) if e.raw_os_error() == Some(11)) {
                let _ = fs::remove_file(&target);
                res = fs::copy(&f.abs, &target);
            }
            match res {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_respeta_reserva() {
        assert_eq!(budget(5_000_000_000, 2000), 3_000_000_000);
        assert_eq!(budget(1_000_000_000, 2000), 0);
    }

    #[test]
    fn lote_limitado_por_tamano_y_por_espacio() {
        let s = [100, 100, 100, 100];
        assert_eq!(pick_batch(&s, 10_000, 250), 2); // límite del lote
        assert_eq!(pick_batch(&s, 250, 10_000), 2); // límite de espacio
        assert_eq!(pick_batch(&s, 1_000, 1_000), 4);
    }

    #[test]
    fn archivo_grande_va_solo_si_cabe() {
        assert_eq!(pick_batch(&[900, 10], 1_000, 500), 1); // mayor que el lote pero cabe
        assert_eq!(pick_batch(&[900, 10], 800, 500), 0); // no cabe: pausa
        assert_eq!(pick_batch(&[], 800, 500), 0);
    }

    #[test]
    fn adopta_solo_si_es_el_mismo_archivo() {
        assert!(can_adopt(100, 2000, 100, 1500)); // copiado después de la última modificación
        assert!(can_adopt(100, 1500, 100, 1500));
        assert!(!can_adopt(100, 1000, 100, 1500)); // el origen cambió después de copiarlo
        assert!(!can_adopt(99, 2000, 100, 1500)); // distinto tamaño
    }

    #[test]
    fn ignora_archivos_basura() {
        for n in [".DS_Store", ".localized", "Icon\r", "._foto.jpg", "Thumbs.db", ".Spotlight-V100", "desktop.ini"] {
            assert!(is_junk(n), "{n}");
        }
        for n in ["Icon", "foto.jpg", ".gitignore", "localized", "Icono.png"] {
            assert!(!is_junk(n), "{n}");
        }
    }

    #[test]
    fn free_space_funciona() {
        assert!(free_space(Path::new("/")).unwrap() > 0);
        assert!(free_space(Path::new("/no/existe/seguro")).is_none());
    }
}
