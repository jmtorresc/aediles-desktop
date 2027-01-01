#!/usr/bin/env bash
# Compila el Flatpak y publica la versión nueva en flatpak.jamonete.com.
# Quien tenga el repositorio añadido la recibe con `flatpak update` o GNOME Software.
#
#   ./build-and-publish.sh              compila, firma y sube
#   ./build-and-publish.sh --no-deploy  compila y firma, sin subir
#
# Antes de publicar, sube la versión del proyecto (meson.build y <release> del metainfo).
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"

# El manifiesto compila sin red: cargo-sources.json tiene que corresponder a Cargo.lock.
python3 build-aux/flatpak-cargo-sources.py Cargo.lock cargo-sources.json >/dev/null

exec "${FLATPAK_REPO_DIR:-$HOME/Proyectos/flatpak.jamonete.com}/repo.sh" publish "$PWD/com.jamonete.Aediles.json" "$@"
