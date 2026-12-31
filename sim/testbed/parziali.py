#!/usr/bin/env python3
"""Prova dello scambio di pezzi tra chi scarica (crates/latens-node/src/app/partials.rs), con nodi veri.

  sudo python3 parziali.py BINARIO CARTELLA     (binario con la feature `diagnostica`)
  BIN_OLD=... per un nodo con una versione precedente (la 0.4.0)

Rete: 2 nodi noti, 3 relay (2, 3, 4), una fonte lenta (5), tre che scaricano e hanno accettato (6, 7, 8), uno che
non ha scelto o è vecchio (9).
 0. i tre si scambiano davvero pezzi, e il primo finisce molto prima che se ognuno prendesse tutto dalla fonte;
 1. appena uno dei tre ha finito, la fonte si spegne: gli altri due finiscono lo stesso;
 1b. a download finito non restano copie nello store; tolto dalla lista e chiesto di nuovo, si riscarica;
 3. aggiornato il 9, all'avvio si libera la copia lasciata dalla versione vecchia; cancellato il file dalla
    fonte, che era l'unica nel catalogo, lei avvisa.
 2. il 9 resta fermo a metà, come prima, e non dà errori; finisce quando la fonte torna.
"""
import hashlib, json, os, random, shutil, sys, time
import testbed as tb

BIN, ROOT = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
OLD = os.environ.get("BIN_OLD") or BIN
MB, UP = int(os.environ.get("MB", "160")), int(os.environ.get("MBIT", "20"))
tb.require_root(); tb.NETEM = False
KEY = f"latens-testbed-{random.randrange(16**12):012x}"


class Args: bin = BIN; bootstraps = 2


PARTIAL = {}   # nodo -> fonti parziali viste insieme, al massimo


def dl(n):
    """(stato, pezzi, in tutto, fonti, di cui parziali)"""
    d = n.api("/downloads") or []
    if d: PARTIAL[n.i] = max(PARTIAL.get(n.i, 0), d[0].get("partial_sources") or 0)
    return tuple(d[0].get(k) for k in ("state", "pieces_done", "pieces_total", "sources", "partial_sources")) if d else None


def sessions(nodes, last=40):
    """Le righe del registro sulle trattative."""
    for n in nodes:
        lines = [l.rstrip()[:240] for l in open(os.path.join(n.data, "nodo.log"), errors="replace") if "[" in l or "session" in l or "request" in l]
        print(f"--- nodo {n.i}", *lines[-last:], sep="\n", flush=True)


def wait(what, ok, get, nodes, secs, every=1):
    t = time.time(); shown = 0
    while time.time() - t < secs:
        st = {n.i: get(n) for n in nodes}
        if ok(st): print(f"OK   {what} ({time.time()-t:.0f} s) {st}", flush=True); return True
        if time.time() - shown > 20: shown = time.time(); print(f"     {time.time()-t:.0f} s", st, flush=True)
        time.sleep(every)
    print(f"FALLITO {what}: {st}", flush=True); return False


def copies(n):
    """MB tenuti nello store oltre al file dell'utente"""
    d = os.path.join(n.data, "blobs", "data")
    return sum(os.path.getsize(os.path.join(d, f)) for f in os.listdir(d) if f.endswith(".data")) >> 20


def status(n):
    s = n.api("/status") or {}
    return bool(s.get("network_ready")), s.get("relays_directory", 0), s.get("shares", 0)


tb.clean(); tb.setup_bridge(); shutil.rmtree(ROOT, ignore_errors=True); os.makedirs(ROOT)
nodes, good = [], True
try:
    boots, records = tb.start_bootstraps(Args, KEY, ROOT, random.Random(1))
    apps = [tb.Node(i, "app", os.path.join(ROOT, f"nodo{i:04d}"), tb.LINKS[-1]) for i in range(2, 10)]
    seeds = [f"{tb.relay_identity(BIN, n.data)}@http://{tb.node_ip(n.i)}:3340" for n in apps[:3]]
    nodes = boots + apps
    for n in apps:
        tb.add_node_net(n.i, n.link, 0)
        tb.write_app_config(n, KEY, records, 1 if n.i == 5 else 0, seeds)
        p = os.path.join(n.data, "config.json"); c = json.load(open(p))
        if n.i == 5: c["upload_limit_mbit"] = UP
        if n.i in (6, 7, 8): c["share_downloads"] = True
        if n.i > 4:   # come dietro un router chiuso: non fanno da relay
            tb.sh(f"ip netns exec {tb.ns(n.i)} iptables -I INPUT ! -i lo -p tcp --dport 3340 -j DROP")
        json.dump(c, open(p, "w"))
    source, new, old = apps[3], apps[4:7], apps[7]
    share = os.path.join(source.data, "condivisi"); os.makedirs(share)
    data = os.urandom(MB << 20); want = hashlib.sha256(data).hexdigest()
    open(os.path.join(share, "prova.bin"), "wb").write(data)
    for n in apps: n.start(OLD if n is old else BIN, ["app", "--headless", "--data", n.data], tb.env_for()); time.sleep(1)
    good &= wait("nodi in rete e file condiviso", lambda s: all(v[0] and v[1] >= 3 for v in s.values()) and s[5][2] == 1, status, apps[3:], 900)
    file = (source.api("/shares") or [{}])[0].get("hash")
    print("file", file, f"{MB} MB, la fonte dà {UP} Mbit/s: una copia in {MB*8/UP:.0f} s", flush=True)
    t = time.time()
    for n in new + [old]: n.api("/downloads", "POST", {"hash": file, "name": "prova.bin", "kind": "file", "code": "", "sha256": ""})
    done = lambda v: v and v[0] == "completato"
    good &= good and wait("uno ha finito", lambda s: any(done(s[i]) for i in (6, 7, 8)), dl, new + [old], 1800)
    if good:
        took, copy = time.time() - t, MB * 8 / UP
        fine = all(PARTIAL.get(n.i) for n in new)
        print("OK  " if fine else "FALLITO", "si scambiano pezzi (fonti parziali viste)", PARTIAL, flush=True); good &= fine
        fine = took < copy * 3   # in quattro, senza scambio, ci vogliono quattro copie
        print("OK  " if fine else "FALLITO", f"il primo finisce in {took:.0f} s, {took/copy:.1f} copie", flush=True); good &= fine
        source.stop(); print(f"fonte spenta dopo {time.time()-t:.0f} s", {n.i: dl(n) for n in new + [old]}, flush=True)
        good &= wait("finiscono anche gli altri due", lambda s: all(map(done, s.values())), dl, new, 900)
        for n in new if good else []:
            got = hashlib.sha256(open(os.path.join(n.data, "scaricati", "prova.bin"), "rb").read()).hexdigest()
            if got != want: print("FALLITO: file diverso sul nodo", n.i); good = False
        left = {n.i: copies(n) for n in new}
        fine = max(left.values()) <= 4; good   # 4 MB: il blocco di riempimento
        good &= fine
        print("OK  " if fine else "FALLITO", "nessuna copia nello store (MB)", left, flush=True)
        v = dl(old); print("OK  " if v and not done(v) else "FALLITO", "il nodo di prima resta in attesa", v); good &= bool(v) and not done(v)
        os.remove(os.path.join(source.data, "interfaccia.txt"))
        source.start(BIN, ["app", "--headless", "--data", source.data], tb.env_for())
        good &= wait("la fonte è tornata", lambda s: s[5][0] and s[5][2] == 1, status, [source], 900)
        # Tolto dalla lista, il file cancellato a mano, chiesto di nuovo: lo store non deve credere di averlo.
        n = new[0]; path = os.path.join(n.data, "scaricati", "prova.bin")
        n.api("/downloads/remove", "POST", {"hash": file}); time.sleep(2)
        if not os.path.exists(path): print("FALLITO: Rimuovi ha cancellato il file dell'utente"); good = False
        else: os.remove(path)
        n.api("/downloads", "POST", {"hash": file, "name": "prova.bin", "kind": "file", "code": "", "sha256": ""})
        good &= wait("riscaricato dopo averlo tolto", lambda s: done(s[6]), dl, [n], 900)
        if good and hashlib.sha256(open(path, "rb").read()).hexdigest() != want: print("FALLITO: file diverso"); good = False
        time.sleep(30); old.api("/downloads/retry", "POST", {"hash": file})
        # Ucciso appena finito: è il momento in cui lo store può non avere ancora registrato il file.
        good &= wait("e il nodo di prima finisce", lambda s: done(s[9]), dl, [old], 1500, 0.05)
        if good and OLD != BIN:
            if os.environ.get("UCCIDI"): time.sleep(0.1); old.proc.kill(); old.proc.wait()
            before = copies(old); old.stop(); os.remove(os.path.join(old.data, "interfaccia.txt"))
            old.start(BIN, ["app", "--headless", "--data", old.data], tb.env_for())
            fine = wait("aggiornato, libera la copia vecchia (MB)", lambda s: before >= MB and s[9] <= 4, copies, [old], 300)
            mine = os.path.join(old.data, "scaricati", "prova.bin")
            fine = fine and hashlib.sha256(open(mine, "rb").read()).hexdigest() == want
            print("OK  " if fine else "FALLITO", f"il file dell'utente c'è ed è intero (prima {before} MB nello store)", flush=True); good &= fine
        dep = lambda n: tuple(len((n.api("/depends") or {}).get(k, [])) for k in ("sole", "lost"))
        def rescan(n): n.api("/shares/rescan", "POST", {}); time.sleep(8); return dep(n)
        good &= wait("la fonte sa di essere l'unica", lambda s: s[5] == (1, 0), rescan, [source], 900)
        os.remove(os.path.join(share, "prova.bin"))
        good &= wait("sparito il file, avvisa", lambda s: s[5] == (0, 1), rescan, [source], 300)
        print("    ", source.api("/depends"), flush=True)
finally:
    if not good:
        sessions(apps[3:7])
        print("--- nodo 9", *[l.rstrip()[:200] for l in open(os.path.join(apps[7].data, "nodo.log"), errors="replace") if " ops " not in l][-40:], sep="\n")
        for f in ("downloads.json",): print(open(os.path.join(apps[7].data, f)).read())
        d = os.path.join(apps[7].data, "blobs", "data"); print(*[(f, os.path.getsize(os.path.join(d, f))) for f in sorted(os.listdir(d))], sep="\n", flush=True)
    for n in nodes: n.stop()
    tb.clean()
print("RISULTATO:", "tutto bene" if good else "qualcosa non va")
sys.exit(not good)
