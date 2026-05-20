//! Background worker loop. Polls the shared slot, calls the LLM HTTP endpoint
//! synchronously, and writes the response back into the slot.

use crate::llm::call_llm;
use crate::shmem::LLM_SHARED;
use pgrx::bgworkers::{BackgroundWorker, SignalWakeFlags};
use pgrx::prelude::*;
use std::time::Duration;

#[pg_guard]
#[unsafe(no_mangle)]
pub extern "C-unwind" fn bgw_main(_arg: pg_sys::Datum) {
    BackgroundWorker::attach_signal_handlers(
        SignalWakeFlags::SIGHUP | SignalWakeFlags::SIGTERM,
    );
    BackgroundWorker::connect_worker_to_spi(Some("postgres"), None);

    log!("pg_llm_bgw: started");

    while BackgroundWorker::wait_latch(Some(Duration::from_millis(500))) {
        if BackgroundWorker::sighup_received() {
            // No reload work yet — placeholder for future GUC handling.
        }

        let prompt_text: Option<String> = {
            let mut guard = LLM_SHARED.exclusive();
            if guard.request.ready {
                let len = guard.request.prompt_len.min(guard.request.prompt.len());
                let s = std::str::from_utf8(&guard.request.prompt[..len])
                    .unwrap_or("")
                    .to_owned();
                guard.request.ready = false;
                Some(s)
            } else {
                None
            }
        };

        let Some(prompt) = prompt_text else { continue };

        log!("pg_llm_bgw: handling request ({} bytes)", prompt.len());
        match call_llm(&prompt) {
            Ok(text) => {
                let mut guard = LLM_SHARED.exclusive();
                let bytes = text.as_bytes();
                let len = bytes.len().min(guard.response.text.len());
                guard.response.text[..len].copy_from_slice(&bytes[..len]);
                guard.response.text_len = len;
                guard.response.error = false;
                guard.response.done = true;
            }
            Err(e) => {
                log!("pg_llm_bgw: LLM error: {}", e);
                let mut guard = LLM_SHARED.exclusive();
                let msg = e.as_bytes();
                let len = msg.len().min(guard.response.text.len());
                guard.response.text[..len].copy_from_slice(&msg[..len]);
                guard.response.text_len = len;
                guard.response.error = true;
                guard.response.done = true;
            }
        }
    }

    log!("pg_llm_bgw: shutting down");
}
