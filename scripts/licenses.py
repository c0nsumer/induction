#!/usr/bin/env python3
"""Write licenses/rust-libraries.txt: the licenses of the Rust libraries in Induction.

Run this when Cargo.lock changes. A test fails when the file lists a version
which is no longer there, or lacks one of our own dependencies.

It needs cargo-about (`cargo install cargo-about --locked --features cli`),
which may fetch license files from the libraries' own repositories.

Where cargo-about can't make out a library's license file, it puts in the
license's blank template ("Copyright (c) <year> <copyright holders>"), and the
copyright notice the license asks to be kept is lost. So for those, this adds
the library's own license files as they are or, if it has none, its authors.
"""

import json
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LICENSES = ROOT / "licenses"
OUTPUT = LICENSES / "rust-libraries.txt"
RULE = "-" * 80
BLANK = re.compile(r"<year>|<copyright holders?>|<owner>")
LICENSE_FILE = re.compile(r"(licen[cs]e|copying|copyright|notice)", re.IGNORECASE)


def run(*command):
    return subprocess.run(
        command, cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True
    ).stdout


def main():
    text = run(
        "cargo", "about", "generate", "--locked", "--all-features",
        "-c", str(LICENSES / "about.toml"), str(LICENSES / "about.hbs"),
    )  # fmt: skip
    metadata = run("cargo", "metadata", "--locked", "--all-features", "--format-version", "1")
    packages = {(p["name"], p["version"]): p for p in json.loads(metadata)["packages"]}

    blank = set()
    for section in text.split(RULE + "\n")[1:]:
        if BLANK.search(section):
            blank.update(re.findall(r"^- (\S+) (\S+)", section, re.MULTILINE))

    parts = [text.rstrip() + "\n"]
    for name, version in sorted(blank):
        package = packages[name, version]
        folder = Path(package["manifest_path"]).parent
        files = sorted(f for f in folder.iterdir() if f.is_file() and LICENSE_FILE.match(f.name))
        parts.append(f"\n{RULE}\n{name} {version}: its own notice\n")
        for file in files:
            own = file.read_text(encoding="utf-8", errors="replace").strip()
            parts.append(f"\n{file.name}:\n\n{own}\n")
        if not files:
            authors = re.sub(r" <[^>]*>", "", ", ".join(package["authors"])) or f"the {name} authors"
            parts.append(f"\nCopyright (c) {authors}\nLicense: {package['license']}\n")

    result = "".join(parts).replace("\r\n", "\n")
    OUTPUT.write_text("\n".join(line.rstrip() for line in result.split("\n")), encoding="utf-8")
    print(f"Wrote {OUTPUT.relative_to(ROOT)}, with the own notices of {len(blank)} libraries")


if __name__ == "__main__":
    main()
