#!/bin/bash
# Genera el manual en PDF, compila la app y empaqueta el DMG.
# Uso: scripts/release.sh   (desde cualquier carpeta)
set -euo pipefail
cd "$(dirname "$0")/.."
VER=$(node -p "require('./package.json').version")
OUT=dist; STAGE=$(mktemp -d)
mkdir -p "$OUT"

echo "==> Manual PDF"
swiftc -O scripts/html2pdf.swift -o "$STAGE/html2pdf" 2>/dev/null
"$STAGE/html2pdf" docs/manual.html "docs/HiveSync-Manual-$VER.pdf" 2>/dev/null

echo "==> Ayudante y app"
swiftc -O helper/hvhelper.swift -o helper/hvhelper
npm install --silent
npx tauri build --bundles app

echo "==> Firma ad-hoc del paquete completo"
APP=src-tauri/target/release/bundle/macos/HiveSync.app
codesign --force --deep --sign - "$APP"
codesign --verify --deep --strict "$APP"

echo "==> DMG"
mkdir -p "$STAGE/dmg"
cp -R "$APP" "$STAGE/dmg/"
ln -s /Applications "$STAGE/dmg/Applications"
cp "docs/HiveSync-Manual-$VER.pdf" "$STAGE/dmg/Manual de HiveSync.pdf"
cp LICENSE "$STAGE/dmg/LICENSE.txt"
DMG="$OUT/HiveSync-$VER.dmg"
rm -f "$DMG"
hdiutil create -volname "HiveSync $VER" -srcfolder "$STAGE/dmg" -ov -format UDZO -fs HFS+ "$DMG" >/dev/null
rm -rf "$STAGE"
shasum -a 256 "$DMG" | tee "$OUT/HiveSync-$VER.dmg.sha256"
echo "Listo: $DMG"
