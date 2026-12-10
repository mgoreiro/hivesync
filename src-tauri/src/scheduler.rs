//! Cola de sincronizaciones y planificador por carpeta.
//!
//! Un único trabajador procesa la cola de una en una (el cuello de botella es la subida de Hivenet).
//! El planificador revisa cada pocos segundos qué carpetas tienen la próxima ejecución vencida.

use crate::db::{now, Db, RunResult};
use crate::engine;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter};

#[derive(Default)]
struct Inner {
    queue: VecDeque<String>,
    current: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct QueueState {
    pub current: Option<String>,
    pub queued: Vec<String>,
}

#[derive(Default)]
pub struct JobQueue {
    inner: Mutex<Inner>,
    cv: Condvar,
    cancel: AtomicBool,
}

impl JobQueue {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Añade una carpeta a la cola. Devuelve `false` si ya estaba en cola o en curso.
    pub fn push(&self, id: &str) -> bool {
        let mut g = self.lock();
        if g.current.as_deref() == Some(id) || g.queue.iter().any(|q| q == id) {
            return false;
        }
        g.queue.push_back(id.to_string());
        self.cv.notify_one();
        true
    }

    /// Espera un trabajo (hasta `timeout`) y lo marca como en curso.
    pub fn pop_wait(&self, timeout: Duration) -> Option<String> {
        let mut g = self.lock();
        if g.queue.is_empty() {
            g = self.cv.wait_timeout(g, timeout).unwrap_or_else(|p| p.into_inner()).0;
        }
        let id = g.queue.pop_front()?;
        g.current = Some(id.clone());
        self.cancel.store(false, Ordering::SeqCst); // dentro del candado: una cancelación anterior no afecta a este trabajo
        Some(id)
    }

    pub fn finish(&self) {
        self.lock().current = None;
    }

    /// Vacía la cola y pide parar el trabajo en curso, si lo hay.
    pub fn cancel_all(&self) {
        let mut g = self.lock();
        g.queue.clear();
        if g.current.is_some() {
            self.cancel.store(true, Ordering::SeqCst);
        }
    }

    pub fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }

    pub fn snapshot(&self) -> QueueState {
        let g = self.lock();
        QueueState { current: g.current.clone(), queued: g.queue.iter().cloned().collect() }
    }
}

fn emit_queue(app: &AppHandle, q: &JobQueue) {
    let _ = app.emit("queue-state", q.snapshot());
}

fn run_job(app: &AppHandle, db: &Db, q: &JobQueue, id: &str) {
    let Some(folder) = db.get_folder(id) else { return };
    let settings = db.get_settings();
    let started = now();
    let _ = app.emit("sync-log", format!("── {}", folder.name));
    let result = match engine::run_folder(app, db, &settings, &folder, q.cancel_flag()) {
        Ok(o) => {
            let (status, message) = if o.cancelled {
                ("cancelled", format!("Cancelado. {} archivos sincronizados.", o.files))
            } else if o.total == 0 {
                ("uptodate", "Todo al día.".to_string())
            } else if o.files == 0 {
                ("error", format!("No se pudo sincronizar ninguno de los {} archivos pendientes.", o.total))
            } else {
                ("ok", format!("{} archivos sincronizados.", o.files))
            };
            RunResult { status: status.into(), files: o.files as i64, bytes: o.bytes as i64, message }
        }
        Err(e) => RunResult { status: "error".into(), files: 0, bytes: 0, message: e },
    };
    let ok = result.status != "error";
    let _ = app.emit("sync-log-line", serde_json::json!({ "ok": ok, "message": format!("{}: {}", folder.name, result.message) }));
    if let Err(e) = db.finish_run(id, started, now(), &result) {
        let _ = app.emit("sync-log-line", serde_json::json!({ "ok": false, "message": format!("No se pudo guardar el resultado: {e}") }));
    }
}

/// Arranca el planificador y el trabajador en hilos propios.
pub fn start(app: AppHandle, db: Db, q: Arc<JobQueue>) {
    {
        let (app, db, q) = (app.clone(), db.clone(), q.clone());
        std::thread::spawn(move || loop {
            let mut changed = false;
            for id in db.due_folders(now()) {
                changed |= q.push(&id);
            }
            if changed {
                emit_queue(&app, &q);
            }
            std::thread::sleep(Duration::from_secs(20));
        });
    }
    std::thread::spawn(move || loop {
        if let Some(id) = q.pop_wait(Duration::from_secs(2)) {
            emit_queue(&app, &q);
            run_job(&app, &db, &q, &id);
            q.finish();
            emit_queue(&app, &q);
            let _ = app.emit("folders-changed", ());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_no_duplica_en_cola_ni_en_curso() {
        let q = JobQueue::default();
        assert!(q.push("a"));
        assert!(!q.push("a"));
        assert!(q.push("b"));
        assert_eq!(q.pop_wait(Duration::from_millis(10)).as_deref(), Some("a"));
        assert!(!q.push("a")); // en curso
        q.finish();
        assert!(q.push("a")); // ya terminó: se puede volver a encolar
        assert_eq!(q.snapshot(), QueueState { current: None, queued: vec!["b".into(), "a".into()] });
    }

    #[test]
    fn orden_fifo_y_espera_con_timeout() {
        let q = JobQueue::default();
        assert_eq!(q.pop_wait(Duration::from_millis(10)), None);
        q.push("x");
        q.push("y");
        assert_eq!(q.pop_wait(Duration::from_millis(10)).as_deref(), Some("x"));
        q.finish();
        assert_eq!(q.pop_wait(Duration::from_millis(10)).as_deref(), Some("y"));
    }

    #[test]
    fn cancelar_vacia_la_cola_y_marca_el_trabajo_en_curso() {
        let q = JobQueue::default();
        q.push("a");
        q.push("b");
        q.pop_wait(Duration::from_millis(10));
        q.cancel_all();
        assert!(q.cancel_flag().load(Ordering::SeqCst));
        assert!(q.snapshot().queued.is_empty());
        q.finish();
        // El siguiente trabajo arranca sin la cancelación anterior.
        q.push("c");
        q.pop_wait(Duration::from_millis(10));
        assert!(!q.cancel_flag().load(Ordering::SeqCst));
    }

    #[test]
    fn cancelar_sin_trabajo_en_curso_no_deja_marca_pendiente() {
        let q = JobQueue::default();
        q.push("a");
        q.cancel_all();
        assert!(!q.cancel_flag().load(Ordering::SeqCst));
        assert!(q.snapshot().queued.is_empty());
    }

    #[test]
    fn despierta_al_encolar_desde_otro_hilo() {
        let q = Arc::new(JobQueue::default());
        let q2 = q.clone();
        let h = std::thread::spawn(move || q2.pop_wait(Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(100));
        q.push("z");
        assert_eq!(h.join().unwrap().as_deref(), Some("z"));
    }
}
