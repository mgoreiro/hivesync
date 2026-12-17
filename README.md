# HiveSync

**Versión 1.0.3** · Licencia [MIT](LICENSE) · [Manual de usuario (PDF)](docs/HiveSync-Manual-1.0.3.pdf) · [Cambios](CHANGELOG.md)

App de escritorio para macOS que copia una o varias carpetas locales a tu almacenamiento de **Hivenet** (Store) y libera el espacio local cuando termina de subir.

> **¿Todavía no tienes Hivenet?** [Regístrate aquí (enlace con referido)](https://www.hivenet.com/referral?referral_code=80jIWoenhjO3EBMlnY5ERrOZNkEJnLdTBD%2F4jZBj%2BmCkV5DTiKmv39zNpRR645iSw6SEHw%3D%3D). Es un enlace de referido del autor: si te registras con él, el autor puede recibir un beneficio del programa de referidos de Hivenet. HiveSync funciona igual sin él.

## Cómo funciona

La app de Hivenet para macOS monta tu almacenamiento como una carpeta normal mediante una extensión File Provider:

```
~/Library/CloudStorage/Hivenet/My Disk
```

HiveSync no usa ninguna API de Hivenet. Copia archivos a esa carpeta y deja que la app de Hivenet los cifre y suba.

Puedes añadir tantas carpetas locales como quieras. Cada una tiene un **nombre propio** dentro de `My Disk` (por ejemplo, `~/Fotos` → `My Disk/Fotos 2026`) y, opcionalmente, un **intervalo en minutos** para sincronizarse sola. Por defecto, cada carpeta nueva se sincroniza **una vez al día** (1440 minutos; la primera, 10 minutos después de añadirla, para dar tiempo a ajustar el nombre y el intervalo). Puedes cambiar el intervalo o dejarlo vacío para sincronizar solo a mano.

Cada sincronización se hace por lotes:

1. Escanea la carpeta de origen y compara tamaño y fecha de modificación con lo ya sincronizado.
2. Copia un lote de archivos (por defecto, hasta 500 MB). Antes de cada lote mira el espacio libre del disco: si no cabe entero, lo reduce para no gastar la reserva (por defecto 2000 MB libres). Si ni un archivo cabe, **pausa**, avisa con un pop-up y continúa sola cuando hay espacio de nuevo (o al cancelar).
3. Espera a que la extensión termine de subirlos.
4. Expulsa la copia local de cada archivo subido (quedan como `dataless`, con 0 bytes en disco).
5. Repite con el siguiente lote.

Hivenet no libera el espacio por sí sola, por eso el paso 4 lo hace HiveSync. Así un disco casi lleno no se llena al sincronizar una carpeta grande.

### Planificación

- Un planificador revisa cada 20 s qué carpetas activas tienen la próxima ejecución vencida y las pone en una cola.
- Un único trabajador procesa la cola de una en una, para no saturar la subida de Hivenet. Una carpeta que ya está en cola o en curso no se vuelve a encolar.
- El intervalo cuenta desde que **termina** la última ejecución.
- Si una ejecución falla (por ejemplo, Hivenet no sube nada en 30 minutos), se **reintenta sola a los 10 minutos**, hasta 3 errores seguidos; después vuelve a su intervalo o queda en manual. Un éxito reinicia la cuenta.
- Si el Mac estuvo dormido o la app cerrada, al volver se hace una sola ejecución (no se recuperan las perdidas).
- Al cerrar la ventana, la app sigue en la barra de menú y continúa sincronizando. "Salir" del icono de la barra la cierra del todo. Opcionalmente se abre al iniciar sesión, sin ventana.

### Datos

Todo se guarda en una base de datos SQLite, `~/Library/Application Support/dev.hivesync.app/hivesync.db`:

| Tabla | Contenido |
|---|---|
| `folders` | nombre en Hivenet (único, sin distinguir mayúsculas), origen, activa, intervalo, estado de la última ejecución y próxima |
| `files` | archivos ya sincronizados de cada carpeta (ruta, tamaño, fecha) |
| `runs` | historial de ejecuciones (las últimas 50 por carpeta; las ejecuciones "al día" no se anotan) |
| `settings` | tamaño de lote, reserva de espacio libre y liberar espacio |

Cambiar el nombre o el origen de una carpeta reinicia su registro de archivos y se vuelve a copiar entera. Quitar una carpeta de la lista borra su registro pero no toca nada en Hivenet.

## Piezas

- `src-tauri/src/db.rs`: base de datos (carpetas, archivos, historial, ajustes) y sus tests.
- `src-tauri/src/engine.rs`: sincronización de una carpeta (escaneo, lotes, espera, expulsión).
- `src-tauri/src/scheduler.rs`: cola de trabajos, planificador y trabajador, con tests.
- `src-tauri/src/main.rs`: comandos de Tauri, icono de la barra de menú y ciclo de vida de la ventana.
- `ui/index.html`: interfaz (HTML sin framework).
- `helper/hvhelper.swift`: ayudante nativo. `hvhelper status <ruta>` informa si un archivo está subido y descargado; `hvhelper evict <ruta>` libera su copia local con `FileManager.evictUbiquitousItem`.

## Instalación

1. Descarga `HiveSync-1.0.3.dmg` (o genéralo con `scripts/release.sh`).
2. Ábrelo y arrastra **HiveSync** a **Applications**.
3. La app no está firmada con un certificado de Apple (solo con firma ad-hoc), así que macOS la bloquea la primera vez:
   - **macOS 15 o posterior:** intenta abrirla, ve a **Ajustes del Sistema → Privacidad y seguridad**, baja hasta el aviso de HiveSync y pulsa **Abrir igualmente**.
   - **Versiones anteriores:** clic derecho sobre la app → **Abrir** → **Abrir**.
   - **Alternativa en el Terminal:** `xattr -dr com.apple.quarantine /Applications/HiveSync.app`

El DMG incluye también el manual en PDF y la licencia. Dentro de la app, el botón **?** abre la ayuda (⌘?).

## Requisitos

- macOS con la app de Hivenet instalada y la sesión iniciada.
- Node.js y npm.
- Rust (`cargo`).
- Herramientas de línea de comandos de Xcode (`swiftc`).

## Compilar

```bash
swiftc -O helper/hvhelper.swift -o helper/hvhelper
npm install
npx tauri build
```

La app queda en `src-tauri/target/release/bundle/macos/HiveSync.app`. Para regenerar todo de una vez (manual PDF, app y DMG en `dist/`):

```bash
scripts/release.sh
```

El manual se escribe en `docs/manual.html` y se convierte a PDF con `scripts/html2pdf.swift` (WebKit, sin dependencias).

La app compilada es `HiveSync.app`. Hay que compilar el ayudante primero: `tauri.conf.json` lo incluye como recurso y no está en el repositorio.

La app no está firmada, así que macOS puede pedir confirmación la primera vez que se abre.

## Uso

1. Abre la app de Hivenet y comprueba que `My Disk` aparece en el Finder.
2. Abre HiveSync y pulsa **Añadir carpeta** para cada carpeta local. El nombre en Hivenet se rellena con el de la carpeta (y se hace único si ya existe); puedes cambiarlo.
3. El nombre debe ser de un solo nivel: sin barras ni dos puntos y sin empezar por punto.
4. Cada carpeta nueva queda programada una vez al día (1440 min). Para cambiarlo, escribe otros minutos en el campo de intervalo (mínimo 1). Vacío = solo manual.
5. Pulsa **Sincronizar** en una carpeta o **Sincronizar todo**. Desmarcar una carpeta la excluye de las ejecuciones automáticas y de "Sincronizar todo".

## Tests

```bash
cd src-tauri && cargo test
```

Cubren la base de datos (unicidad de nombres, programación, historial, cascada), la cola de trabajos y el cálculo de espacio libre y tamaño de lote (24 tests).

## Límites conocidos

- No copia archivos basura de macOS/Windows: `.DS_Store`, `._*`, `.localized`, `Icon` (el archivo oculto de icono de Finder), `.Spotlight-V100`, `.Trashes`, `.fseventsd`, `.TemporaryItems`, `Thumbs.db`, `desktop.ini` y similares.
- Solo local → nube. No propaga borrados: lo que borres en local sigue en Hivenet.
- Solo macOS, y con la app de Hivenet en ejecución.
- Si Hivenet lleva 30 minutos sin subir nada, la sincronización se detiene con un error.
- Si cancelas durante la subida de un archivo, ese archivo queda copiado en Hivenet pero no registrado, y la siguiente sincronización lo vuelve a copiar.

## Licencia

MIT. Copyright (c) 2026 Miguel Gonzalez Oreiro. Ver [LICENSE](LICENSE). HiveSync es un proyecto independiente, sin relación oficial con Hivenet.
