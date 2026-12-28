#!/usr/bin/env python3
"""Prova dei nodi di ingresso imparati (crates/latens-node/src/entry.rs), con nodi veri.

  sudo python3 ingressi.py BINARIO CARTELLA     (binario con la feature `diagnostica`)

Rete: 2 nodi noti, 3 relay di avvio, 2 nodi normali con porte a caso (il 5 solo IPv4), uno dietro un router con
le porte aperte a mano (7), uno dietro un router senza porte aperte (8) e uno dietro un router che le apre da solo
(9: UPnP, senza indirizzo pubblico nella configurazione, come una linea di casa; serve miniupnpd-iptables).
 1. i nodi raggiungibili diventano ingressi da soli, quello chiuso no;
 2. gli altri li imparano, anche quello dietro il router con le porte aperte;
 3. spenti tutti i nodi noti, un nodo che ha perso lo stato della rete rientra da loro.
"""
import json, os, random, shutil, subprocess, sys, time
import testbed as tb

# Rete mista: con BIN_OLD i nodi 3 e 6 (e il nodo noto 1) girano con quel binario, precedente agli ingressi.
OLD = os.environ.get("BIN_OLD"); OLD_NODES = (3, 6) if OLD else ()
BIN, ROOT = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
tb.require_root(); tb.NETEM = False
KEY = f"latens-testbed-{random.randrange(16**12):012x}"


class Args: bin = BIN; bootstraps = 2


def behind_router(i, ports):
    """Sposta il nodo i in una rete di casa: il suo namespace diventa il router."""
    n, inner = tb.ns(i), f"casa{i}"
    r = f"ip netns exec {n} "
    tb.sh(f"ip netns add {inner}")
    os.makedirs(f"/etc/netns/{inner}", exist_ok=True)
    shutil.copy(f"/etc/netns/{n}/resolv.conf", f"/etc/netns/{inner}/resolv.conf")
    tb.sh(f"ip link add rt{i} type veth peer name pc{i}")
    tb.sh(f"ip link set rt{i} netns {n}"); tb.sh(f"ip link set pc{i} netns {inner}")
    tb.sh(r + f"ip addr add 192.168.50.1/24 dev rt{i}"); tb.sh(r + f"ip link set rt{i} up")
    tb.sh(r + "sysctl -qw net.ipv4.ip_forward=1")
    c = f"ip netns exec {inner} "
    tb.sh(c + f"ip addr add 192.168.50.2/24 dev pc{i}"); tb.sh(c + f"ip link set pc{i} up")
    tb.sh(c + "ip link set lo up"); tb.sh(c + "ip route add default via 192.168.50.1")
    tb.sh(r + f"iptables -t nat -A POSTROUTING -o lt{i}n -j MASQUERADE")
    for proto, port in ports:
        tb.sh(r + f"iptables -t nat -A PREROUTING -i lt{i}n -p {proto} --dport {port} -j DNAT --to 192.168.50.2")
    return inner


def upnp_router(i):
    """Il router del nodo i apre le porte a richiesta (UPnP)."""
    n, conf = tb.ns(i), os.path.join(ROOT, f"upnp{i}.conf")
    # miniupnpd scrive solo nelle tabelle "legacy"; valgono insieme a quelle di nft.
    for table, chain in (("nat", "PREROUTING"), ("filter", "FORWARD")):
        tb.sh(f"ip netns exec {n} iptables-legacy -t {table} -N MINIUPNPD")
        tb.sh(f"ip netns exec {n} iptables-legacy -t {table} -A {chain} -i lt{i}n -j MINIUPNPD")
    tb.sh(f"ip netns exec {n} iptables-legacy -t nat -N MINIUPNPD-POSTROUTING")
    tb.sh(f"ip netns exec {n} iptables-legacy -t nat -I POSTROUTING -o lt{i}n -j MINIUPNPD-POSTROUTING")
    with open(conf, "w") as f:
        f.write(f"ext_ifname=lt{i}n\nlistening_ip=rt{i}\nenable_upnp=yes\nenable_pcp_pmp=no\nsecure_mode=yes\n"
                f"uuid=00000000-0000-0000-0000-{i:012d}\nallow 1024-65535 192.168.50.0/24 1024-65535\n"
                "deny 0-65535 0.0.0.0/0 0-65535\n")
    return subprocess.Popen(["ip", "netns", "exec", n, "miniupnpd", "-d", "-f", conf, "-P", os.path.join(ROOT, f"upnp{i}.pid")],
                            stdout=open(os.path.join(ROOT, f"upnp{i}.log"), "w"), stderr=subprocess.STDOUT)


def config(n, records, seeds, veilid=5150, relay=3340, public=None):
    tb.write_app_config(n, KEY, records, 0, seeds)
    p = os.path.join(n.data, "config.json"); c = json.load(open(p))
    c.update(veilid_port=veilid, relay_port=relay, relay_public_url=public, bootstrap=[])
    json.dump(c, open(p, "w"))


def status(n):
    s = n.api("/status") or {}
    peers = (s.get("veilid_traffic") or {}).get("peers", 0)
    return bool(s.get("entry")), s.get("entries_known", 0), peers, s.get("relays_directory", 0)


def debug(n, *cmds):
    """Ciò che Veilid sa di sé (come `latens diag`)."""
    n.api("/status")
    for c in cmds:
        print(f"--- nodo {n.i}: {c}")
        print(tb.sh(f"ip netns exec {tb.ns(n.i)} curl -s -m 10 -H 'x-latens-token: {n.token}' "
                    f"'http://127.0.0.1:{n.port}/api/debug?cmd={c.replace(' ', '%20')}'", check=False)[-9000:], flush=True)


def restart(n):
    """Riavvia il nodo senza la memoria della rete dei messaggi."""
    n.stop()
    for d in os.listdir(n.data):
        if d.startswith("veilid"): shutil.rmtree(os.path.join(n.data, d))
    os.remove(os.path.join(n.data, "interfaccia.txt"))
    n.start(BIN, ["app", "--headless", "--data", n.data], tb.env_for())


PROBE = """import socket,sys
for a in sys.argv[1:]:
    ip,port=a.split(','); f=socket.AF_INET6 if ':' in ip else socket.AF_INET
    s=socket.socket(f); s.settimeout(6)
    try:
        s.connect((ip,int(port))); s.sendall(b'VL\\x08\\x00BOOTB02T'); r=s.recv(8); print(ip,port,'risponde' if r[4:8]==b'B02T' else r)
    except Exception as e: print(ip,port,'no:',type(e).__name__)
"""


def probe(nodes):
    """Chi risponde come ingresso, visto dal nodo 2 (la stessa domanda di un nuovo arrivato)."""
    a = [f"{tb.node_ip(n.i)},{n.port_v}" for n in nodes]
    print(tb.sh(f"ip netns exec lt2 python3 -c \"{PROBE}\" " + " ".join(a), check=False), flush=True)


def wait(what, ok, nodes, secs):
    t = time.time()
    while time.time() - t < secs * LIM:
        st = {n.i: status(n) for n in nodes}
        if ok(st):
            print(f"OK   {what} ({time.time()-t:.0f} s)", flush=True); return True
        if os.environ.get("DIAG"):
            print(f"{time.time()-t:.0f} s (ingresso, ingressi noti, nodi vicini, relay verificati)", st); probe([n for n in all_nodes if n.alive()])
            time.sleep(50)
        time.sleep(10)
    print(f"FALLITO {what}: {st}", flush=True); return False


tb.clean(); tb.setup_bridge(); shutil.rmtree(ROOT, ignore_errors=True); os.makedirs(ROOT)
os.system("for i in 7 8 9; do ip netns del casa$i 2>/dev/null; done")
LIM = float(os.environ.get("LIMITE", "1"))
nodes, good, upnp = [], True, None
all_nodes = nodes
try:
    boots, records = tb.start_bootstraps(Args, KEY, ROOT, random.Random(1))
    apps = [tb.Node(i, "app", os.path.join(ROOT, f"nodo{i:04d}"), tb.LINKS[-1]) for i in range(2, 10)]
    ids = [tb.relay_identity(BIN, n.data) for n in apps[:3]]
    seeds = [f"{h}@http://{tb.node_ip(n.i)}:3340" for h, n in zip(ids, apps)]
    nodes = boots + apps; all_nodes = nodes
    for n in nodes: n.port_v = 5150 if n.i < 5 else 23000 + n.i
    for n in apps:
        tb.add_node_net(n.i, n.link, 0)
        public = f"http://{tb.node_ip(n.i)}:"
        if n.i < 5: config(n, records, seeds, public=public + "3340")
        elif n.i < 7: config(n, records, seeds, 23000 + n.i, 33000 + n.i, public + str(33000 + n.i))
        elif n.i == 9: config(n, records, seeds, 23000 + n.i, 33000 + n.i)
        else: config(n, records, seeds, 23000 + n.i, 33000 + n.i, public + str(33000 + n.i))
        name = tb.ns(n.i)
        if n.i in (5, 7, 8, 9):   # solo IPv4, come molte linee di casa
            tb.sh(f"ip netns exec {name} sysctl -qw net.ipv6.conf.all.disable_ipv6=1")
        if n.i == 7: name = behind_router(7, [("tcp", 23007), ("udp", 23007), ("tcp", 33007)])
        if n.i == 8: name = behind_router(8, [("tcp", 33008)])   # solo il relay, non i messaggi
        if n.i == 9: name = behind_router(9, []); upnp = upnp_router(9)
        n.space = name
    real_ns = tb.ns
    tb.ns = lambda i: next((n.space for n in apps if n.i == i), real_ns(i))
    for n in apps:
        n.start(OLD if n.i in OLD_NODES else BIN, ["app", "--headless", "--data", n.data], tb.env_for()); time.sleep(1)
    opened = [n for n in apps if n.i != 8 and n.i not in OLD_NODES]
    if OLD:
        b = boots[1]; b.stop()
        b.start(OLD, ["bootstrap", "--network-key", KEY, "--public-host", tb.node_ip(1), "--veilid-port", "5150", "--data", b.data], tb.env_for())
    good &= wait("i nodi raggiungibili sono ingressi", lambda s: all(v[0] for v in s.values()), opened, 2400)
    if not good:
        debug(apps[5], "dialinfo"); debug(apps[7], "dialinfo")
        print("connessione al nodo 7:", tb.sh(f"ip netns exec lt2 bash -c 'timeout 5 bash -c \"</dev/tcp/{tb.node_ip(7)}/23007\" && echo aperta || echo chiusa'", check=False))
        sys.exit("fermo qui")
    good &= wait("tutti conoscono gli altri ingressi", lambda s: all(v[1] >= len(opened) - 1 for v in s.values()), opened, 1800)
    print("stato", {n.i: status(n) for n in apps}, flush=True)
    if OLD:
        old = {n.i: status(n) for n in apps if n.i in OLD_NODES}
        fine = all(v[2] >= 6 and v[3] >= 6 for v in old.values())
        print("OK  " if fine else "FALLITO", "i nodi vecchi restano in rete e vedono i relay di tutti", old); good &= fine
    closed = status(apps[6])
    print(("OK  " if not closed[0] else "FALLITO"), "quello con la porta dei messaggi chiusa non lo è", closed)
    good &= not closed[0]
    known = [e["addr"] for e in json.load(open(os.path.join(apps[3].data, "ingressi.json")))["entries"]]
    print("ingressi del nodo 5:", known)
    behind = all(f"{tb.node_ip(i)}:{23000 + i}" in known for i in (7, 9))
    print("OK  " if behind else "FALLITO", "ci sono i due dietro un router con le porte aperte, a mano o da solo"); good &= behind

    # Nodi noti spenti; il nodo 6 riparte senza la memoria di Veilid.
    v = apps[3] if OLD else apps[4]
    for b in boots: b.stop()
    v.stop(); restart(v)
    good &= wait("rientra senza nodi noti", lambda s: all(x[2] >= 3 for x in s.values()), [v], 600)
    # Controprova: senza ingressi imparati non può entrare.
    v.stop(); os.remove(os.path.join(v.data, "ingressi.json")); restart(v)
    time.sleep(200); s = status(v)
    print("OK  " if not s[2] else "FALLITO", "controprova: senza ingressi imparati resta fuori", s); good &= not s[2]
finally:
    for n in nodes: n.stop()
    if upnp: upnp.kill()
    os.system("for i in 7 8 9; do ip netns del casa$i 2>/dev/null; done"); tb.clean()
print("RISULTATO:", "tutto bene" if good else "qualcosa non va")
sys.exit(not good)
