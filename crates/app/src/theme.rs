//! Paleta y medidas de la interfaz de Soniq.
//!
//! Todos los colores vienen de la paleta oscura acordada (inspiración Zed):
//! superficies planas, bordes de 1 px y acentos azules muy contenidos.

use gpui::Hsla;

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
pub const STATUS_BAR_HEIGHT: f32 = 26.0;
pub const CONTROL_RADIUS: f32 = 6.0;
pub const CONTAINER_RADIUS: f32 = 8.0;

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
