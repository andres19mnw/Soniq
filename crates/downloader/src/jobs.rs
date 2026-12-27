//! Gestor de trabajos de descarga (single/playlist) con progreso, pausa,
//! reanudación y cancelación cooperativa.
//!
//! Independiente de GPUI y de HTTP: los eventos se entregan a un listener
//! (por ejemplo, el canal `mpsc` que usa la UI).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use soniq_core::now_unix_ms;

/// Opciones serializables de una descarga (se guardan en el historial para
/// poder reintentar una pista fallida con la misma configuración).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadJobOptions {
    pub output_dir: String,
    pub quality: String,
    pub container: String,
    pub embed_thumbnail: bool,
    pub embed_metadata: bool,
    pub skip_existing: bool,
    pub overwrite: bool,
    pub retries: u32,
}

impl Default for DownloadJobOptions {
    fn default() -> Self {
        Self {
            output_dir: ".".to_string(),
            quality: "best".to_string(),
            container: "auto".to_string(),
            embed_thumbnail: true,
            embed_metadata: true,
            skip_existing: false,
            overwrite: false,
            retries: 2,
        }
    }
}

/// Estado de un trabajo de descarga.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "paused" => Self::Paused,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Queued,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Tipo de trabajo de descarga.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadJobKind {
    Single,
    Playlist,
}

impl DownloadJobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Playlist => "playlist",
        }
    }
}

/// Pista actual de un trabajo (datos para la UI de Descargas).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JobTrackInfo {
    pub video_id: Option<String>,
    pub title: String,
    pub artist: Option<String>,
    pub thumbnail_url: Option<String>,
    pub duration_seconds: Option<i64>,
}

/// Instantánea serializable del estado de un trabajo para la UI.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadJobSnapshot {
    pub id: String,
    pub kind: DownloadJobKind,
    pub state: JobState,
    pub progress: f64,
    pub message: String,
    pub title: Option<String>,
    pub current_track: Option<JobTrackInfo>,
    pub playlist_title: Option<String>,
    pub total_tracks: usize,
    pub selected_tracks: usize,
    pub completed_tracks: usize,
    pub successful: usize,
    pub failed: usize,
    pub skipped: usize,
    pub song_percent: Option<f64>,
    pub speed_bytes_per_second: Option<f64>,
    pub eta_seconds: Option<u64>,
    pub output_dir: String,
    pub filepath: Option<String>,
    pub error: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

impl Default for DownloadJobSnapshot {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: DownloadJobKind::Single,
            state: JobState::Queued,
            progress: 0.0,
            message: String::new(),
            title: None,
            current_track: None,
            playlist_title: None,
            total_tracks: 0,
            selected_tracks: 0,
            completed_tracks: 0,
            successful: 0,
            failed: 0,
            skipped: 0,
            song_percent: None,
            speed_bytes_per_second: None,
            eta_seconds: None,
            output_dir: String::new(),
            filepath: None,
            error: None,
            created_at: 0,
            started_at: None,
            finished_at: None,
        }
    }
}

/// Especificación inicial para crear un trabajo.
#[derive(Debug, Clone)]
pub struct JobSpec {
    pub kind: DownloadJobKind,
    pub title: Option<String>,
    pub playlist_title: Option<String>,
    pub total_tracks: usize,
    pub selected_tracks: usize,
    pub output_dir: String,
}

impl JobSpec {
    pub fn single(title: impl Into<String>, output_dir: impl Into<String>) -> Self {
        Self {
            kind: DownloadJobKind::Single,
            title: Some(title.into()),
            playlist_title: None,
            total_tracks: 1,
            selected_tracks: 1,
            output_dir: output_dir.into(),
        }
    }

    pub fn playlist(
        playlist_title: impl Into<String>,
        total_tracks: usize,
        selected_tracks: usize,
        output_dir: impl Into<String>,
    ) -> Self {
        let playlist_title = playlist_title.into();
        Self {
            kind: DownloadJobKind::Playlist,
            title: Some(playlist_title.clone()),
            playlist_title: Some(playlist_title),
            total_tracks,
            selected_tracks,
            output_dir: output_dir.into(),
        }
    }
}

/// Resumen final que devuelve la tarea de un trabajo.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadJobOutcome {
    pub successful: usize,
    pub failed: usize,
    pub skipped: usize,
    pub cancelled: bool,
    pub output_dir: String,
    pub filepath: Option<String>,
}

struct JobShared {
    snapshot: Mutex<DownloadJobSnapshot>,
    cancel: AtomicBool,
    pause: AtomicBool,
}

type Listener = Arc<dyn Fn(DownloadJobSnapshot) + Send + Sync>;

struct ManagerInner {
    jobs: Mutex<HashMap<String, Arc<JobShared>>>,
    listener: Listener,
    next_id: AtomicU64,
}

/// Contexto entregado a la tarea de un trabajo.
pub struct JobContext {
    id: String,
    shared: Arc<JobShared>,
    listener: Listener,
}

impl JobContext {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn is_cancelled(&self) -> bool {
        self.shared.cancel.load(Ordering::Relaxed)
    }

    pub fn is_paused(&self) -> bool {
        self.shared.pause.load(Ordering::Relaxed)
    }

    pub fn cancel_flag(&self) -> &AtomicBool {
        &self.shared.cancel
    }

    pub fn pause_flag(&self) -> &AtomicBool {
        &self.shared.pause
    }

    /// Bloquea mientras el trabajo esté pausado. Devuelve `true` si se canceló.
    pub fn wait_if_paused(&self) -> bool {
        loop {
            if self.is_cancelled() {
                return true;
            }
            if !self.is_paused() {
                return false;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Actualiza la instantánea del trabajo y notifica al listener.
    pub fn update(&self, update: impl FnOnce(&mut DownloadJobSnapshot)) -> DownloadJobSnapshot {
        let snapshot = {
            let mut guard = self.shared.snapshot.lock().unwrap();
            update(&mut guard);
            guard.clone()
        };
        (self.listener)(snapshot.clone());
        snapshot
    }

    /// Devuelve la instantánea actual sin notificar.
    pub fn snapshot(&self) -> DownloadJobSnapshot {
        self.shared.snapshot.lock().unwrap().clone()
    }
}

fn notify(listener: &Listener, shared: &JobShared) {
    let snapshot = shared.snapshot.lock().unwrap().clone();
    listener(snapshot);
}

/// Gestor de trabajos de descarga en hilos de sistema.
#[derive(Clone)]
pub struct DownloadJobManager {
    inner: Arc<ManagerInner>,
}

impl DownloadJobManager {
    /// Crea un gestor que reenvía cada cambio de trabajo al `listener`.
    pub fn new(listener: impl Fn(DownloadJobSnapshot) + Send + Sync + 'static) -> Self {
        Self {
            inner: Arc::new(ManagerInner {
                jobs: Mutex::new(HashMap::new()),
                listener: Arc::new(listener),
                next_id: AtomicU64::new(1),
            }),
        }
    }

    /// Crea y arranca un trabajo en un hilo nuevo. Devuelve su id.
    pub fn start_job<F>(&self, spec: JobSpec, task: F) -> String
    where
        F: FnOnce(JobContext) -> Result<DownloadJobOutcome, String> + Send + 'static,
    {
        let id = format!(
            "job-{}-{}",
            now_unix_ms(),
            self.inner.next_id.fetch_add(1, Ordering::Relaxed)
        );
        let snapshot = DownloadJobSnapshot {
            id: id.clone(),
            kind: spec.kind,
            state: JobState::Queued,
            progress: 0.0,
            message: "En cola".to_string(),
            title: spec.title,
            playlist_title: spec.playlist_title,
            total_tracks: spec.total_tracks,
            selected_tracks: spec.selected_tracks,
            output_dir: spec.output_dir,
            created_at: now_unix_ms(),
            ..DownloadJobSnapshot::default()
        };
        let shared = Arc::new(JobShared {
            snapshot: Mutex::new(snapshot),
            cancel: AtomicBool::new(false),
            pause: AtomicBool::new(false),
        });
        self.inner
            .jobs
            .lock()
            .unwrap()
            .insert(id.clone(), Arc::clone(&shared));

        let listener = Arc::clone(&self.inner.listener);
        let context = JobContext {
            id: id.clone(),
            shared: Arc::clone(&shared),
            listener: Arc::clone(&listener),
        };

        thread::spawn(move || {
            {
                let mut snapshot = shared.snapshot.lock().unwrap();
                if shared.cancel.load(Ordering::Relaxed) {
                    snapshot.state = JobState::Cancelled;
                    snapshot.message = "Cancelado".to_string();
                    snapshot.finished_at = Some(now_unix_ms());
                } else {
                    snapshot.state = JobState::Running;
                    snapshot.started_at = Some(now_unix_ms());
                    snapshot.message = "Iniciando…".to_string();
                }
            }
            notify(&listener, &shared);
            if shared.cancel.load(Ordering::Relaxed) {
                return;
            }

            let result = task(context);
            let cancelled = shared.cancel.load(Ordering::Relaxed)
                || matches!(&result, Ok(outcome) if outcome.cancelled);
            let mut snapshot = shared.snapshot.lock().unwrap();
            snapshot.finished_at = Some(now_unix_ms());
            shared.pause.store(false, Ordering::Relaxed);
            match result {
                Ok(outcome) => {
                    snapshot.successful = outcome.successful;
                    snapshot.failed = outcome.failed;
                    snapshot.skipped = outcome.skipped;
                    snapshot.completed_tracks =
                        outcome.successful + outcome.failed + outcome.skipped;
                    if !outcome.output_dir.is_empty() {
                        snapshot.output_dir = outcome.output_dir;
                    }
                    if outcome.filepath.is_some() {
                        snapshot.filepath = outcome.filepath;
                    }
                    snapshot.song_percent = Some(if cancelled { 0.0 } else { 100.0 });
                    if cancelled {
                        snapshot.state = JobState::Cancelled;
                        snapshot.message = "Cancelado".to_string();
                        snapshot.error = None;
                    } else {
                        snapshot.state = JobState::Completed;
                        snapshot.progress = 100.0;
                        snapshot.error = None;
                        snapshot.message = if snapshot.kind == DownloadJobKind::Playlist {
                            format!(
                                "Playlist completada: {} ok, {} fallidas, {} saltadas",
                                snapshot.successful, snapshot.failed, snapshot.skipped
                            )
                        } else if snapshot.successful > 0 {
                            "Descarga completada".to_string()
                        } else if snapshot.skipped > 0 {
                            "Ya existía; descarga omitida".to_string()
                        } else {
                            "Completado".to_string()
                        };
                    }
                }
                Err(error) => {
                    if cancelled {
                        snapshot.state = JobState::Cancelled;
                        snapshot.message = "Cancelado".to_string();
                        snapshot.error = None;
                    } else {
                        snapshot.state = JobState::Failed;
                        snapshot.message = format!("Error: {error}");
                        snapshot.error = Some(error);
                    }
                }
            }
            drop(snapshot);
            notify(&listener, &shared);
        });

        id
    }

    /// Pausa un trabajo en ejecución. Devuelve `false` si no se puede pausar.
    pub fn pause(&self, id: &str) -> bool {
        let Some(shared) = self.shared(id) else {
            return false;
        };
        {
            let mut snapshot = shared.snapshot.lock().unwrap();
            if snapshot.state != JobState::Running {
                return false;
            }
            snapshot.state = JobState::Paused;
            snapshot.message = "Pausado".to_string();
        }
        shared.pause.store(true, Ordering::Relaxed);
        notify(&self.inner.listener, &shared);
        true
    }

    /// Reanuda un trabajo pausado. Devuelve `false` si no estaba pausado.
    pub fn resume(&self, id: &str) -> bool {
        let Some(shared) = self.shared(id) else {
            return false;
        };
        {
            let mut snapshot = shared.snapshot.lock().unwrap();
            if snapshot.state != JobState::Paused {
                return false;
            }
            snapshot.state = JobState::Running;
            snapshot.message = "Reanudando…".to_string();
        }
        shared.pause.store(false, Ordering::Relaxed);
        notify(&self.inner.listener, &shared);
        true
    }

    /// Solicita cancelación cooperativa. Devuelve `false` si ya terminó.
    pub fn cancel(&self, id: &str) -> bool {
        let Some(shared) = self.shared(id) else {
            return false;
        };
        if shared.snapshot.lock().unwrap().state.is_terminal() {
            return false;
        }
        shared.cancel.store(true, Ordering::Relaxed);
        shared.pause.store(false, Ordering::Relaxed);
        {
            let mut snapshot = shared.snapshot.lock().unwrap();
            if !snapshot.state.is_terminal() {
                snapshot.message = "Cancelando…".to_string();
            }
        }
        notify(&self.inner.listener, &shared);
        true
    }

    /// Obtiene la instantánea actual de un trabajo.
    pub fn get_job(&self, id: &str) -> Option<DownloadJobSnapshot> {
        self.shared(id)
            .map(|shared| shared.snapshot.lock().unwrap().clone())
    }

    /// Lista todos los trabajos registrados (más recientes primero).
    pub fn list_jobs(&self) -> Vec<DownloadJobSnapshot> {
        let shared_jobs: Vec<Arc<JobShared>> =
            self.inner.jobs.lock().unwrap().values().cloned().collect();
        let mut snapshots: Vec<DownloadJobSnapshot> = shared_jobs
            .into_iter()
            .map(|shared| shared.snapshot.lock().unwrap().clone())
            .collect();
        snapshots.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        snapshots
    }

    /// Lista solo trabajos activos (no terminales).
    pub fn active_jobs(&self) -> Vec<DownloadJobSnapshot> {
        self.list_jobs()
            .into_iter()
            .filter(|snapshot| !snapshot.state.is_terminal())
            .collect()
    }

    /// Elimina del gestor un trabajo ya terminado.
    pub fn remove(&self, id: &str) -> bool {
        let mut jobs = self.inner.jobs.lock().unwrap();
        let removable = jobs
            .get(id)
            .map(|shared| shared.snapshot.lock().unwrap().state.is_terminal())
            .unwrap_or(false);
        if removable {
            jobs.remove(id);
            true
        } else {
            false
        }
    }

    /// Conserva como máximo `max_finished` trabajos terminados (los más viejos
    /// se eliminan). Los trabajos activos nunca se eliminan.
    pub fn cleanup(&self, max_finished: usize) -> usize {
        let mut jobs = self.inner.jobs.lock().unwrap();
        let mut finished: Vec<(i64, String)> = jobs
            .iter()
            .filter_map(|(id, shared)| {
                let snapshot = shared.snapshot.lock().unwrap();
                if snapshot.state.is_terminal() {
                    Some((
                        snapshot
                            .finished_at
                            .or(Some(snapshot.created_at))
                            .unwrap_or(0),
                        id.clone(),
                    ))
                } else {
                    None
                }
            })
            .collect();
        finished.sort_by_key(|(time, _)| *time);
        let excess = finished.len().saturating_sub(max_finished);
        let mut removed = 0;
        for (_, id) in finished.into_iter().take(excess) {
            if jobs.remove(&id).is_some() {
                removed += 1;
            }
        }
        removed
    }

    fn shared(&self, id: &str) -> Option<Arc<JobShared>> {
        self.inner.jobs.lock().unwrap().get(id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    fn wait_terminal(manager: &DownloadJobManager, id: &str) -> DownloadJobSnapshot {
        let started = Instant::now();
        loop {
            let snapshot = manager.get_job(id).unwrap();
            if snapshot.state.is_terminal() {
                return snapshot;
            }
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "el trabajo no terminó: {snapshot:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn job_completes_and_notifies_states() {
        let (tx, rx) = mpsc::channel();
        let manager = DownloadJobManager::new(move |snapshot| {
            let _ = tx.send(snapshot);
        });
        let id = manager.start_job(JobSpec::single("Song", "C:\\Music"), |ctx| {
            ctx.update(|snapshot| {
                snapshot.progress = 50.0;
                snapshot.current_track = Some(JobTrackInfo {
                    title: "Song".into(),
                    ..Default::default()
                });
            });
            Ok(DownloadJobOutcome {
                successful: 1,
                output_dir: "C:\\Music".into(),
                filepath: Some("C:\\Music\\Song.m4a".into()),
                ..Default::default()
            })
        });
        let final_snapshot = wait_terminal(&manager, &id);
        assert_eq!(final_snapshot.state, JobState::Completed);
        assert_eq!(final_snapshot.progress, 100.0);
        assert_eq!(final_snapshot.successful, 1);
        assert_eq!(
            final_snapshot.filepath.as_deref(),
            Some("C:\\Music\\Song.m4a")
        );
        let messages: Vec<DownloadJobSnapshot> = rx.try_iter().collect();
        assert!(messages.iter().any(|s| s.state == JobState::Running));
        assert!(messages.iter().any(|s| s.progress == 50.0));
        assert_eq!(messages.last().unwrap().state, JobState::Completed);
    }

    #[test]
    fn job_failure_sets_error() {
        let manager = DownloadJobManager::new(|_| {});
        let id = manager.start_job(JobSpec::single("Song", "C:\\Music"), |_ctx| {
            Err("falló la red".to_string())
        });
        let final_snapshot = wait_terminal(&manager, &id);
        assert_eq!(final_snapshot.state, JobState::Failed);
        assert_eq!(final_snapshot.error.as_deref(), Some("falló la red"));
    }

    #[test]
    fn job_pause_resume_and_cancel_are_cooperative() {
        let manager = DownloadJobManager::new(|_| {});
        let id = manager.start_job(JobSpec::playlist("Lista", 1, 1, "C:\\Music"), |ctx| {
            // Simula una descarga por pasos que respeta pausa/cancelación.
            let mut steps = 0;
            while steps < 200 {
                if ctx.wait_if_paused() {
                    return Ok(DownloadJobOutcome {
                        cancelled: true,
                        ..Default::default()
                    });
                }
                steps += 1;
                ctx.update(|snapshot| snapshot.progress = steps as f64 / 2.0);
                thread::sleep(Duration::from_millis(5));
            }
            Ok(DownloadJobOutcome {
                successful: 1,
                ..Default::default()
            })
        });
        // Esperar a que esté Running antes de pausar.
        let started = Instant::now();
        loop {
            let snapshot = manager.get_job(&id).unwrap();
            if snapshot.state == JobState::Running {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(5));
        }
        assert!(manager.pause(&id));
        let paused = manager.get_job(&id).unwrap();
        assert_eq!(paused.state, JobState::Paused);
        thread::sleep(Duration::from_millis(30));
        let progress_while_paused = manager.get_job(&id).unwrap().progress;
        assert!(progress_while_paused < 100.0);
        // Mientras está pausado no debe avanzar.
        thread::sleep(Duration::from_millis(30));
        assert_eq!(
            manager.get_job(&id).unwrap().progress,
            progress_while_paused
        );
        assert!(manager.resume(&id));
        assert_eq!(manager.get_job(&id).unwrap().state, JobState::Running);
        // Cancelar antes de que termine.
        assert!(manager.cancel(&id));
        let final_snapshot = wait_terminal(&manager, &id);
        assert_eq!(final_snapshot.state, JobState::Cancelled);
        assert!(manager.remove(&id));
    }

    #[test]
    fn cleanup_only_removes_terminal_jobs() {
        let manager = DownloadJobManager::new(|_| {});
        let id1 = manager.start_job(JobSpec::single("A", "."), |_| {
            Ok(DownloadJobOutcome::default())
        });
        let id2 = manager.start_job(JobSpec::single("B", "."), |_| {
            Ok(DownloadJobOutcome::default())
        });
        wait_terminal(&manager, &id1);
        wait_terminal(&manager, &id2);
        assert_eq!(manager.cleanup(1), 1);
        assert_eq!(manager.list_jobs().len(), 1);
    }
}
