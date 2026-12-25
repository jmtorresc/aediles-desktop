#!/bin/bash
# Todo lo que debe pasar un cambio antes de integrarse: formato, Clippy (con las versiones de
# GTK y libadwaita del runtime de GNOME 51 y con las mínimas), pruebas, traducción completa,
# ficheros de escritorio y metainfo, y fuentes de Cargo para Flatpak e inventario de licencias de
# terceros al día.
#
# Uso: build-aux/check.sh [--quick] [--audit]
#   --quick   sin las pruebas
#   --audit   busca además vulnerabilidades conocidas en las dependencias (cargo-audit)
set -euo pipefail
cd "$(dirname "$0")/.."

quick=false
audit=false
for arg in "$@"; do
  case "$arg" in
    --quick) quick=true ;;
    --audit) audit=true ;;
    -h|--help) sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "opción desconocida: $arg (ver --help)" >&2; exit 2 ;;
  esac
done
step() { printf '\n== %s\n' "$*"; }

step "Formato"
cargo fmt --all --check

step "Clippy"
cargo clippy --workspace --all-targets -- -D warnings

step "Clippy con GTK 4.24 y libadwaita 1.10 (runtime de GNOME 51)"
cargo clippy -p aediles --all-targets --features gtk/v4_24,adw/v1_10 -- -D warnings

if ! $quick; then
  step "Pruebas"
  cargo test --workspace
fi

step "Traducciones"
msgfmt --check --statistics -o /dev/null po/es.po
# Todo fichero con textos traducibles está en POTFILES.in (si no, sus textos no se extraen)
unlisted="$(grep -rlE --include='*.rs' '\b(gettext|ngettext|pgettext)\(' src | sort | comm -23 - <(grep -v '^#' po/POTFILES.in | sort))"
if [ -n "$unlisted" ]; then
  echo "po/POTFILES.in no incluye estos ficheros con textos traducibles:" >&2
  echo "$unlisted" >&2
  exit 1
fi
if [ -f _build/build.ninja ]; then
  # Todos los textos del código deben estar traducidos. La plantilla se regenera y se repone
  # después, para que la comprobación no cambie ningún fichero.
  tmp="$(mktemp -d)"
  trap 'cp "$tmp/aediles.pot" po/aediles.pot 2>/dev/null; rm -rf "$tmp"' EXIT
  cp po/aediles.pot "$tmp/aediles.pot"
  meson compile -C _build aediles-pot >/dev/null
  msgmerge --quiet --no-fuzzy-matching -o "$tmp/es.po" po/es.po po/aediles.pot
  missing="$(msgattrib --untranslated --no-obsolete "$tmp/es.po" | grep -c '^msgid ' || true)"
  if [ "$missing" -gt 0 ]; then
    echo "po/es.po no traduce $missing textos del código:" >&2
    msgattrib --untranslated --no-obsolete "$tmp/es.po" | grep -A1 '^msgid ' >&2 || true
    exit 1
  fi
else
  echo "(sin directorio _build: ejecuta 'meson setup _build' para comprobar también que todo está traducido)"
fi

step "Ficheros de escritorio, metainfo y esquema"
tmp_desktop="$(mktemp --suffix=.desktop)"
cp data/com.jamonete.Aediles.desktop.in "$tmp_desktop"
desktop-file-validate "$tmp_desktop"
rm -f "$tmp_desktop"
appstreamcli validate --no-net data/com.jamonete.Aediles.metainfo.xml.in
glib-compile-schemas --strict --dry-run data

step "Fuentes de Cargo para Flatpak (cargo-sources.json)"
python3 build-aux/flatpak-cargo-sources.py Cargo.lock "${TMPDIR:-/tmp}/aediles-cargo-sources.json" >/dev/null
if ! cmp -s cargo-sources.json "${TMPDIR:-/tmp}/aediles-cargo-sources.json"; then
  echo "cargo-sources.json no está al día: ejecuta build-aux/flatpak-cargo-sources.py" >&2
  exit 1
fi

step "Licencias de terceros (data/third-party-licenses.json)"
python3 build-aux/third-party-licenses.py "${TMPDIR:-/tmp}/aediles-third-party-licenses.json" >/dev/null
if ! cmp -s data/third-party-licenses.json "${TMPDIR:-/tmp}/aediles-third-party-licenses.json"; then
  echo "data/third-party-licenses.json no está al día: ejecuta build-aux/third-party-licenses.py" >&2
  exit 1
fi

if $audit; then
  step "Vulnerabilidades conocidas en las dependencias"
  cargo audit
fi

printf '\nTodo correcto.\n'
