#!/usr/bin/env python3
"""Documento di un canale: il manifesto, carattere per carattere, e le sue attestazioni.

Uso: documento.py <manifest.json> <attestazione> [<attestazione>...]
Un'attestazione può essere anche un altro documento: se ne prendono le attestazioni.
"""
import json
import pathlib
import sys

manifest = pathlib.Path(sys.argv[1]).read_bytes().decode()
attestations = []
for f in sys.argv[2:]:
    d = json.loads(pathlib.Path(f).read_text())
    if "attestations" in d:
        assert d["manifest"] == manifest, f"{f}: manifesto diverso"
        attestations += d["attestations"]
    else:
        attestations.append(d)
print(json.dumps({"manifest": manifest, "attestations": attestations}))
