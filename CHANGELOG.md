# Cambios

## 1.0.0 — 2026-12-10

Primera versión estable.

- Sincronización local → Hivenet de **n carpetas**, cada una con su nombre en Hivenet.
- Copia por lotes, espera de subida y liberación del espacio local (`evictUbiquitousItem`).
- **Intervalo en minutos por carpeta**, con cola secuencial y planificador.
- Base de datos SQLite: carpetas, archivos sincronizados, historial y ajustes.
- Comprobación de **espacio libre** antes de cada lote: reduce el lote, o pausa con aviso en pantalla y continúa sola.
- Segundo plano: icono en la barra de menú, la ventana se oculta al cerrar, inicio opcional al abrir sesión.
- Botón de ayuda (**?**) dentro de la app.
- Manual de usuario en PDF y empaquetado en DMG.
- Licencia MIT.
