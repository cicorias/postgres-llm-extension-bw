#!/usr/bin/env bash
# scripts/smoke.sh — end-to-end smoke test: call llm_ask via psql.
# Prompt may be passed as $1; otherwise a default is used.

source "$(dirname "$0")/_lib.sh"

prompt="${1:-hello world}"
escaped=${prompt//\'/\'\'}   # escape single quotes for SQL

psql_pg -d "$EXT_DB" -c "SELECT llm_ask('$escaped');"
