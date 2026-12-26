//! Configuración de la app (rutas de herramientas, etc.) persistida en SQLite.

use crate::Database;
use crate::Result;

/// Claves de configuración usadas por la app de escritorio.
pub const KEY_YT_DLP: &str = "app.yt_dlp";
pub const KEY_FFMPEG: &str = "app.ffmpeg";
pub const KEY_COOKIES_TXT: &str = "app.cookies_txt";
pub const KEY_SPOTIFY_VENV: &str = "app.spotify_venv";

/// Lee un valor de configuración por su clave. Devuelve `None` si no existe.
pub fn get_setting(db: &Database, key: &str) -> Result<Option<String>> {
    let mut stmt = db.connection().prepare("SELECT value FROM app_settings WHERE key = ?1")?;
    let mut rows = stmt.query([key])?;
    if let Some(row) = rows.next()? {
        let value: String = row.get(0)?;
        Ok(Some(value))
    } else {
        Ok(None)
    }
}

/// Guarda (o actualiza) un valor de configuración por su clave.
pub fn set_setting(db: &mut Database, key: &str, value: &str) -> Result<()> {
    db.connection_mut().execute(
        "INSERT INTO app_settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

/// Lee los cuatro valores de configuración de la app de escritorio.
pub fn load_app_settings(db: &Database) -> Result<crate::AppSettingsDto> {
    Ok(crate::AppSettingsDto {
        yt_dlp: get_setting(db, KEY_YT_DLP)?.unwrap_or_default(),
        ffmpeg: get_setting(db, KEY_FFMPEG)?.unwrap_or_default(),
        cookies_txt: get_setting(db, KEY_COOKIES_TXT)?.unwrap_or_default(),
        spotify_venv: get_setting(db, KEY_SPOTIFY_VENV)?.unwrap_or_default(),
    })
}

/// Persiste los cuatro valores de configuración de la app de escritorio.
pub fn save_app_settings(db: &mut Database, dto: &crate::AppSettingsDto) -> Result<()> {
    set_setting(db, KEY_YT_DLP, &dto.yt_dlp)?;
    set_setting(db, KEY_FFMPEG, &dto.ffmpeg)?;
    set_setting(db, KEY_COOKIES_TXT, &dto.cookies_txt)?;
    set_setting(db, KEY_SPOTIFY_VENV, &dto.spotify_venv)?;
    Ok(())
}
