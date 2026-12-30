#!/usr/bin/env python3
"""Prova della distribuzione degli aggiornamenti tra nodi veri (crates/latens-node/src/app/updates.rs).

  sudo python3 aggiornamenti.py BINARIO CARTELLA PRONTI     (binario con la feature `diagnostica`)

PRONTI: la cartella "ready" di release.yml (beta.json e dist/). In LATENS_REF_DI_PROVA il ref che l'ha prodotta.
Rete: 2 nodi noti, 3 relay (2, 3, 4) e 2 nodi normali (5, 6). Solo il relay 2 trova qualcosa sul web.
 1. gli altri relay e i nodi normali sanno della versione nuova, controllata, senza averla cercata sul web;
 2. il nodo 5 (aggiornamenti automatici) si aggiorna da solo e rientra in rete; il 6 (solo avviso) no.
"""
import filecmp, functools, glob, http.server, json, os, random, shutil, subprocess, sys, threading, time
import testbed as tb

BIN, ROOT, READY = (os.path.abspath(a) for a in sys.argv[1:4])
tb.require_root(); tb.NETEM = False
KEY = f"latens-testbed-{random.randrange(16**12):012x}"
VERSION = json.loads(json.load(open(f"{READY}/beta.json"))["manifest"])["version"]


class Args: bin = BIN; bootstraps = 2


class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a): ASKED.append((self.client_address[0], self.path))


ASKED = []


def serve(folder, port):
    s = http.server.ThreadingHTTPServer((tb.BRIDGE_IP, port), functools.partial(Quiet, directory=folder))
    threading.Thread(target=s.serve_forever, daemon=True).start()


def view(n):
    """(ha già il programma nuovo, versione che propone, nodi vicini)"""
    s = n.api("/status") or {}
    new = filecmp.cmp(n.exe, f"{ROOT}/nuovo/latens", shallow=False)
    return new, (s.get("update") or {}).get("version"), (s.get("veilid_traffic") or {}).get("peers", 0)


def wait(what, ok, nodes, secs):
    t = time.time(); shown = 0
    while time.time() - t < secs:
        st = {n.i: view(n) for n in nodes}
        if ok(st): print(f"OK   {what} ({time.time()-t:.0f} s) {st}", flush=True); return True
        if time.time() - shown > 60: shown = time.time(); print(f"     {time.time()-t:.0f} s", st, flush=True)
        time.sleep(5)
    print(f"FALLITO {what}: {st}", flush=True); return False


tb.clean(); tb.setup_bridge(); shutil.rmtree(ROOT, ignore_errors=True)
for d in ("web", "vuoto", "nuovo"): os.makedirs(f"{ROOT}/{d}")
shutil.copy(f"{READY}/beta.json", f"{ROOT}/web/beta.json")
subprocess.run(["tar", "xzf", f"{READY}/dist/latens-linux-x86_64.tar.gz", "-C", f"{ROOT}/nuovo", "--strip-components=1"], check=True)
for folder, port in ((f"{ROOT}/web", 8001), (f"{ROOT}/vuoto", 8002), (f"{READY}/dist", 8003)): serve(folder, port)
nodes, good = [], True
try:
    boots, records = tb.start_bootstraps(Args, KEY, ROOT, random.Random(1))
    apps = [tb.Node(i, "app", os.path.join(ROOT, f"nodo{i:04d}"), tb.LINKS[-1]) for i in range(2, 7)]
    seeds = [f"{tb.relay_identity(BIN, n.data)}@http://{tb.node_ip(n.i)}:3340" for n in apps[:3]]
    nodes = boots + apps
    for n in apps:
        tb.add_node_net(n.i, n.link, 0)
        tb.write_app_config(n, KEY, records, 0, seeds)
        p = os.path.join(n.data, "config.json"); c = json.load(open(p))
        c.update(beta_updates=True, auto_update=n.i == 5)
        if n.i > 4:   # come dietro un router chiuso: il relay ascolta ma da fuori non si raggiunge
            tb.sh(f"ip netns exec {tb.ns(n.i)} iptables -I INPUT ! -i lo -p tcp --dport 3340 -j DROP")
        json.dump(c, open(p, "w"))
        n.exe = os.path.join(ROOT, f"programma{n.i}", "latens"); os.makedirs(os.path.dirname(n.exe)); shutil.copy(BIN, n.exe)
        env = tb.env_for()
        env.update(LATENS_FINGE_VERSIONE="0.0.1", LATENS_ORE_BREVI="1", LATENS_URL_PACCHETTI=f"http://{tb.BRIDGE_IP}:8003",
                   LATENS_URL_AGGIORNAMENTI=f"http://{tb.BRIDGE_IP}:{8001 if n.i == 2 else 8002}")
        n.start(n.exe, ["app", "--headless", "--data", n.data], env)
    good &= wait("il relay 2 ha trovato la versione sul web", lambda s: s[2][1] == VERSION, apps, 900)
    good &= good and wait("tutti lo sanno, dai relay", lambda s: all(v[1] == VERSION or v[0] for v in s.values()), apps, 900)
    # Le attese di prova durano al massimo 12 minuti dalla compilazione.
    good &= good and wait("il nodo 5 si è aggiornato ed è in rete", lambda s: s[5][0] and s[5][1] is None and s[5][2] > 0, apps[3:], 1500)
    if good:
        run = os.readlink(f"/proc/{apps[3].proc.pid}/exe"); same = run == apps[3].exe
        print("OK  " if same else "FALLITO", "il nodo 5 gira con il programma nuovo:", run); good &= same
        same = filecmp.cmp(apps[4].exe, BIN, shallow=False)
        print("OK  " if same else "FALLITO", "quello del nodo 6 non è cambiato", view(apps[4])); good &= same
        time.sleep(30)
        st = json.load(open(f"{apps[3].data}/aggiornamenti.json")); fine = not st["pending"] and not st["failed"]
        print("OK  " if fine else "FALLITO", "aggiornamento confermato", st["pending"], st["failed"]); good &= fine
    web = {a for a, p in ASKED if p.startswith("/beta.json")}; plain = {tb.node_ip(i) for i in (5, 6)}
    print("OK  " if not web & plain else "FALLITO", "i nodi che non sono relay non hanno cercato sul web:", web); good &= not web & plain
finally:
    for n in nodes: n.stop()
    tb.clean()
    if not good:
        for f in sorted(glob.glob(f"{ROOT}/nodo*/nodo.log")): print("---", f); print(open(f, errors="replace").read()[-1500:])
print("RISULTATO:", "tutto bene" if good else "qualcosa non va")
sys.exit(not good)
