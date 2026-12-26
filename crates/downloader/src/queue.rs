//! Cola de descarga con deduplicación por `videoId` y manejo de errores
//! parciales sin abortar toda la cola.

use std::collections::HashMap;

use crate::error::{DownloadError, DownloadResult, TrackDownloadStatus};

/// Entrada de la cola de descarga.
#[derive(Debug, Clone)]
pub struct QueueEntry {
    pub video_id: String,
    pub title: String,
    pub url: String,
    pub priority: u32,
}

impl QueueEntry {
    pub fn new(video_id: impl Into<String>, title: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            video_id: video_id.into(),
            title: title.into(),
            url: url.into(),
            priority: 0,
        }
    }
}

/// Cola de descarga con deduplicación por `videoId`.
///
/// Los errores de una pista individual no abortan el resto de la cola:
/// se registran como `failed` con `last_error` y se continúa con la siguiente.
pub struct DownloadQueue {
    entries: Vec<QueueEntry>,
    results: HashMap<String, DownloadResult>,
    deduped: Vec<String>,
}

impl DownloadQueue {
    /// Crea una cola vacía.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            results: HashMap::new(),
            deduped: Vec::new(),
        }
    }

    /// Agrega una entrada a la cola. Si el `videoId` ya está presente, se
    /// ignora (deduplicación).
    pub fn push(&mut self, entry: QueueEntry) {
        if self.entries.iter().any(|e| e.video_id == entry.video_id) {
            self.deduped.push(entry.video_id);
            return;
        }
        self.entries.push(entry);
    }

    /// Devuelve el número de entradas en la cola (sin contar duplicados).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Devuelve `true` si la cola está vacía.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Devuelve los videoIds que fueron deduplicados.
    pub fn deduped_ids(&self) -> &[String] {
        &self.deduped
    }

    /// Registra el resultado de una descarga.
    pub fn record_result(&mut self, result: DownloadResult) {
        self.results.insert(result.video_id.clone(), result);
    }

    /// Marca una pista como fallida con un error.
    pub fn mark_failed(&mut self, video_id: &str, error: String) {
        let result = DownloadResult {
            video_id: video_id.to_string(),
            title: String::new(),
            local_path: None,
            file_size: None,
            status: TrackDownloadStatus::Failed,
            last_error: Some(error),
        };
        self.results.insert(video_id.to_string(), result);
    }

    /// Marca una pista como descargada.
    pub fn mark_downloaded(
        &mut self,
        video_id: &str,
        title: &str,
        local_path: String,
        file_size: i64,
    ) {
        let result = DownloadResult {
            video_id: video_id.to_string(),
            title: title.to_string(),
            local_path: Some(local_path),
            file_size: Some(file_size),
            status: TrackDownloadStatus::Downloaded,
            last_error: None,
        };
        self.results.insert(video_id.to_string(), result);
    }

    /// Obtiene el resultado de una video_id específica.
    pub fn get_result(&self, video_id: &str) -> Option<&DownloadResult> {
        self.results.get(video_id)
    }

    /// Devuelve todos los resultados.
    pub fn results(&self) -> &HashMap<String, DownloadResult> {
        &self.results
    }

    /// Devuelve los resultados de pistas fallidas.
    pub fn failed_results(&self) -> Vec<&DownloadResult> {
        self.results
            .values()
            .filter(|r| r.status == TrackDownloadStatus::Failed)
            .collect()
    }

    /// Devuelve los resultados de pistas descargadas exitosamente.
    pub fn successful_results(&self) -> Vec<&DownloadResult> {
        self.results
            .values()
            .filter(|r| r.status == TrackDownloadStatus::Downloaded)
            .collect()
    }

    /// Devuelve el número de pistas fallidas.
    pub fn failed_count(&self) -> usize {
        self.failed_results().len()
    }

    /// Devuelve el número de pistas descargadas exitosamente.
    pub fn success_count(&self) -> usize {
        self.successful_results().len()
    }

    /// Ejecuta una función sobre cada entrada de la cola, capturando errores
    /// individuales sin abortar.
    ///
    /// `process` recibe la entrada y un callback para reportar progreso.
    /// Devuelve un vector de `DownloadResult` (uno por entrada procesada).
    pub fn process<F>(&mut self, mut process: F) -> Vec<DownloadResult>
    where
        F: FnMut(&QueueEntry) -> Result<DownloadResult, DownloadError>,
    {
        let mut processed = Vec::new();

        // Clonar las entradas para evitar problemas de préstamo al mutar self.
        let entries: Vec<QueueEntry> = self.entries.clone();

        for entry in &entries {
            match process(entry) {
                Ok(result) => {
                    self.record_result(result.clone());
                    processed.push(result);
                }
                Err(e) => {
                    let result = DownloadResult {
                        video_id: entry.video_id.clone(),
                        title: entry.title.clone(),
                        local_path: None,
                        file_size: None,
                        status: TrackDownloadStatus::Failed,
                        last_error: Some(e.to_string()),
                    };
                    self.record_result(result.clone());
                    processed.push(result);
                }
            }
        }

        processed
    }
}

impl Default for DownloadQueue {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::TrackDownloadStatus;

    #[test]
    fn push_y_deduplicacion_por_video_id() {
        let mut queue = DownloadQueue::new();
        queue.push(QueueEntry::new("v1", "Canción 1", "https://youtube.com/watch?v=v1"));
        queue.push(QueueEntry::new("v2", "Canción 2", "https://youtube.com/watch?v=v2"));
        queue.push(QueueEntry::new("v1", "Canción 1 duplicada", "https://youtube.com/watch?v=v1"));

        assert_eq!(queue.len(), 2);
        assert_eq!(queue.deduped_ids(), &["v1"]);
    }

    #[test]
    fn record_and_get_result() {
        let mut queue = DownloadQueue::new();
        queue.push(QueueEntry::new("v1", "Canción 1", "url1"));

        let result = DownloadResult {
            video_id: "v1".to_string(),
            title: "Canción 1".to_string(),
            local_path: Some("/tmp/v1.m4a".to_string()),
            file_size: Some(1024),
            status: TrackDownloadStatus::Downloaded,
            last_error: None,
        };
        queue.record_result(result);

        let stored = queue.get_result("v1").unwrap();
        assert_eq!(stored.status, TrackDownloadStatus::Downloaded);
        assert_eq!(stored.file_size, Some(1024));
    }

    #[test]
    fn mark_failed_y_contar_fallos() {
        let mut queue = DownloadQueue::new();
        queue.mark_failed("v1", "error de red".to_string());
        queue.mark_failed("v2", "video no disponible".to_string());
        queue.mark_downloaded("v3", "Canción 3", "/tmp/v3.m4a".to_string(), 2048);

        assert_eq!(queue.failed_count(), 2);
        assert_eq!(queue.success_count(), 1);
        assert_eq!(queue.len(), 0); // no hay entradas en la cola, solo resultados
    }

    #[test]
    fn procesar_captura_errores_sin_abortar() {
        let mut queue = DownloadQueue::new();
        queue.push(QueueEntry::new("v1", "OK", "url1"));
        queue.push(QueueEntry::new("v2", "FAIL", "url2"));
        queue.push(QueueEntry::new("v3", "OK2", "url3"));

        let results = queue.process(|entry| {
            if entry.title == "FAIL" {
                Err(crate::error::DownloadError::Process {
                    tool: "yt-dlp".to_string(),
                    message: "fallo simulado".to_string(),
                })
            } else {
                Ok(DownloadResult {
                    video_id: entry.video_id.clone(),
                    title: entry.title.clone(),
                    local_path: Some(format!("/tmp/{}.m4a", entry.video_id)),
                    file_size: Some(1000),
                    status: TrackDownloadStatus::Downloaded,
                    last_error: None,
                })
            }
        });

        assert_eq!(results.len(), 3);
        assert_eq!(queue.failed_count(), 1);
        assert_eq!(queue.success_count(), 2);

        let fail_result = queue.get_result("v2").unwrap();
        assert_eq!(fail_result.status, TrackDownloadStatus::Failed);
        assert!(fail_result.last_error.is_some());
    }

    #[test]
    fn cola_vacia() {
        let queue = DownloadQueue::new();
        assert!(queue.is_empty());
        assert_eq!(queue.len(), 0);
        assert!(queue.results().is_empty());
    }
}
