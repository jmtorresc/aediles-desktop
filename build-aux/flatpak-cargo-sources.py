#!/usr/bin/env python3
"""Genera cargo-sources.json (fuentes de flatpak-builder) a partir de Cargo.lock.

El manifiesto compila sin red: cada crate se descarga antes de compilar desde static.crates.io,
comprobado con la suma de Cargo.lock, y Cargo lo usa como fuente local (vendored). Hay que
volver a generarlo cada vez que cambie Cargo.lock (build-aux/check.sh lo comprueba).

Uso: build-aux/flatpak-cargo-sources.py [Cargo.lock] [cargo-sources.json]
"""
import json
import sys
import tomllib

CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"


def main() -> int:
    lock_path = sys.argv[1] if len(sys.argv) > 1 else "Cargo.lock"
    out_path = sys.argv[2] if len(sys.argv) > 2 else "cargo-sources.json"
    with open(lock_path, "rb") as f:
        lock = tomllib.load(f)
    sources = []
    for package in lock.get("package", []):
        source = package.get("source")
        if source is None:  # crates del propio workspace
            continue
        if source != CRATES_IO:
            print(f"origen no admitido: {package['name']} {source}", file=sys.stderr)
            return 1
        name, version, checksum = package["name"], package["version"], package["checksum"]
        dest = f"cargo/vendor/{name}-{version}"
        sources.append({
            "type": "archive",
            "archive-type": "tar-gzip",
            "url": f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
            "sha256": checksum,
            "dest": dest,
        })
        sources.append({
            "type": "inline",
            "contents": json.dumps({"package": checksum, "files": {}}),
            "dest": dest,
            "dest-filename": ".cargo-checksum.json",
        })
    sources.append({
        "type": "inline",
        "contents": '[source.vendored-sources]\ndirectory = "cargo/vendor"\n\n'
                    '[source.crates-io]\nreplace-with = "vendored-sources"\n',
        "dest": "cargo",
        "dest-filename": "config.toml",
    })
    with open(out_path, "w") as f:
        json.dump(sources, f, indent=2)
        f.write("\n")
    print(f"{out_path}: {len(sources) // 2} crates")
    return 0


if __name__ == "__main__":
    sys.exit(main())
