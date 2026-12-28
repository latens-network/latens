#!/usr/bin/env bash
# Confronto tra due versioni nel banco di prova: la stessa rete con la prima e poi con la seconda.
#
# Uso: bash confronto.sh VERSIONE1 VERSIONE2 [opzioni di scala.sh...]   (es. v0.3.1 master --ore 2)
# Chiede la password una volta sola, all'inizio, poi lavora da solo: si può chiudere il terminale.
# Alla fine il risultato è in ~/latens-tb/confronto.txt (l'ultima riga è FINITO).
set -u
QUI=$(cd "$(dirname "$0")" && pwd)
if [ "$(id -u)" -ne 0 ]; then
  exec sudo env HOME_UTENTE="$HOME" UTENTE="$USER" bash "$QUI/confronto.sh" "$@"
fi
TB=$HOME_UTENTE/latens-tb
if [ -z "${STACCATO:-}" ]; then
  if pgrep -f "testbed.py (run|sweep)" >/dev/null; then echo "C'è già una prova in corso: non parto."; exit 1; fi
  STACCATO=1 setsid nohup bash "$QUI/confronto.sh" "$@" >/dev/null 2>&1 </dev/null &
  echo "Partito. Puoi chiudere: il risultato sarà in $TB/confronto.txt"
  exit 0
fi
A=$1; B=$2; shift 2
exec > "$TB/confronto.txt" 2>&1
for V in "$A" "$B"; do
  echo "################ $V: $(date '+%d/%m %H:%M')"
  bash "$QUI/scala.sh" --ramo "$V" "$@" > "$TB/confronto-$V.txt" 2>&1 || echo "scala.sh si è fermato con errore"
  # Commit provato, errori e confronto; il resto è nel file della versione.
  grep -a -E '^commit |FALLIT|NON TROVATO|Traceback' "$TB/confronto-$V.txt"
  sed -n '/^=== 4/,/^=== 5/p' "$TB/confronto-$V.txt" | sed '$d'
done
chown "$UTENTE" "$TB"/confronto*.txt
echo "FINITO $(date '+%d/%m %H:%M')"
