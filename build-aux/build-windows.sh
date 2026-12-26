#!/bin/bash
# Construye Aediles para Windows y su instalador. Se ejecuta en Windows, en la consola «UCRT64» de
# MSYS2 (https://www.msys2.org), con Inno Setup 6 (https://jrsoftware.org) para el instalador.
#
# Uso: build-aux/build-windows.sh [--deps] [--check]
#   --deps    instala antes con pacman lo que falte de MSYS2 (Rust, GTK, libadwaita…)
#   --check   pasa antes las pruebas
#
# Deja dist/aediles-VERSIÓN-setup.exe, que se instala en Windows 10 o posterior (64 bits) sin
# permisos de administrador. La carpeta que empaqueta queda en _build/windows/Aediles:
#   bin/     aediles.exe y las bibliotecas que necesita
#   lib/     lectores de imágenes de gdk-pixbuf
#   share/   esquemas, traducciones, iconos, licencias y las fuentes de GNOME (src/fonts.rs)
# GTK y GLib encuentran lib/ y share/ a partir de la carpeta de sus bibliotecas.
set -euo pipefail
cd "$(dirname "$0")/.."

APP_ID=com.jamonete.Aediles
PACKAGES=(gcc rust pkgconf glib2 gtk4 libadwaita librsvg webp-pixbuf-loader adwaita-icon-theme python)
OUT=_build/windows/Aediles

deps=false
check=false
for arg in "$@"; do
  case "$arg" in
    --deps) deps=true ;;
    --check) check=true ;;
    -h|--help) sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "opción desconocida: $arg (ver --help)" >&2; exit 2 ;;
  esac
done
step() { printf '\n== %s\n' "$*"; }
fail() { echo "error: $*" >&2; exit 1; }

[ "${MSYSTEM:-}" = UCRT64 ] || fail "ejecútalo en la consola UCRT64 de MSYS2"
if $deps; then
  step "Dependencias"
  pacman -S --needed --noconfirm gettext "${PACKAGES[@]/#/$MINGW_PACKAGE_PREFIX-}"
fi
for package in "${PACKAGES[@]}"; do
  pacman -Qq "$MINGW_PACKAGE_PREFIX-$package" >/dev/null 2>&1 || fail "falta $package: usa --deps"
done
command -v msgfmt >/dev/null || fail "falta gettext: usa --deps"
version="$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version = "\(.*\)"$/\1/p}' Cargo.toml)"

iscc="${ISCC:-}"
for candidate in "$(cygpath -u "${PROGRAMFILES:-C:/Program Files}") (x86)/Inno Setup 6/ISCC.exe" \
    "$(cygpath -u "${LOCALAPPDATA:-C:/}")/Programs/Inno Setup 6/ISCC.exe"; do
  [ -z "$iscc" ] && [ -f "$candidate" ] && iscc="$candidate"
done
[ -n "$iscc" ] || fail "no encuentro Inno Setup 6 (ISCC.exe): indica su ruta en ISCC"

if $check; then
  step "Pruebas"
  cargo test --workspace --locked
fi

step "Compilación"
cargo build --release --locked -p aediles

step "Paquete"
rm -rf "$OUT"
mkdir -p "$OUT"/{bin,lib,share/glib-2.0/schemas,share/icons/hicolor,share/fonts/adwaita,share/licenses/aediles}
cp target/release/aediles.exe "$OUT/bin/"
# El bus de sesión, para no abrir la aplicación dos veces, y los auxiliares de GLib
cp "$MINGW_PREFIX"/bin/{gdbus,gspawn-win64-helper,gspawn-win64-helper-console}.exe "$OUT/bin/"
cp -r "$MINGW_PREFIX/lib/gdk-pixbuf-2.0" "$OUT/lib/"
find "$OUT/lib" -name '*.a' -delete

# Las bibliotecas de MSYS2 que usan esos ficheros (ldd da también las de las bibliotecas)
mapfile -t dlls < <(find "$OUT" -name '*.exe' -o -name '*.dll' | xargs -d '\n' -n1 ldd |
  awk '{print $3}' | grep -i "^$MINGW_PREFIX/bin/" | sort -u)
cp "${dlls[@]}" "$OUT/bin/"
# Con la licencia de los paquetes de donde salen
pacman -Qqo "${dlls[@]}" | sort -u | while read -r package; do
  for dir in "$MINGW_PREFIX/share/licenses/${package#"$MINGW_PACKAGE_PREFIX"-}"; do
    if [ -d "$dir" ]; then cp -r "$dir" "$OUT/share/licenses/"; fi
  done
done
cp COPYING "$OUT/share/licenses/aediles/"
# Y el inventario de las bibliotecas de Rust que van dentro del ejecutable, con sus textos
python3 build-aux/third-party-licenses.py --text windows data/third-party-licenses.json \
  "$OUT/share/licenses/aediles/THIRD-PARTY-LICENSES.txt"

cp "$MINGW_PREFIX"/share/glib-2.0/schemas/org.gtk.gtk4.*.xml "data/$APP_ID.gschema.xml" "$OUT/share/glib-2.0/schemas/"
glib-compile-schemas --strict "$OUT/share/glib-2.0/schemas"

for po in po/*.po; do
  lang="$(basename "$po" .po)"
  mkdir -p "$OUT/share/locale/$lang/LC_MESSAGES"
  msgfmt --check -o "$OUT/share/locale/$lang/LC_MESSAGES/aediles.mo" "$po"
  for domain in glib20 gtk40 libadwaita gdk-pixbuf; do
    mo="$MINGW_PREFIX/share/locale/$lang/LC_MESSAGES/$domain.mo"
    if [ -f "$mo" ]; then cp "$mo" "$OUT/share/locale/$lang/LC_MESSAGES/"; fi
  done
done

cp -r "$MINGW_PREFIX/share/icons/Adwaita" "$OUT/share/icons/"
cp "$MINGW_PREFIX/share/icons/hicolor/index.theme" "$OUT/share/icons/hicolor/"
cp -r data/icons/hicolor/{scalable,symbolic,32x32} "$OUT/share/icons/hicolor/"
cp data/windows/fonts/* "$OUT/share/fonts/adwaita/"
echo "$OUT ($(du -sh "$OUT" | cut -f1), ${#dlls[@]} bibliotecas)"

step "Instalador"
mkdir -p dist
# Las opciones de ISCC empiezan por «/»: que MSYS2 no las tome por rutas
MSYS2_ARG_CONV_EXCL='*' "$iscc" /Q "/DAppVersion=$version" 'build-aux\windows-installer.iss'
installer="dist/aediles-$version-setup.exe"
echo "$PWD/$installer ($(du -h "$installer" | cut -f1))"
sha256sum "$installer" | sed 's/ .*//; s/^/SHA-256: /'
