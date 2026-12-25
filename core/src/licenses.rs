//! Bibliotecas de terceros que van con la aplicación y sus licencias: lectura del inventario que
//! genera `build-aux/third-party-licenses.py` (`data/third-party-licenses.json`).

use serde::Deserialize;

/// Plataforma de esta compilación, como la nombra el inventario.
pub const PLATFORM: &str = if cfg!(windows) { "windows" } else { "linux" };

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Inventory {
    /// Lo que no es un crate: las bibliotecas del sistema y lo que va compilado dentro.
    pub system: Vec<SystemLibrary>,
    pub libraries: Vec<Library>,
    /// Textos de licencia y avisos de copyright, cada uno una sola vez.
    pub texts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SystemLibrary {
    pub name: String,
    /// Expresión SPDX (`blessing` es el dominio público de SQLite).
    pub license: String,
    /// Dónde está su código fuente.
    pub source: String,
    pub platforms: Vec<String>,
    /// Compilada dentro del ejecutable; si no, es una biblioteca aparte que se puede sustituir.
    pub bundled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Library {
    pub name: String,
    pub version: String,
    pub license: String,
    pub source: String,
    pub platforms: Vec<String>,
    pub files: Vec<LicenseFile>,
}

/// Un fichero de licencia o de avisos de una biblioteca: su nombre y la posición de su texto.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LicenseFile {
    pub file: String,
    pub text: usize,
}

/// Bibliotecas con la misma licencia.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group<'a> {
    pub license: &'a str,
    pub libraries: Vec<&'a Library>,
}

impl Inventory {
    pub fn parse(json: &str) -> Result<Inventory, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Las bibliotecas aparte (no compiladas dentro) de una plataforma.
    pub fn shared(&self, platform: &str) -> Vec<&SystemLibrary> {
        self.system.iter().filter(|l| !l.bundled && l.platforms.iter().any(|p| p == platform)).collect()
    }

    /// Lo que va compilado dentro y no es un crate (SQLite, la biblioteca estándar de Rust).
    pub fn bundled(&self, platform: &str) -> Vec<&SystemLibrary> {
        self.system.iter().filter(|l| l.bundled && l.platforms.iter().any(|p| p == platform)).collect()
    }

    /// Las bibliotecas de una plataforma agrupadas por licencia: primero los grupos más
    /// numerosos y, a igualdad, por orden alfabético; dentro, en el orden del inventario (por nombre).
    pub fn groups(&self, platform: &str) -> Vec<Group<'_>> {
        let mut groups: Vec<Group<'_>> = Vec::new();
        for library in self.libraries.iter().filter(|l| l.platforms.iter().any(|p| p == platform)) {
            match groups.iter_mut().find(|g| g.license == library.license) {
                Some(group) => group.libraries.push(library),
                None => groups.push(Group { license: &library.license, libraries: vec![library] }),
            }
        }
        groups.sort_by(|a, b| b.libraries.len().cmp(&a.libraries.len()).then(a.license.cmp(b.license)));
        groups
    }

    /// Los ficheros de licencia de una biblioteca, con su texto.
    pub fn texts_of<'a>(&'a self, library: &'a Library) -> Vec<(&'a str, &'a str)> {
        library
            .files
            .iter()
            .filter_map(|f| self.texts.get(f.text).map(|text| (f.file.as_str(), text.as_str())))
            .collect()
    }
}

/// Si una biblioteca casa con lo que se busca: por su nombre o por su licencia, sin distinguir
/// mayúsculas. Una búsqueda vacía casa con todas.
pub fn matches(query: &str, name: &str, license: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty() || name.to_lowercase().contains(&query) || license.to_lowercase().contains(&query)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Inventory {
        Inventory::parse(
            r#"{
            "system": [
                {"name": "GTK", "license": "LGPL-2.1-or-later", "source": "https://gitlab.gnome.org/GNOME/gtk",
                 "platforms": ["linux", "windows"], "bundled": false},
                {"name": "OpenSSL", "license": "Apache-2.0", "source": "https://github.com/openssl/openssl",
                 "platforms": ["linux"], "bundled": false},
                {"name": "SQLite", "license": "blessing", "source": "https://sqlite.org/src",
                 "platforms": ["linux", "windows"], "bundled": true}
            ],
            "libraries": [
                {"name": "anyhow", "version": "1.0.0", "license": "Apache-2.0 OR MIT", "source": "https://e.org/anyhow",
                 "platforms": ["linux", "windows"], "files": [{"file": "LICENSE-APACHE", "text": 0}, {"file": "LICENSE-MIT", "text": 1}]},
                {"name": "oo7", "version": "0.7.0", "license": "MIT", "source": "https://e.org/oo7",
                 "platforms": ["linux"], "files": [{"file": "LICENSE", "text": 2}]},
                {"name": "serde", "version": "1.0.0", "license": "Apache-2.0 OR MIT", "source": "https://e.org/serde",
                 "platforms": ["linux", "windows"], "files": [{"file": "LICENSE-APACHE", "text": 0}]},
                {"name": "windows-sys", "version": "0.61.0", "license": "MIT", "source": "https://e.org/windows",
                 "platforms": ["windows"], "files": [{"file": "license-mit", "text": 9}]}
            ],
            "texts": ["Apache License", "MIT de anyhow", "MIT de oo7"]
        }"#,
        )
        .unwrap()
    }

    #[test]
    fn groups_the_libraries_of_each_platform_by_license() {
        let inventory = sample();
        let linux = inventory.groups("linux");
        let summary: Vec<(&str, Vec<&str>)> =
            linux.iter().map(|g| (g.license, g.libraries.iter().map(|l| l.name.as_str()).collect())).collect();
        assert_eq!(summary, [("Apache-2.0 OR MIT", vec!["anyhow", "serde"]), ("MIT", vec!["oo7"])]);
        // En Windows no está el llavero de Linux, y sí lo suyo
        let windows = inventory.groups("windows");
        assert_eq!(windows[1].libraries.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["windows-sys"]);
        assert_eq!(inventory.shared("linux").iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["GTK", "OpenSSL"]);
        assert_eq!(inventory.shared("windows").iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["GTK"]);
        assert_eq!(inventory.bundled("windows").iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["SQLite"]);
    }

    #[test]
    fn gives_the_texts_of_a_library_once_each() {
        let inventory = sample();
        let texts = inventory.texts_of(&inventory.libraries[0]);
        assert_eq!(texts, [("LICENSE-APACHE", "Apache License"), ("LICENSE-MIT", "MIT de anyhow")]);
        // El mismo texto de Apache lo comparten las dos
        assert_eq!(inventory.texts_of(&inventory.libraries[2]), [("LICENSE-APACHE", "Apache License")]);
        // Un índice que no existe no rompe nada
        assert!(inventory.texts_of(&inventory.libraries[3]).is_empty());
    }

    #[test]
    fn searches_by_name_or_license() {
        assert!(matches("", "serde", "MIT"));
        assert!(matches(" SER ", "serde", "MIT"));
        assert!(matches("apache", "serde", "Apache-2.0 OR MIT"));
        assert!(!matches("zlib", "serde", "Apache-2.0 OR MIT"));
    }

    /// El inventario que se publica: completo y bien formado.
    #[test]
    fn the_shipped_inventory_has_a_text_for_every_library() {
        let inventory = Inventory::parse(include_str!("../../data/third-party-licenses.json")).unwrap();
        assert!(inventory.libraries.len() > 100);
        for library in &inventory.libraries {
            assert!(!library.license.is_empty() && !library.source.is_empty(), "{}", library.name);
            assert!(!library.files.is_empty(), "{} no trae el texto de su licencia", library.name);
            assert_eq!(inventory.texts_of(library).len(), library.files.len(), "{}", library.name);
            assert!(library.platforms.iter().all(|p| p == "linux" || p == "windows"), "{}", library.name);
        }
        for platform in ["linux", "windows"] {
            assert!(inventory.groups(platform).iter().map(|g| g.libraries.len()).sum::<usize>() > 100);
            // GTK y libadwaita, que son LGPL, con la dirección de su código fuente
            let shared = inventory.shared(platform);
            for name in ["GTK", "libadwaita", "GLib"] {
                let library = shared.iter().find(|l| l.name == name).unwrap_or_else(|| panic!("falta {name}"));
                assert!(library.license.starts_with("LGPL") && library.source.starts_with("https://"));
            }
            assert!(inventory.bundled(platform).iter().any(|l| l.name == "SQLite"));
        }
    }
}
