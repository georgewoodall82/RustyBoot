#!/usr/bin/env bash
# Package the release build as an AppImage in dist/.
# Needs `appimagetool` on PATH, or APPIMAGETOOL pointing at it.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cargo build --release -p rustyboot-installer

app=target/RustyBoot.AppDir
rm -rf "$app"
install -Dm755 target/release/rustyboot-installer "$app/usr/bin/rustyboot-installer"
install -Dm644 packaging/rustyboot-installer.desktop "$app/usr/share/applications/rustyboot-installer.desktop"
install -Dm644 packaging/rustyboot.svg "$app/usr/share/icons/hicolor/scalable/apps/rustyboot.svg"
install -Dm644 LICENSE "$app/usr/share/licenses/rustyboot/LICENSE"
install -Dm644 THIRD-PARTY.md "$app/usr/share/licenses/rustyboot/THIRD-PARTY.md"
cp packaging/rustyboot-installer.desktop packaging/rustyboot.svg "$app/"
ln -s usr/bin/rustyboot-installer "$app/AppRun"
cp packaging/rustyboot.png "$app/.DirIcon"

mkdir -p dist
ARCH=x86_64 "${APPIMAGETOOL:-appimagetool}" "$app" "dist/RustyBoot-Installer-$version-x86_64.AppImage"
