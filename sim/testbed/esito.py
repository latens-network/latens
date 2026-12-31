import csv, json, sys
root, want = sys.argv[1], int(sys.argv[2])
last = {}
for r in csv.DictReader(open(root + "/stato.csv")): last[r["nodo"]] = r
heads = sorted(int(r["teste_viste"] or 0) for r in last.values())
copied = sorted(int(r["registri_copiati"] or 0) for r in last.values())
print("nodi", len(last), "teste viste min/mediana/max", heads[0], heads[len(heads)//2], heads[-1], "attese", want, "| registri copiati mediana", copied[len(copied)//2])
# Traffico per nodo dopo 30 minuti, MB al giorno: tutti i nodi app insieme.
rows = {}
for r in csv.DictReader(open(root + "/traffico.csv")):
    if r["ruolo"] != "bootstrap": rows.setdefault(r["nodo"], []).append((float(r["t"]), int(r["inviati"]) + int(r["ricevuti"])))
v = []
for x in rows.values():
    x = [p for p in x if p[0] >= 1800]
    if len(x) > 5: v.append((x[-1][1] - x[0][1]) / (x[-1][0] - x[0][0]) * 86400 / 1e6)
v.sort()
if v: print(f"ESITO MB/giorno per nodo: media {sum(v)/len(v):.0f}, mediana {v[len(v)//2]:.0f}, min {v[0]:.0f}, max {v[-1]:.0f}, nodi {len(v)}")

# Andamento: finite le prime copie dei registri il traffico deve scendere. Conta solo la parte finale.
def med(v): v = sorted(v); return v[len(v)//2] if v else 0
def rate(t0, t1):
    out = []
    for x in rows_all.values():
        y = [p for p in x if t0 <= p[0] <= t1]
        if len(y) > 1: out.append((y[-1][1] - y[0][1]) / (y[-1][0] - y[0][0]) * 86400 / 1e6)
    return out
rows_all = {}
for r in csv.DictReader(open(root + "/traffico.csv")):
    if r["ruolo"] != "bootstrap": rows_all.setdefault(r["nodo"], []).append((float(r["t"]), int(r["inviati"]) + int(r["ricevuti"])))
end = max(p[0] for x in rows_all.values() for p in x)
copies = {}
for r in csv.DictReader(open(root + "/stato.csv")):
    copies.setdefault(int(float(r["t"])) // 1200, {}).setdefault(r["nodo"], []).append((int(r["registri_copiati"] or 0), int(r["veilid_giu_bps"] or 0) + int(r["veilid_su_bps"] or 0)))
for w in range(int(end) // 1200):
    v = rate(w * 1200, (w + 1) * 1200); c = copies.get(w, {})
    print(f"FINESTRA {w*20:3d}-{w*20+20:3d} min: MB/giorno mediana {med(v):.0f} media {sum(v)/max(1,len(v)):.0f} | registri copiati {med([x[-1][0] for x in c.values()])} | veilid MB/giorno {med([x[-1][1] for x in c.values()])*0.0864:.0f}")
v = rate(end - 3600, end)
print(f"REGIME (ultima ora): mediana {med(v):.0f}, media {sum(v)/len(v):.0f} MB/giorno")
import glob, re
tot = {}; k = 0
for f in glob.glob(root + "/nodo*/nodo.log"):
    L = []
    for l in open(f, errors="replace"):
        m = re.match(r"latens ops t=(\d+) (.*)", l)
        if m: L.append((int(m[1]), {a: (int(b), int(c)) for a, b, c in re.findall(r"(\S+)=(\d+)/(\d+)B", m[2])}))
    if len(L) < 5: continue
    last = L[-1]; first = next(x for x in L if x[0] >= last[0] - 3600); h = (last[0] - first[0]) / 3600
    if h <= 0: continue
    k += 1
    for a, (n, b) in last[1].items():
        n0, b0 = first[1].get(a, (0, 0)); t = tot.setdefault(a, [0, 0]); t[0] += (n - n0) / h; t[1] += (b - b0) / h
for a, (n, b) in sorted(tot.items(), key=lambda x: -x[1][0])[:40]: print(f"OPS {a}: {n/k:.1f} all'ora per nodo, {b/k/1024:.0f} KB/ora")
if heads[len(heads)//2] < want * 0.9: sys.exit("FALLITO: mancano teste")
