//! Configuración de compilación.

pub const APP_ID: &str = "com.jamonete.Aediles";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GETTEXT_PACKAGE: &str = "aediles";
pub const RESOURCE_BASE: &str = "/com/jamonete/Aediles";

/// Directorio de traducciones; Meson pasa el prefijo de instalación por el entorno.
const LOCALEDIR: &str = match option_env!("AEDILES_LOCALEDIR") {
    Some(dir) => dir,
    None => "/usr/share/locale",
};

/// Letra de ancho fijo: la que elige el sistema en Linux y, en Windows, la que lleva el paquete.
pub const MONOSPACE: &str = if cfg!(windows) { "Adwaita Mono" } else { "monospace" };

/// La carpeta `share` que se instala con la aplicación en Windows, junto a la `bin` del ejecutable
/// (build-aux/build-windows.sh): allí no hay un prefijo fijo como en Linux.
#[cfg(windows)]
pub fn share_dir() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.parent()?.join("share");
    dir.is_dir().then_some(dir)
}

/// Directorio de traducciones al ejecutar. En desarrollo, AEDILES_LOCALEDIR permite probarlas sin
/// instalar.
pub fn locale_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("AEDILES_LOCALEDIR") {
        return dir.into();
    }
    #[cfg(windows)]
    if let Some(share) = share_dir() {
        return share.join("locale");
    }
    LOCALEDIR.into()
}

/// Esquema de GSettings compilado por `build.rs`, para ejecutar sin instalar.
pub const DEV_SCHEMA_DIR: &str = env!("AEDILES_SCHEMA_DIR");

/// Servidor que se propone la primera vez (el de desarrollo en compilaciones de depuración).
pub const DEFAULT_SERVER: &str = if cfg!(debug_assertions) { "http://localhost:8000" } else { "" };
