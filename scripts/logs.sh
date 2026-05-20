#!/usr/bin/env bash
# scripts/logs.sh — tail the pgrx Postgres server log.

set -euo pipefail

if compgen -G "$HOME/.pgrx/data-18/log/*.log" > /dev/null; then
  exec tail -F "$HOME/.pgrx/data-18/log/"*.log
elif [[ -f "$HOME/.pgrx/log/pg18.log" ]]; then
  exec tail -F "$HOME/.pgrx/log/pg18.log"
else
  echo "no pgrx server log found under \$HOME/.pgrx — has the cluster been started?" >&2
  exit 1
fi
