#!/usr/bin/env bash
# scripts/create-ext.sh — ensure the target database exists and CREATE EXTENSION.

source "$(dirname "$0")/_lib.sh"

if psql_pg -d postgres -tAc \
     "SELECT 1 FROM pg_database WHERE datname='$EXT_DB';" \
     | grep -q 1; then
  echo "database '$EXT_DB' already exists"
else
  psql_pg -d postgres -c "CREATE DATABASE \"$EXT_DB\";"
fi

psql_pg -d "$EXT_DB" -c "CREATE EXTENSION IF NOT EXISTS \"$EXT_NAME\";"
