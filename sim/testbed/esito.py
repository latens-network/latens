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
if heads[len(heads)//2] < want * 0.9: sys.exit("FALLITO: mancano teste")
