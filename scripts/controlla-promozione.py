#!/usr/bin/env python3
"""Si può promuovere questa versione? Uso: controlla-promozione.py <versione> <pubblicata il> <urgente>

Legge manifest.json, beta.json e (se c'è) stable.json nella cartella corrente.
"""
import datetime
import json
import os
import sys

MIN_DAYS = 7
version, published, urgent = sys.argv[1], sys.argv[2], sys.argv[3] == "true"
manifest = open("manifest.json", newline="").read()
number = lambda v: tuple(int(x) for x in v.split("."))

if json.loads(manifest)["version"] != version:
    sys.exit("il manifesto è di un'altra versione")
if json.load(open("beta.json"))["manifest"] != manifest:
    sys.exit("nel canale di prova c'è un'altra versione: si promuove solo l'ultima provata")
if os.path.exists("stable.json"):
    stable = json.loads(json.load(open("stable.json"))["manifest"])["version"]
    if number(stable) >= number(version):
        sys.exit(f"la versione stabile è già la {stable}")
age = datetime.datetime.now(datetime.timezone.utc) - datetime.datetime.fromisoformat(published)
if age < datetime.timedelta(days=MIN_DAYS) and not urgent:
    sys.exit(f"in prova da {age.days} giorni: ne servono {MIN_DAYS}, oppure va segnata come urgente")
print(f"{version}: in prova da {age.days} giorni, si può promuovere")
