#!/usr/bin/env bash
# Prepara dist/ con la app Rust (desktop-rs/) para los mismos scripts de
# instaladores que usaba la salida de PyInstaller.
# Uso: packaging/stage-rust.sh [version]
# Requiere el binario release ya compilado. El compose y la imagen del backend
# se copian junto al ejecutable: ahí los busca desktop-rs/src/runtime.rs.
# (En macOS los añade build-macos.sh dentro de Contents/Resources.)
set -euo pipefail

VERSION="${1:-2.5.0}"
cd "$(dirname "$0")/.."
TARGET="${CARGO_TARGET_DIR:-desktop-rs/target}/release"

if [ "$(uname -s)" = "Darwin" ]; then
    APP="dist/Blackwire.app/Contents"
    mkdir -p "${APP}/MacOS" "${APP}/Resources"
    install -m 755 "${TARGET}/blackwire-desktop" "${APP}/MacOS/blackwire-desktop"
    cat > "${APP}/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Blackwire</string>
  <key>CFBundleIdentifier</key><string>com.blackwire.app</string>
  <key>CFBundleExecutable</key><string>blackwire-desktop</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
EOF
    exit 0
fi

DIST="dist/blackwire-desktop"
mkdir -p "${DIST}"
case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*) cp "${TARGET}/blackwire-desktop.exe" "${DIST}/" ;;
    *) install -m 755 "${TARGET}/blackwire-desktop" "${DIST}/" ;;
esac
cp packaging/docker-compose.runtime.yml "${DIST}/docker-compose.yml"
if [ -f dist-image/blackwire-image.tar.gz ]; then
    cp dist-image/blackwire-image.tar.gz "${DIST}/"
else
    echo "WARN: falta dist-image/blackwire-image.tar.gz" >&2
fi
