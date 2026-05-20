#!/usr/bin/env bash
# scripts/_lib.sh — shared variables for pg_llm_bgw dev tasks.
# Source this from other scripts:  source "$(dirname "$0")/_lib.sh"

set -euo pipefail

# pgrx-managed PG18 cluster (defaults match `cargo pgrx start pg18`).
PGRX_DATA_DIR="${PGRX_DATA_DIR:-$HOME/.pgrx/data-18}"
PGRX_SOCKET_DIR="${PGRX_SOCKET_DIR:-$HOME/.pgrx}"
PGRX_PORT="${PGRX_PORT:-28818}"

EXT_NAME="${EXT_NAME:-pg_llm_bgw}"
EXT_DB="${EXT_DB:-pg_llm_bgw}"

# Convenience: a fully-formed psql invocation against the pgrx cluster.
psql_pg() {
  psql -h "$PGRX_SOCKET_DIR" -p "$PGRX_PORT" "$@"
}
