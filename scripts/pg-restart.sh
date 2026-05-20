#!/usr/bin/env bash
# scripts/pg-restart.sh — strictly sequential stop → start.
# (`mise`'s `depends = [...]` runs deps in parallel, which races stop+start.)

set -euo pipefail

cargo pgrx stop pg18
cargo pgrx start pg18
