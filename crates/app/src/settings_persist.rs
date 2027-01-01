//! Persistencia pura de ajustes (sin GPUI) y helpers de setters testeables.

use soniq_storage::{
    load_download_settings, load_metadata_settings, load_playlist_settings, save_app_settings,
    save_download_settings, save_metadata_settings, save_playlist_settings, set_setting,
    AppSettingsDto, Database, DownloadSettings, MetadataSettings, PlaylistSettings,
    KEY_COOKIES_CONFIGURED_AT,
};

use crate::state;

/// Valores crudos de los ajustes tal como llegan de los inputs/estado de la UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsDraft {
    pub yt_dlp: String,
    pub ffmpeg: String,
    pub cookies_txt: String,
    pub spotify_venv: String,
    pub match_threshold: String,
    pub download_quality: String,
    pub download_container: String,
    pub download_embed_thumbnail: bool,
    pub download_embed_metadata: bool,
    pub playlist_quality: String,
    pub playlist_container: String,
    pub playlist_embed_thumbnail: bool,
    pub playlist_embed_metadata: bool,
    pub playlist_skip_existing: bool,
    pub playlist_retries: String,
    pub playlist_tracks_per_page: String,
    pub metadata_prefetch_delay_ms: u32,
    pub metadata_prefetch_count: u32,
    pub metadata_prefetch_concurrency: u32,
    pub metadata_prefetch_lyrics: bool,
    pub metadata_auto_write_enabled: bool,
    pub metadata_auto_write_threshold: String,
    pub metadata_files_per_page: String,
    pub metadata_square_cover: bool,
}

/// Resultado ya saneado y persistido en SQLite.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedSettings {
    pub app: AppSettingsDto,
    pub download: DownloadSettings,
    pub playlist: PlaylistSettings,
    pub metadata: MetadataSettings,
    pub match_threshold: i64,
}

impl SettingsDraft {
    /// Valores por defecto usados por «Restablecer valores por defecto».
    pub fn defaults() -> Self {
        let downloads = DownloadSettings::default();
        let playlist = PlaylistSettings::default();
        let metadata = MetadataSettings::default();
        Self {
            yt_dlp: String::new(),
            ffmpeg: String::new(),
            cookies_txt: String::new(),
            spotify_venv: String::new(),
            match_threshold: state::DEFAULT_MATCH_THRESHOLD.to_string(),
            download_quality: downloads.quality,
            download_container: downloads.container,
            download_embed_thumbnail: downloads.embed_thumbnail,
            download_embed_metadata: downloads.embed_metadata,
            playlist_quality: playlist.quality,
            playlist_container: playlist.container,
            playlist_embed_thumbnail: playlist.embed_thumbnail,
            playlist_embed_metadata: playlist.embed_metadata,
            playlist_skip_existing: playlist.skip_existing,
            playlist_retries: playlist.retries.to_string(),
            playlist_tracks_per_page: playlist.tracks_per_page.to_string(),
            metadata_prefetch_delay_ms: metadata.prefetch_delay_ms,
            metadata_prefetch_count: metadata.prefetch_count,
            metadata_prefetch_concurrency: metadata.prefetch_concurrency,
            metadata_prefetch_lyrics: metadata.prefetch_lyrics,
            metadata_auto_write_enabled: metadata.auto_write_enabled,
            metadata_auto_write_threshold: metadata.auto_write_threshold.to_string(),
            metadata_files_per_page: metadata.files_per_page.to_string(),
            metadata_square_cover: metadata.square_cover,
        }
    }
}

fn parse_clamped_i64(raw: &str, default: i64, min: i64, max: i64) -> i64 {
    raw.trim().parse::<i64>().unwrap_or(default).clamp(min, max)
}

fn parse_clamped_u32(raw: &str, default: u32, min: u32, max: u32) -> u32 {
    raw.trim().parse::<u32>().unwrap_or(default).clamp(min, max)
}

/// Parsea, sanea y guarda todos los ajustes en SQLite. Devuelve los valores
/// canónicos tal como quedan en la base de datos.
pub fn persist_settings(db: &mut Database, draft: &SettingsDraft) -> Result<SavedSettings, String> {
    let app = AppSettingsDto {
        yt_dlp: draft.yt_dlp.trim().to_string(),
        ffmpeg: draft.ffmpeg.trim().to_string(),
        cookies_txt: draft.cookies_txt.trim().to_string(),
        spotify_venv: draft.spotify_venv.trim().to_string(),
    };
    save_app_settings(db, &app)
        .map_err(|error| format!("no se pudieron guardar los ajustes: {error}"))?;

    let match_threshold = parse_clamped_i64(
        &draft.match_threshold,
        state::DEFAULT_MATCH_THRESHOLD,
        0,
        100,
    );
    state::save_match_threshold(db, match_threshold)?;

    let downloads = DownloadSettings {
        quality: draft.download_quality.trim().to_string(),
        container: draft.download_container.trim().to_string(),
        embed_thumbnail: draft.download_embed_thumbnail,
        embed_metadata: draft.download_embed_metadata,
    };
    save_download_settings(db, &downloads)
        .map_err(|error| format!("no se pudieron guardar los ajustes de descarga: {error}"))?;
    let download = load_download_settings(db)
        .map_err(|error| format!("no se pudieron recargar los ajustes de descarga: {error}"))?;

    let retries = parse_clamped_u32(&draft.playlist_retries, 2, 0, 5);
    let tracks_per_page = parse_clamped_u32(&draft.playlist_tracks_per_page, 100, 10, 1000);
    let playlists = PlaylistSettings {
        quality: draft.playlist_quality.trim().to_string(),
        container: draft.playlist_container.trim().to_string(),
        embed_thumbnail: draft.playlist_embed_thumbnail,
        embed_metadata: draft.playlist_embed_metadata,
        skip_existing: draft.playlist_skip_existing,
        retries,
        tracks_per_page,
    };
    save_playlist_settings(db, &playlists)
        .map_err(|error| format!("no se pudieron guardar los ajustes de playlist: {error}"))?;
    let playlist = load_playlist_settings(db)
        .map_err(|error| format!("no se pudieron recargar los ajustes de playlist: {error}"))?;

    let files_per_page = parse_clamped_u32(&draft.metadata_files_per_page, 100, 25, 1000);
    let metadata = MetadataSettings {
        prefetch_delay_ms: draft.metadata_prefetch_delay_ms.min(10_000),
        prefetch_count: draft.metadata_prefetch_count.clamp(1, 10),
        prefetch_concurrency: draft.metadata_prefetch_concurrency.clamp(1, 10),
        prefetch_lyrics: draft.metadata_prefetch_lyrics,
        auto_write_enabled: draft.metadata_auto_write_enabled,
        auto_write_threshold: parse_clamped_i64(&draft.metadata_auto_write_threshold, 80, 0, 100),
        files_per_page,
        square_cover: draft.metadata_square_cover,
    };
    save_metadata_settings(db, &metadata)
        .map_err(|error| format!("no se pudieron guardar los ajustes de metadata: {error}"))?;
    let metadata = load_metadata_settings(db)
        .map_err(|error| format!("no se pudieron recargar los ajustes de metadata: {error}"))?;

    Ok(SavedSettings {
        app,
        download,
        playlist,
        metadata,
        match_threshold,
    })
}

/// Restablece los ajustes por defecto y limpia la fecha de cookies.
pub fn reset_settings(db: &mut Database) -> Result<SavedSettings, String> {
    let saved = persist_settings(db, &SettingsDraft::defaults())?;
    set_setting(db, KEY_COOKIES_CONFIGURED_AT, "")
        .map_err(|error| format!("no se pudo limpiar la fecha de cookies: {error}"))?;
    Ok(saved)
}

// --- Setters puros usados por los métodos GPUI de Ajustes ---

pub fn set_download_quality(settings: &mut DownloadSettings, value: &str) {
    settings.quality = value.to_string();
}

pub fn set_download_container(settings: &mut DownloadSettings, value: &str) {
    settings.container = value.to_string();
}

pub fn set_playlist_quality(settings: &mut PlaylistSettings, value: &str) {
    settings.quality = value.to_string();
}

pub fn set_playlist_container(settings: &mut PlaylistSettings, value: &str) {
    settings.container = value.to_string();
}

pub fn bump_playlist_retries(settings: &mut PlaylistSettings, delta: i64) -> u32 {
    let next = (settings.retries as i64 + delta).clamp(0, 5) as u32;
    settings.retries = next;
    next
}

pub fn bump_auto_write_threshold(settings: &mut MetadataSettings, delta: i64) -> i64 {
    let next = (settings.auto_write_threshold + delta).clamp(0, 100);
    settings.auto_write_threshold = next;
    next
}

pub fn bump_prefetch_concurrency(settings: &mut MetadataSettings, delta: i64) -> u32 {
    let next = (settings.prefetch_concurrency as i64 + delta).clamp(1, 10) as u32;
    settings.prefetch_concurrency = next;
    next
}

pub fn set_metadata_page_size(
    settings: &mut MetadataSettings,
    page_size: &mut u32,
    page: &mut usize,
    display_order: &mut Option<Vec<usize>>,
    size: u32,
) {
    *page_size = size;
    settings.files_per_page = size;
    *page = 0;
    *display_order = None;
}

pub fn set_playlist_page_size(
    settings: &mut PlaylistSettings,
    page_size: &mut u32,
    page: &mut usize,
    size: u32,
) {
    *page_size = size;
    settings.tracks_per_page = size;
    *page = 0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use soniq_storage::{
        get_setting, load_app_settings, KEY_COOKIES_CONFIGURED_AT, KEY_MATCH_THRESHOLD,
    };

    #[test]
    fn setter_helpers_update_clamp_and_reset_page_state() {
        let mut downloads = DownloadSettings::default();
        set_download_quality(&mut downloads, "high");
        set_download_container(&mut downloads, "opus");
        assert_eq!(downloads.quality, "high");
        assert_eq!(downloads.container, "opus");

        let mut playlist = PlaylistSettings::default();
        set_playlist_quality(&mut playlist, "low");
        set_playlist_container(&mut playlist, "m4a");
        assert_eq!(playlist.quality, "low");
        assert_eq!(playlist.container, "m4a");
        assert_eq!(bump_playlist_retries(&mut playlist, 10), 5);
        assert_eq!(playlist.retries, 5);
        assert_eq!(bump_playlist_retries(&mut playlist, -99), 0);
        assert_eq!(playlist.retries, 0);

        let mut metadata = MetadataSettings::default();
        assert_eq!(bump_auto_write_threshold(&mut metadata, 50), 100);
        assert_eq!(metadata.auto_write_threshold, 100);
        assert_eq!(bump_auto_write_threshold(&mut metadata, -500), 0);
        assert_eq!(metadata.auto_write_threshold, 0);

        let mut meta_page_size = 100;
        let mut meta_page = 3;
        let mut meta_order = Some(vec![2, 0, 1]);
        set_metadata_page_size(
            &mut metadata,
            &mut meta_page_size,
            &mut meta_page,
            &mut meta_order,
            250,
        );
        assert_eq!(meta_page_size, 250);
        assert_eq!(metadata.files_per_page, 250);
        assert_eq!(meta_page, 0);
        assert_eq!(meta_order, None);

        let mut pl_page_size = 100;
        let mut pl_page = 4;
        set_playlist_page_size(&mut playlist, &mut pl_page_size, &mut pl_page, 50);
        assert_eq!(pl_page_size, 50);
        assert_eq!(playlist.tracks_per_page, 50);
        assert_eq!(pl_page, 0);
    }

    #[test]
    fn setters_then_save_then_reload() {
        let mut db = Database::open_in_memory().unwrap();
        let mut downloads = DownloadSettings::default();
        let mut playlist = PlaylistSettings::default();
        let mut metadata = MetadataSettings::default();

        // Simula los setters GPUI: actualizan structs (y sus inputs espejo).
        set_download_quality(&mut downloads, "high");
        set_download_container(&mut downloads, "opus");
        set_playlist_quality(&mut playlist, "medium");
        set_playlist_container(&mut playlist, "m4a");
        bump_playlist_retries(&mut playlist, 1); // 2 -> 3
        let mut playlist_page_size = 100;
        let mut playlist_page = 2;
        set_playlist_page_size(
            &mut playlist,
            &mut playlist_page_size,
            &mut playlist_page,
            50,
        );
        bump_auto_write_threshold(&mut metadata, 9); // 80 -> 89
        bump_prefetch_concurrency(&mut metadata, 2); // 5 -> 7
        let mut metadata_page_size = 100;
        let mut metadata_page = 1;
        let mut metadata_order = Some(vec![0, 1]);
        set_metadata_page_size(
            &mut metadata,
            &mut metadata_page_size,
            &mut metadata_page,
            &mut metadata_order,
            250,
        );

        let draft = SettingsDraft {
            yt_dlp: " C:/tools/yt-dlp.exe ".into(),
            ffmpeg: "C:/tools/ffmpeg.exe".into(),
            cookies_txt: String::new(),
            spotify_venv: String::new(),
            match_threshold: "89".into(),
            download_quality: downloads.quality.clone(),
            download_container: downloads.container.clone(),
            download_embed_thumbnail: downloads.embed_thumbnail,
            download_embed_metadata: downloads.embed_metadata,
            playlist_quality: playlist.quality.clone(),
            playlist_container: playlist.container.clone(),
            playlist_embed_thumbnail: playlist.embed_thumbnail,
            playlist_embed_metadata: playlist.embed_metadata,
            playlist_skip_existing: playlist.skip_existing,
            playlist_retries: playlist.retries.to_string(),
            playlist_tracks_per_page: playlist.tracks_per_page.to_string(),
            metadata_prefetch_delay_ms: metadata.prefetch_delay_ms,
            metadata_prefetch_count: metadata.prefetch_count,
            metadata_prefetch_concurrency: metadata.prefetch_concurrency,
            metadata_prefetch_lyrics: metadata.prefetch_lyrics,
            metadata_auto_write_enabled: metadata.auto_write_enabled,
            metadata_auto_write_threshold: metadata.auto_write_threshold.to_string(),
            metadata_files_per_page: metadata.files_per_page.to_string(),
            metadata_square_cover: metadata.square_cover,
        };
        let saved = persist_settings(&mut db, &draft).unwrap();

        // Recarga independiente desde SQLite.
        let app = load_app_settings(&db).unwrap();
        assert_eq!(app.yt_dlp, "C:/tools/yt-dlp.exe");
        assert_eq!(app.ffmpeg, "C:/tools/ffmpeg.exe");
        assert_eq!(app.cookies_txt, "");
        assert_eq!(saved.app, app);

        let reloaded_downloads = load_download_settings(&db).unwrap();
        assert_eq!(reloaded_downloads.quality, "high");
        assert_eq!(reloaded_downloads.container, "opus");
        assert_eq!(saved.download, reloaded_downloads);

        let reloaded_playlist = load_playlist_settings(&db).unwrap();
        assert_eq!(reloaded_playlist.quality, "medium");
        assert_eq!(reloaded_playlist.container, "m4a");
        assert_eq!(reloaded_playlist.retries, 3);
        assert_eq!(reloaded_playlist.tracks_per_page, 50);
        assert_eq!(saved.playlist, reloaded_playlist);

        let reloaded_metadata = load_metadata_settings(&db).unwrap();
        assert_eq!(reloaded_metadata.auto_write_threshold, 89);
        assert_eq!(reloaded_metadata.files_per_page, 250);
        assert_eq!(reloaded_metadata.prefetch_delay_ms, 3000);
        assert_eq!(reloaded_metadata.prefetch_count, 1);
        assert_eq!(reloaded_metadata.prefetch_concurrency, 7);
        assert_eq!(saved.metadata, reloaded_metadata);
        assert_eq!(saved.match_threshold, 89);
    }

    #[test]
    fn invalid_inputs_are_sanitized_and_clamped_before_save() {
        let mut db = Database::open_in_memory().unwrap();
        let mut draft = SettingsDraft::defaults();
        draft.match_threshold = "150".into();
        draft.download_quality = "ALTO".into();
        draft.download_container = "mp3".into();
        draft.playlist_quality = "raro".into();
        draft.playlist_container = " OPUS ".into();
        draft.playlist_retries = "99".into();
        draft.playlist_tracks_per_page = "1".into();
        draft.metadata_prefetch_delay_ms = 99_999;
        draft.metadata_prefetch_count = 0;
        draft.metadata_prefetch_concurrency = 0;
        draft.metadata_auto_write_threshold = "-3".into();
        draft.metadata_files_per_page = "5000".into();
        draft.metadata_prefetch_lyrics = false;
        draft.metadata_auto_write_enabled = false;
        draft.metadata_square_cover = false;

        let saved = persist_settings(&mut db, &draft).unwrap();

        assert_eq!(saved.match_threshold, 100);
        assert_eq!(saved.download.quality, "best");
        assert_eq!(saved.download.container, "auto");
        assert_eq!(saved.playlist.quality, "best");
        assert_eq!(saved.playlist.container, "opus");
        assert_eq!(saved.playlist.retries, 5);
        assert_eq!(saved.playlist.tracks_per_page, 10);
        assert_eq!(saved.metadata.prefetch_delay_ms, 10_000);
        assert_eq!(saved.metadata.prefetch_count, 1);
        assert_eq!(saved.metadata.prefetch_concurrency, 1);
        assert_eq!(saved.metadata.auto_write_threshold, 0);
        assert_eq!(saved.metadata.files_per_page, 1000);
        assert!(!saved.metadata.prefetch_lyrics);
        assert!(!saved.metadata.auto_write_enabled);
        assert!(!saved.metadata.square_cover);

        assert_eq!(load_download_settings(&db).unwrap(), saved.download);
        assert_eq!(load_playlist_settings(&db).unwrap(), saved.playlist);
        assert_eq!(load_metadata_settings(&db).unwrap(), saved.metadata);
        // El guardado de metadata sincroniza la clave legada (última escritura).
        assert_eq!(
            get_setting(&db, KEY_MATCH_THRESHOLD).unwrap().as_deref(),
            Some("0")
        );

        let mut non_numeric = SettingsDraft::defaults();
        non_numeric.match_threshold = "abc".into();
        non_numeric.playlist_retries = "x".into();
        non_numeric.playlist_tracks_per_page = "-5".into();
        non_numeric.metadata_auto_write_threshold = "abc".into();
        non_numeric.metadata_files_per_page = "".into();
        let saved = persist_settings(&mut db, &non_numeric).unwrap();
        assert_eq!(saved.match_threshold, 80);
        assert_eq!(saved.playlist.retries, 2);
        assert_eq!(saved.playlist.tracks_per_page, 100);
        assert_eq!(saved.metadata.auto_write_threshold, 80);
        assert_eq!(saved.metadata.files_per_page, 100);
    }

    #[test]
    fn reset_settings_restores_defaults_and_clears_cookie_date() {
        let mut db = Database::open_in_memory().unwrap();
        let mut custom = SettingsDraft::defaults();
        custom.yt_dlp = "C:/yt-dlp.exe".into();
        custom.playlist_quality = "low".into();
        custom.playlist_tracks_per_page = "500".into();
        custom.metadata_auto_write_threshold = "60".into();
        custom.metadata_files_per_page = "300".into();
        persist_settings(&mut db, &custom).unwrap();
        set_setting(&mut db, KEY_COOKIES_CONFIGURED_AT, "2026-12-29").unwrap();

        let saved = reset_settings(&mut db).unwrap();

        assert_eq!(saved.app, AppSettingsDto::default());
        assert_eq!(saved.download, DownloadSettings::default());
        assert_eq!(saved.playlist, PlaylistSettings::default());
        assert_eq!(saved.metadata, MetadataSettings::default());
        assert_eq!(saved.match_threshold, state::DEFAULT_MATCH_THRESHOLD);
        assert_eq!(load_app_settings(&db).unwrap(), AppSettingsDto::default());
        assert_eq!(
            load_download_settings(&db).unwrap(),
            DownloadSettings::default()
        );
        assert_eq!(
            load_playlist_settings(&db).unwrap(),
            PlaylistSettings::default()
        );
        assert_eq!(
            load_metadata_settings(&db).unwrap(),
            MetadataSettings::default()
        );
        assert_eq!(
            get_setting(&db, KEY_MATCH_THRESHOLD).unwrap().as_deref(),
            Some("80")
        );
        assert_eq!(
            get_setting(&db, KEY_COOKIES_CONFIGURED_AT)
                .unwrap()
                .as_deref(),
            Some("")
        );
    }
}
