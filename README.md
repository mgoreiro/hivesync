# HiveSync

App de escritorio para macOS que copia una o varias carpetas locales a tu almacenamiento de **Hivenet** (Store) y libera el espacio local cuando termina de subir.

## Cómo funciona

La app de Hivenet para macOS monta tu almacenamiento como una carpeta normal mediante una extensión File Provider:

```
~/Library/CloudStorage/Hivenet/My Disk
```

HiveSync no usa ninguna API de Hivenet. Copia archivos a esa carpeta y deja que la app de Hivenet los cifre y suba.

Cada carpeta local se asocia a un nombre propio dentro de `My Disk` (por ejemplo, `~/Fotos` → `My Disk/Fotos 2026`). Las carpetas se sincronizan una detrás de otra, cada una con su propio registro de archivos.

Cada carpeta se procesa por lotes:

1. Escanea la carpeta de origen y compara tamaño y fecha de modificación con un registro local de esa carpeta.
2. Copia un lote de archivos (por defecto, hasta 500 MB).
3. Espera a que la extensión termine de subirlos.
4. Expulsa la copia local de cada archivo subido (quedan como `dataless`, con 0 bytes en disco).
5. Repite con el siguiente lote.

Hivenet no libera el espacio por sí sola, por eso el paso 4 lo hace HiveSync. Así un disco casi lleno no se llena al sincronizar una carpeta grande.

## Piezas

- `src-tauri/src/engine.rs`: motor de sincronización (escaneo, lotes, espera, expulsión).
- `src-tauri/src/main.rs`: comandos de Tauri y vigilante de cambios (sincroniza 30 s después del último cambio si la opción automática está activa).
- `ui/index.html`: interfaz (HTML sin framework).
- `helper/hvhelper.swift`: ayudante nativo. `hvhelper status <ruta>` informa si un archivo está subido y descargado; `hvhelper evict <ruta>` libera su copia local con `FileManager.evictUbiquitousItem`.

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

La app queda en `src-tauri/target/release/bundle/macos/HiveSync.app`. Hay que compilar el ayudante primero: `tauri.conf.json` lo incluye como recurso y no está en el repositorio.

La app no está firmada, así que macOS puede pedir confirmación la primera vez que se abre.

## Uso

1. Abre la app de Hivenet y comprueba que `My Disk` aparece en el Finder.
2. Abre HiveSync y pulsa **Añadir carpeta** para cada carpeta local. El nombre en Hivenet se rellena con el de la carpeta; puedes cambiarlo.
3. Cada nombre debe ser distinto, de un solo nivel (sin barras ni dos puntos) y no empezar por punto.
4. Pulsa **Sincronizar** en una carpeta, **Sincronizar todo**, o activa la sincronización automática. Desmarcar una carpeta la excluye; quitarla de la lista no borra nada en Hivenet.

La configuración y un registro por carpeta (`manifest-<id>.json`) se guardan en `~/Library/Application Support/dev.hivesync.app/`.

## Límites conocidos

- Solo local → nube. No propaga borrados: lo que borres en local sigue en Hivenet.
- Solo macOS, y con la app de Hivenet en ejecución.
- Si Hivenet lleva 30 minutos sin subir nada, la sincronización se detiene con un error.
- La cancelación y el modo automático no se han probado a fondo.
