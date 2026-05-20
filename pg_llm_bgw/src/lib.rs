//! pg_llm_bgw — PostgreSQL 18 background worker that proxies SQL-callable
//! prompts to an LLM responses API and returns the text result.
//!
//! Build / load:
//!   1. `cargo pgrx install --pg-config $(mise exec -- which pg_config)`
//!   2. Append to `postgresql.conf`:
//!        shared_preload_libraries = 'pg_llm_bgw'
//!   3. Export `LLM_API_KEY` (and optionally `LLM_API_URL`, `LLM_MODEL`,
//!      `LLM_MAX_TOKENS`) in the postmaster's environment before starting it.
//!   4. Restart the cluster, then `CREATE EXTENSION pg_llm_bgw;`.

use pgrx::bgworkers::{BackgroundWorkerBuilder, BgWorkerStartTime};
use pgrx::prelude::*;
use std::time::Duration;

mod bgw;
mod llm;
mod shmem;

use crate::llm::Provider;
use crate::shmem::LLM_SHARED;

::pgrx::pg_module_magic!();

/// Called by the postmaster when the library is loaded via
/// `shared_preload_libraries`. Registers shared memory and the static BGW.
#[allow(non_snake_case)]
#[pg_guard]
pub extern "C-unwind" fn _PG_init() {
    pgrx::pg_shmem_init!(LLM_SHARED);

    BackgroundWorkerBuilder::new("pg_llm_bgw")
        .set_type("pg_llm_bgw")
        .set_library("pg_llm_bgw")
        .set_function("bgw_main")
        .set_start_time(BgWorkerStartTime::RecoveryFinished)
        .set_restart_time(Some(Duration::from_secs(10)))
        .enable_spi_access()
        .load();
}

/// `llm_ask(prompt text) RETURNS text` — sends `prompt` to the BGW and waits
/// (spin + 1 ms sleep) for the response. Replace the spin-loop with a proper
/// latch wait once the scaffold is working.
#[pg_extern]
fn llm_ask(prompt: &str) -> String {
    {
        let mut guard = LLM_SHARED.exclusive();
        guard.response.done = false;
        guard.response.error = false;
        guard.response.text_len = 0;

        let bytes = prompt.as_bytes();
        let cap = guard.request.prompt.len();
        if bytes.len() > cap {
            error!(
                "pg_llm_bgw: prompt too large ({} bytes; max {})",
                bytes.len(),
                cap
            );
        }
        guard.request.prompt[..bytes.len()].copy_from_slice(bytes);
        guard.request.prompt_len = bytes.len();
        guard.request.ready = true;
    }

    // Spin up to ~60s; 1 ms per iteration. CHECK_FOR_INTERRUPTS keeps the
    // backend cancellable.
    for _ in 0..60_000u32 {
        {
            let guard = LLM_SHARED.share();
            if guard.response.done {
                let text = std::str::from_utf8(&guard.response.text[..guard.response.text_len])
                    .unwrap_or("")
                    .to_string();
                if guard.response.error {
                    error!("pg_llm_bgw: LLM call failed: {}", text);
                }
                return text;
            }
        }
        unsafe { pg_sys::pg_usleep(1_000) };
        check_for_interrupts!();
    }

    error!("pg_llm_bgw: timed out waiting for LLM response");
}

/// `llm_provider() RETURNS text` — returns the provider name that *this backend*
/// would resolve from its environment (`openai`, `azure_openai`, `anthropic`).
///
/// Note: the BGW reads the **postmaster's** environment, which is what actually
/// drives `llm_ask()` calls. In typical setups (env vars exported in the shell
/// before `cargo pgrx start pg18`) the postmaster and a child backend see the
/// same values, so this helper is reliable for debugging. If they diverge,
/// trust the BGW.
#[pg_extern]
fn llm_provider() -> String {
    Provider::resolve().name().to_string()
}

/// Required by `cargo pgrx test`.
#[cfg(test)]
pub mod pg_test {
    pub fn setup(_options: Vec<&str>) {}
    pub fn postgresql_conf_options() -> Vec<&'static str> {
        vec!["shared_preload_libraries='pg_llm_bgw'"]
    }
}
