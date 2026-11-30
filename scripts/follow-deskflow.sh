#!/usr/bin/env bash
# Démarre audiobridge quand une session Deskflow/Waynergy est établie (TCP 24800)
# et l'arrête quand elle se coupe. Fonctionne sur macOS (lsof) et Linux (ss).
# Usage : follow-deskflow.sh receive --output "KT_USB"     (ou)   follow-deskflow.sh send --device BlackHole
set -u
PORT="${DESKFLOW_PORT:-24800}"
BIN="${AUDIOBRIDGE_BIN:-audiobridge}"
pid=""

connected() {
  if command -v ss >/dev/null 2>&1; then
    ss -Htn state established "( sport = :$PORT or dport = :$PORT )" | grep -q .
  else
    lsof -nP -iTCP:"$PORT" -sTCP:ESTABLISHED >/dev/null 2>&1
  fi
}
cleanup() { [ -n "$pid" ] && kill "$pid" 2>/dev/null; exit 0; }
trap cleanup INT TERM

while true; do
  if connected; then
    if [ -z "$pid" ] || ! kill -0 "$pid" 2>/dev/null; then
      echo "deskflow connecté -> démarrage de audiobridge $*"
      "$BIN" "$@" & pid=$!
    fi
  elif [ -n "$pid" ]; then
    echo "deskflow déconnecté -> arrêt"
    kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; pid=""
  fi
  sleep 2
done
