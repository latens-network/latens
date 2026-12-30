#!/usr/bin/env python3
"""Manifesto di una versione: nome, dimensione e SHA-256 di ogni pacchetto.

Uso: manifesto.py <versione> <cartella dei pacchetti>
"""
import hashlib
import json
import pathlib
import sys

# Tutti i pacchetti che `latens update` può chiedere (crates/latens-node/src/update/install.rs).
EXPECTED = """latens_amd64.deb latens_arm64.deb latens.x86_64.rpm latens.aarch64.rpm
latens-linux-x86_64.tar.gz latens-linux-aarch64.tar.gz Latens-x86_64.AppImage
Latens-windows-x64-setup.exe latens-windows-x64.zip
Latens-macos-universal.zip latens-macos-universal.tar.gz""".split()

version, folder = sys.argv[1], pathlib.Path(sys.argv[2])
packages = [
    {"name": p.name, "size": p.stat().st_size, "sha256": hashlib.sha256(p.read_bytes()).hexdigest()}
    for p in sorted(folder.iterdir())
]
names = [p["name"] for p in packages]
if sorted(names) != sorted(EXPECTED):
    sys.exit(f"pacchetti inattesi o mancanti: {sorted(set(names) ^ set(EXPECTED))}")
print(json.dumps({"format": 1, "version": version, "packages": packages}, indent=1))
