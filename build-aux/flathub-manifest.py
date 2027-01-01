#!/usr/bin/env python3
"""Genera el manifiesto para Flathub a partir del de desarrollo (com.jamonete.Aediles.json).

Flathub no compila una carpeta local: necesita la fuente en git, fijada por etiqueta y commit.
Este guion copia el manifiesto y cambia la carpeta por el repositorio (en la etiqueta de la
versión, con su commit). Deja en la carpeta de salida lo que va en
el repositorio de la aplicación en Flathub: el manifiesto y cargo-sources.json.

Uso: build-aux/flathub-manifest.py [--tag ETIQUETA] [--url URL] CARPETA
  --tag   etiqueta de la versión (por defecto desktop-vX.Y.Z con la versión de meson.build);
          tiene que existir en este repositorio
  --url   repositorio git (por defecto el <url type="vcs-browser"> del metainfo, con .git)
"""
import argparse
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

DESKTOP = Path(__file__).resolve().parent.parent
APP_ID = 'com.jamonete.Aediles'


def default_tag() -> str:
    version = re.search(r"version:\s*'([^']+)'", (DESKTOP / 'meson.build').read_text())
    if not version:
        sys.exit('No encuentro la versión en meson.build')
    return f'desktop-v{version.group(1)}'


def default_url() -> str:
    metainfo = (DESKTOP / 'data' / f'{APP_ID}.metainfo.xml.in').read_text()
    url = re.search(r'<url type="vcs-browser">([^<]+)</url>', metainfo)
    if not url:
        sys.exit('El metainfo no tiene <url type="vcs-browser">')
    return url.group(1).rstrip('/') + '.git'


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--tag', default=default_tag())
    parser.add_argument('--url', default=default_url())
    parser.add_argument('out', type=Path)
    args = parser.parse_args()

    commit = subprocess.run(['git', 'rev-parse', '--verify', '--quiet', f'refs/tags/{args.tag}^{{commit}}'],
                            cwd=DESKTOP, capture_output=True, text=True).stdout.strip()
    if not commit:
        sys.exit(f'No existe la etiqueta {args.tag} (créala con build-aux/bump-version.sh y git tag)')
    top = subprocess.run(['git', 'rev-parse', '--show-toplevel'], cwd=DESKTOP, capture_output=True, text=True,
                         check=True).stdout.strip()
    subdir = DESKTOP.relative_to(Path(top).resolve()).as_posix()

    manifest = json.loads((DESKTOP / f'{APP_ID}.json').read_text())
    (module,) = [m for m in manifest['modules'] if m['name'] == 'aediles']
    module['sources'] = [
        {
            'type': 'git',
            'url': args.url,
            'tag': args.tag,
            'commit': commit,
            # flatpak-external-data-checker (el robot de Flathub) propone las versiones nuevas
            'x-checker-data': {'type': 'git', 'tag-pattern': r'^desktop-v([\d.]+)$'},
        },
        'cargo-sources.json',
    ]
    # Solo si la aplicación no está en la raíz de su repositorio
    if subdir != '.':
        module['subdir'] = subdir

    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / f'{APP_ID}.json').write_text(json.dumps(manifest, indent=4, ensure_ascii=False) + '\n')
    shutil.copyfile(DESKTOP / 'cargo-sources.json', args.out / 'cargo-sources.json')
    print(f'{args.out / (APP_ID + ".json")}: {args.url} {args.tag} ({commit[:12]})' + (f', subcarpeta {subdir}' if subdir != '.' else ''))


if __name__ == '__main__':
    main()
