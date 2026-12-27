//! Parseo de progreso de yt-dlp y ffmpeg.

use serde::Deserialize;
use serde_json::Value;

/// Estado de progreso de una descarga.
#[derive(Debug, Clone, PartialEq)]
pub enum ProgressStatus {
    Descargando,
    Completo,
    Fallido,
}

/// Progreso de descarga parseado de la salida de yt-dlp.
#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub status: ProgressStatus,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<f64>,
    pub eta_seconds: Option<u64>,
    pub speed_bytes_per_second: Option<f64>,
    pub filename: Option<String>,
    pub video_id: Option<String>,
    pub title: Option<String>,
}

impl DownloadProgress {
    pub fn new() -> Self {
        Self {
            status: ProgressStatus::Descargando,
            downloaded_bytes: 0,
            total_bytes: None,
            percent: None,
            eta_seconds: None,
            speed_bytes_per_second: None,
            filename: None,
            video_id: None,
            title: None,
        }
    }

    /// Devuelve `true` si la descarga está completa.
    pub fn is_complete(&self) -> bool {
        matches!(self.status, ProgressStatus::Completo)
    }

    /// Devuelve el porcentaje (0.0 ..= 1.0) o 0.0 si no se conoce.
    pub fn percent_or_zero(&self) -> f64 {
        self.percent.unwrap_or(0.0).clamp(0.0, 1.0)
    }
}

impl Default for DownloadProgress {
    fn default() -> Self {
        Self::new()
    }
}

/// Respuesta de progreso de yt-dlp en formato JSON (línea por línea).
///
/// yt-dlp puede emitir números o cadenas (`"NA"`, `"None"`, etc.) según la
/// versión y el template; por eso los campos numéricos se leen como `Value`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct YtDlpProgressLine {
    status: Option<String>,
    downloaded_bytes: Option<Value>,
    total_bytes: Option<Value>,
    total_bytes_estimate: Option<Value>,
    speed: Option<Value>,
    eta: Option<Value>,
    filename: Option<String>,
    #[serde(default)]
    _filename: Option<String>,
    #[serde(default)]
    info_dict: Option<YtDlpInfoDict>,
}

/// Diccionario de información de yt-dlp dentro de una línea de progreso.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct YtDlpInfoDict {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
}

fn value_as_f64(value: &Option<Value>) -> Option<f64> {
    match value.as_ref()? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn value_as_u64(value: &Option<Value>) -> Option<u64> {
    match value.as_ref()? {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_f64().filter(|v| *v >= 0.0).map(|v| v as u64)),
        Value::String(text) => text.trim().parse::<u64>().ok().or_else(|| {
            text.trim()
                .parse::<f64>()
                .ok()
                .filter(|v| *v >= 0.0)
                .map(|v| v as u64)
        }),
        _ => None,
    }
}

/// Parsea una línea de salida de yt-dlp (formato `--progress-template` o JSON).
pub fn parse_yt_dlp_progress(line: &str) -> Option<DownloadProgress> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    // El template puede venir con prefijo `download:` (tipo de progreso de
    // yt-dlp) o directamente como objeto JSON.
    let json_part = trimmed
        .strip_prefix("download:")
        .or_else(|| trimmed.strip_prefix("postprocess:"))
        .unwrap_or(trimmed)
        .trim();
    let json_part = match json_part.find('{') {
        Some(index) => &json_part[index..],
        None => json_part,
    };

    // Intentar parsear como JSON (yt-dlp con --progress-template).
    if let Ok(progress) = serde_json::from_str::<YtDlpProgressLine>(json_part) {
        let mut result = DownloadProgress::new();

        result.status = match progress.status.as_deref() {
            Some("downloading") => ProgressStatus::Descargando,
            Some("finished") => ProgressStatus::Completo,
            Some("error") | Some("failed") => ProgressStatus::Fallido,
            _ => ProgressStatus::Descargando,
        };
        result.downloaded_bytes = value_as_u64(&progress.downloaded_bytes).unwrap_or(0);
        result.total_bytes = value_as_u64(&progress.total_bytes)
            .or_else(|| value_as_u64(&progress.total_bytes_estimate));
        result.eta_seconds = value_as_u64(&progress.eta);
        result.speed_bytes_per_second = value_as_f64(&progress.speed);
        result.filename = progress._filename.or(progress.filename);
        result.video_id = progress.info_dict.as_ref().and_then(|d| d.id.clone());
        result.title = progress.info_dict.as_ref().and_then(|d| d.title.clone());

        result.percent = result.total_bytes.map(|total| {
            if total == 0 {
                0.0
            } else {
                result.downloaded_bytes as f64 / total as f64
            }
        });

        return Some(result);
    }

    // Si no es JSON, intentar parsear como texto plano de ffmpeg.
    parse_ffmpeg_progress(line)
}

/// Parsea una línea de salida de ffmpeg (progreso en formato `key=value`).
pub(crate) fn parse_ffmpeg_progress(line: &str) -> Option<DownloadProgress> {
    let trimmed = line.trim();
    if !trimmed.starts_with("frame=") && !trimmed.contains("time=") {
        return None;
    }

    let mut result = DownloadProgress::new();
    result.status = ProgressStatus::Descargando;

    for part in trimmed.split_whitespace() {
        if let Some((key, value)) = part.split_once('=') {
            match key {
                "time" => {
                    // ffmpeg time format: HH:MM:SS.mmm
                    if let Some(seconds) = parse_ffmpeg_time(value) {
                        result.eta_seconds = Some(seconds);
                    }
                }
                _ => {}
            }
        }
    }

    Some(result)
}

/// Parsea un tiempo de ffmpeg `HH:MM:SS.mmm` a segundos.
fn parse_ffmpeg_time(time_str: &str) -> Option<u64> {
    let parts: Vec<&str> = time_str.split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let hours: u64 = parts[0].parse().ok()?;
    let minutes: u64 = parts[1].parse().ok()?;
    let seconds_part: &str = parts[2];
    let seconds: u64 = seconds_part
        .split('.')
        .next()
        .and_then(|s| s.parse().ok())?;
    Some(hours * 3600 + minutes * 60 + seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_yt_dlp_progress_json_downloading() {
        let line = r#"{"status":"downloading","downloaded_bytes":102400,"total_bytes":1024000,"speed":51200.0,"eta":10,"info_dict":{"id":"abc123","title":"Test Song"}}"#;
        let progress = parse_yt_dlp_progress(line).unwrap();
        assert_eq!(progress.status, ProgressStatus::Descargando);
        assert_eq!(progress.downloaded_bytes, 102400);
        assert_eq!(progress.total_bytes, Some(1024000));
        assert_eq!(progress.percent, Some(0.1));
        assert_eq!(progress.eta_seconds, Some(10));
        assert_eq!(progress.video_id.as_deref(), Some("abc123"));
        assert_eq!(progress.title.as_deref(), Some("Test Song"));
    }

    #[test]
    fn parse_yt_dlp_progress_json_finished() {
        let line = r#"{"status":"finished","downloaded_bytes":1024000,"total_bytes":1024000}"#;
        let progress = parse_yt_dlp_progress(line).unwrap();
        assert_eq!(progress.status, ProgressStatus::Completo);
        assert!(progress.is_complete());
    }

    #[test]
    fn parse_yt_dlp_progress_json_error() {
        let line = r#"{"status":"error","downloaded_bytes":0}"#;
        let progress = parse_yt_dlp_progress(line).unwrap();
        assert_eq!(progress.status, ProgressStatus::Fallido);
    }

    #[test]
    fn parse_yt_dlp_progress_template_strings_and_na() {
        let line = r#"download:{"status":"downloading","downloaded_bytes":"512","total_bytes":"NA","total_bytes_estimate":"1024","speed":"128.5","eta":"NA"}"#;
        let progress = parse_yt_dlp_progress(line).unwrap();
        assert_eq!(progress.status, ProgressStatus::Descargando);
        assert_eq!(progress.downloaded_bytes, 512);
        assert_eq!(progress.total_bytes, Some(1024));
        assert_eq!(progress.percent, Some(0.5));
        assert_eq!(progress.speed_bytes_per_second, Some(128.5));
        assert_eq!(progress.eta_seconds, None);

        let finished = r#"download:{"status":"finished","downloaded_bytes":"1024","total_bytes":"1024","speed":"None","eta":"None"}"#;
        let progress = parse_yt_dlp_progress(finished).unwrap();
        assert_eq!(progress.status, ProgressStatus::Completo);
        assert_eq!(progress.percent, Some(1.0));
        assert_eq!(progress.speed_bytes_per_second, None);
    }

    #[test]
    fn parse_yt_dlp_progress_invalid_json() {
        let line = "no es json";
        assert!(parse_yt_dlp_progress(line).is_none());
    }

    #[test]
    fn parse_yt_dlp_progress_empty_line() {
        assert!(parse_yt_dlp_progress("").is_none());
        assert!(parse_yt_dlp_progress("   ").is_none());
    }

    #[test]
    fn parse_ffmpeg_progress_time() {
        let line =
            "frame=  123 fps= 25 q=28.0 size=    1024kB time=00:01:30.50 bitrate= 128.0kbit/s";
        let progress = parse_ffmpeg_progress(line).unwrap();
        assert_eq!(progress.eta_seconds, Some(90));
    }

    #[test]
    fn parse_ffmpeg_progress_no_time() {
        let line = "ffmpeg version 6.0";
        assert!(parse_ffmpeg_progress(line).is_none());
    }

    #[test]
    fn parse_ffmpeg_time_formats() {
        assert_eq!(parse_ffmpeg_time("00:00:01.500"), Some(1));
        assert_eq!(parse_ffmpeg_time("00:01:30.500"), Some(90));
        assert_eq!(parse_ffmpeg_time("01:00:00.000"), Some(3600));
        assert_eq!(parse_ffmpeg_time("invalid"), None);
    }

    #[test]
    fn percent_clamp() {
        let mut p = DownloadProgress::new();
        p.percent = Some(1.5);
        assert_eq!(p.percent_or_zero(), 1.0);

        p.percent = Some(-0.5);
        assert_eq!(p.percent_or_zero(), 0.0);
    }
}
