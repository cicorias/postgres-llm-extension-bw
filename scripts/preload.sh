#!/usr/bin/env bash
# scripts/preload.sh — idempotently add the extension to shared_preload_libraries.

source "$(dirname "$0")/_lib.sh"

conf="$PGRX_DATA_DIR/postgresql.conf"
line="shared_preload_libraries = '$EXT_NAME'"

if [[ ! -f "$conf" ]]; then
  echo "error: $conf not found. Has the cluster been initialized? Try: mise run pgrx-init" >&2
  exit 1
fi

if grep -Fqx "$line" "$conf"; then
  echo "already configured: $line"
  exit 0
fi

echo "$line" >> "$conf"
echo "appended to $conf:"
echo "  $line"
echo "(restart the cluster with 'mise run pg-restart' to take effect)"
