//! Compila el GResource y, para ejecutar sin instalar (`cargo run`), el esquema de GSettings. En
//! Windows, además, el icono y los datos de versión del ejecutable.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    glib_build_tools::compile_resources(
        &["data/resources"],
        "data/resources/resources.gresource.xml",
        "aediles.gresource",
    );

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let schema_dir = out_dir.join("schemas");
    std::fs::create_dir_all(&schema_dir).expect("create the schema directory");
    std::fs::copy("data/com.jamonete.Aediles.gschema.xml", schema_dir.join("com.jamonete.Aediles.gschema.xml"))
        .expect("copy the schema");
    let status = Command::new("glib-compile-schemas")
        .arg("--strict")
        .arg(&schema_dir)
        .status()
        .expect("glib-compile-schemas must be installed");
    assert!(status.success(), "glib-compile-schemas failed");
    println!("cargo:rustc-env=AEDILES_SCHEMA_DIR={}", schema_dir.display());
    println!("cargo:rerun-if-changed=data/com.jamonete.Aediles.gschema.xml");
    println!("cargo:rerun-if-changed=data/com.jamonete.Aediles.metainfo.xml.in");
    println!("cargo:rerun-if-changed=data/third-party-licenses.json");
    println!("cargo:rerun-if-changed=data/icons");
    println!("cargo:rerun-if-env-changed=AEDILES_LOCALEDIR");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources(&out_dir);
    }
}

/// Icono e información de versión de aediles.exe, con el `windres` de MinGW.
fn windows_resources(out_dir: &std::path::Path) {
    let icon = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"))
        .join("data/windows/aediles.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let version = std::env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION");
    let numbers = format!("{},0", version.split('-').next().unwrap_or_default().replace('.', ","));
    let icon = icon.display().to_string().replace('\\', "/");
    let script = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Jaime Torres"
      VALUE "FileDescription", "Aediles"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "aediles"
      VALUE "LegalCopyright", "GPL-3.0-or-later"
      VALUE "OriginalFilename", "aediles.exe"
      VALUE "ProductName", "Aediles"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    );
    let (source, object) = (out_dir.join("aediles.rc"), out_dir.join("aediles-resources.o"));
    std::fs::write(&source, script).expect("write the resource script");
    let status = Command::new("windres")
        .args(["--codepage=65001", "--output-format=coff", "--input"])
        .arg(&source)
        .arg("--output")
        .arg(&object)
        .status()
        .expect("windres (MinGW binutils) must be installed");
    assert!(status.success(), "windres failed");
    println!("cargo:rustc-link-arg-bins={}", object.display());
}
