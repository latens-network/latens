#!/usr/bin/env python3
"""Prova dei download finiti che restano disponibili (crates/latens-node/src/app/finished.rs), con nodi veri.

  sudo python3 scaricati.py BINARIO CARTELLA     (binario con la feature `diagnostica`)

Rete: 2 nodi noti, 3 relay (2, 3, 4), una fonte (5), uno che ha accettato tutto (6), uno che ha accettato solo lo
scambio durante il download (7), uno che arriva dopo (8).
 1. 6 e 7 scaricano; la fonte si spegne; 8 scarica lo stesso, da 6, che non è ancora nel catalogo;
 2. 6 compare nel catalogo con un altro pseudonimo; 7 no;
 3. riavviato 6 (e chiuso e riaperto il catalogo), 8 riscarica dal catalogo;
 4. cancellato il file, 6 esce dal catalogo.

Con GIORNO=90 (secondi che dura un giorno) prova invece il cambio mensile: 6 scarica un file raro (solo da 5) e uno
comune (da 5 e 7); finito il mese scarica un terzo file e comincia un altro pseudonimo; il raro ci passa senza mai
uscire dal catalogo, il comune esce, il vecchio pseudonimo si svuota e si chiude; spento 5, il raro si scarica da 6.
"""
import hashlib, json, os, random, shutil, sqlite3, sys, time
import testbed as tb

BIN, ROOT = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
MB, WAIT = int(os.environ.get("MB", "40")), int(os.environ.get("ATTESA", "900"))
tb.require_root(); tb.NETEM = False
DAY = int(os.environ.get("GIORNO", "0"))
KEY = f"latens-testbed-{random.randrange(16**12):012x}"


class Args: bin = BIN; bootstraps = 2


def wait(what, ok, get, secs):
    t = time.time(); shown = 0; v = None
    while time.time() - t < secs:
        try: v = get()
        except Exception as e: v = repr(e)
        else:
            if ok(v): print(f"OK   {what} ({time.time()-t:.0f} s) {v}", flush=True); return True
        if time.time() - shown > 60: shown = time.time(); print(f"     {time.time()-t:.0f} s", v, flush=True)
        time.sleep(2)
    print(f"FALLITO {what}: {v}", flush=True); return False


def check(what, ok, v=""):
    print("OK  " if ok else "FALLITO", what, v, flush=True); return bool(ok)


def env(n):
    e = tb.env_for(); e["LATENS_SCARICATI_ATTESA"] = str(WAIT)
    if DAY: e["LATENS_GIORNO"] = str(DAY)
    return e


def start(n):
    f = os.path.join(n.data, "interfaccia.txt")
    if os.path.exists(f): os.remove(f)
    n.start(BIN, ["app", "--headless", "--data", n.data], env(n))


def status(n):
    s = n.api("/status") or {}
    return bool(s.get("network_ready")), s.get("relays_directory", 0), s.get("shares", 0)


def dl(n):
    d = n.api("/downloads") or []
    return (d[0]["state"], d[0]["pieces_done"], d[0]["pieces_total"], d[0]["sources"], d[0]["kept"]) if d else None


def sources(n, h):
    """Pseudonimi che offrono il file secondo il catalogo di questo nodo, accesi o no."""
    db = sqlite3.connect(f"file:{n.data}/catalogo.sqlite?mode=ro", uri=True, timeout=10)
    q = "SELECT p.pubkey, p.online FROM sources s JOIN releases r ON r.id=s.release JOIN publishers p ON p.id=s.publisher WHERE r.hash=?"
    try: return sorted((k.hex()[:12], bool(on)) for k, on in db.execute(q, (bytes.fromhex(h),)))
    finally: db.close()


def month(source, keeper, other, late):
    """Il cambio mensile di pseudonimo."""
    hashes = {s["name"]: s["hash"] for s in source.api("/shares")}
    rare, common, third = (hashes[n] for n in ("raro.bin", "comune.bin", "terzo.bin"))
    state = lambda: json.load(open(os.path.join(keeper.data, "pseudonimi", "stato.json")))
    places = lambda h: [p["name"] for i in state()["items"] if i["hash"] == h for p in i["places"]]
    ask = lambda n, h, name: n.api("/downloads", "POST", {"hash": h, "name": name, "kind": "file", "code": "", "sha256": ""})
    got = lambda n, h: next((d["state"] for d in n.api("/downloads") or [] if d["hash"] == h), None)
    mains = {n.i: (n.api("/status") or {})["pseudonym"][:12] for n in (source, keeper, other)}
    seen = lambda h: [s for s in sources(late, h) if s[0] not in mains.values()]
    lost, gap, longest = [0], [None], [0]

    def watch(get, after):
        """Mentre aspetta controlla che il raro non esca mai: per 6 mai, per 8 non più di un aggiornamento."""
        def f():
            v = get()
            if after:
                if not places(rare): lost[0] += 1
                if seen(rare): gap[0] = None
                else: gap[0] = gap[0] or time.time(); longest[0] = max(longest[0], time.time() - gap[0])
            return v
        return f

    ask(keeper, rare, "raro.bin"); ask(keeper, common, "comune.bin")
    ok = wait("6 ha scaricato il raro e il comune", lambda s: s == ["completato"] * 2, lambda: [got(keeper, h) for h in (rare, common)], 900)
    ok = ok and wait("8 li vede sotto lo stesso pseudonimo", lambda s: len(s[0]) == 1 and s[0] == s[1] and s[0][0][1], lambda: [seen(rare), seen(common)], WAIT + 1500)
    if not ok: return False
    first = seen(rare)[0][0]; a = state()["names"][0]
    ok &= wait("finisce il mese", lambda s: s <= 0, watch(lambda: round(a["renew_at"] - time.time()), True), 34 * DAY + 60)
    ok &= check("senza download nuovi non cambia niente", len(state()["names"]) == 1)
    ask(keeper, third, "terzo.bin")
    ok &= wait("con un download nuovo comincia il secondo", lambda s: len(s) == 2, watch(lambda: state()["names"], True), 900)
    ok = ok and wait("8 vede il terzo sotto un altro pseudonimo", lambda s: len(s) == 1 and s[0][1] and s[0][0] != first, watch(lambda: seen(third), True), WAIT + 1500)
    if not ok: return False
    second = seen(third)[0][0]
    keeper.stop(); time.sleep(5); start(keeper)
    ok &= wait("6 riavviato", lambda s: s[0], lambda: status(keeper), 600)
    b = state()["names"][-1]["dir"]
    ok &= wait("il raro è solo sotto il secondo, il comune è fuori", lambda s: s == ([b], []), watch(lambda: (places(rare), places(common)), True), 30 * DAY)
    ok &= wait("lo stesso nel catalogo di 8", lambda s: [x[0] for x in s[0]] == [second] and not s[1], watch(lambda: (seen(rare), seen(common)), True), 1500)
    ok &= wait("il primo si chiude", lambda s: s[0] == [b] and len(s[1]) == 2, watch(lambda: ([n["dir"] for n in state()["names"]], os.listdir(os.path.join(keeper.data, "pseudonimi"))), True), 3 * DAY + 300)
    ok &= check("8 non conta più il primo tra le fonti", first not in [s[0] for h in (rare, common, third) for s in sources(late, h)])
    ok &= check("il raro non è mai uscito dal catalogo (6: volte; 8: secondi)", lost[0] == 0 and longest[0] < 900, (lost[0], round(longest[0])))
    source.stop(); ask(late, rare, "raro.bin")
    ok &= wait("spento 5, 8 scarica il raro da 6", lambda s: s == "completato", lambda: got(late, rare), 900)
    whole = lambda n, d: hashlib.sha256(open(os.path.join(n.data, d, "raro.bin"), "rb").read()).digest()
    return ok and check("file intero", whole(late, "scaricati") == whole(source, "condivisi"))


tb.clean(); tb.setup_bridge(); shutil.rmtree(ROOT, ignore_errors=True); os.makedirs(ROOT)
nodes, good = [], True
try:
    boots, records = tb.start_bootstraps(Args, KEY, ROOT, random.Random(1))
    apps = [tb.Node(i, "app", os.path.join(ROOT, f"nodo{i:04d}"), tb.LINKS[-1]) for i in range(2, 9)]
    seeds = [f"{tb.relay_identity(BIN, n.data)}@http://{tb.node_ip(n.i)}:3340" for n in apps[:3]]
    nodes = boots + apps
    for n in apps:
        tb.add_node_net(n.i, n.link, 0)
        tb.write_app_config(n, KEY, records, 1 if n.i == 5 or (DAY and n.i == 7) else 0, seeds)
        p = os.path.join(n.data, "config.json"); c = json.load(open(p))
        if n.i in (6, 7): c["share_downloads"] = True
        if n.i in (6, 7): c["share_finished"] = n.i == 6
        if n.i > 4: tb.sh(f"ip netns exec {tb.ns(n.i)} iptables -I INPUT ! -i lo -p tcp --dport 3340 -j DROP")
        json.dump(c, open(p, "w"))
    source, keeper, other, late = apps[3:]
    share = os.path.join(source.data, "condivisi"); os.makedirs(share)
    if DAY:
        both = os.path.join(other.data, "condivisi"); os.makedirs(both)
        for name in ("raro.bin", "comune.bin", "terzo.bin"): open(os.path.join(share, name), "wb").write(os.urandom(8 << 20))
        shutil.copy(os.path.join(share, "comune.bin"), both)
    data = os.urandom(MB << 20); want = hashlib.sha256(data).hexdigest()
    if not DAY: open(os.path.join(share, "prova.bin"), "wb").write(data)
    for n in apps: start(n); time.sleep(1)
    good &= wait("nodi in rete e file condiviso", lambda s: all(v[0] and v[1] >= 3 for v in s) and s[0][2] == (3 if DAY else 1), lambda: [status(n) for n in apps[3:]], 900)
    if DAY:
        good = good and month(source, keeper, other, late)
        raise SystemExit(not good)
    file = (source.api("/shares") or [{}])[0].get("hash")
    ask = lambda n: n.api("/downloads", "POST", {"hash": file, "name": "prova.bin", "kind": "file", "code": "", "sha256": ""})
    done = lambda v: v and v[0] == "completato"
    mine = lambda n: os.path.join(n.data, "scaricati", "prova.bin")
    intact = lambda n: hashlib.sha256(open(mine(n), "rb").read()).hexdigest() == want
    t0 = time.time(); ask(keeper); ask(other)
    good &= good and wait("6 e 7 hanno finito", lambda s: all(map(done, s)), lambda: [dl(keeper), dl(other)], 900)
    if good:
        good &= wait("6 continua a fornirlo, 7 no", lambda s: s[0][4] and not s[1][4], lambda: [dl(keeper), dl(other)], 150)
        main = sources(late, file)
        source.stop(); other.stop(); ask(late)
        good &= wait("8 scarica da 6, con la fonte spenta", done, lambda: dl(late), 900) and check("file intero", intact(late))
        good &= check("6 non è ancora nel catalogo", time.time() - t0 < WAIT and len(sources(keeper, file)) <= 1, sources(keeper, file))
        new = lambda n: [s for s in sources(n, file) if s not in main and (s[0], not s[1]) not in main]
        good &= wait("6 compare nel catalogo di 8, con un altro pseudonimo", lambda s: len(s) == 1 and s[0][1], lambda: new(late), WAIT + 1500)
        names = os.listdir(os.path.join(keeper.data, "pseudonimi"))
        me = (keeper.api("/status") or {}).get("pseudonym") or ""
        good &= check("uno pseudonimo solo, diverso dal principale", len(names) == 2 and good and not new(late)[0][0].startswith(me or "?"), (names, me))
        keeper.stop(); time.sleep(5); start(keeper)
        good &= wait("6 riavviato lo fornisce ancora", lambda s: s and s[4], lambda: dl(keeper), 600)
        time.sleep(120)
        late.api("/downloads/remove", "POST", {"hash": file}); time.sleep(90); os.remove(mine(late)); ask(late)
        good &= wait("8 lo riscarica", done, lambda: dl(late), 900) and check("file intero", intact(late))
        os.remove(mine(keeper))
        good &= wait("cancellato il file, 6 smette", lambda s: s and not s[4], lambda: dl(keeper), 300)
        good &= wait("e 8 non lo trova più", lambda s: not s, lambda: new(late), 1500)
except SystemExit: pass
except BaseException: good = False; raise
finally:
    for n in nodes: n.stop()
    if not good:
        for n in apps[3:]:
            lines = [l.rstrip()[:240] for l in open(os.path.join(n.data, "nodo.log"), errors="replace")]
            print(f"--- nodo {n.i}", *[l for l in lines if "ops" not in l][-40:], sep="\n", flush=True)
    tb.clean()
print("RISULTATO:", "tutto bene" if good else "qualcosa non va")
sys.exit(not good)
