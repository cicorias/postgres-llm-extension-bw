# pg_llm_bgw — PostgreSQL 18 background worker → LLM (Rust / pgrx)

A PostgreSQL 18 extension written in Rust with [pgrx](https://github.com/pgcentralfoundation/pgrx) 0.18.
It registers a **static background worker** (BGW) at postmaster start, and exposes a SQL-callable
function `llm_ask(prompt text) → text` that proxies the prompt to a non-streaming LLM responses
API through a shared-memory slot guarded by an LWLock.

```
┌────────────┐  prompt   ┌──────────────────┐  HTTP   ┌─────────┐
│  SQL       │ ────────▶ │ shared memory    │ ──────▶ │   LLM   │
│  backend   │           │ (LlmShared +     │         │ (block- │
│ llm_ask()  │ ◀──────── │  PgLwLock)       │ ◀────── │  ing)   │
└────────────┘  response └──────────────────┘         └─────────┘
                              ▲ latch wake
                              │
                       ┌──────┴───────┐
                       │ bgw_main()   │   static BGW, always running
                       └──────────────┘
```

## Repository layout

```
bgworker1/                  ← workspace root
├── Cargo.toml              ← virtual workspace + shared release profile
├── mise.toml               ← tool versions + dev tasks (delegates to scripts/)
├── README.md
├── scripts/                ← shell logic for mise tasks
│   ├── _lib.sh             ← shared cluster vars + psql helper
│   ├── bootstrap.sh        ← install → preload → restart → create-ext
│   ├── create-ext.sh       ← CREATE DATABASE + CREATE EXTENSION
│   ├── logs.sh             ← tail server log
│   ├── pg-restart.sh       ← sequential stop → start
│   ├── preload.sh          ← idempotent shared_preload_libraries edit
│   ├── psql.sh             ← psql shell into the extension DB
│   └── smoke.sh            ← SELECT llm_ask('<prompt>')
└── pg_llm_bgw/             ← the extension crate
    ├── Cargo.toml
    ├── pg_llm_bgw.control
    └── src/
        ├── lib.rs          ← _PG_init, pg_module_magic!, SQL fns llm_ask + llm_provider
        ├── bgw.rs          ← background worker loop
        ├── shmem.rs        ← LlmShared + PgLwLock
        └── llm.rs          ← multi-provider blocking HTTP client
```

## Prerequisites

| Tool          | How to get it                                       |
|---------------|-----------------------------------------------------|
| **mise**      | <https://mise.jdx.dev>                              |
| **Rust 1.80+**| `mise use rust@latest` or rustup                    |
| **libclang**  | `sudo apt install -y libclang-dev` (Debian/Ubuntu)  |
| **PostgreSQL 18** | provided by mise via [vfox-postgres](https://github.com/mise-plugins/vfox-postgres) |
| **cargo-pgrx**| `cargo install cargo-pgrx --version 0.18.0 --locked`|

PostgreSQL is pinned by `mise.toml` (`postgres = "18.4"`). To activate this project's tools
in your shell:

```bash
cd bgworker1/
mise install            # installs Postgres 18.4 into ~/.local/share/mise/installs/postgres/18.4
mise use postgres       # adds it to PATH for this directory
```

> **About `mise use postgres`**: this project uses the
> [vfox-postgres](https://github.com/mise-plugins/vfox-postgres) mise plugin. Installing
> with `mise install postgres@latest` (or pinning a version like `18.4`) puts a full PG
> tree under `~/.local/share/mise/installs/postgres/<version>/`, including `pg_config`,
> `postgres`, `psql`, headers, and libraries. Any command run via `mise exec --` or in a
> shell after `mise use postgres` will see them on `PATH`.

## First-time setup

```bash
# 1. Install the dev tools (cargo-pgrx + libclang per Prerequisites).
# 2. Register the mise PG18 with pgrx — only needed once per machine:
mise run pgrx-init        # equivalent to:  cargo pgrx init --pg18 $(which pg_config)

# 3. One-shot bootstrap: build → install → enable shared_preload_libraries →
#    restart the pgrx-managed cluster → CREATE DATABASE + CREATE EXTENSION.
mise run bootstrap
```

After `bootstrap`, the cluster is running on **port 28818** with a Unix socket in
`~/.pgrx/`, the BGW is alive (look for `postgres: pg_llm_bgw` in `ps`), and the
`pg_llm_bgw` database has the extension installed.

## Connecting from an external psql

`mise run psql` connects over the Unix socket and is the easiest path, but the
cluster also accepts TCP on `127.0.0.1:28818` with `trust` auth — useful for IDE
DB tools, JetBrains, DBeaver, pgcli, etc.

```bash
psql -h 127.0.0.1 -p 28818 -U <username> -d pg_llm_bgw
```

**What `<username>` is:** the OS user that ran `cargo pgrx init` becomes the
cluster superuser (pgrx invokes `initdb` as the current user). On a single-user
laptop that's just `$USER`. To be sure, list the cluster's roles:

```bash
psql -h 127.0.0.1 -p 28818 -d postgres -tAc "SELECT rolname FROM pg_roles WHERE rolsuper;"
# → cicorias        (your machine will show your own login)
```

Equivalently, on your own machine:

```bash
psql -h 127.0.0.1 -p 28818 -U "$USER" -d pg_llm_bgw
```

No password is required — `~/.pgrx/data-18/pg_hba.conf` allows
`host all all 127.0.0.1/32 trust` and the cluster runs with `listen_addresses = '*'`.
Lock these down before exposing the box to anything other than localhost.

## Running an LLM call

`llm.rs` follows **LangChain-style env-var conventions** and resolves the active
provider from the **postmaster's** environment (so the BGW inherits it). After
exporting variables, restart the cluster with `mise run pg-restart`.

### Provider resolution

1. If `LLM_PROVIDER` is set (`openai` | `azure` / `azure_openai` | `anthropic` / `claude`), it wins.
2. Otherwise auto-detect by env-var presence, in this order:
   `AZURE_OPENAI_ENDPOINT` → Azure · `ANTHROPIC_API_KEY` → Anthropic · `OPENAI_API_KEY` → OpenAI.
3. Fallback: **OpenAI with model `gpt-5.2`** (the call fails fast with
   `[openai] OPENAI_API_KEY not set` if no key is configured).

Inspect what the backend would resolve right now:

```sql
SELECT llm_provider();    -- → 'openai' | 'azure_openai' | 'anthropic'
```

### OpenAI

| Variable          | Required | Default                              |
|-------------------|----------|--------------------------------------|
| `OPENAI_API_KEY`  | ✅       | —                                    |
| `OPENAI_BASE_URL` |          | `https://api.openai.com/v1`          |
| `OPENAI_MODEL`    |          | `gpt-5.2`                            |

### Azure OpenAI

| Variable                    | Required | Default                                  |
|-----------------------------|----------|------------------------------------------|
| `AZURE_OPENAI_ENDPOINT`     | ✅       | — (e.g. `https://my-res.openai.azure.com`)|
| `AZURE_OPENAI_DEPLOYMENT`   | ✅       | — (the deployment name)                  |
| `AZURE_OPENAI_API_VERSION`  |          | `2025-04-01-preview`                     |
| `AZURE_OPENAI_API_KEY`      | one of   | static API-key auth                      |
| `AZURE_OPENAI_AD_TOKEN`     | one of   | pre-acquired AAD bearer token            |

**On AAD credentials:** the full async `azure_identity` `DefaultAzureCredential`
flow is incompatible with this blocking BGW. The supported pattern is to
pre-acquire a token in your launch wrapper:

```bash
export AZURE_OPENAI_AD_TOKEN=$(
  az account get-access-token \
    --resource https://cognitiveservices.azure.com/.default \
    --query accessToken -o tsv
)
mise run pg-restart
```

Refresh strategy (cron, systemd timer, etc.) and in-process token rotation are
follow-ups. When both `AZURE_OPENAI_AD_TOKEN` and `AZURE_OPENAI_API_KEY` are set,
the AAD token wins.

### Anthropic

| Variable             | Required | Default                          |
|----------------------|----------|----------------------------------|
| `ANTHROPIC_API_KEY`  | ✅       | —                                |
| `ANTHROPIC_BASE_URL` |          | `https://api.anthropic.com/v1`   |
| `ANTHROPIC_MODEL`    |          | `claude-sonnet-4-20250514`       |

### Cross-provider

| Variable          | Default |
|-------------------|---------|
| `LLM_MAX_TOKENS`  | `1024`  |

### Smoke

```bash
export OPENAI_API_KEY=sk-...        # or AZURE_*, or ANTHROPIC_API_KEY
mise run pg-restart
mise run smoke                       # SELECT llm_ask('hello world');
mise run smoke "summarize bgworkers in one sentence"
```

Without any provider configured, `mise run smoke` returns:

```
ERROR:  pg_llm_bgw: LLM call failed: [openai] OPENAI_API_KEY not set
```

That's the success signal that the full shmem + LWLock + latch round-trip works.

## mise tasks (cheat sheet)

Run `mise tasks` to list them, or `mise task info <name>` for details. Multi-step
shell logic lives in `scripts/`; mise tasks just dispatch.

| Task            | Backing script           | What it does                                           |
|-----------------|--------------------------|--------------------------------------------------------|
| `check`         | inline                   | `cargo check`                                          |
| `build`         | inline                   | Debug build                                            |
| `build-release` | inline                   | Release build                                          |
| `fmt`           | inline                   | `cargo fmt --all`                                      |
| `clippy`        | inline                   | `cargo clippy -- -D warnings`                          |
| `clean`         | inline                   | `cargo clean`                                          |
| `test`          | inline                   | `cargo test` (no Postgres started)                     |
| `pgrx-test`     | inline                   | `cargo pgrx test pg18` (boots temp PG)                 |
| `pgrx-init`     | inline                   | One-time pgrx registration of active PG18              |
| `install`       | inline                   | Release build + install into mise PG18                 |
| `preload`       | `scripts/preload.sh`     | Idempotent `shared_preload_libraries` edit             |
| `pg-start`      | inline                   | Start the pgrx-managed PG18 cluster                    |
| `pg-stop`       | inline                   | Stop the cluster                                       |
| `pg-status`     | inline                   | Cluster status                                         |
| `pg-restart`    | `scripts/pg-restart.sh`  | Sequential stop → start (use after env-var changes)    |
| `create-ext`    | `scripts/create-ext.sh`  | `CREATE DATABASE` + `CREATE EXTENSION`                 |
| `psql`          | `scripts/psql.sh`        | psql shell into the extension DB                       |
| `smoke`         | `scripts/smoke.sh`       | `SELECT llm_ask('<prompt>');` (prompt arg optional)    |
| `bootstrap`     | `scripts/bootstrap.sh`   | install → preload → pg-restart → create-ext            |
| `logs`          | `scripts/logs.sh`        | Tail the pgrx server log                               |

## Pgrx 0.18 gotchas hit while bootstrapping

- `pg_module_magic!()` only accepts `key = value` pairs in 0.18 despite docs/template
  suggesting `pg_module_magic!(c"name", VERSION)`. Use the no-arg form.
- Interrupt check: use the `check_for_interrupts!()` macro from the prelude.
  `pg_sys::CHECK_FOR_INTERRUPTS` does not exist in 0.18 bindings.
- BGW main signature: `#[pg_guard] #[unsafe(no_mangle)] pub extern "C-unwind" fn bgw_main(arg: pg_sys::Datum)`
- `_PG_init` signature: `#[pg_guard] pub extern "C-unwind" fn _PG_init()`
- Shared memory:
  `static FOO: PgLwLock<T> = unsafe { PgLwLock::new(c"name") };` plus
  `pgrx::pg_shmem_init!(FOO)` inside `_PG_init`.
- BGW registration: `BackgroundWorkerBuilder::new(...).set_function(...).set_library(...).load()`
  — there is no separate `BackgroundWorker::register()`.

## What to build next

1. Replace the 1 ms spin-poll in `llm_ask` with a proper `WaitLatch`/`SetLatch` round-trip.
2. Expand the single request slot into a fixed-size ring buffer so multiple sessions can
   queue concurrent requests.
3. Promote the env-var convention to Postgres GUCs (via `pgrx::guc::*`) so operators can
   `ALTER SYSTEM SET pg_llm_bgw.openai_model = '…'` without restarts.
4. Real Azure AAD credential support: integrate `azure_identity` with an internal tiny
   tokio runtime in the BGW thread so `DefaultAzureCredential` / managed identity work
   without a launch-wrapper token grab. Cache + auto-refresh tokens.
5. Add an `llm_request` table + trigger pattern so jobs can be fired and polled
   asynchronously instead of blocking the caller.
6. Add `pgvector`-compatible embedding functions through the same BGW/HTTP pattern.
