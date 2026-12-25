#!/usr/bin/env python3
"""Inventario de las bibliotecas de terceros que van en la aplicación, con sus licencias.

Sale de las dependencias reales del binario de publicación (`cargo metadata`, sin las de
desarrollo, las de compilación ni las macros, que no acaban en el binario), para Linux y para
Windows, y de los ficheros de licencia y avisos (LICENSE*, COPYING*, NOTICE*…) que trae cada
biblioteca. Los textos idénticos se guardan una sola vez. No necesita red: lee los crates que
Cargo ya tiene descargados.

Uso:
  third-party-licenses.py [SALIDA.json]
      Genera el inventario (por defecto, data/third-party-licenses.json). Falla si alguna
      biblioteca no tiene una licencia de las admitidas en deny.toml o no se encuentra su texto.
  third-party-licenses.py --text linux|windows INVENTARIO.json SALIDA.txt
      Escribe, a partir del inventario, el fichero de texto que se instala con la aplicación
      (share/licenses/aediles/THIRD-PARTY-LICENSES.txt). No usa Cargo.

build-aux/check.sh comprueba que el inventario guardado corresponde a Cargo.lock.
"""

import hashlib
import json
import os
import re
import subprocess
import sys
import tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# Plataformas para las que se publica y su destino de Rust (en Windows, el de MSYS2 UCRT64)
PLATFORMS = {"linux": "x86_64-unknown-linux-gnu", "windows": "x86_64-pc-windows-gnu"}

# Ficheros de un crate con el texto de su licencia o sus avisos (el NOTICE de Apache-2.0 incluido)
LICENSE_FILE = re.compile(r"^(licen[sc]e|copying|notice|copyright|unlicense)", re.IGNORECASE)

# Lo que no es un crate y también va con la aplicación o se enlaza con ella: no lo conoce Cargo,
# así que se mantiene aquí. `bundled`: compilado dentro del ejecutable; si no, es una biblioteca
# aparte (del entorno de GNOME en Flatpak; un fichero .dll del instalador en Windows).
SYSTEM = [
    ("GTK", "LGPL-2.1-or-later", "https://gitlab.gnome.org/GNOME/gtk", ["linux", "windows"], False),
    ("libadwaita", "LGPL-2.1-or-later", "https://gitlab.gnome.org/GNOME/libadwaita", ["linux", "windows"], False),
    ("GLib", "LGPL-2.1-or-later", "https://gitlab.gnome.org/GNOME/glib", ["linux", "windows"], False),
    ("Pango", "LGPL-2.0-or-later", "https://gitlab.gnome.org/GNOME/pango", ["linux", "windows"], False),
    ("GdkPixbuf", "LGPL-2.1-or-later", "https://gitlab.gnome.org/GNOME/gdk-pixbuf", ["linux", "windows"], False),
    ("Cairo", "LGPL-2.1-only OR MPL-1.1", "https://gitlab.freedesktop.org/cairo/cairo", ["linux", "windows"], False),
    ("Graphene", "MIT", "https://github.com/ebassi/graphene", ["linux", "windows"], False),
    ("HarfBuzz", "MIT-Modern-Variant", "https://github.com/harfbuzz/harfbuzz", ["linux", "windows"], False),
    ("FriBidi", "LGPL-2.1-or-later", "https://github.com/fribidi/fribidi", ["linux", "windows"], False),
    ("GNU gettext (libintl)", "LGPL-2.1-or-later", "https://savannah.gnu.org/projects/gettext", ["windows"], False),
    ("GNU C Library", "LGPL-2.1-or-later", "https://sourceware.org/glibc", ["linux"], False),
    ("OpenSSL", "Apache-2.0", "https://github.com/openssl/openssl", ["linux"], False),
    ("SQLite", "blessing", "https://sqlite.org/src", ["linux", "windows"], True),
    ("Rust standard library", "MIT OR Apache-2.0", "https://github.com/rust-lang/rust", ["linux", "windows"], True),
]

# Texto estándar para la biblioteca que no trae fichero de licencia, con su aviso de copyright
STANDARD = {
    "MIT": """Copyright (c) {holders}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
""",
    "BSD-3-Clause": """Copyright (c) {holders}

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its contributors
   may be used to endorse or promote products derived from this software
   without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
""",
}


def fail(message):
    print(f"third-party-licenses: {message}", file=sys.stderr)
    sys.exit(1)


# ---- Expresiones SPDX ---------------------------------------------------------------------


def tokens(expression):
    """Trozos de una expresión SPDX; la barra de los crates antiguos («MIT/Apache-2.0») es un OR."""
    return re.findall(r"\(|\)|[^\s()]+", expression.replace("/", " OR "))


def parse(expression):
    """Árbol de la expresión: ("OR"|"AND", [ramas]) o el nombre de una licencia (con su WITH)."""
    items = tokens(expression)
    position = 0

    def atom():
        nonlocal position
        if position >= len(items):
            fail(f"licencia incompleta: {expression}")
        token = items[position]
        position += 1
        if token == "(":
            tree = either()
            position += 1
            return tree
        if position + 1 < len(items) and items[position] == "WITH":
            token = f"{token} WITH {items[position + 1]}"
            position += 2
        return token

    def chain(operator, branch):
        nonlocal position
        branches = [branch()]
        while position < len(items) and items[position] == operator:
            position += 1
            branches.append(branch())
        return branches[0] if len(branches) == 1 else (operator, branches)

    def both():
        return chain("AND", atom)

    def either():
        return chain("OR", both)

    return either()


def show(tree, inner=False):
    """La expresión, escrita siempre igual: las alternativas, por orden alfabético."""
    if isinstance(tree, str):
        return tree
    operator, branches = tree
    parts = [show(branch, True) for branch in branches]
    text = f" {operator} ".join(sorted(parts) if operator == "OR" else parts)
    return f"({text})" if inner else text


def allowed(tree, allow):
    if isinstance(tree, str):
        return tree in allow
    operator, branches = tree
    results = [allowed(branch, allow) for branch in branches]
    return any(results) if operator == "OR" else all(results)


def names(tree):
    if isinstance(tree, str):
        return [tree]
    return [name for branch in tree[1] for name in names(branch)]


# ---- Inventario ---------------------------------------------------------------------------


def metadata(target):
    command = ["cargo", "metadata", "--format-version", "1", "--offline", "--locked", "--filter-platform", target]
    result = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        fail(f"cargo metadata ha fallado para {target}:\n{result.stderr}")
    return json.loads(result.stdout)


def linked(data):
    """Los paquetes que acaban en el binario de `aediles`: sus dependencias normales, sin las
    macros (se ejecutan al compilar) ni lo que solo usan ellas."""
    packages = {package["id"]: package for package in data["packages"]}
    nodes = {node["id"]: node for node in data["resolve"]["nodes"]}
    root = next(package["id"] for package in data["packages"] if package["name"] == "aediles")
    seen, pending = set(), [root]
    while pending:
        current = pending.pop()
        if current in seen:
            continue
        seen.add(current)
        for dependency in nodes[current]["deps"]:
            if not any(kind["kind"] is None for kind in dependency["dep_kinds"]):
                continue
            package = packages[dependency["pkg"]]
            if any("proc-macro" in target["kind"] for target in package["targets"]):
                continue
            pending.append(dependency["pkg"])
    members = set(data["workspace_members"])
    return [packages[identifier] for identifier in seen - members]


def read_text(path):
    with open(path, encoding="utf-8", errors="replace") as file:
        text = file.read()
    # Mismos saltos de línea en todas partes y sin espacios al final: así coinciden los iguales
    lines = [line.rstrip() for line in text.replace("\r\n", "\n").replace("\r", "\n").split("\n")]
    return "\n".join(lines).strip("\n") + "\n"


def license_files(package, tree):
    """(nombre, texto) de cada fichero de licencia o de avisos del crate; si no trae ninguno, el
    texto estándar de su licencia con sus autores."""
    folder = os.path.dirname(package["manifest_path"])
    found = sorted(name for name in os.listdir(folder) if LICENSE_FILE.match(name))
    declared = package.get("license_file")
    if declared and os.path.basename(declared) not in found:
        found.append(declared)
    files = []
    for name in found:
        path = os.path.join(folder, name)
        if os.path.isfile(path):
            files.append((os.path.basename(name), read_text(path)))
    if files:
        return files
    holders = ", ".join(re.sub(r"\s*<[^>]*>", "", author) for author in package.get("authors") or [])
    holders = holders or f"the {package['name']} authors"
    for name in names(tree):
        if name in STANDARD:
            return [(f"LICENSE-{name}", STANDARD[name].format(holders=holders))]
    fail(
        f"{package['name']} {package['version']} no trae el texto de su licencia ({package['license']}) "
        "y no hay texto estándar para ella en este script: añádelo a STANDARD"
    )
    return []


def generate():
    with open(os.path.join(ROOT, "deny.toml"), "rb") as file:
        allow = set(tomllib.load(file)["licenses"]["allow"])
    libraries = {}
    for platform, target in PLATFORMS.items():
        for package in linked(metadata(target)):
            key = (package["name"], package["version"])
            libraries.setdefault(key, (package, []))[1].append(platform)
    texts, index, entries = [], {}, []
    for (name, version), (package, platforms) in sorted(libraries.items(), key=lambda item: (item[0][0].lower(), item[0])):
        if not package.get("license"):
            fail(f"{name} {version} no declara su licencia")
        tree = parse(package["license"])
        if not allowed(tree, allow):
            fail(f"{name} {version} tiene una licencia que deny.toml no admite: {package['license']}")
        files = []
        for file_name, text in license_files(package, tree):
            digest = hashlib.sha256(text.encode()).hexdigest()
            if digest not in index:
                index[digest] = len(texts)
                texts.append(text)
            files.append({"file": file_name, "text": index[digest]})
        entries.append(
            {
                "name": name,
                "version": version,
                "license": show(tree),
                "source": package.get("repository") or package.get("homepage") or f"https://crates.io/crates/{name}",
                "platforms": sorted(platforms),
                "files": files,
            }
        )
    system = [
        {"name": name, "license": license, "source": source, "platforms": platforms, "bundled": bundled}
        for name, license, source, platforms, bundled in SYSTEM
    ]
    return {"system": system, "libraries": entries, "texts": texts}


# ---- Fichero de texto que se instala --------------------------------------------------------

RULE = "=" * 78


def as_text(inventory, platform):
    libraries = [library for library in inventory["libraries"] if platform in library["platforms"]]
    system = [library for library in inventory["system"] if platform in library["platforms"]]
    out = [
        "Aediles: third-party licences",
        "",
        "Aediles uses these free software libraries. Thanks to the people who make them.",
        "",
        "Aediles itself is free software under the GNU General Public License, version 3",
        "or later (see COPYING).",
        "",
        RULE,
        "Libraries used alongside the application",
        RULE,
        "",
    ]
    if platform == "windows":
        out += [
            "These are installed with Aediles as separate .dll files, which you can replace",
            "with your own builds. Their licences are next to this file, in the other",
            "folders of share\\licenses, and their source code is at each address.",
        ]
    else:
        out += [
            "These are not part of Aediles: they come with the GNOME runtime or with the",
            "system, which also has their licences. Their source code is at each address.",
        ]
    out.append("")
    for library in (library for library in system if not library["bundled"]):
        out.append(f"  {library['name']} ({library['license']})\n    {library['source']}")
    out += ["", RULE, "Libraries built into the application", RULE, ""]
    for library in (library for library in system if library["bundled"]):
        license = "public domain" if library["license"] == "blessing" else library["license"]
        out.append(f"  {library['name']} ({license})\n    {library['source']}")
    out.append("")
    for library in libraries:
        out.append(f"  {library['name']} {library['version']} ({library['license']})\n    {library['source']}")
    out += ["", RULE, "Licence texts and copyright notices", RULE]
    # Cada texto, una vez, con las bibliotecas que lo traen
    users = {}
    for library in libraries:
        for file in library["files"]:
            users.setdefault(file["text"], []).append(f"{library['name']} {library['version']} ({file['file']})")
    for number, text in enumerate(inventory["texts"]):
        if number not in users:
            continue
        out += ["", RULE, *users[number], RULE, "", text.rstrip("\n")]
    return "\n".join(out) + "\n"


def main():
    arguments = sys.argv[1:]
    if arguments[:1] == ["--text"]:
        if len(arguments) != 4 or arguments[1] not in PLATFORMS:
            fail("uso: --text linux|windows INVENTARIO.json SALIDA.txt")
        with open(arguments[2], encoding="utf-8") as file:
            inventory = json.load(file)
        with open(arguments[3], "w", encoding="utf-8", newline="\n") as file:
            file.write(as_text(inventory, arguments[1]))
        return
    if len(arguments) > 1 or (arguments and arguments[0].startswith("-")):
        print(__doc__.strip())
        sys.exit(0 if arguments[0] in ("-h", "--help") else 2)
    output = arguments[0] if arguments else os.path.join(ROOT, "data", "third-party-licenses.json")
    inventory = generate()
    with open(output, "w", encoding="utf-8", newline="\n") as file:
        json.dump(inventory, file, ensure_ascii=False, indent=1)
        file.write("\n")
    print(f"{len(inventory['libraries'])} bibliotecas, {len(inventory['texts'])} textos de licencia distintos")


if __name__ == "__main__":
    main()
