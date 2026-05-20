#!/usr/bin/env bash
# scripts/bootstrap.sh — full first-time setup, in strict order.
# Each step is independent and idempotent; safe to re-run.

set -euo pipefail
cd "$(dirname "$0")/.."

mise run install
./scripts/preload.sh
./scripts/pg-restart.sh
./scripts/create-ext.sh
