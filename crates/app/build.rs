//! Incrusta `assets/app.ico` como icono del ejecutable en Windows.
//!
//! El icono se hereda automáticamente en la titlebar de la ventana, la barra
//! de tareas, Alt-Tab y el explorador de archivos (GPUI usa ventana nativa).

fn main() {
    #[cfg(windows)]
    {
        // `winres` escribe el recurso `.ico` en el PE del binario.
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/app_round.ico");
        res.compile().expect("no se pudo incrustar el icono del ejecutable");
    }
}