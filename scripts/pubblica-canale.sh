#!/bin/sh
# Mette un file nel ramo `updates`, da cui i nodi leggono gli aggiornamenti.
# Uso (nelle GitHub Actions): pubblica-canale.sh <nome nel ramo> <file> <messaggio>
set -eu
name=$1 file=$(realpath "$2") message=$3
work=$(mktemp -d)
url="https://x-access-token:$GH_TOKEN@github.com/$GITHUB_REPOSITORY.git"
if ! git clone -q --depth 1 --branch updates "$url" "$work" 2>/dev/null; then
  git init -q -b updates "$work"
  git -C "$work" remote add origin "$url"
fi
cp "$file" "$work/$name"
cd "$work"
git add -- "$name"
if git diff --cached --quiet; then echo "niente di nuovo"; exit 0; fi
git -c user.name="github-actions[bot]" -c user.email="41898282+github-actions[bot]@users.noreply.github.com" \
  commit -q -m "$message"
git push -q origin updates
