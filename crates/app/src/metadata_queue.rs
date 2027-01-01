//! Estado y lógica pura de la vista Metadata (Etapa Y6).
//!
//! Aquí no hay GPUI ni red: cola de procesamiento, selección/orden de la
//! lista de archivos, campos editables y decisiones de auto-write. La UI
//! (`metadata_ui.rs`) orquesta las tareas de fondo y pinta este estado.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use soniq_core::{FileInfo, MatchCandidate, Provider};
use soniq_metadata::{
    is_auto_write_eligible, AudioFileEntry, FinalMetadata, LocalMetadata, PrepareResult,
};
use soniq_storage::MetadataSettings;

/// Confianza mínima (estricta `>`) para buscar letras automáticamente al mejor
/// candidato, igual que la página Metadata de YouTube Downloader.
pub const AUTO_LYRICS_CONFIDENCE: f64 = 0.80;

/// Orden de la lista de archivos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileSortBy {
    Name,
    Added,
    Modified,
    Size,
    M3u,
}

impl FileSortBy {
    pub fn label(self) -> &'static str {
        match self {
            FileSortBy::Name => "Nombre",
            FileSortBy::Added => "Fecha agregada",
            FileSortBy::Modified => "Fecha modificada",
            FileSortBy::Size => "Tamaño",
            FileSortBy::M3u => "M3U",
        }
    }
}

/// Dirección de orden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

impl SortDir {
    pub fn flipped(self) -> Self {
        match self {
            SortDir::Asc => SortDir::Desc,
            SortDir::Desc => SortDir::Asc,
        }
    }
}

/// Normaliza texto para búsqueda local: minúsculas y sin acentos comunes.
pub fn normalize_search_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars().flat_map(char::to_lowercase) {
        let folded = match ch {
            'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' | 'ā' => 'a',
            'é' | 'è' | 'ë' | 'ê' | 'ē' => 'e',
            'í' | 'ì' | 'ï' | 'î' | 'ī' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' | 'ø' | 'ō' => 'o',
            'ú' | 'ù' | 'ü' | 'û' | 'ū' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            'ý' | 'ÿ' => 'y',
            'æ' => {
                out.push('a');
                'e'
            }
            'œ' => {
                out.push('o');
                'e'
            }
            other => other,
        };
        out.push(folded);
    }
    out
}

/// Campos editables del formulario de metadatos.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MetadataFields {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub year: String,
    pub track: String,
    pub disc: String,
    pub lyrics: String,
    pub cover_url: String,
    /// Pide eliminar la portada embebida al escribir.
    pub clear_cover: bool,
}

impl MetadataFields {
    /// Construye los campos desde un candidato y unas letras opcionales.
    pub fn from_match(candidate: &MatchCandidate, lyrics: Option<&str>) -> Self {
        Self {
            title: candidate.title.clone(),
            artist: candidate.artist.clone(),
            album: candidate.album.clone(),
            album_artist: candidate.album_artist.clone().unwrap_or_default(),
            genre: candidate.genre.clone().unwrap_or_default(),
            year: candidate.year.map(|value| value.to_string()).unwrap_or_default(),
            track: candidate
                .track_number
                .map(|value| value.to_string())
                .unwrap_or_default(),
            disc: candidate
                .disc_number
                .map(|value| value.to_string())
                .unwrap_or_default(),
            lyrics: lyrics.unwrap_or_default().to_string(),
            cover_url: candidate.cover_url.clone().unwrap_or_default(),
            clear_cover: false,
        }
    }

    /// Construye los campos desde un `PrepareResult` (merge + letras).
    pub fn from_prepare(prepare: &PrepareResult) -> Self {
        Self::from_match(&prepare.matched, prepare.lyrics.as_deref())
    }

    /// Construye los campos desde la información básica del archivo.
    pub fn from_file_info(info: &FileInfo) -> Self {
        Self {
            title: info.title.clone(),
            artist: info.artist.clone(),
            album: info.album.clone(),
            ..Self::default()
        }
    }

    /// Construye los campos desde la lectura local completa de tags.
    pub fn from_local(local: &LocalMetadata) -> Self {
        let tags = &local.tags;
        Self {
            title: tags.title.clone(),
            artist: tags.artist.clone(),
            album: tags.album.clone(),
            album_artist: tags.album_artist.clone(),
            genre: tags.genre.clone(),
            year: tags.year.map(|value| value.to_string()).unwrap_or_default(),
            track: tags
                .track_number
                .map(|value| value.to_string())
                .unwrap_or_default(),
            disc: tags
                .disc_number
                .map(|value| value.to_string())
                .unwrap_or_default(),
            lyrics: tags.lyrics.clone(),
            cover_url: String::new(),
            clear_cover: false,
        }
    }

    /// Valida los campos numéricos (`year`, `track`, `disc`).
    pub fn parse_numeric_fields(&self) -> Result<(Option<i64>, Option<i64>, Option<i64>), String> {
        fn parse(label: &str, raw: &str) -> Result<Option<i64>, String> {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            trimmed
                .parse::<i64>()
                .map(Some)
                .map_err(|_| format!("{label} debe ser un número entero"))
        }
        Ok((
            parse("Año", &self.year)?,
            parse("Track", &self.track)?,
            parse("Disc", &self.disc)?,
        ))
    }

    /// Convierte el formulario en `FinalMetadata` listo para escribir.
    ///
    /// Los campos vacíos no se incluyen (`None`). Las letras solo se envían si
    /// hay texto o si el usuario pidió limpiar las existentes
    /// (`lyrics_cleared` -> `Some("")`).
    pub fn to_final_metadata(&self, lyrics_cleared: bool) -> Result<FinalMetadata, String> {
        let (year, track_number, disc_number) = self.parse_numeric_fields()?;
        let non_empty = |value: &str| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| value.trim().to_string())
        };
        let lyrics = if lyrics_cleared {
            Some(String::new())
        } else {
            let trimmed = self.lyrics.trim();
            (!trimmed.is_empty()).then(|| self.lyrics.clone())
        };
        Ok(FinalMetadata {
            title: non_empty(&self.title),
            artist: non_empty(&self.artist),
            album: non_empty(&self.album),
            album_artist: non_empty(&self.album_artist),
            year: year.filter(|value| *value > 0),
            genre: non_empty(&self.genre),
            track_number: track_number.filter(|value| *value > 0),
            disc_number: disc_number.filter(|value| *value > 0),
            isrc: None,
            composer: None,
            lyrics,
            cover_url: if self.clear_cover {
                None
            } else {
                non_empty(&self.cover_url)
            },
            cover_bytes: None,
            clear_cover: self.clear_cover,
        })
    }
}

/// Estado de una entrada de la cola.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueEntryStatus {
    Pending,
    Analyzing,
    Ready,
    Completed,
    Skipped,
    Error,
    Deferred,
}

impl QueueEntryStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, QueueEntryStatus::Completed | QueueEntryStatus::Skipped)
    }

    pub fn label(self) -> &'static str {
        match self {
            QueueEntryStatus::Pending => "Pendiente",
            QueueEntryStatus::Analyzing => "Analizando",
            QueueEntryStatus::Ready => "Listo",
            QueueEntryStatus::Completed => "Completado",
            QueueEntryStatus::Skipped => "Omitido",
            QueueEntryStatus::Error => "Error",
            QueueEntryStatus::Deferred => "Diferido",
        }
    }
}

/// Estado de la búsqueda automática de letras del mejor candidato.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoLyricsStatus {
    Idle,
    Loading,
    Found,
    NotFound,
}

/// Una entrada de la cola de procesamiento.
#[derive(Debug, Clone)]
pub struct MetadataQueueEntry {
    pub file: AudioFileEntry,
    pub status: QueueEntryStatus,
    pub file_info: Option<FileInfo>,
    pub matches: Vec<MatchCandidate>,
    /// `None`: sin candidato elegido (lista de candidatos);
    /// `Some(-1)`: edición manual («Ninguno»); `Some(i)`: candidato `i`.
    pub selected_index: Option<i32>,
    pub fields: Option<MetadataFields>,
    pub lyrics: Option<String>,
    pub lyrics_provider: Option<String>,
    pub file_lyrics: Option<String>,
    /// Portada embebida del archivo (en edición manual se muestra en el panel
    /// multimedia mientras no haya un `cover_url` explícito).
    pub file_cover: Option<soniq_metadata::EmbeddedCover>,
    pub error: Option<String>,
    pub manual_edit: bool,
    pub auto_lyrics_status: AutoLyricsStatus,
    pub prepared_lyrics: Option<String>,
    pub prepared_lyrics_provider: Option<String>,
    pub saved_fields: Option<MetadataFields>,
    pub lyrics_cleared: bool,
}

impl MetadataQueueEntry {
    pub fn new(file: AudioFileEntry) -> Self {
        Self {
            file,
            status: QueueEntryStatus::Pending,
            file_info: None,
            matches: Vec::new(),
            selected_index: None,
            fields: None,
            lyrics: None,
            lyrics_provider: None,
            file_lyrics: None,
            file_cover: None,
            error: None,
            manual_edit: false,
            auto_lyrics_status: AutoLyricsStatus::Idle,
            prepared_lyrics: None,
            prepared_lyrics_provider: None,
            saved_fields: None,
            lyrics_cleared: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.file.path
    }

    /// `true` si el formulario de edición está visible.
    pub fn is_editing(&self) -> bool {
        self.selected_index.is_some()
    }

    /// `true` si el candidato `index` es el elegido actualmente.
    pub fn selected_candidate(&self) -> Option<usize> {
        self.selected_index
            .filter(|value| *value >= 0)
            .map(|value| value as usize)
    }

    /// `true` si la letra mostrada (en campos o preparada) está presente.
    pub fn lyrics_found(&self) -> bool {
        self.fields
            .as_ref()
            .is_some_and(|fields| !fields.lyrics.trim().is_empty())
            || self.lyrics.as_deref().is_some_and(|text| !text.trim().is_empty())
    }

    /// Aplica el resultado de analizar el archivo.
    pub fn apply_analysis(&mut self, result: &soniq_metadata::AnalysisResult) {
        self.file_info = Some(result.file_info.clone());
        self.matches = result.matches.clone();
        self.auto_lyrics_status = AutoLyricsStatus::Idle;
        self.error = if self.matches.is_empty() {
            Some("No se encontraron candidatos".to_string())
        } else {
            None
        };
        self.status = if self.matches.is_empty() {
            QueueEntryStatus::Error
        } else {
            QueueEntryStatus::Ready
        };
    }

    /// Aplica el resultado de preparar un candidato para edición.
    pub fn apply_prepared_edit(
        &mut self,
        index: usize,
        prepare: &PrepareResult,
        file_lyrics: Option<String>,
    ) {
        self.selected_index = Some(index as i32);
        self.manual_edit = false;
        self.lyrics_cleared = false;
        self.fields = Some(MetadataFields::from_prepare(prepare));
        self.lyrics = prepare.lyrics.clone();
        self.lyrics_provider = prepare.lyrics_provider.clone();
        self.file_lyrics = file_lyrics.filter(|text| !text.trim().is_empty());
        self.error = None;
        self.status = QueueEntryStatus::Ready;
    }

    /// Aplica la edición manual («Ninguno – editar manualmente»).
    pub fn apply_manual_fields(&mut self, fields: MetadataFields, file_lyrics: Option<String>) {
        self.selected_index = Some(-1);
        self.manual_edit = true;
        self.lyrics_cleared = false;
        self.fields = Some(fields);
        self.lyrics = None;
        self.lyrics_provider = None;
        self.file_lyrics = file_lyrics.filter(|text| !text.trim().is_empty());
        self.error = None;
        self.status = QueueEntryStatus::Ready;
    }

    /// Reinicia la entrada para re-escanear con overrides.
    pub fn begin_rescan(&mut self, saved_fields: MetadataFields) {
        self.saved_fields = Some(saved_fields);
        self.selected_index = None;
        self.manual_edit = false;
        self.lyrics_cleared = false;
        self.fields = None;
        self.lyrics = None;
        self.lyrics_provider = None;
        self.file_lyrics = None;
        self.matches.clear();
        self.error = None;
        self.prepared_lyrics = None;
        self.prepared_lyrics_provider = None;
        self.auto_lyrics_status = AutoLyricsStatus::Idle;
        self.status = QueueEntryStatus::Analyzing;
    }

    /// Fallback de edición de candidato si `prepare_for_write` falla: aplica el
    /// candidato sin merge ni letras (paridad con YouTube Downloader).
    pub fn apply_prepared_fallback(&mut self, index: usize, candidate: &MatchCandidate) {
        self.selected_index = Some(index as i32);
        self.manual_edit = false;
        self.lyrics_cleared = false;
        self.fields = Some(MetadataFields::from_match(candidate, None));
        self.lyrics = None;
        self.lyrics_provider = None;
        self.file_lyrics = None;
        self.error = None;
        self.status = QueueEntryStatus::Ready;
    }

    /// Añade un candidato de Spotify al inicio y lo selecciona en el formulario.
    pub fn apply_spotify_candidate(&mut self, candidate: MatchCandidate) {
        self.fields = Some(MetadataFields::from_match(&candidate, None));
        self.matches.insert(0, candidate);
        self.selected_index = Some(0);
        self.manual_edit = false;
        self.lyrics_cleared = false;
        self.lyrics = None;
        self.lyrics_provider = None;
        self.error = None;
        self.status = QueueEntryStatus::Ready;
    }

    /// Fusiona detalles de Deezer en el candidato y en los campos del formulario
    /// (solo valores presentes; no toca la portada).
    pub fn apply_deezer_details(&mut self, candidate_index: usize, enriched: &MatchCandidate) {
        if let Some(slot) = self.matches.get_mut(candidate_index) {
            *slot = enriched.clone();
        }
        let Some(fields) = self.fields.as_mut() else {
            return;
        };
        if !enriched.title.trim().is_empty() {
            fields.title = enriched.title.clone();
        }
        if !enriched.artist.trim().is_empty() {
            fields.artist = enriched.artist.clone();
        }
        if !enriched.album.trim().is_empty() {
            fields.album = enriched.album.clone();
        }
        if let Some(album_artist) = enriched.album_artist.clone() {
            if !album_artist.trim().is_empty() {
                fields.album_artist = album_artist;
            }
        }
        if let Some(year) = enriched.year {
            fields.year = year.to_string();
        }
        if let Some(track) = enriched.track_number {
            fields.track = track.to_string();
        }
        if let Some(disc) = enriched.disc_number {
            fields.disc = disc.to_string();
        }
    }
}

/// Decisión de auto-write para la entrada actual.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoWriteDecision {
    /// Aún no corresponde (deshabilitado, pausado, analizando, edición, etc.).
    Wait,
    /// No hay candidato elegible: diferir al final para revisión manual.
    Defer,
    /// Escribir automáticamente el candidato indicado.
    Write { candidate_index: usize },
}

/// Decisión de auto-letras para la entrada actual.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoLyricsAction {
    None,
    MarkNotFound,
    Fetch {
        title: String,
        artist: String,
        duration_ms: i64,
    },
}

/// Avance de la búsqueda de candidatos en proveedores para la cola actual.
///
/// `completed` cuenta canciones cuyo análisis ya terminó (con o sin
/// candidatos); `in_flight` son las que están consultando proveedores ahora.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderSearchProgress {
    pub completed: usize,
    pub total: usize,
    pub in_flight: usize,
}

impl ProviderSearchProgress {
    /// Porcentaje completado en el rango `0..=100`.
    pub fn percent(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.completed as f32 / self.total as f32 * 100.0).clamp(0.0, 100.0)
        }
    }

    /// Texto en vivo mostrado en `Logs`.
    pub fn label(&self) -> String {
        let noun = if self.total == 1 { "canción" } else { "canciones" };
        format!(
            "Buscando en proveedores: {} de {} {}",
            self.completed, self.total, noun
        )
    }
}

/// Cola de procesamiento de archivos.
#[derive(Debug, Clone, Default)]
pub struct MetadataQueue {
    pub entries: Vec<MetadataQueueEntry>,
    pub current_index: usize,
    pub auto_write_paused: bool,
    /// Rutas que ya intentaron auto-write (no se reintenta al volver atrás).
    auto_write_attempted: HashSet<PathBuf>,
}

impl MetadataQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_active(&self) -> bool {
        !self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `true` cuando todas las entradas quedaron completadas u omitidas.
    pub fn is_done(&self) -> bool {
        self.is_active()
            && self
                .entries
                .iter()
                .all(|entry| entry.status.is_terminal())
    }

    pub fn completed_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.status.is_terminal())
            .count()
    }

    pub fn current(&self) -> Option<&MetadataQueueEntry> {
        self.entries.get(self.current_index)
    }

    pub fn current_mut(&mut self) -> Option<&mut MetadataQueueEntry> {
        self.entries.get_mut(self.current_index)
    }

    pub fn reset(&mut self) {
        self.entries.clear();
        self.current_index = 0;
        self.auto_write_paused = false;
        self.auto_write_attempted.clear();
    }

    /// Inicia la cola con los archivos ya en el orden deseado.
    pub fn start(&mut self, files: Vec<AudioFileEntry>) {
        self.entries = files.into_iter().map(MetadataQueueEntry::new).collect();
        self.current_index = 0;
        self.auto_write_attempted.clear();
        self.advance_to_actionable();
    }

    pub fn index_of_path(&self, path: &Path) -> Option<usize> {
        self.entries.iter().position(|entry| entry.file.path == path)
    }

    pub fn entry_by_path(&self, path: &Path) -> Option<&MetadataQueueEntry> {
        self.entries.iter().find(|entry| entry.file.path == path)
    }

    pub fn entry_mut_by_path(&mut self, path: &Path) -> Option<&mut MetadataQueueEntry> {
        self.entries
            .iter_mut()
            .find(|entry| entry.file.path == path)
    }

    /// Avanza el índice saltando entradas ya completadas/omitidas y, al llegar
    /// al final, envuelve a la primera entrada diferida pendiente de revisión.
    pub fn advance_to_actionable(&mut self) {
        while self.current_index < self.entries.len()
            && self.entries[self.current_index].status.is_terminal()
        {
            self.current_index += 1;
        }
        if self.current_index >= self.entries.len() {
            if let Some(first_deferred) = self
                .entries
                .iter()
                .position(|entry| entry.status == QueueEntryStatus::Deferred)
            {
                self.current_index = first_deferred;
            }
        }
    }

    /// Marca la entrada actual como completada/omitida y avanza.
    pub fn finish_current(&mut self, status: QueueEntryStatus) -> Option<PathBuf> {
        let path = self.current()?.file.path.clone();
        if let Some(entry) = self.current_mut() {
            entry.status = status;
            entry.error = None;
        }
        self.current_index = (self.current_index + 1).min(self.entries.len());
        self.advance_to_actionable();
        Some(path)
    }

    /// Difiera la entrada actual al final de la cola para revisión manual.
    pub fn defer_current(&mut self) -> Option<PathBuf> {
        let path = self.current()?.file.path.clone();
        let index = self.current_index;
        let Some(mut entry) = self.entries.get(index).cloned() else {
            return None;
        };
        entry.status = QueueEntryStatus::Deferred;
        self.entries.remove(index);
        self.entries.push(entry);
        // El índice queda apuntando a la siguiente entrada (o a la propia
        // diferida si era la última).
        self.advance_to_actionable();
        Some(path)
    }

    /// Retrocede a la entrada anterior si existe. Devuelve los campos que debe
    /// mostrar el editor para esa entrada.
    pub fn go_back(&mut self) -> Option<(PathBuf, MetadataFields)> {
        if self.current_index == 0 {
            return None;
        }
        let idx = self.current_index;
        // La entrada actual vuelve a pendiente para reprocesarse si hace falta.
        if let Some(current) = self.entries.get_mut(idx) {
            if current.status == QueueEntryStatus::Ready {
                current.status = QueueEntryStatus::Pending;
                current.matches.clear();
                current.selected_index = None;
                current.manual_edit = false;
                current.fields = None;
                current.lyrics = None;
                current.lyrics_provider = None;
                current.file_lyrics = None;
                current.file_cover = None;
                current.auto_lyrics_status = AutoLyricsStatus::Idle;
                current.prepared_lyrics = None;
                current.prepared_lyrics_provider = None;
                current.saved_fields = None;
                current.lyrics_cleared = false;
                current.error = None;
            }
        }
        let prev_index = idx - 1;
        let prev = self.entries.get_mut(prev_index)?;
        prev.status = QueueEntryStatus::Ready;
        prev.error = None;
        let fields = if let Some(fields) = prev.fields.clone() {
            fields
        } else if let Some(info) = prev.file_info.clone() {
            let fields = MetadataFields::from_file_info(&info);
            prev.fields = Some(fields.clone());
            fields
        } else {
            let stem = prev
                .file
                .name
                .rsplit_once('.')
                .map(|(stem, _)| stem.to_string())
                .unwrap_or_else(|| prev.file.name.clone());
            let fields = MetadataFields {
                title: stem,
                ..MetadataFields::default()
            };
            prev.fields = Some(fields.clone());
            fields
        };
        let prev_path = prev.file.path.clone();
        self.auto_write_attempted.insert(prev_path.clone());
        self.current_index = prev_index;
        Some((prev_path, fields))
    }

    pub fn mark_auto_write_attempted(&mut self, path: &Path) {
        self.auto_write_attempted.insert(path.to_path_buf());
    }

    pub fn was_auto_write_attempted(&self, path: &Path) -> bool {
        self.auto_write_attempted.contains(path)
    }

    /// Decide si la entrada actual debe recibir auto-letras.
    ///
    /// `threshold_pct` es el porcentaje configurado (0..=100, mismo umbral de
    /// auto-escritura): solo se consultan letras si el mejor candidato lo
    /// supera estrictamente.
    pub fn auto_lyrics_action(&self, threshold_pct: f64) -> AutoLyricsAction {
        let Some(entry) = self.current() else {
            return AutoLyricsAction::None;
        };
        if entry.status != QueueEntryStatus::Ready
            || entry.selected_index.is_some()
            || entry.manual_edit
            || entry.auto_lyrics_status != AutoLyricsStatus::Idle
            || entry.matches.is_empty()
        {
            return AutoLyricsAction::None;
        }
        let Some(best_index) = best_confidence_index(&entry.matches) else {
            return AutoLyricsAction::None;
        };
        let best = &entry.matches[best_index];
        let threshold = (threshold_pct / 100.0).clamp(0.0, 1.0);
        if best.confidence_or_zero() <= threshold {
            return AutoLyricsAction::MarkNotFound;
        }
        AutoLyricsAction::Fetch {
            title: best.title.clone(),
            artist: best.artist.clone(),
            duration_ms: best.duration_ms,
        }
    }

    /// Decide el auto-write de la entrada actual según los ajustes.
    pub fn auto_write_decision(&self, settings: &MetadataSettings) -> AutoWriteDecision {
        if !settings.auto_write_enabled || self.auto_write_paused {
            return AutoWriteDecision::Wait;
        }
        let Some(entry) = self.current() else {
            return AutoWriteDecision::Wait;
        };
        if entry.status != QueueEntryStatus::Ready
            || entry.manual_edit
            || entry.selected_index.is_some()
            || (settings.prefetch_lyrics
                && matches!(
                    entry.auto_lyrics_status,
                    AutoLyricsStatus::Idle | AutoLyricsStatus::Loading
                ))
            || entry.matches.is_empty()
            || self.auto_write_attempted.contains(entry.path())
        {
            return AutoWriteDecision::Wait;
        }
        match pick_auto_write_index(&entry.matches, settings.auto_write_threshold as f64) {
            Some(candidate_index) => AutoWriteDecision::Write { candidate_index },
            None => AutoWriteDecision::Defer,
        }
    }

    /// Avance de la búsqueda en proveedores de la cola, para mostrarlo en vivo
    /// en `Logs`. Devuelve `None` si no hay cola activa o ya se analizaron
    /// todas las canciones (no queda nada `Pending`/`Analyzing`).
    pub fn provider_search_progress(&self) -> Option<ProviderSearchProgress> {
        if !self.is_active() || self.is_done() {
            return None;
        }
        let total = self.entries.len();
        let in_flight = self
            .entries
            .iter()
            .filter(|entry| entry.status == QueueEntryStatus::Analyzing)
            .count();
        let pending = self
            .entries
            .iter()
            .filter(|entry| entry.status == QueueEntryStatus::Pending)
            .count();
        if in_flight == 0 && pending == 0 {
            return None;
        }
        let completed = total.saturating_sub(in_flight + pending);
        Some(ProviderSearchProgress {
            completed,
            total,
            in_flight,
        })
    }

    /// Primer índice posterior al actual con estado `Pending`, usado por el
    /// pool de prefetch en segundo plano. Devuelve `None` si la cola no está
    /// activa, ya terminó o no quedan pendientes posteriores.
    pub fn next_prefetch_index(&self) -> Option<usize> {
        if !self.is_active() || self.is_done() {
            return None;
        }
        let start = self.current_index.checked_add(1)?;
        (start..self.entries.len())
            .find(|&index| self.entries[index].status == QueueEntryStatus::Pending)
    }
}

/// Mejor candidato por confianza (empates: gana el primero).
pub fn best_confidence_index(matches: &[MatchCandidate]) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for (index, candidate) in matches.iter().enumerate() {
        let conf = candidate.confidence_or_zero();
        match best {
            Some((_, best_conf)) if conf <= best_conf => {}
            _ => best = Some((index, conf)),
        }
    }
    best.map(|(index, _)| index)
}

fn provider_resolution_priority(provider: &Provider) -> i32 {
    match provider {
        Provider::Apple => 100,
        Provider::Spotify => 90,
        Provider::Deezer => 80,
        Provider::Other(name) if name.eq_ignore_ascii_case("ytmusic") => 60,
        Provider::Other(_) => 30,
    }
}

/// Índice del «mejor candidato» mostrado en la lista (badge Best / auto-letras).
///
/// Requiere portada, título, artista y álbum, confianza estricta `> 0.80`, y
/// desempata por Apple > Spotify > Deezer > YouTube Music.
///
/// El usuario pidió priorizar Deezer sobre Spotify en el auto-write automático
/// (ver [`pick_auto_write_index`]); el orden de la lista no cambia.
pub fn best_candidate_index(matches: &[MatchCandidate], selected_index: Option<i32>) -> Option<usize> {
    if selected_index.is_some() || matches.is_empty() {
        return None;
    }
    let mut best: Option<(usize, f64, i32)> = None;
    for (index, candidate) in matches.iter().enumerate() {
        let has_cover = candidate
            .cover_url
            .as_deref()
            .is_some_and(|url| !url.trim().is_empty());
        let conf = candidate.confidence_or_zero();
        if !has_cover
            || candidate.title.trim().is_empty()
            || candidate.artist.trim().is_empty()
            || candidate.album.trim().is_empty()
            || conf <= AUTO_LYRICS_CONFIDENCE
        {
            continue;
        }
        let priority = provider_resolution_priority(&candidate.source);
        let replace = match best {
            None => true,
            Some((_, best_conf, best_res)) => {
                conf > best_conf || (conf == best_conf && priority > best_res)
            }
        };
        if replace {
            best = Some((index, conf, priority));
        }
    }
    best.map(|(index, _, _)| index)
}

/// Mejor candidato elegible para auto-write con umbral estricto `>`.
///
/// Para los metadatos se usa el mejor candidato por confianza. Solo la
/// portada tiene prioridad de proveedor (ver `pick_cover_candidate_deezer_first`).
pub fn pick_auto_write_index(matches: &[MatchCandidate], threshold_pct: f64) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for (index, candidate) in matches.iter().enumerate() {
        if !is_auto_write_eligible(candidate, threshold_pct) {
            continue;
        }
        let conf = candidate.confidence_or_zero();
        match best {
            Some((_, best_conf)) if conf <= best_conf => {}
            _ => best = Some((index, conf)),
        }
    }
    best.map(|(index, _)| index)
}

/// Índices filtrados y ordenados de la lista de archivos.
pub fn filtered_sorted_indices(
    files: &[AudioFileEntry],
    query: &str,
    sort_by: FileSortBy,
    sort_dir: SortDir,
    m3u_order: Option<&[String]>,
) -> Vec<usize> {
    let normalized_query = normalize_search_text(query.trim());
    let mut indices: Vec<usize> = files
        .iter()
        .enumerate()
        .filter(|(_, file)| {
            normalized_query.is_empty()
                || normalize_search_text(&file.name).contains(&normalized_query)
        })
        .map(|(index, _)| index)
        .collect();

    match sort_by {
        FileSortBy::M3u => {
            let order_map: HashMap<String, usize> = m3u_order
                .unwrap_or(&[])
                .iter()
                .enumerate()
                .map(|(index, name)| (name.to_lowercase(), index))
                .collect();
            let rank = |file: &AudioFileEntry| {
                order_map
                    .get(&file.name.to_lowercase())
                    .copied()
                    .unwrap_or(usize::MAX)
            };
            indices.sort_by(|a, b| {
                let ra = rank(&files[*a]);
                let rb = rank(&files[*b]);
                match sort_dir {
                    SortDir::Asc => ra.cmp(&rb),
                    SortDir::Desc => rb.cmp(&ra),
                }
            });
        }
        FileSortBy::Name => {
            indices.sort_by(|a, b| {
                let fa = &files[*a];
                let fb = &files[*b];
                let name_a = normalize_search_text(&fa.name);
                let name_b = normalize_search_text(&fb.name);
                let cmp = name_a.cmp(&name_b).then_with(|| fa.name.cmp(&fb.name));
                match sort_dir {
                    SortDir::Asc => cmp,
                    SortDir::Desc => cmp.reverse(),
                }
            });
        }
        FileSortBy::Added => {
            indices.sort_by(|a, b| {
                let cmp = files[*a].ctime_ms.cmp(&files[*b].ctime_ms);
                match sort_dir {
                    SortDir::Asc => cmp,
                    SortDir::Desc => cmp.reverse(),
                }
            });
        }
        FileSortBy::Modified => {
            indices.sort_by(|a, b| {
                let cmp = files[*a].mtime_ms.cmp(&files[*b].mtime_ms);
                match sort_dir {
                    SortDir::Asc => cmp,
                    SortDir::Desc => cmp.reverse(),
                }
            });
        }
        FileSortBy::Size => {
            indices.sort_by(|a, b| {
                let cmp = files[*a].size_bytes.cmp(&files[*b].size_bytes);
                match sort_dir {
                    SortDir::Asc => cmp,
                    SortDir::Desc => cmp.reverse(),
                }
            });
        }
    }
    indices
}

/// Superpone un orden manual de arrastre sobre la lista base.
pub fn apply_manual_order(base: &[usize], display_order: Option<&[usize]>) -> Vec<usize> {
    let Some(order) = display_order else {
        return base.to_vec();
    };
    let present: HashSet<usize> = base.iter().copied().collect();
    let mut result = Vec::with_capacity(base.len());
    let mut used: HashSet<usize> = HashSet::new();
    for index in order {
        if present.contains(index) && used.insert(*index) {
            result.push(*index);
        }
    }
    for index in base {
        if used.insert(*index) {
            result.push(*index);
        }
    }
    result
}

/// Alterna la selección de un archivo (índice en `metadata_files`). Mantiene
/// `ordered` en orden de selección (`#1, #2, ...`): al seleccionar añade al
/// final; al deseleccionar elimina conservando el orden del resto.
pub fn toggle_selection(
    selected: &mut HashSet<usize>,
    ordered: &mut Vec<usize>,
    index: usize,
) -> bool {
    if selected.remove(&index) {
        ordered.retain(|value| *value != index);
        false
    } else {
        selected.insert(index);
        if !ordered.contains(&index) {
            ordered.push(index);
        }
        true
    }
}

/// Selecciona o deselecciona un grupo de índices (página o lista filtrada).
/// Si todos estaban seleccionados los quita; si falta alguno, añade los que
/// falten al final del orden de selección.
pub fn toggle_selection_set(
    selected: &mut HashSet<usize>,
    ordered: &mut Vec<usize>,
    indices: &[usize],
) {
    if indices.is_empty() {
        return;
    }
    let all_selected = indices.iter().all(|index| selected.contains(index));
    if all_selected {
        let to_remove: HashSet<usize> = indices.iter().copied().collect();
        selected.retain(|index| !to_remove.contains(index));
        ordered.retain(|index| !to_remove.contains(index));
    } else {
        for index in indices {
            selected.insert(*index);
            if !ordered.contains(index) {
                ordered.push(*index);
            }
        }
    }
}

/// Vacía la selección y el orden de selección.
pub fn clear_selection(selected: &mut HashSet<usize>, ordered: &mut Vec<usize>) {
    selected.clear();
    ordered.clear();
}

/// Mapa índice original → posición 1-based dentro del orden de selección.
pub fn selection_positions(ordered: &[usize]) -> HashMap<usize, usize> {
    ordered
        .iter()
        .enumerate()
        .map(|(position, index)| (*index, position + 1))
        .collect()
}

/// Índices de archivo que inician la cola, con la misma precedencia que
/// `handleStartQueue`: lista explícita > `orderedSelection` filtrado por
/// seleccionados > conjunto de seleccionados > todos los archivos.
pub fn queue_start_indices(
    explicit: Option<&[usize]>,
    selected: &HashSet<usize>,
    ordered: &[usize],
    total: usize,
) -> Vec<usize> {
    if let Some(list) = explicit {
        if !list.is_empty() {
            return list.to_vec();
        }
    }
    let from_order: Vec<usize> = ordered
        .iter()
        .copied()
        .filter(|index| selected.contains(index))
        .collect();
    if !from_order.is_empty() {
        return from_order;
    }
    if !selected.is_empty() {
        let mut from_set: Vec<usize> = selected.iter().copied().collect();
        from_set.sort_unstable();
        return from_set;
    }
    (0..total).collect()
}

/// Aplica un reordenamiento manual (drag & drop): mueve el elemento en la
/// posición visible `from` a la posición `to` y devuelve el `display_order`
/// completo resultante (índices originales de `metadata_files`).
pub fn reorder_display_order(
    base: &[usize],
    display_order: Option<&[usize]>,
    from: usize,
    to: usize,
) -> Vec<usize> {
    let mut current = apply_manual_order(base, display_order);
    if current.is_empty() || from >= current.len() {
        return current;
    }
    let to = to.min(current.len().saturating_sub(1));
    let item = current.remove(from);
    current.insert(to, item);
    current
}

/// Cuenta cuántas entradas del `.m3u` coinciden por nombre con los archivos.
pub fn m3u_matched_count(files: &[AudioFileEntry], m3u_order: &[String]) -> usize {
    let names: HashSet<String> = files.iter().map(|file| file.name.to_lowercase()).collect();
    m3u_order
        .iter()
        .filter(|name| names.contains(&name.to_lowercase()))
        .count()
}

/// Rutas en orden M3U (coincidencias primero en orden de playlist, luego el
/// resto de archivos en su orden).
pub fn m3u_paths_in_order(files: &[AudioFileEntry], m3u_order: &[String]) -> Vec<PathBuf> {
    let by_name: HashMap<String, usize> = files
        .iter()
        .enumerate()
        .map(|(index, file)| (file.name.to_lowercase(), index))
        .collect();
    let mut used = vec![false; files.len()];
    let mut paths = Vec::with_capacity(files.len());
    for name in m3u_order {
        if let Some(index) = by_name.get(&name.to_lowercase()).copied() {
            if !used[index] {
                used[index] = true;
                paths.push(files[index].path.clone());
            }
        }
    }
    for (index, file) in files.iter().enumerate() {
        if !used[index] {
            paths.push(file.path.clone());
        }
    }
    paths
}

/// Extrae los nombres de archivo de las entradas de un `.m3u`.
pub fn m3u_entry_names(entries: &[soniq_m3u::M3uEntry]) -> Vec<String> {
    entries
        .iter()
        .filter_map(|entry| {
            entry
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .or_else(|| {
                    entry
                        .path_line
                        .trim()
                        .rsplit(['/', '\\'])
                        .next()
                        .map(|name| name.to_string())
                })
                .filter(|name| !name.is_empty())
        })
        .collect()
}

/// Recorta una lista ordenada a la página indicada (base 0) de `page_size`
/// elementos. Fuera de rango o página vacía devuelve una porción vacía.
pub fn visible_page_indices(ordered: &[usize], page: usize, page_size: usize) -> &[usize] {
    if page_size == 0 {
        return &[];
    }
    let start = page.saturating_mul(page_size);
    if start >= ordered.len() {
        return &[];
    }
    let end = start.saturating_add(page_size).min(ordered.len());
    &ordered[start..end]
}

/// Fila (posición dentro de la página) bajo la coordenada vertical `y`, dadas
/// las bandas `(top, bottom)` de las filas en coordenadas de pantalla. Si el
/// cursor queda fuera de la lista devuelve la primera/última fila (arrastre
/// tipo explorador); en los huecos entre filas elige la más cercana.
pub fn row_at_y(rows: &[(f32, f32)], y: f32) -> Option<usize> {
    if rows.is_empty() {
        return None;
    }
    let mut best: Option<(usize, f32)> = None;
    for (index, &(top, bottom)) in rows.iter().enumerate() {
        let distance = if y < top {
            top - y
        } else if y > bottom {
            y - bottom
        } else {
            return Some(index);
        };
        if best.map_or(true, |(_, best_distance)| distance < best_distance) {
            best = Some((index, distance));
        }
    }
    best.map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, size: u64, mtime: i64, ctime: i64) -> AudioFileEntry {
        AudioFileEntry {
            name: name.to_string(),
            path: PathBuf::from("C:/music").join(name),
            size_bytes: size,
            mtime_ms: mtime,
            ctime_ms: ctime,
        }
    }

    fn candidate(source: Provider, title: &str, album: &str, conf: f64) -> MatchCandidate {
        MatchCandidate {
            source,
            title: title.to_string(),
            artist: "Artist".to_string(),
            album: album.to_string(),
            cover_url: Some("https://img/cover.jpg".to_string()),
            confidence: Some(conf),
            ..MatchCandidate::default()
        }
    }

    fn analysis(matches: Vec<MatchCandidate>) -> soniq_metadata::AnalysisResult {
        soniq_metadata::AnalysisResult {
            source_file: PathBuf::from("C:/music/a.mp3"),
            file_info: FileInfo::new("A", "Artist", "Album", 180_000),
            matches,
            warnings: Vec::new(),
            errors: Vec::new(),
        }
    }

    #[test]
    fn busqueda_normaliza_mayusculas_y_acentos() {
        assert_eq!(normalize_search_text("Canción Ñandú"), "cancion nandu");
        assert!(normalize_search_text("Mi Canción.mp3").contains(&normalize_search_text("cancion")));
    }

    #[test]
    fn orden_y_filtro_de_archivos() {
        let files = vec![
            entry("Zeta.mp3", 300, 10, 5),
            entry("Canción.m4a", 100, 30, 1),
            entry("beta.flac", 200, 20, 9),
        ];
        let by_name = filtered_sorted_indices(&files, "", FileSortBy::Name, SortDir::Asc, None);
        assert_eq!(by_name, vec![2, 1, 0]);
        let by_size_desc =
            filtered_sorted_indices(&files, "", FileSortBy::Size, SortDir::Desc, None);
        assert_eq!(by_size_desc, vec![0, 2, 1]);
        let filtered =
            filtered_sorted_indices(&files, "cancion", FileSortBy::Modified, SortDir::Desc, None);
        assert_eq!(filtered, vec![1]);
        let m3u = vec!["beta.flac".to_string(), "Zeta.mp3".to_string()];
        let by_m3u =
            filtered_sorted_indices(&files, "", FileSortBy::M3u, SortDir::Asc, Some(&m3u));
        assert_eq!(by_m3u, vec![2, 0, 1]);
        assert_eq!(m3u_matched_count(&files, &m3u), 2);
    }

    #[test]
    fn orden_manual_superpuesto() {
        let files = vec![entry("a.mp3", 1, 1, 1), entry("b.mp3", 1, 1, 1)];
        let base = vec![0, 1];
        assert_eq!(apply_manual_order(&base, Some(&[1, 0])), vec![1, 0]);
        assert_eq!(apply_manual_order(&base, Some(&[1])), vec![1, 0]);
        assert_eq!(m3u_paths_in_order(&files, &["b.mp3".to_string()]), vec![files[1].path.clone(), files[0].path.clone()]);
    }

    #[test]
    fn campos_numericos_y_letras() {
        let fields = MetadataFields {
            title: "T".into(),
            artist: "A".into(),
            year: "2024".into(),
            track: "3".into(),
            disc: "".into(),
            lyrics: "[00:00.00]hola".into(),
            ..MetadataFields::default()
        };
        let meta = fields.to_final_metadata(false).unwrap();
        assert_eq!(meta.year, Some(2024));
        assert_eq!(meta.track_number, Some(3));
        assert_eq!(meta.disc_number, None);
        assert_eq!(meta.lyrics.as_deref(), Some("[00:00.00]hola"));
        let cleared = fields.to_final_metadata(true).unwrap();
        assert_eq!(cleared.lyrics.as_deref(), Some(""));
        let mut invalid = fields.clone();
        invalid.year = "abc".into();
        assert!(invalid.to_final_metadata(false).is_err());
    }

    #[test]
    fn next_prefetch_index_ignora_estados_y_anteriores() {
        let mut queue = MetadataQueue::new();
        assert_eq!(queue.next_prefetch_index(), None);
        queue.start(
            (0..8)
                .map(|i| entry(&format!("{i}.mp3"), 1, 1, 1))
                .collect(),
        );
        queue.entries[0].status = QueueEntryStatus::Ready;
        queue.entries[1].status = QueueEntryStatus::Analyzing;
        queue.entries[2].status = QueueEntryStatus::Ready;
        queue.entries[3].status = QueueEntryStatus::Completed;
        queue.entries[4].status = QueueEntryStatus::Skipped;
        queue.entries[5].status = QueueEntryStatus::Deferred;
        queue.entries[6].status = QueueEntryStatus::Error;
        queue.entries[7].status = QueueEntryStatus::Pending;
        assert_eq!(queue.next_prefetch_index(), Some(7));

        // Las entradas anteriores al índice actual no se proponen.
        queue.entries[0].status = QueueEntryStatus::Pending;
        queue.entries[1].status = QueueEntryStatus::Pending;
        queue.current_index = 2;
        queue.entries[7].status = QueueEntryStatus::Analyzing;
        queue.entries[6].status = QueueEntryStatus::Pending;
        assert_eq!(queue.next_prefetch_index(), Some(6));
    }

    #[test]
    fn next_prefetch_index_encadena_y_respeta_limites() {
        let mut queue = MetadataQueue::new();
        queue.start(vec![
            entry("a.mp3", 1, 1, 1),
            entry("b.mp3", 1, 1, 1),
            entry("c.mp3", 1, 1, 1),
        ]);
        assert_eq!(queue.next_prefetch_index(), Some(1));
        queue.entries[1].status = QueueEntryStatus::Analyzing;
        assert_eq!(queue.next_prefetch_index(), Some(2));
        queue.entries[2].status = QueueEntryStatus::Analyzing;
        assert_eq!(queue.next_prefetch_index(), None);

        // Avanzar el índice actual no vuelve a proponer lo ya procesado.
        let mut queue = MetadataQueue::new();
        queue.start(vec![
            entry("a.mp3", 1, 1, 1),
            entry("b.mp3", 1, 1, 1),
            entry("c.mp3", 1, 1, 1),
        ]);
        queue.entries[0].status = QueueEntryStatus::Completed;
        queue.entries[1].status = QueueEntryStatus::Ready;
        queue.entries[2].status = QueueEntryStatus::Pending;
        queue.current_index = 1;
        assert_eq!(queue.next_prefetch_index(), Some(2));
        queue.go_back();
        assert_eq!(queue.current_index, 0);
        // `go_back` deja la entrada anterior (b) en Pending para reprocesarla;
        // la entrada ya procesada (a) no se vuelve a proponer.
        assert_eq!(queue.next_prefetch_index(), Some(1));

        // Último índice actual o cola terminada: nada que prefetchear.
        queue.entries[1].status = QueueEntryStatus::Ready;
        queue.entries[2].status = QueueEntryStatus::Skipped;
        assert_eq!(queue.next_prefetch_index(), None);
        let mut done = MetadataQueue::new();
        done.start(vec![entry("a.mp3", 1, 1, 1)]);
        done.entries[0].status = QueueEntryStatus::Completed;
        assert!(done.is_done());
        assert_eq!(done.next_prefetch_index(), None);
    }

    #[test]
    fn progreso_busqueda_proveedores_cuenta_pendientes_y_en_vuelo() {
        let mut queue = MetadataQueue::new();
        assert_eq!(queue.provider_search_progress(), None);

        queue.start(
            (0..5)
                .map(|i| entry(&format!("{i}.mp3"), 1, 1, 1))
                .collect(),
        );
        // Recién iniciada: todo pendiente.
        assert_eq!(
            queue.provider_search_progress(),
            Some(ProviderSearchProgress {
                completed: 0,
                total: 5,
                in_flight: 0,
            })
        );
        queue.entries[0].status = QueueEntryStatus::Analyzing;
        queue.entries[1].status = QueueEntryStatus::Analyzing;
        assert_eq!(
            queue.provider_search_progress().unwrap().label(),
            "Buscando en proveedores: 0 de 5 canciones"
        );

        // Terminan 2 (una con error de análisis), quedan 2 en vuelo y 1 pendiente.
        queue.entries[0].status = QueueEntryStatus::Ready;
        queue.entries[2].status = QueueEntryStatus::Error;
        queue.entries[3].status = QueueEntryStatus::Analyzing;
        let progress = queue.provider_search_progress().unwrap();
        assert_eq!(progress.completed, 2);
        assert_eq!(progress.in_flight, 2);
        assert_eq!(progress.label(), "Buscando en proveedores: 2 de 5 canciones");

        // Cuando todas las canciones ya fueron analizadas no hay búsqueda en curso.
        queue.entries[1].status = QueueEntryStatus::Ready;
        queue.entries[3].status = QueueEntryStatus::Ready;
        queue.entries[4].status = QueueEntryStatus::Ready;
        assert_eq!(queue.provider_search_progress(), None);
    }

    #[test]
    fn progreso_busqueda_proveedores_singular_y_cola_vacia() {
        let mut queue = MetadataQueue::new();
        queue.start(vec![entry("unica.mp3", 1, 1, 1)]);
        queue.entries[0].status = QueueEntryStatus::Analyzing;
        assert_eq!(
            queue.provider_search_progress().unwrap().label(),
            "Buscando en proveedores: 0 de 1 canción"
        );
        queue.entries[0].status = QueueEntryStatus::Completed;
        assert_eq!(queue.provider_search_progress(), None);
    }

    #[test]
    fn cols_y_diferidos() {
        let files = vec![
            entry("a.mp3", 1, 1, 1),
            entry("b.mp3", 1, 1, 1),
            entry("c.mp3", 1, 1, 1),
        ];
        let mut queue = MetadataQueue::new();
        queue.start(files);
        assert_eq!(queue.current().unwrap().file.name, "a.mp3");
        assert!(!queue.is_done());

        // Diferir la primera la envía al final y avanza a la siguiente.
        let deferred = queue.defer_current().unwrap();
        assert_eq!(deferred, PathBuf::from("C:/music/a.mp3"));
        assert_eq!(queue.current().unwrap().file.name, "b.mp3");
        assert_eq!(queue.entries.last().unwrap().status, QueueEntryStatus::Deferred);

        queue.finish_current(QueueEntryStatus::Completed);
        assert_eq!(queue.current().unwrap().file.name, "c.mp3");
        queue.finish_current(QueueEntryStatus::Skipped);
        // Envuelve a la diferida para revisión manual.
        assert_eq!(queue.current().unwrap().file.name, "a.mp3");
        assert_eq!(queue.current().unwrap().status, QueueEntryStatus::Deferred);
        assert!(!queue.is_done());
        queue.finish_current(QueueEntryStatus::Completed);
        assert!(queue.is_done());
    }

    #[test]
    fn auto_letras_solo_mejor_candidato_mayor_a_80() {
        let mut queue = MetadataQueue::new();
        queue.start(vec![entry("a.mp3", 1, 1, 1)]);
        let low = vec![candidate(Provider::Apple, "T", "Alb", 0.80)];
        queue.entries[0].apply_analysis(&analysis(low));
        assert_eq!(
            queue.auto_lyrics_action(80.0),
            AutoLyricsAction::MarkNotFound
        );

        let high = vec![
            candidate(Provider::Deezer, "T", "Alb", 0.82),
            candidate(Provider::Apple, "T", "Alb", 0.95),
        ];
        queue.entries[0].apply_analysis(&analysis(high));
        match queue.auto_lyrics_action(80.0) {
            AutoLyricsAction::Fetch { title, artist, .. } => {
                assert_eq!(title, "T");
                assert_eq!(artist, "Artist");
            }
            other => panic!("esperaba Fetch, obtuve {other:?}"),
        }
        // El umbral sale de Ajustes (estricto `>`), no está fijo en 80.
        assert_eq!(
            queue.auto_lyrics_action(95.0),
            AutoLyricsAction::MarkNotFound
        );
        queue.entries[0].auto_lyrics_status = AutoLyricsStatus::Loading;
        assert_eq!(queue.auto_lyrics_action(80.0), AutoLyricsAction::None);
        // Seleccionar candidato bloquea auto-letras/auto-write.
        queue.entries[0].auto_lyrics_status = AutoLyricsStatus::Idle;
        queue.entries[0].selected_index = Some(0);
        assert_eq!(queue.auto_lyrics_action(80.0), AutoLyricsAction::None);
    }

    #[test]
    fn auto_write_respeta_umbral_estricto_campos_y_pausa() {
        let mut queue = MetadataQueue::new();
        queue.start(vec![entry("a.mp3", 1, 1, 1)]);
        let equal = vec![candidate(Provider::Apple, "T", "Alb", 0.80)];
        queue.entries[0].apply_analysis(&analysis(equal));
        queue.entries[0].auto_lyrics_status = AutoLyricsStatus::NotFound;
        let mut settings = MetadataSettings::default();
        settings.auto_write_enabled = true;
        settings.auto_write_threshold = 80;
        assert_eq!(queue.auto_write_decision(&settings), AutoWriteDecision::Defer);

        let good = vec![
            candidate(Provider::Deezer, "T", "Alb", 0.88),
            candidate(Provider::Apple, "T", "Alb", 0.95),
        ];
        queue.entries[0].apply_analysis(&analysis(good));
        queue.entries[0].auto_lyrics_status = AutoLyricsStatus::Found;
        assert_eq!(
            queue.auto_write_decision(&settings),
            AutoWriteDecision::Write { candidate_index: 1 }
        );

        queue.auto_write_paused = true;
        assert_eq!(queue.auto_write_decision(&settings), AutoWriteDecision::Wait);
        queue.auto_write_paused = false;
        settings.auto_write_enabled = false;
        assert_eq!(queue.auto_write_decision(&settings), AutoWriteDecision::Wait);
    }

    #[test]
    fn auto_write_elige_mejor_confianza_no_por_proveedor() {
        // Deezer 81, Spotify 85: gana Spotify por más confianza (metadatos).
        let matches = vec![
            candidate(Provider::Deezer, "T", "Alb", 0.81),
            candidate(Provider::Spotify, "T", "Alb", 0.85),
        ];
        assert_eq!(pick_auto_write_index(&matches, 80.0), Some(1));
    }

    #[test]
    fn seleccion_manual_y_restauracion() {
        let mut entry = MetadataQueueEntry::new(entry("a.mp3", 1, 1, 1));
        let saved = MetadataFields {
            title: "Editado".into(),
            lyrics: "[00:01.00]x".into(),
            ..MetadataFields::default()
        };
        entry.begin_rescan(saved.clone());
        assert_eq!(entry.status, QueueEntryStatus::Analyzing);
        entry.apply_analysis(&analysis(vec![candidate(Provider::Apple, "T", "Alb", 0.9)]));
        assert_eq!(entry.saved_fields.as_ref(), Some(&saved));

        let restored = entry.saved_fields.clone().unwrap();
        entry.apply_manual_fields(restored.clone(), Some("[00:00.00]old".into()));
        assert_eq!(entry.selected_index, Some(-1));
        assert!(entry.manual_edit);
        assert_eq!(entry.fields.as_ref(), Some(&restored));
        assert!(entry.is_editing());
    }

    #[test]
    fn mejor_candidato_prioriza_proveedor_en_empate() {
        let matches = vec![
            candidate(Provider::Deezer, "T", "Alb", 0.9),
            candidate(Provider::Apple, "T", "Alb", 0.9),
            candidate(Provider::Spotify, "T", "Alb", 0.9),
        ];
        assert_eq!(best_candidate_index(&matches, None), Some(1));
        assert_eq!(best_candidate_index(&matches, Some(0)), None);

        let no_album = vec![candidate(Provider::Apple, "T", "", 0.95)];
        assert_eq!(best_candidate_index(&no_album, None), None);
        assert_eq!(pick_auto_write_index(&no_album, 80.0), None);
    }

    #[test]
    fn quitar_portada_se_refleja_en_final_metadata() {
        let fields = MetadataFields {
            title: "T".into(),
            cover_url: "https://img/cover.jpg".into(),
            clear_cover: true,
            ..MetadataFields::default()
        };
        let meta = fields.to_final_metadata(false).unwrap();
        assert!(meta.clear_cover);
        assert_eq!(meta.cover_url, None);

        let keep = MetadataFields {
            title: "T".into(),
            cover_url: "https://img/cover.jpg".into(),
            ..MetadataFields::default()
        };
        let meta = keep.to_final_metadata(false).unwrap();
        assert!(!meta.clear_cover);
        assert_eq!(meta.cover_url.as_deref(), Some("https://img/cover.jpg"));
    }

    #[test]
    fn seleccion_mantiene_orden_y_precedencia_de_cola() {
        let mut selected = HashSet::new();
        let mut ordered = Vec::new();
        assert!(toggle_selection(&mut selected, &mut ordered, 5));
        assert!(toggle_selection(&mut selected, &mut ordered, 2));
        assert!(toggle_selection(&mut selected, &mut ordered, 7));
        assert_eq!(ordered, vec![5, 2, 7]);
        assert_eq!(selection_positions(&ordered).get(&2), Some(&2));

        // Deseleccionar quita y conserva el orden relativo del resto.
        assert!(!toggle_selection(&mut selected, &mut ordered, 2));
        assert_eq!(ordered, vec![5, 7]);
        assert_eq!(selected.len(), 2);

        // Seleccionar grupo añade solo los que faltan.
        toggle_selection_set(&mut selected, &mut ordered, &[7, 1, 5]);
        assert_eq!(ordered, vec![5, 7, 1]);
        // Si todos ya estaban, el grupo se deselecciona.
        toggle_selection_set(&mut selected, &mut ordered, &[7, 1]);
        assert_eq!(ordered, vec![5]);
        assert_eq!(selected.len(), 1);

        // Precedencia: explícito > orderedSelection ∩ selected > selected > todos.
        let mut sel = HashSet::new();
        let mut ord = Vec::new();
        toggle_selection(&mut sel, &mut ord, 3);
        toggle_selection(&mut sel, &mut ord, 1);
        assert_eq!(queue_start_indices(None, &sel, &ord, 5), vec![3, 1]);
        assert_eq!(queue_start_indices(Some(&[4, 0]), &sel, &ord, 5), vec![4, 0]);
        // orderedSelection con elemento no seleccionado se filtra.
        ord.push(9);
        assert_eq!(queue_start_indices(None, &sel, &ord, 5), vec![3, 1]);
        // Sin orden pero con conjunto: orden ascendente estable.
        assert_eq!(queue_start_indices(None, &sel, &[], 5), vec![1, 3]);
        // Sin nada: todos.
        clear_selection(&mut sel, &mut ord);
        assert_eq!(queue_start_indices(None, &sel, &ord, 3), vec![0, 1, 2]);
    }

    #[test]
    fn reorden_manual_mueve_posicion_en_lista_visible() {
        let base = vec![0, 1, 2, 3];
        let moved = reorder_display_order(&base, None, 0, 2);
        assert_eq!(moved, vec![1, 2, 0, 3]);
        let moved_again = reorder_display_order(&base, Some(&moved), 3, 1);
        assert_eq!(moved_again, vec![1, 3, 2, 0]);
        // Lista filtrada: solo se reordena lo presente y se conserva la base.
        let filtered = vec![1, 3];
        let moved_filtered = reorder_display_order(&filtered, Some(&moved), 1, 0);
        assert_eq!(moved_filtered, vec![3, 1]);
    }

    #[test]
    fn spotify_deezer_y_fallback_de_edicion() {
        let mut entry = MetadataQueueEntry::new(entry("a.mp3", 1, 1, 1));
        let apple = candidate(Provider::Apple, "Apple T", "Alb", 0.9);
        entry.apply_analysis(&analysis(vec![apple]));
        let spotify = MatchCandidate {
            source: Provider::Spotify,
            title: "Spot T".into(),
            artist: "Spot A".into(),
            album: "Spot Alb".into(),
            cover_url: Some("https://img/spot.jpg".into()),
            confidence: Some(0.99),
            ..MatchCandidate::default()
        };
        entry.apply_spotify_candidate(spotify);
        assert_eq!(entry.matches.len(), 2);
        assert_eq!(entry.matches[0].source, Provider::Spotify);
        assert_eq!(entry.selected_index, Some(0));
        let fields = entry.fields.clone().unwrap();
        assert_eq!(fields.title, "Spot T");
        assert!(!fields.lyrics.contains("no"));

        let enriched = MatchCandidate {
            source: Provider::Deezer,
            title: "Deezer T".into(),
            artist: "Deezer A".into(),
            album: "Deezer Alb".into(),
            album_artist: Some("AA".into()),
            year: Some(2020),
            track_number: Some(4),
            disc_number: Some(1),
            ..MatchCandidate::default()
        };
        entry.apply_deezer_details(0, &enriched);
        let fields = entry.fields.clone().unwrap();
        assert_eq!(fields.title, "Deezer T");
        assert_eq!(fields.year, "2020");
        assert_eq!(fields.track, "4");
        assert_eq!(fields.disc, "1");
        assert_eq!(fields.album_artist, "AA");
        assert_eq!(entry.matches[0].source, Provider::Deezer);

        // Fallback de edición de candidato: sin merge ni letras.
        let fallback = candidate(Provider::Apple, "Solo T", "Solo Alb", 0.5);
        entry.apply_prepared_fallback(1, &fallback);
        assert_eq!(entry.selected_index, Some(1));
        let fields = entry.fields.clone().unwrap();
        assert_eq!(fields.title, "Solo T");
        assert_eq!(fields.lyrics, "");
        assert!(entry.lyrics.is_none());
        assert_eq!(entry.status, QueueEntryStatus::Ready);
    }

    #[test]
    fn visible_page_indices_recorta_paginas() {
        let ordered = [5, 4, 3, 2, 1];
        assert_eq!(visible_page_indices(&ordered, 0, 2), &[5, 4]);
        assert_eq!(visible_page_indices(&ordered, 1, 2), &[3, 2]);
        assert_eq!(visible_page_indices(&ordered, 2, 2), &[1]);
        assert_eq!(visible_page_indices(&ordered, 3, 2), &[] as &[usize]);
        assert_eq!(visible_page_indices(&[], 0, 2), &[] as &[usize]);
        assert_eq!(visible_page_indices(&ordered, 0, 0), &[] as &[usize]);
    }

    #[test]
    fn row_at_y_mapea_bandas_y_extremos() {
        let rows = [(100.0, 140.0), (144.0, 184.0), (188.0, 228.0)];
        assert_eq!(row_at_y(&rows, 100.0), Some(0));
        assert_eq!(row_at_y(&rows, 140.0), Some(0));
        // Huecos entre filas: la más cercana (empate conserva la anterior).
        assert_eq!(row_at_y(&rows, 142.0), Some(0));
        assert_eq!(row_at_y(&rows, 143.0), Some(1));
        assert_eq!(row_at_y(&rows, 200.0), Some(2));
        // Fuera de la lista: clamp a primera/última fila (arrastre tipo explorador).
        assert_eq!(row_at_y(&rows, 10.0), Some(0));
        assert_eq!(row_at_y(&rows, 400.0), Some(2));
        assert_eq!(row_at_y(&[], 100.0), None);
    }
}
