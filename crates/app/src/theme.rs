//! Paleta y medidas de la interfaz de Soniq.
//!
//! Todos los colores vienen de la paleta oscura acordada (inspiración Zed):
//! superficies planas, bordes de 1 px y acentos azules muy contenidos.
//!
//! La tipografía pasa por [`ts`] / [`lh`], que aplican el zoom de interfaz
//! configurable en Ajustes (100 %, 110 %, 115 %, 125 % y 140 %).

use gpui::Hsla;
use std::sync::atomic::{AtomicU32, Ordering};

pub const BG: u32 = 0x101113;
pub const SURFACE: u32 = 0x17191C;
pub const ELEVATED: u32 = 0x1D2024;
pub const BORDER: u32 = 0x292C31;
pub const TEXT: u32 = 0xE6E8EB;
pub const TEXT_SECONDARY: u32 = 0x9298A1;
pub const TEXT_DISABLED: u32 = 0x626871;
pub const ACCENT: u32 = 0x8AB4F8;
pub const POSITIVE: u32 = 0x8CCF9A;
pub const WARNING: u32 = 0xD9AD70;
pub const ERROR: u32 = 0xDF8585;

pub const SIDEBAR_WIDTH: f32 = 200.0;
pub const INSPECTOR_WIDTH: f32 = 320.0;
pub const CONTROL_RADIUS: f32 = 6.0;
pub const CONTAINER_RADIUS: f32 = 8.0;

/// Ancho del sidebar escalado con el zoom (así los rótulos largos no se
/// recortan al subir la tipografía).
pub fn sidebar_width() -> f32 {
    SIDEBAR_WIDTH * ui_scale()
}

/// Ancho del inspector derecho escalado con el zoom.
pub fn inspector_width() -> f32 {
    INSPECTOR_WIDTH * ui_scale()
}

// ---------------------------------------------------------------------------
// Zoom de interfaz
// ---------------------------------------------------------------------------

/// Presets de zoom ofrecidos en Ajustes (porcentaje sobre el diseño base).
pub const UI_SCALE_PRESETS: [u32; 5] = [100, 110, 115, 125, 140];

/// Zoom por defecto: el diseño base de 10-12 px se lee chico en pantallas
/// grandes, así que arrancamos con un 15 % extra.
pub const DEFAULT_UI_SCALE_PERCENT: u32 = 115;

const MIN_UI_SCALE_PERCENT: u32 = 80;
const MAX_UI_SCALE_PERCENT: u32 = 160;

/// Escala vigente en milésimas (1100 = 110 %). Atómica para poder cambiarla
/// desde Ajustes y leerla en cualquier render sin pasar estado por parámetro.
static UI_SCALE_PERMILLE: AtomicU32 = AtomicU32::new(DEFAULT_UI_SCALE_PERCENT * 10);

/// Normaliza un porcentaje de zoom al rango soportado.
pub fn clamp_ui_scale_percent(percent: u32) -> u32 {
    percent.clamp(MIN_UI_SCALE_PERCENT, MAX_UI_SCALE_PERCENT)
}

/// Zoom vigente en porcentaje (el que muestran los chips de Ajustes).
pub fn ui_scale_percent() -> u32 {
    UI_SCALE_PERMILLE.load(Ordering::Relaxed) / 10
}

/// Fija el zoom global. Devuelve el porcentaje ya normalizado.
pub fn set_ui_scale_percent(percent: u32) -> u32 {
    let percent = clamp_ui_scale_percent(percent);
    UI_SCALE_PERMILLE.store(percent * 10, Ordering::Relaxed);
    percent
}

/// Factor de escala vigente (1.10 = 110 %).
pub fn ui_scale() -> f32 {
    UI_SCALE_PERMILLE.load(Ordering::Relaxed) as f32 / 1000.0
}

/// Tamaño de fuente escalado por el zoom de interfaz.
pub fn ts(base: f32) -> gpui::Pixels {
    gpui::px(base * ui_scale())
}

/// Interlineado escalado por el zoom de interfaz.
pub fn lh(base: f32) -> gpui::Pixels {
    gpui::px(base * ui_scale())
}

/// Medida (ancho o alto) escalada por el zoom de interfaz. Se usa solo en
/// contenedores que deben crecer con la tipografía (tarjetas, portadas).
pub fn sz(base: f32) -> gpui::Pixels {
    gpui::px(base * ui_scale())
}

pub fn color(hex: u32) -> Hsla {
    gpui::rgb(hex).into()
}

pub fn bg() -> Hsla {
    color(BG)
}

pub fn surface() -> Hsla {
    color(SURFACE)
}

pub fn elevated() -> Hsla {
    color(ELEVATED)
}

pub fn border() -> Hsla {
    color(BORDER)
}

pub fn text() -> Hsla {
    color(TEXT)
}

pub fn text_secondary() -> Hsla {
    color(TEXT_SECONDARY)
}

pub fn text_disabled() -> Hsla {
    color(TEXT_DISABLED)
}

pub fn accent() -> Hsla {
    color(ACCENT)
}

pub fn accent_hover() -> Hsla {
    color(0x9DC2FA)
}

pub fn positive() -> Hsla {
    color(POSITIVE)
}

pub fn warning() -> Hsla {
    color(WARNING)
}

pub fn error() -> Hsla {
    color(ERROR)
}

/// Fondo tonal con el acento al 10 % (estado activo de navegación).
pub fn accent_soft() -> Hsla {
    accent().opacity(0.10)
}

/// Fondo tonal con el acento al 18 % (chips y selección).
pub fn accent_tint() -> Hsla {
    accent().opacity(0.16)
}
