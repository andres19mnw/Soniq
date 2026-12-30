//! Punto de entrada de la interfaz nativa de Soniq (GPUI, DirectX 11 en Windows).
//!
//! En compilaciones release se usa el subsistema `windows` para que no aparezca
//! ninguna ventana de consola al abrir la aplicación.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use gpui::{
    prelude::*, px, size, App, Application, Bounds, SharedString, TitlebarOptions, WindowBounds,
    WindowOptions,
};
use soniq_app::{register_keybindings, Assets, ReqwestHttpClient, SoniqApp};
use std::sync::Arc;

fn main() {
    Application::new()
        .with_http_client(Arc::new(ReqwestHttpClient::new()))
        .with_assets(Assets)
        .run(|cx: &mut App| {
            register_keybindings(cx);

            let bounds = Bounds::centered(None, size(px(1180.0), px(760.0)), cx);
            let options = WindowOptions {
                // Abre maximizada; los bounds quedan como tamaño de restauración.
                window_bounds: Some(WindowBounds::Maximized(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from("Soniq")),
                    appears_transparent: false,
                    ..Default::default()
                }),
                window_min_size: Some(size(px(940.0), px(620.0))),
                focus: true,
                show: true,
                is_resizable: true,
                ..Default::default()
            };

            cx.open_window(options, |_window, cx| cx.new(SoniqApp::new))
                .expect("no se pudo abrir la ventana de Soniq");
            cx.activate(true);
        });
}
