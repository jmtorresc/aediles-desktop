# Aediles para GNOME

Aplicación de escritorio de Aediles: Rust, GTK 4 y libadwaita, empaquetada en Flatpak. Sigue las [guías de interfaz de GNOME](https://developer.gnome.org/hig/) (ver docs/diseno.md) y trabaja **sin conexión**: guarda una copia de los tableros y una cola de cambios pendientes que se envía al volver la red.

Aediles es un gestor de tareas en tableros, para una persona o un equipo. Tiene tres aplicaciones, las tres software libre: [Android](https://github.com/jmtorresc/aediles-android), [GNOME y Windows](https://github.com/jmtorresc/aediles-desktop) y [web](https://github.com/jmtorresc/aediles-web). Todas se conectan a un servidor de Aediles, cuyo código no es público.

Este es uno de los cuatro repositorios de Aediles: el del servidor (API, despliegue y documentación, no público) y uno por aplicación. Para desarrollar, este se clona dentro del repositorio del servidor con el nombre `Desktop`, junto a `Web` y `Android`. Las rutas `docs/…`, `Api/…`, `Web/…` y `Android/…` que aparecen en este documento y en los comentarios del código se refieren a esa disposición: `docs/` y `Api/` son del servidor, y las otras dos, de las demás aplicaciones. Los cambios de esta aplicación se confirman, se etiquetan (`desktop-vX.Y.Z`) y se suben aquí.

## Organización

| Carpeta | Contenido |
|---|---|
| `core/` | `aediles-core`, sin GTK y con sus pruebas: modelo, réplica y cola de operaciones (`replica.rs`), SQLite (`store.rs`), API (`api.rs`), OAuth con PKCE y escucha *loopback* (`auth.rs`), tiempo real de Reverb (`realtime.rs`), planificador (`planner.rs`), campos personalizados (`fields.rs`), índices fraccionarios y Markdown a marcado de Pango |
| `src/session.rs` | une la réplica con la red: envía la cola, sincroniza, reintenta con espera creciente y avisa a las vistas |
| `src/window.rs`, `src/widgets/` | interfaz: barra lateral, tablero, tarjeta, campos personalizados, bandeja, planificador, búsqueda, avisos, importación (Trello, Aediles y CSV), automatizaciones, preferencias y diálogos |
| `src/secrets.rs` | la sesión en el llavero (`oo7`: Secret Service o portal de secretos; en Windows, el Administrador de credenciales) |
| `src/fonts.rs` | en Windows, las fuentes de GNOME que lleva el paquete |
| `src/search_provider.rs`, `src/background.rs`, `src/portals.rs` | integración con GNOME: proveedor de búsqueda de GNOME Shell, segundo plano, inicio con la sesión y atajo global (portales por D-Bus con `gio`) |
| `src/release_notes.rs` | sección **Novedades** de *Acerca de*, desde el metainfo |
| `data/` | escritorio, metainfo, esquema de GSettings, iconos y recursos (`style.css`, iconos simbólicos, atajos) |
| `po/` | traducciones (textos fuente en inglés, como en GNOME; `es.po` completo) |
| `build-aux/` | comprobaciones, versión, fuentes de Cargo para Flatpak, inventario de licencias de terceros y los guiones que construyen el Flatpak y el instalador de Windows |

La lógica de sincronización es la de la web (docs/sincronizacion.md): cada acción se aplica al momento en la réplica, se encola y se envía por `/sync/ops`; los cambios de los demás llegan por el canal privado del usuario en Reverb y por `/sync`; mientras una entidad tiene cambios propios pendientes, los del servidor se aplazan. Al iniciar sesión se descargan todos los tableros abiertos para tenerlos sin conexión.

## Desarrollo

Hacen falta Rust, GTK ≥ 4.20 y libadwaita ≥ 1.8 con sus cabeceras, y la API en marcha (`docker compose up -d` en el repositorio del servidor). `build.rs` compila los recursos y el esquema de GSettings, así que basta con:

```bash
cargo run
```

En las compilaciones de depuración la dirección del servidor propuesta es `http://localhost:8000`. Fuera del propio equipo solo se aceptan direcciones `https`. La aplicación obtiene de `GET /api/v1/config` el cliente OAuth público y la configuración del tiempo real, así que no necesita nada más.

Para probar la traducción sin instalar:

```bash
mkdir -p /tmp/aediles-locale/es/LC_MESSAGES && msgfmt po/es.po -o /tmp/aediles-locale/es/LC_MESSAGES/aediles.mo
AEDILES_LOCALEDIR=/tmp/aediles-locale LANGUAGE=es cargo run
```

Antes de integrar un cambio:

```bash
build-aux/check.sh
```

Comprueba formato, Clippy (también con GTK 4.24 y libadwaita 1.10), pruebas, que todos los textos estén traducidos (con `meson setup _build` hecho), los ficheros de escritorio y metainfo, y que `cargo-sources.json` y el inventario de licencias de terceros estén al día. Con `--audit` busca además vulnerabilidades en las dependencias.

## Integración con GNOME

### Búsqueda desde la vista general

Al escribir en la vista general de GNOME Shell aparecen hasta seis resultados de Aediles: primero los tableros (con su espacio de trabajo) y después las tarjetas abiertas, como «título · #n» con «tablero › lista» (o «Bandeja de entrada») debajo. La búsqueda es la de la aplicación, con la misma sintaxis de filtros (docs/busqueda.md): `vence:hoy`, `etiqueta:urgente`, `#42`… Se hace en la réplica local, así que funciona sin conexión; sin sesión iniciada no hay resultados.

- Pulsar un resultado abre la ventana en la tarjeta o el tablero. Pulsar el icono de Aediles junto a los resultados abre la búsqueda de la aplicación con ese texto.
- Es el objeto `org.gnome.Shell.SearchProvider2` en `/com/jamonete/Aediles/SearchProvider`, en la propia conexión de la aplicación, y `data/com.jamonete.Aediles.search-provider.ini`, que Meson instala en `share/gnome-shell/search-providers/` y Flatpak exporta solo (no hace falta ningún permiso).
- Si la aplicación no estaba abierta, GNOME Shell la arranca por D-Bus solo para buscar: no abre ventana, lee la réplica guardada y termina sola 30 segundos después de la última búsqueda (salvo que esté en segundo plano). En GNOME Shell se puede desactivar en Configuración › Buscar.

Para probarlo sin GNOME Shell, con la aplicación abierta o no:

```bash
gdbus call --session --dest com.jamonete.Aediles --object-path /com/jamonete/Aediles/SearchProvider \
  --method org.gnome.Shell.SearchProvider2.GetInitialResultSet "['demo', 'vence:hoy']"
gdbus call --session --dest com.jamonete.Aediles --object-path /com/jamonete/Aediles/SearchProvider \
  --method org.gnome.Shell.SearchProvider2.GetResultMetas "['card:ID']"
```

### Captura rápida a la bandeja

**Añadir a la bandeja** es un diálogo pequeño con el título y una descripción opcional (Intro en el título o Ctrl+Intro en la descripción añaden). Con la ventana abierta aparece sobre ella; si no, como ventana aparte, sin abrir la principal. Funciona sin conexión: la tarjeta entra en la cola y se envía al volver la red.

- Desde el menú del icono de Aediles en el dock o la cuadrícula de aplicaciones: **Nueva tarjeta en la bandeja** (acción `capture` del `.desktop`, que llega por D-Bus a la acción `app.capture`).
- Desde la terminal: `aediles --capture` (en Flatpak, `flatpak run com.jamonete.Aediles --capture`). Sirve también para un atajo propio en Configuración › Teclado › Atajos personalizados.
- Con un **atajo global**, si la aplicación sigue en segundo plano: Preferencias › Avisos › **Atajo global para añadir a la bandeja**. Usa el portal `org.freedesktop.portal.GlobalShortcuts` (GNOME 48 o posterior): al activarlo, el sistema pregunta qué teclas usar (propone Ctrl+Alt+A). Si el sistema no tiene el portal, la preferencia queda desactivada y explica las alternativas anteriores; si lo tiene pero no registra el atajo, el interruptor vuelve atrás con un aviso. El portal identifica la aplicación por su id: en Flatpak siempre; sin empaquetar, solo si se abrió desde GNOME Shell.

Si la aplicación no estaba abierta, tras añadir espera a que se envíe la tarjeta (como mucho 10 segundos; sin conexión queda en la cola guardada) y termina. Sin sesión iniciada, abre la ventana para iniciarla y después muestra el diálogo.

### Segundo plano y avisos con la ventana cerrada

En Preferencias › Avisos › **En segundo plano** (las dos desactivadas por defecto):

- **Seguir en segundo plano al cerrar la ventana**: al cerrar la ventana, Aediles sigue abierto con la conexión de tiempo real y la sincronización, y los avisos (menciones, comentarios, asignaciones, vencimientos) llegan como notificaciones del sistema. Pulsar una abre la ventana en esa tarjeta. Al activarla se pide permiso con el portal `org.freedesktop.portal.Background` (`RequestBackground` con el motivo); si el sistema lo niega, el interruptor vuelve atrás y lo explica (si el portal falla o no está, se sigue sin él). Mientras tanto, en Flatpak, la aplicación aparece en **Aplicaciones en segundo plano** del menú del sistema, desde donde también se puede cerrar. Ctrl+Q cierra del todo.
- **Iniciar al iniciar sesión**: arranca en segundo plano, sin ventana, con `aediles --background`. En Flatpak lo registra el mismo portal (`autostart` y la orden); fuera de Flatpak, se escribe `~/.config/autostart/com.jamonete.Aediles.desktop`.

Con la ventana cerrada, la ventana solo se oculta: se cierran sus diálogos, se suelta la vista abierta (para no aparecer como presente en el tablero) y se vuelve a construir al mostrarla. La ventana oculta retiene la aplicación (`GtkApplication` sigue mientras tenga ventanas). Al cerrar sesión, si la sesión caduca o al desactivar la preferencia, la ventana se destruye y la aplicación termina, no sin antes acabar de escribir en el llavero (una rotación de tokens a medias revocaría la sesión). No hay icono en la bandeja del sistema: GNOME no la tiene.

## Flatpak

El manifiesto compila **sin red**: `flatpak-builder` descarga antes cada crate de `cargo-sources.json`. `build-aux/build-flatpak.sh` lo hace todo:
- comprueba el runtime;
- regenera `cargo-sources.json` si cambió `Cargo.lock`;
- compila;
- deja un paquete instalable en un solo fichero, `dist/aediles-VERSIÓN.flatpak`, que se instala en otro equipo con `flatpak install --user`.

```bash
build-aux/build-flatpak.sh --run
```

Sus opciones son `--install` (lo instala para el usuario), `--run` (lo instala y lo abre), `--deps` (instala desde Flathub el runtime y el SDK que falten) y `--clean` (empieza de cero). Lo mismo, a mano:

```bash
flatpak-builder --user --install --force-clean _build/flatpak com.jamonete.Aediles.json
```

La aplicación no está en Flathub: se publica en un repositorio Flatpak propio, `flatpak.jamonete.com`, firmado y con acceso por enlace personal. `./build-and-publish.sh` pone al día `cargo-sources.json`, compila, firma y sube la versión (con `--no-deploy`, sin subirla); necesita el proyecto de ese repositorio en `~/Proyectos/flatpak.jamonete.com` o en la carpeta de `FLATPAK_REPO_DIR`. Quien tiene el repositorio añadido la recibe con `flatpak update` o GNOME Software; los pasos están en docs/publicacion.md. Las capturas del metainfo están en `data/screenshots/` y se hacen con datos ficticios (docs/publicacion.md).

Permisos del *sandbox*: red, Wayland (X11 de reserva), DRI e IPC. Nada del sistema de ficheros: adjuntar y guardar pasan por el portal de ficheros, el navegador por el portal OpenURI, las notificaciones por su portal, la sesión por el portal de secretos, y el segundo plano, el inicio con la sesión y el atajo global por los suyos.

## Windows

La misma aplicación, con GTK y libadwaita de [MSYS2](https://www.msys2.org) (UCRT64), en un instalador de [Inno Setup 6](https://jrsoftware.org/isinfo.php) para Windows 10 o posterior de 64 bits. Se instala sin permisos de administrador (o para todo el equipo, si se elige) y una versión nueva se instala encima de la anterior.

Se construye en Windows, en la consola «UCRT64» de MSYS2 y desde esta carpeta. `--deps` instala lo que falte y `--check` pasa antes las pruebas:

```bash
build-aux/build-windows.sh --deps --check
```

Deja `dist/aediles-VERSIÓN-setup.exe`. No está firmado: Windows avisa al abrirlo («Windows protegió su PC» → Más información → Ejecutar de todas formas). Para quitar ese aviso hace falta un certificado de firma de código.

Qué cambia respecto a Linux:

- **Fuentes**: las de GNOME, Adwaita Sans y Adwaita Mono (`data/windows/fonts`, las del runtime de GNOME 51, con licencia OFL), cargadas solo para la aplicación. Los emoji son los de Windows, que no tiene los de banderas.
- **Sesión**: en el Administrador de credenciales, repartida en varias porque cada una admite 2560 bytes.
- **Datos**: `%LOCALAPPDATA%\aediles`, y las portadas y los adjuntos abiertos, en la caché del sistema (`INetCache\aediles`); los ajustes, en el registro (`HKCU\Software\GSettings`). Al desinstalar no se borran; al cerrar sesión, sí se borra la copia de los tableros.
- **Iniciar al iniciar sesión**: en `HKCU\…\CurrentVersion\Run`; lo quita el desinstalador. No hay atajo global ni búsqueda desde el sistema.
- **Avisos**: son las notificaciones de Windows, pero pulsarlas no abre la tarjeta: GLib aún no lo admite allí.
- **Adjuntos**: no se abren desde la aplicación los tipos que Windows ejecutaría (`.exe`, `.js`, `.lnk`…), solo se guardan, y todos llevan la marca de descargados de Internet.
- **TLS**: con Schannel y los certificados de Windows.

## Seguridad

- **Inicio de sesión** con OAuth 2 (Authorization Code + PKCE S256) en el navegador del sistema; la aplicación nunca ve la contraseña. La respuesta vuelve a una escucha en `127.0.0.1` con puerto aleatorio que solo acepta la respuesta con el `state` esperado, sirve una página sin scripts (CSP `default-src 'none'`) y se cierra (RFC 8252). Caduca a los 5 minutos.
- **Tokens** solo en el llavero. Se renuevan de uno en uno porque el servidor rota el *refresh token* y revoca la sesión si ve uno reutilizado. Nunca aparecen en los registros (`Debug` los oculta).
- **Datos locales** en `~/.var/app/com.jamonete.Aediles/data/aediles/replica.db`, con permisos `0600` y `secure_delete`. Se borran al cerrar sesión o al entrar con otra cuenta, y se purgan los tableros a los que se pierde el acceso, con sus cambios pendientes.
- **Contenido**: el Markdown se convierte a marcado de Pango escapando todo, sin HTML y con enlaces solo `http`, `https` y `mailto`. Las descargas solo se hacen del propio servidor.
- **TLS** con el OpenSSL y los certificados del sistema (los del runtime de GNOME en Flatpak, actualizados con él), con la verificación siempre activa.

## Publicar una versión

Las novedades de cada versión se escriben una sola vez, en `<releases>` de [data/com.jamonete.Aediles.metainfo.xml.in](data/com.jamonete.Aediles.metainfo.xml.in) (la más reciente primero). De ahí las toman GNOME Software y la sección **Novedades** del diálogo *Acerca de*, que muestra el historial completo.

1. Añade un `<release version="X.Y.Z" date="AAAA-MM-DD">` con su descripción al principio de `<releases>`.
2. Sube la versión con `build-aux/bump-version.sh X.Y.Z`: cambia `Cargo.toml`, `Cargo.lock`, `meson.build`, `cargo-sources.json` y la etiqueta de las URL de las capturas, y avisa si falta el paso 1.
3. Actualiza las traducciones (`meson compile -C _build aediles-update-po`) y traduce los textos nuevos.
4. `build-aux/check.sh`, y commit, etiqueta y subida en este repositorio:

```bash
git tag -a desktop-vX.Y.Z -m "Aediles para GNOME y Windows X.Y.Z"
git push origin main desktop-vX.Y.Z
```

5. Publica en `flatpak.jamonete.com` con `./build-and-publish.sh` (docs/publicacion.md).

## Licencia

© 2026 Jaime Torres. Software libre bajo la [GPL-3.0-or-later](LICENSE): puedes usarlo, estudiarlo, modificarlo y redistribuirlo en los términos de esa licencia, sin ninguna garantía.

Las bibliotecas que usa y sus licencias están en la propia aplicación (**Acerca de → Legal**) y en [`data/third-party-licenses.json`](data/third-party-licenses.json). Las fuentes Adwaita que lleva el instalador de Windows tienen la suya en [`data/windows/fonts/LICENSE`](data/windows/fonts/LICENSE).

El nombre «Aediles» y su logotipo no se pueden usar en versiones modificadas.
