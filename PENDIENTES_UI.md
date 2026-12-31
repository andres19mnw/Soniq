# Pendientes — Interfaz (UI)

> Creado el 2026-12-30. Ideas de mejora anotadas para después de cerrar el trabajo en curso (revisión de Inspect + zoom de tipografía).
> **No commitear `soniq.db`.**

## Por hacer

- [x] **1. Ocultar sidebar** — poder colapsar/mostrar la barra lateral (botón de toggle o atajo) para que el área de trabajo ocupe todo el ancho, al menos en vistas densas como Inspect y Metadata. Al estar oculta, el estado `DB: soniq.db • Listo` y los accesos de navegación deben seguir siendo alcanzables.

- [ ] **2. Mejorar interfaz de Metadata al editar** — pulir la vista de Metadata en el paso de edición: jerarquía y espaciado de los campos, foco/estado de edición más claro, proporción de las tarjetas y que la información aproveche el alto completo de la ventana (misma línea del ajuste recién hecho en Inspect).

- [x] **3. Progreso en Logs durante la búsqueda en proveedores** — en la pantalla `Logs`, mostrar cuántas canciones se están buscando y el avance (p. ej. `Buscando en proveedores: 12 de 103 canciones`), actualizado en vivo a medida que avanza el prefetch/enriquecimiento.
