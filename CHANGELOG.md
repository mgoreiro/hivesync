# Cambios

## 1.0.2 — 2026-12-11

- **Carpetas nuevas con sincronización diaria por defecto** (1440 min; la primera, 10 minutos después de añadirla). El usuario puede ajustar o quitar el intervalo.
- **Reintento automático:** si una ejecución falla, se repite sola a los 10 minutos, hasta 3 errores seguidos (también en carpetas sin intervalo). La interfaz muestra «reintento en…».
- **Archivos basura ignorados:** `.localized`, `Icon` (icono de Finder), `.Spotlight-V100`, `.Trashes`, `.fseventsd`, `.TemporaryItems`, `Thumbs.db`, `desktop.ini`, además de `.DS_Store` y `._*`.
- **Interfaz estable:** el texto de estado bajo la barra de progreso ocupa siempre una línea (se corta con «…» y el texto completo sale al pasar el ratón), para que la ventana ya no se mueva.
- **Icono nuevo:** hexágono de panal con flecha de subida sobre fondo naranja. El fuente vectorial está en `assets/icon.svg`.
- Ayuda y manual: qué hacer si Hivenet se atasca (reiniciarla).

## 1.0.1 — 2026-12-10

- **Corrige que la app no se pudiera abrir:** el paquete tenía la firma rota y macOS lo bloqueaba como «dañado». Ahora se firma el paquete completo (firma ad-hoc) y se verifica al empaquetar.
- README y manual explican cómo abrir una app sin firma de Apple en macOS 15 o posterior (Privacidad y seguridad → Abrir igualmente).
- La versión 1.0.0 tiene este fallo: usa la 1.0.1.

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
