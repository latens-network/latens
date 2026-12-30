#!/usr/bin/env bash
# Prova generale di `latens update` nelle GitHub Actions, dopo la compilazione dei pacchetti: su ogni
# sistema un programma che finge di essere la 0.0.1 si aggiorna davvero ai pacchetti attestati.
# Parte da sola nei rami prova/** (job `prova` di release.yml).
# Uso: prova-aggiornamento.sh <cartella "ready"> <latens compilato con la funzione diagnostica>
set -euo pipefail
R=$(cd "$1" && pwd) OLD=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
W=$(mktemp -d); cd "$W"
mkdir srv && cp "$R"/dist/* "$R"/beta.json srv/
PY=$(command -v python3 || command -v python)
"$PY" -m http.server 8123 --bind 0.0.0.0 --directory srv >/dev/null 2>&1 & S=$!
trap 'kill $S' EXIT
export LATENS_URL_AGGIORNAMENTI=http://127.0.0.1:8123 LATENS_REF_DI_PROVA=${LATENS_REF_DI_PROVA:-$GITHUB_REF} LATENS_FINGE_VERSIONE=0.0.1
for _ in $(seq 50); do curl -sf $LATENS_URL_AGGIORNAMENTI/beta.json -o /dev/null && break; sleep 0.2; done

titolo() { echo; echo "=== $*"; }
# Verifica una condizione: con `set -e` un `[ ... ] && echo` falso passerebbe in silenzio.
vero() { local what=$1; shift; if "$@"; then echo "OK   $what"; else echo "ERRORE: non è vero: $what"; exit 1; fi; }
uguali() { cmp "$1" "$2" && echo "OK   $1 è quello del pacchetto"; }
rifiuta() { # rifiuta <cosa> <comando...>
  local what=$1; shift
  if "$@" > out.txt 2>&1; then cat out.txt; echo "ERRORE: accettato: $what"; exit 1; fi
  echo "OK   rifiutato: $what ($(grep -m1 Error out.txt || tail -1 out.txt))"
}

titolo "controlli"
"$OLD" update --data "$W/d" --beta --check
ls "$W/d/sigstore/trusted_root.json" && echo "OK   chiavi di Sigstore lette dal sito"
cp srv/beta.json srv/stable.json
rifiuta "versione di prova sul canale stabile" "$OLD" update --data "$W/d" --check
rm srv/stable.json
rifiuta "ref diverso dal tag" env -u LATENS_REF_DI_PROVA "$OLD" update --data "$W/d" --beta --check

vecchio() { mkdir -p "$1"; cp "$OLD" "$1/$(basename "$OLD")"; }

case "$(uname -s)" in
Linux)
  mkdir tgz && tar xzf srv/latens-linux-x86_64.tar.gz -C tgz --strip-components=1
  titolo "programma copiato a mano"
  vecchio mano
  cp srv/latens-linux-x86_64.tar.gz buono; printf x >> srv/latens-linux-x86_64.tar.gz
  rifiuta "pacchetto cambiato sul server" mano/latens update --data "$W/d" --beta --yes
  mv buono srv/latens-linux-x86_64.tar.gz
  uguali mano/latens "$OLD"
  mano/latens update --data "$W/d" --beta --yes
  uguali mano/latens tgz/latens

  titolo "AppImage"
  mkdir montata && vecchio montata/usr/bin && echo vecchia > L.AppImage && chmod +x L.AppImage
  APPDIR=$W/montata APPIMAGE=$W/L.AppImage montata/usr/bin/latens update --data "$W/d" --beta --yes
  uguali L.AppImage srv/Latens-x86_64.AppImage
  ./L.AppImage --appimage-extract-and-run update --help >/dev/null && echo "OK   si avvia"

  titolo ".deb con il servizio"
  sudo dpkg -i srv/latens_amd64.deb
  dpkg-deb -x srv/latens_amd64.deb deb
  sudo install -m 755 "$OLD" /usr/bin/latens
  rifiuta "senza sudo" /usr/bin/latens update --beta --yes
  P1=$(systemctl show -p MainPID --value latens)
  # Non `sudo -E`: il sudo delle Ubuntu recenti lo ignora.
  sudo env LATENS_URL_AGGIORNAMENTI=$LATENS_URL_AGGIORNAMENTI LATENS_REF_DI_PROVA=$LATENS_REF_DI_PROVA LATENS_FINGE_VERSIONE=0.0.1 \
    /usr/bin/latens update --beta --yes
  uguali /usr/bin/latens deb/usr/bin/latens
  sleep 5; systemctl is-active latens; P2=$(systemctl show -p MainPID --value latens)
  vero "servizio ripartito" [ "$P1" != "$P2" ]
  sudo ls -la /var/lib/latens/sigstore | head -4

  titolo ".rpm"
  docker run --rm --network host -v "$W:/w" -v "$(dirname "$OLD"):/old:ro" -e LATENS_URL_AGGIORNAMENTI -e LATENS_REF_DI_PROVA -e LATENS_FINGE_VERSIONE fedora:latest sh -ec '
    dnf -y -q install shadow-utils diffutils >/dev/null
    dnf -y -q install /w/srv/latens.x86_64.rpm # come nella guida
    cp /usr/bin/latens /tmp/giusto; install -m 755 /old/latens /usr/bin/latens
    /usr/bin/latens update --beta --yes; cmp /usr/bin/latens /tmp/giusto; echo "OK   /usr/bin/latens è quello del pacchetto"'
  ;;
Darwin)
  titolo "Latens.app"
  mkdir giusta app; ditto -x -k srv/Latens-macos-universal.zip giusta; ditto -x -k srv/Latens-macos-universal.zip app
  cp "$OLD" app/Latens.app/Contents/MacOS/latens
  app/Latens.app/Contents/MacOS/latens update --data "$W/d" --beta --yes
  uguali app/Latens.app/Contents/MacOS/latens giusta/Latens.app/Contents/MacOS/latens
  codesign --verify --deep app/Latens.app && echo "OK   firma dell'app integra"
  titolo "archivio"
  mkdir tgz && tar xzf srv/latens-macos-universal.tar.gz -C tgz --strip-components=1
  vecchio mano; mano/latens update --data "$W/d" --beta --yes; uguali mano/latens tgz/latens
  ;;
*)
  mkdir zip && /c/Windows/System32/tar.exe -xf srv/latens-windows-x64.zip -C zip; Z=$(echo zip/*)
  titolo "zip"
  vecchio mano; mano/latens.exe update --data "$W/d" --beta --yes; uguali mano/latens.exe "$Z/latens.exe"

  titolo "installer, con Latens acceso"
  MSYS_NO_PATHCONV=1 srv/Latens-windows-x64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
  I=$(cygpath "$LOCALAPPDATA")/Programs/Latens D=$(cygpath "$LOCALAPPDATA")/Latens
  "$I/latens-app.exe" & 
  for _ in $(seq 60); do [ -s "$D/interfaccia.txt" ] && break; sleep 1; done; sleep 5
  cp "$OLD" "$I/latens.exe"
  "$I/latens.exe" update --beta --yes | tee out.txt
  uguali "$I/latens.exe" "$Z/latens.exe"; uguali "$I/latens-app.exe" "$Z/latens-app.exe"
  for _ in $(seq 60); do rm -f "$I/latens-app.exe.precedente" 2>/dev/null && [ ! -e "$I/latens-app.exe.precedente" ] && break; sleep 1; done
  vero "il programma di prima non è più acceso" [ ! -e "$I/latens-app.exe.precedente" ]
  sleep 3; tasklist | grep -i latens-app && echo "OK   gira quello nuovo"
  taskkill //F //IM latens-app.exe
  ;;
esac
echo; echo "TUTTO OK"
