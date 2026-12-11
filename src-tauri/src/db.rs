//! Persistencia en SQLite: carpetas, archivos sincronizados, historial y ajustes.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Un nombre de destino válido es un único nivel: sin barras ni dos puntos, y no oculto.
pub fn valid_dest_name(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && n == name && !n.contains('/') && !n.contains(':') && !n.starts_with('.')
}

#[derive(Serialize, Clone, Debug)]
pub struct Folder {
    pub id: String,
    pub name: String,
    pub source: String,
    pub enabled: bool,
    /// Minutos entre sincronizaciones; `None` = solo manual.
    pub interval_min: Option<i64>,
    pub last_run_at: Option<i64>,
    pub last_status: Option<String>,
    pub last_message: Option<String>,
    pub next_run_at: Option<i64>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct FolderEdit {
    pub name: String,
    pub source: String,
    pub enabled: bool,
    pub interval_min: Option<i64>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Run {
    pub started_at: i64,
    pub finished_at: i64,
    pub status: String,
    pub files: i64,
    pub bytes: i64,
    pub message: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Settings {
    /// Tamaño máximo de cada lote, en MB.
    pub batch_mb: u64,
    /// Expulsar la copia local cuando termine de subir.
    pub evict: bool,
    /// Espacio libre (MB) que nunca se debe consumir al copiar lotes.
    #[serde(default = "default_reserve")]
    pub reserve_mb: u64,
}

fn default_reserve() -> u64 {
    2000
}

impl Default for Settings {
    fn default() -> Self {
        Settings { batch_mb: 500, evict: true, reserve_mb: default_reserve() }
    }
}

pub struct RunResult {
    /// "ok", "uptodate", "error" o "cancelled".
    pub status: String,
    pub files: i64,
    pub bytes: i64,
    pub message: String,
}

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS folders (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL UNIQUE COLLATE NOCASE,
    source       TEXT NOT NULL,
    enabled      INTEGER NOT NULL DEFAULT 1,
    interval_min INTEGER,
    last_run_at  INTEGER,
    last_status  TEXT,
    last_message TEXT,
    next_run_at  INTEGER,
    created_at   INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS files (
    folder_id TEXT NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    rel       TEXT NOT NULL,
    size      INTEGER NOT NULL,
    mtime     INTEGER NOT NULL,
    synced_at INTEGER NOT NULL,
    PRIMARY KEY (folder_id, rel)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS runs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    folder_id   TEXT NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    started_at  INTEGER NOT NULL,
    finished_at INTEGER NOT NULL,
    status      TEXT NOT NULL,
    files       INTEGER NOT NULL,
    bytes       INTEGER NOT NULL,
    message     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS runs_folder ON runs(folder_id, id);
CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

/// Intervalo con el que nace cada carpeta: una vez al día (el usuario lo ajusta).
pub const DEFAULT_INTERVAL_MIN: i64 = 1440;
/// Segundos hasta la primera sincronización automática, para dar tiempo a ajustar nombre e intervalo.
const FIRST_RUN_DELAY: i64 = 600;
/// Errores seguidos tras los que se deja de reintentar solo.
const MAX_RETRIES: i64 = 3;
/// Espera antes de reintentar tras un error.
const RETRY_SECS: i64 = 600;
const MAX_RUNS_PER_FOLDER: i64 = 50;
const COLS: &str = "id, name, source, enabled, interval_min, last_run_at, last_status, last_message, next_run_at";

fn es(e: rusqlite::Error) -> String {
    e.to_string()
}

fn is_unique_violation(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation)
}

fn row_to_folder(r: &rusqlite::Row) -> rusqlite::Result<Folder> {
    Ok(Folder {
        id: r.get(0)?,
        name: r.get(1)?,
        source: r.get(2)?,
        enabled: r.get::<_, i64>(3)? != 0,
        interval_min: r.get(4)?,
        last_run_at: r.get(5)?,
        last_status: r.get(6)?,
        last_message: r.get(7)?,
        next_run_at: r.get(8)?,
    })
}

fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    format!("{:012x}", (nanos ^ (COUNTER.fetch_add(1, Ordering::Relaxed) << 44)) & 0xffff_ffff_ffff)
}

fn check_interval(i: Option<i64>) -> Result<(), String> {
    match i {
        Some(n) if !(1..=525_600).contains(&n) => Err("El intervalo debe estar entre 1 y 525600 minutos.".into()),
        _ => Ok(()),
    }
}

impl Db {
    pub fn open(path: &Path) -> Result<Db, String> {
        Self::init(Connection::open(path).map_err(es)?)
    }

    #[cfg(test)]
    pub fn open_memory() -> Result<Db, String> {
        Self::init(Connection::open_in_memory().map_err(es)?)
    }

    fn init(c: Connection) -> Result<Db, String> {
        c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;").map_err(es)?;
        c.execute_batch(SCHEMA).map_err(es)?;
        Ok(Db(Arc::new(Mutex::new(c))))
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    // ----- ajustes -----

    pub fn get_settings(&self) -> Settings {
        let c = self.conn();
        let get = |k: &str| -> Option<String> { c.query_row("SELECT value FROM settings WHERE key=?1", [k], |r| r.get(0)).optional().ok().flatten() };
        let d = Settings::default();
        Settings {
            batch_mb: get("batch_mb").and_then(|v| v.parse().ok()).unwrap_or(d.batch_mb),
            evict: get("evict").map(|v| v == "1").unwrap_or(d.evict),
            reserve_mb: get("reserve_mb").and_then(|v| v.parse().ok()).unwrap_or(d.reserve_mb),
        }
    }

    pub fn set_settings(&self, s: &Settings) -> Result<(), String> {
        let c = self.conn();
        let put = |k: &str, v: String| c.execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![k, v]).map(|_| ()).map_err(es);
        put("batch_mb", s.batch_mb.max(10).to_string())?;
        put("reserve_mb", s.reserve_mb.to_string())?;
        put("evict", if s.evict { "1" } else { "0" }.into())
    }

    // ----- carpetas -----

    pub fn list_folders(&self) -> Result<Vec<Folder>, String> {
        let c = self.conn();
        let mut st = c.prepare(&format!("SELECT {COLS} FROM folders ORDER BY name")).map_err(es)?;
        let rows = st.query_map([], row_to_folder).map_err(es)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(es)
    }

    pub fn get_folder(&self, id: &str) -> Option<Folder> {
        self.conn().query_row(&format!("SELECT {COLS} FROM folders WHERE id=?1"), [id], row_to_folder).optional().ok().flatten()
    }

    /// Crea una carpeta. El nombre sugerido se limpia y se hace único añadiendo un número si hace falta.
    pub fn add_folder(&self, source: &str, name_hint: &str) -> Result<Folder, String> {
        if source.trim().is_empty() {
            return Err("Falta la carpeta de origen.".into());
        }
        let mut base: String = name_hint.chars().map(|c| if c == '/' || c == ':' { '-' } else { c }).collect();
        base = base.trim().trim_start_matches('.').trim().to_string();
        if base.is_empty() {
            base = "Carpeta".into();
        }
        let id = new_id();
        let c = self.conn();
        let mut name = base.clone();
        let mut n = 1;
        while c.query_row("SELECT 1 FROM folders WHERE name=?1", [&name], |_| Ok(())).optional().map_err(es)?.is_some() {
            n += 1;
            name = format!("{base} ({n})");
        }
        let t = now();
        c.execute(
            "INSERT INTO folders(id,name,source,enabled,interval_min,next_run_at,created_at) VALUES(?1,?2,?3,1,?4,?5,?6)",
            params![id, name, source, DEFAULT_INTERVAL_MIN, t + FIRST_RUN_DELAY, t],
        )
        .map_err(es)?;
        drop(c);
        self.get_folder(&id).ok_or_else(|| "No se pudo crear la carpeta.".into())
    }

    pub fn update_folder(&self, id: &str, e: &FolderEdit) -> Result<Folder, String> {
        if !valid_dest_name(&e.name) {
            return Err("Nombre no válido: debe ser un solo nivel, sin barras ni dos puntos y sin empezar por punto.".into());
        }
        if e.source.trim().is_empty() {
            return Err("Falta la carpeta de origen.".into());
        }
        check_interval(e.interval_min)?;
        let old = self.get_folder(id).ok_or("La carpeta ya no existe.")?;
        let next = match e.interval_min {
            None => None,
            Some(n) if old.interval_min != Some(n) || old.next_run_at.is_none() => Some(now() + n * 60),
            Some(_) => old.next_run_at,
        };
        let mut c = self.conn();
        let tx = c.transaction().map_err(es)?;
        if old.name != e.name || old.source != e.source {
            // Otro destino u origen: el registro de archivos ya no sirve.
            tx.execute("DELETE FROM files WHERE folder_id=?1", [id]).map_err(es)?;
        }
        tx.execute(
            "UPDATE folders SET name=?2, source=?3, enabled=?4, interval_min=?5, next_run_at=?6 WHERE id=?1",
            params![id, e.name, e.source, e.enabled as i64, e.interval_min, next],
        )
        .map_err(|err| if is_unique_violation(&err) { format!("Ya existe una carpeta llamada “{}” en Hivenet.", e.name) } else { es(err) })?;
        tx.commit().map_err(es)?;
        drop(c);
        self.get_folder(id).ok_or_else(|| "La carpeta ya no existe.".into())
    }

    /// Quita la carpeta y su registro (archivos e historial). No toca nada en Hivenet.
    pub fn delete_folder(&self, id: &str) -> Result<(), String> {
        self.conn().execute("DELETE FROM folders WHERE id=?1", [id]).map(|_| ()).map_err(es)
    }

    pub fn enabled_ids(&self) -> Vec<String> {
        let c = self.conn();
        let Ok(mut st) = c.prepare("SELECT id FROM folders WHERE enabled=1 ORDER BY name") else { return vec![] };
        st.query_map([], |r| r.get(0)).map(|rows| rows.flatten().collect()).unwrap_or_default()
    }

    /// Carpetas activas con intervalo cuya próxima ejecución ya venció.
    pub fn due_folders(&self, at: i64) -> Vec<String> {
        let c = self.conn();
        let Ok(mut st) = c.prepare("SELECT id FROM folders WHERE enabled=1 AND next_run_at IS NOT NULL AND next_run_at<=?1 ORDER BY next_run_at") else { return vec![] };
        st.query_map([at], |r| r.get(0)).map(|rows| rows.flatten().collect()).unwrap_or_default()
    }

    // ----- ejecuciones -----

    /// Anota el final de una ejecución y programa la siguiente (intervalo contado desde que termina).
    /// Las ejecuciones "al día" actualizan el estado de la carpeta pero no ensucian el historial.
    pub fn finish_run(&self, id: &str, started: i64, finished: i64, r: &RunResult) -> Result<(), String> {
        let mut c = self.conn();
        let tx = c.transaction().map_err(es)?;
        if r.status != "uptodate" {
            tx.execute(
                "INSERT INTO runs(folder_id,started_at,finished_at,status,files,bytes,message) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![id, started, finished, r.status, r.files, r.bytes, r.message],
            )
            .map_err(es)?;
            tx.execute(
                "DELETE FROM runs WHERE folder_id=?1 AND id NOT IN (SELECT id FROM runs WHERE folder_id=?1 ORDER BY id DESC LIMIT ?2)",
                params![id, MAX_RUNS_PER_FOLDER],
            )
            .map_err(es)?;
        }
        // Tras un error se reintenta pronto, hasta MAX_RETRIES errores seguidos.
        let retry = r.status == "error" && {
            let mut st = tx.prepare("SELECT status FROM runs WHERE folder_id=?1 ORDER BY id DESC LIMIT ?2").map_err(es)?;
            let last: Vec<String> = st.query_map(params![id, MAX_RETRIES], |row| row.get(0)).map_err(es)?.flatten().collect();
            !(last.len() as i64 == MAX_RETRIES && last.iter().all(|x| x == "error"))
        };
        tx.execute(
            "UPDATE folders SET last_run_at=?2, last_status=?3, last_message=?4,
             next_run_at = CASE
               WHEN ?5 THEN ?2 + MIN(?6, COALESCE(interval_min*60, ?6))
               WHEN interval_min IS NULL THEN NULL
               ELSE ?2 + interval_min*60 END WHERE id=?1",
            params![id, finished, r.status, r.message, retry, RETRY_SECS],
        )
        .map_err(es)?;
        tx.commit().map_err(es)
    }

    pub fn history(&self, id: &str, limit: i64) -> Result<Vec<Run>, String> {
        let c = self.conn();
        let mut st = c.prepare("SELECT started_at,finished_at,status,files,bytes,message FROM runs WHERE folder_id=?1 ORDER BY id DESC LIMIT ?2").map_err(es)?;
        let rows = st
            .query_map(params![id, limit], |r| Ok(Run { started_at: r.get(0)?, finished_at: r.get(1)?, status: r.get(2)?, files: r.get(3)?, bytes: r.get(4)?, message: r.get(5)? }))
            .map_err(es)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(es)
    }

    // ----- archivos sincronizados -----

    pub fn known_files(&self, id: &str) -> Result<HashMap<String, (u64, i64)>, String> {
        let c = self.conn();
        let mut st = c.prepare("SELECT rel,size,mtime FROM files WHERE folder_id=?1").map_err(es)?;
        let rows = st.query_map([id], |r| Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)?)))).map_err(es)?;
        rows.collect::<Result<HashMap<_, _>, _>>().map_err(es)
    }

    pub fn upsert_files(&self, id: &str, items: &[(String, u64, i64)]) -> Result<(), String> {
        let mut c = self.conn();
        let tx = c.transaction().map_err(es)?;
        {
            let mut st = tx
                .prepare("INSERT INTO files(folder_id,rel,size,mtime,synced_at) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(folder_id,rel) DO UPDATE SET size=excluded.size, mtime=excluded.mtime, synced_at=excluded.synced_at")
                .map_err(es)?;
            let t = now();
            for (rel, size, mtime) in items {
                st.execute(params![id, rel, *size as i64, mtime, t]).map_err(es)?;
            }
        }
        tx.commit().map_err(es)
    }

    #[cfg(test)]
    fn file_count(&self, id: &str) -> i64 {
        self.conn().query_row("SELECT COUNT(*) FROM files WHERE folder_id=?1", [id], |r| r.get(0)).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(f: &Folder) -> FolderEdit {
        FolderEdit { name: f.name.clone(), source: f.source.clone(), enabled: f.enabled, interval_min: f.interval_min }
    }

    fn ok_result(files: i64) -> RunResult {
        RunResult { status: "ok".into(), files, bytes: 10, message: "hecho".into() }
    }

    #[test]
    fn nombres_validos() {
        assert!(valid_dest_name("Fotos 2026"));
        assert!(!valid_dest_name(""));
        assert!(!valid_dest_name(" Fotos"));
        assert!(!valid_dest_name("a/b"));
        assert!(!valid_dest_name("a:b"));
        assert!(!valid_dest_name(".oculta"));
    }

    #[test]
    fn nombre_por_defecto_unico() {
        let db = Db::open_memory().unwrap();
        let a = db.add_folder("/x/Fotos", "Fotos").unwrap();
        let b = db.add_folder("/y/Fotos", "fotos").unwrap();
        let c = db.add_folder("/z/Fotos", "FOTOS").unwrap();
        assert_eq!(a.name, "Fotos");
        assert_eq!(b.name, "fotos (2)");
        assert_eq!(c.name, "FOTOS (3)");
        assert_ne!(a.id, b.id);
        assert_eq!(db.add_folder("/q", "a/b:c").unwrap().name, "a-b-c");
        assert_eq!(db.add_folder("/q2", "").unwrap().name, "Carpeta");
    }

    #[test]
    fn nombre_repetido_rechazado_sin_distinguir_mayusculas() {
        let db = Db::open_memory().unwrap();
        db.add_folder("/a", "Uno").unwrap();
        let b = db.add_folder("/b", "Dos").unwrap();
        let mut e = edit(&b);
        e.name = "uno".into();
        assert!(db.update_folder(&b.id, &e).unwrap_err().contains("Ya existe"));
        assert_eq!(db.get_folder(&b.id).unwrap().name, "Dos");
    }

    #[test]
    fn validaciones_de_edicion() {
        let db = Db::open_memory().unwrap();
        let f = db.add_folder("/a", "Uno").unwrap();
        let mut e = edit(&f);
        e.name = "a/b".into();
        assert!(db.update_folder(&f.id, &e).is_err());
        e.name = "Uno".into();
        e.interval_min = Some(0);
        assert!(db.update_folder(&f.id, &e).is_err());
        e.interval_min = Some(525_601);
        assert!(db.update_folder(&f.id, &e).is_err());
        e.interval_min = Some(1);
        assert!(db.update_folder(&f.id, &e).is_ok());
        assert!(db.update_folder("no-existe", &e).is_err());
    }

    #[test]
    fn programacion_y_vencimiento() {
        let db = Db::open_memory().unwrap();
        let f = add_manual(&db, "/a", "Uno");
        // Sin intervalo: nunca vence.
        assert!(db.due_folders(i64::MAX).is_empty());
        let mut e = edit(&f);
        e.interval_min = Some(10);
        let f = db.update_folder(&f.id, &e).unwrap();
        let t = now();
        let next = f.next_run_at.unwrap();
        assert!((t + 600 - 2..=t + 600 + 2).contains(&next));
        assert!(db.due_folders(next - 1).is_empty());
        assert_eq!(db.due_folders(next), vec![f.id.clone()]);
        // Cambiar otro campo no reprograma.
        let mut e2 = edit(&f);
        e2.enabled = true;
        assert_eq!(db.update_folder(&f.id, &e2).unwrap().next_run_at, Some(next));
        // Desactivada no vence.
        e2.enabled = false;
        db.update_folder(&f.id, &e2).unwrap();
        assert!(db.due_folders(i64::MAX).is_empty());
        // Quitar el intervalo borra la programación.
        e2.interval_min = None;
        assert_eq!(db.update_folder(&f.id, &e2).unwrap().next_run_at, None);
    }

    /// Carpeta sin intervalo (solo manual), para los tests que parten de ahí.
    fn add_manual(db: &Db, src: &str, name: &str) -> Folder {
        let f = db.add_folder(src, name).unwrap();
        let mut e = edit(&f);
        e.interval_min = None;
        db.update_folder(&f.id, &e).unwrap()
    }

    #[test]
    fn carpeta_nueva_se_sincroniza_cada_dia_y_la_primera_vez_pronto() {
        let db = Db::open_memory().unwrap();
        let t = now();
        let f = db.add_folder("/a", "Uno").unwrap();
        assert_eq!(f.interval_min, Some(1440));
        let next = f.next_run_at.unwrap();
        assert!((t + 600 - 2..=t + 600 + 2).contains(&next));
        assert_eq!(db.due_folders(next), vec![f.id.clone()]);
        // Tras sincronizar, la siguiente es a las 24 h.
        db.finish_run(&f.id, 1, 5000, &ok_result(1)).unwrap();
        assert_eq!(db.get_folder(&f.id).unwrap().next_run_at, Some(5000 + 86_400));
    }

    fn err_result() -> RunResult {
        RunResult { status: "error".into(), files: 0, bytes: 0, message: "x".into() }
    }

    #[test]
    fn tras_un_error_se_reintenta_hasta_tres_veces() {
        let db = Db::open_memory().unwrap();
        // Carpeta manual: reintenta a los 10 min, hasta 3 errores seguidos.
        let m = add_manual(&db, "/m", "Manual");
        db.finish_run(&m.id, 1, 1000, &err_result()).unwrap();
        assert_eq!(db.get_folder(&m.id).unwrap().next_run_at, Some(1600));
        assert_eq!(db.due_folders(1600), vec![m.id.clone()]);
        db.finish_run(&m.id, 1, 2000, &err_result()).unwrap();
        assert_eq!(db.get_folder(&m.id).unwrap().next_run_at, Some(2600));
        db.finish_run(&m.id, 1, 3000, &err_result()).unwrap();
        assert_eq!(db.get_folder(&m.id).unwrap().next_run_at, None); // se rinde
        // Un éxito reinicia la cuenta.
        db.finish_run(&m.id, 1, 4000, &ok_result(1)).unwrap();
        db.finish_run(&m.id, 1, 5000, &err_result()).unwrap();
        assert_eq!(db.get_folder(&m.id).unwrap().next_run_at, Some(5600));
        // Con intervalo corto manda el intervalo; con uno largo, el reintento.
        let a = db.add_folder("/a", "A").unwrap();
        let mut e = edit(&a);
        e.interval_min = Some(5);
        db.update_folder(&a.id, &e).unwrap();
        db.finish_run(&a.id, 1, 1000, &err_result()).unwrap();
        assert_eq!(db.get_folder(&a.id).unwrap().next_run_at, Some(1300));
        e.interval_min = Some(120);
        db.update_folder(&a.id, &e).unwrap();
        db.finish_run(&a.id, 1, 1000, &err_result()).unwrap();
        assert_eq!(db.get_folder(&a.id).unwrap().next_run_at, Some(1600));
        // Tras agotar los reintentos, vuelve al intervalo normal.
        db.finish_run(&a.id, 1, 2000, &err_result()).unwrap();
        db.finish_run(&a.id, 1, 3000, &err_result()).unwrap();
        assert_eq!(db.get_folder(&a.id).unwrap().next_run_at, Some(3000 + 7200));
    }

    #[test]
    fn fin_de_ejecucion_programa_la_siguiente_desde_el_final() {
        let db = Db::open_memory().unwrap();
        let f = db.add_folder("/a", "Uno").unwrap();
        let mut e = edit(&f);
        e.interval_min = Some(5);
        db.update_folder(&f.id, &e).unwrap();
        db.finish_run(&f.id, 1000, 2000, &ok_result(3)).unwrap();
        let g = db.get_folder(&f.id).unwrap();
        assert_eq!(g.last_run_at, Some(2000));
        assert_eq!(g.last_status.as_deref(), Some("ok"));
        assert_eq!(g.next_run_at, Some(2000 + 300));
        // Una carpeta manual no se programa.
        let m = add_manual(&db, "/m", "Manual");
        db.finish_run(&m.id, 1, 2, &ok_result(1)).unwrap();
        assert_eq!(db.get_folder(&m.id).unwrap().next_run_at, None);
    }

    #[test]
    fn al_dia_no_entra_en_el_historial() {
        let db = Db::open_memory().unwrap();
        let f = db.add_folder("/a", "Uno").unwrap();
        db.finish_run(&f.id, 1, 2, &RunResult { status: "uptodate".into(), files: 0, bytes: 0, message: "Todo al día.".into() }).unwrap();
        assert!(db.history(&f.id, 10).unwrap().is_empty());
        assert_eq!(db.get_folder(&f.id).unwrap().last_status.as_deref(), Some("uptodate"));
        db.finish_run(&f.id, 3, 4, &ok_result(2)).unwrap();
        let h = db.history(&f.id, 10).unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].files, 2);
    }

    #[test]
    fn el_historial_se_poda() {
        let db = Db::open_memory().unwrap();
        let f = db.add_folder("/a", "Uno").unwrap();
        for i in 0..(MAX_RUNS_PER_FOLDER + 10) {
            db.finish_run(&f.id, i, i + 1, &ok_result(i)).unwrap();
        }
        let h = db.history(&f.id, 1000).unwrap();
        assert_eq!(h.len() as i64, MAX_RUNS_PER_FOLDER);
        assert_eq!(h[0].files, MAX_RUNS_PER_FOLDER + 9); // el más reciente primero
    }

    #[test]
    fn archivos_se_guardan_y_actualizan() {
        let db = Db::open_memory().unwrap();
        let f = db.add_folder("/a", "Uno").unwrap();
        db.upsert_files(&f.id, &[("a.txt".into(), 5, 100), ("sub/b.txt".into(), 7, 200)]).unwrap();
        db.upsert_files(&f.id, &[("a.txt".into(), 6, 150)]).unwrap();
        let k = db.known_files(&f.id).unwrap();
        assert_eq!(k.len(), 2);
        assert_eq!(k["a.txt"], (6, 150));
        assert_eq!(k["sub/b.txt"], (7, 200));
    }

    #[test]
    fn cambiar_nombre_u_origen_reinicia_el_registro() {
        let db = Db::open_memory().unwrap();
        let f = db.add_folder("/a", "Uno").unwrap();
        db.upsert_files(&f.id, &[("a.txt".into(), 5, 100)]).unwrap();
        let mut e = edit(&f);
        e.interval_min = Some(3);
        db.update_folder(&f.id, &e).unwrap();
        assert_eq!(db.file_count(&f.id), 1); // otros cambios lo conservan
        e.name = "Otro".into();
        db.update_folder(&f.id, &e).unwrap();
        assert_eq!(db.file_count(&f.id), 0);
        db.upsert_files(&f.id, &[("a.txt".into(), 5, 100)]).unwrap();
        e.source = "/b".into();
        db.update_folder(&f.id, &e).unwrap();
        assert_eq!(db.file_count(&f.id), 0);
    }

    #[test]
    fn borrar_carpeta_borra_su_registro_en_cascada() {
        let db = Db::open_memory().unwrap();
        let f = db.add_folder("/a", "Uno").unwrap();
        let g = db.add_folder("/b", "Dos").unwrap();
        db.upsert_files(&f.id, &[("a.txt".into(), 5, 100)]).unwrap();
        db.upsert_files(&g.id, &[("b.txt".into(), 5, 100)]).unwrap();
        db.finish_run(&f.id, 1, 2, &ok_result(1)).unwrap();
        db.delete_folder(&f.id).unwrap();
        assert!(db.get_folder(&f.id).is_none());
        assert_eq!(db.file_count(&f.id), 0);
        assert!(db.history(&f.id, 10).unwrap().is_empty());
        assert_eq!(db.file_count(&g.id), 1); // la otra no se toca
    }

    #[test]
    fn ajustes_con_valores_por_defecto() {
        let db = Db::open_memory().unwrap();
        let s = db.get_settings();
        assert_eq!((s.batch_mb, s.evict), (500, true));
        db.set_settings(&Settings { batch_mb: 5, evict: false, reserve_mb: 123 }).unwrap();
        let s = db.get_settings();
        assert_eq!((s.batch_mb, s.evict, s.reserve_mb), (10, false, 123)); // mínimo de 10 MB
    }

    #[test]
    fn activas_en_orden() {
        let db = Db::open_memory().unwrap();
        let b = db.add_folder("/b", "B").unwrap();
        let a = db.add_folder("/a", "A").unwrap();
        let c = db.add_folder("/c", "C").unwrap();
        let mut e = edit(&c);
        e.enabled = false;
        db.update_folder(&c.id, &e).unwrap();
        assert_eq!(db.enabled_ids(), vec![a.id, b.id]);
    }
}
