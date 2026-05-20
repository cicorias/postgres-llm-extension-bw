#!/usr/bin/env bash
# scripts/psql.sh — open a psql shell against the extension's database.

source "$(dirname "$0")/_lib.sh"

exec psql -h "$PGRX_SOCKET_DIR" -p "$PGRX_PORT" -d "$EXT_DB" "$@"
