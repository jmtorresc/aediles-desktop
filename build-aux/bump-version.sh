#!/bin/bash
# Cambia la versión de Aediles para GNOME donde se escribe: Cargo.toml (y Cargo.lock),
# meson.build y la etiqueta de las capturas del metainfo. Las notas no se escriben aquí: el
# metainfo ya debe tener el <release> de esa versión, o el script lo recuerda.
#
# Uso: build-aux/bump-version.sh VERSIÓN      p. ej. build-aux/bump-version.sh 0.2.0
set -euo pipefail
cd "$(dirname "$0")/.."

new="${1:-}"
if ! [[ "$new" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "uso: $0 MAYOR.MENOR.PARCHE" >&2
  exit 2
fi
old="$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version = "\(.*\)"$/\1/p}' Cargo.toml)"
if [ "$old" != "$new" ]; then
  sed -i "/^\[workspace.package\]/,/^\[/s/^version = \"$old\"$/version = \"$new\"/" Cargo.toml
  sed -i "0,/version: '$old'/s//version: '$new'/" meson.build
  # Las capturas se sirven desde la etiqueta de la versión (desktop-vX.Y.Z)
  sed -i "s|/desktop-v$old/|/desktop-v$new/|g" data/com.jamonete.Aediles.metainfo.xml.in
  cargo update --workspace --offline --quiet
  python3 build-aux/flatpak-cargo-sources.py >/dev/null
  echo "Versión $old → $new en Cargo.toml, Cargo.lock, meson.build y las capturas del metainfo."
fi
if ! grep -q "<release version=\"$new\"" data/com.jamonete.Aediles.metainfo.xml.in; then
  echo
  echo "Falta: las notas de $new en data/com.jamonete.Aediles.metainfo.xml.in"
  echo "(un <release version=\"$new\" date=\"$(date +%F)\"> antes de los demás) y su traducción."
fi
echo "Después: build-aux/check.sh, commit y etiqueta (git tag -a desktop-v$new -m \"Aediles para GNOME $new\")."
