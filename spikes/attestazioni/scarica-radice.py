"""Scarica i file TUF di Sigstore in una cartella: è quello che un relay farebbe ogni tanto."""
import json, os, sys, urllib.request, urllib.error
BASE = "https://tuf-repo-cdn.sigstore.dev/"
out = sys.argv[1]
total = 0

def get(name, local=None, missing_ok=False):
    global total
    try:
        raw = urllib.request.urlopen(BASE + name, timeout=30).read()
    except urllib.error.HTTPError as e:
        if missing_ok and e.code in (403, 404):
            return None
        raise
    p = os.path.join(out, local or name)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    open(p, "wb").write(raw)
    total += len(raw)
    print(f"{len(raw):7} {name}")
    return json.loads(raw)

here = os.path.dirname(os.path.abspath(__file__))
v = json.load(open(os.path.join(here, "src", "tuf_root.json")))["signed"]["version"]
while get(f"{v + 1}.root.json", missing_ok=True):
    v += 1
print("radice", v)
ts = get("timestamp.json")["signed"]
print("timestamp scade", ts["expires"])
s = ts["meta"]["snapshot.json"]["version"]
snap = get(f"{s}.snapshot.json")["signed"]
t = snap["meta"]["targets.json"]["version"]
targets = get(f"{t}.targets.json")["signed"]
h = targets["targets"]["trusted_root.json"]["hashes"]["sha256"]
get(f"targets/{h}.trusted_root.json")
print("totale byte", total)
