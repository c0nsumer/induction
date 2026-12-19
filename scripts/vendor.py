#!/usr/bin/env python3
"""Fetch the JavaScript libraries and fonts in src/vendor/ from npm.

Each package is pinned to a version and to the checksum npm publishes for it,
and a download which doesn't match is refused. Only the files listed here are
kept, as they are in the package.

    scripts/vendor.py           fetch every package and write src/vendor/
    scripts/vendor.py --check   fetch, and compare with what is there

To move to a new version, change `version`, set `integrity` to what
`npm view <package>@<version> dist.integrity` prints, run this, remove the old
folder, and change the folder's name in src/web/index.html,
src/viewer/index.html, and src/viewer.rs.
"""

import base64
import hashlib
import io
import re
import sys
import tarfile
import urllib.request
from pathlib import Path

VENDOR = Path(__file__).resolve().parent.parent / "src" / "vendor"

PACKAGES = [
    {
        "name": "maplibre-gl",
        "version": "4.3.2",
        "integrity": "sha512-/oXDsb9I+LkjweL/28aFMLDZoIcXKNEhYNAZDLA4xgTNkfvKQmV/r0KZdxEMcVthincJzdyc6Y4N8YwZtHKNnQ==",
        "files": {
            "dist/maplibre-gl.js": "maplibre-gl.js",
            "dist/maplibre-gl.css": "maplibre-gl.css",
            "LICENSE.txt": "LICENSE.txt",
        },
    },
    {
        "name": "pmtiles",
        "version": "4.4.0",
        "integrity": "sha512-tCLI1C5134MR54i8izUWhse0QUtO/EC33n9yWp1N5dYLLvyc197U0fkF5gAJhq1TdWO9Tvl+9hgvFvM0fR27Zg==",
        "files": {"dist/pmtiles.js": "pmtiles.js"},
        # Not in the package. From github.com/protomaps/PMTiles, added by hand.
        "by_hand": ["LICENSE"],
    },
    {
        "name": "@fontsource-variable/noto-sans",
        "version": "5.3.1",
        "integrity": "sha512-0gTcGz9cgdVkek5D/eg611+2tb+cksWMBU76i/FJZmBIUraTDUDJKRiyxWGneubCbOUY1aQURcNzvzMFJBvQug==",
        "files": {"wght.css": "wght.css", "LICENSE": "LICENSE"},
    },
    {
        "name": "@fontsource/noto-sans-mono",
        "version": "5.3.1",
        "integrity": "sha512-uxrJ5uV9J/5Z0B2N2Qt3XfyzH8zzmYpENXkpLqtPxLlpD12o1Ri/9ngUtPWkzqqVMy+TUOsnFW6WWAb83w9kpQ==",
        "files": {"400.css": "400.css", "LICENSE": "LICENSE"},
    },
]


def fetch(package):
    """The wanted files of a package, as {path under src/vendor: bytes}."""
    name, version = package["name"], package["version"]
    short = name.split("/")[-1]
    url = f"https://registry.npmjs.org/{name}/-/{short}-{version}.tgz"
    with urllib.request.urlopen(url, timeout=60) as response:
        archive = response.read()

    digest = base64.b64encode(hashlib.sha512(archive).digest()).decode()
    if f"sha512-{digest}" != package["integrity"]:
        sys.exit(f"{name}@{version}: checksum is sha512-{digest}, not the one expected")

    out = {}
    with tarfile.open(fileobj=io.BytesIO(archive)) as tar:

        def read(path):
            try:
                return tar.extractfile(f"package/{path}").read()
            except KeyError:
                names = "\n  ".join(tar.getnames()[:40])
                sys.exit(f"{name}@{version} has no {path}. It has:\n  {names}")

        for source, target in package["files"].items():
            out[target] = read(source)
            # The fonts a stylesheet names. It also names older .woff files,
            # for browsers which can't run the page anyway.
            if source.endswith(".css"):
                for font in re.findall(rb"url\(\./(files/[\w.-]+\.woff2)\)", out[target]):
                    out[font.decode()] = read(font.decode())
    return {f"{short}-{version}/{path}": data for path, data in out.items()}


def main():
    check = sys.argv[1:] == ["--check"]
    if sys.argv[1:] and not check:
        sys.exit(__doc__)

    wanted = {}
    for package in PACKAGES:
        wanted.update(fetch(package))

    if check:
        there = {
            str(path.relative_to(VENDOR)): path.read_bytes()
            for path in VENDOR.rglob("*")
            if path.is_file()
        }
        for package in PACKAGES:
            folder = f"{package['name'].split('/')[-1]}-{package['version']}"
            for name in package.get("by_hand", []):
                if not there.pop(f"{folder}/{name}", None):
                    sys.exit(f"{folder}/{name} is missing, and has to be added by hand")
        wrong = sorted(
            path for path in wanted.keys() | there.keys() if wanted.get(path) != there.get(path)
        )
        if wrong:
            sys.exit("these differ:\n  " + "\n  ".join(wrong))
        print(f"{len(wanted)} files are as npm has them")
        return

    for path, data in wanted.items():
        target = VENDOR / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        print(f"{len(data):>8}  {path}")


if __name__ == "__main__":
    main()
