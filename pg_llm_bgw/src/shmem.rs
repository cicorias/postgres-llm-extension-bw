//! Shared-memory request/response slot used by the SQL backend (`llm_ask`) and
//! the background worker (`bgw_main`).
//!
//! The scaffold uses a single slot guarded by one LWLock. Replace with a ring
//! buffer or per-backend slots once the end-to-end path works.

use pgrx::lwlock::PgLwLock;
use pgrx::shmem::PGRXSharedMemory;

pub const PROMPT_CAPACITY: usize = 4096;
pub const RESPONSE_CAPACITY: usize = 16384;

#[derive(Copy, Clone)]
#[repr(C)]
pub struct LlmRequest {
    pub prompt: [u8; PROMPT_CAPACITY],
    pub prompt_len: usize,
    pub ready: bool,
}

impl Default for LlmRequest {
    fn default() -> Self {
        Self { prompt: [0; PROMPT_CAPACITY], prompt_len: 0, ready: false }
    }
}

#[derive(Copy, Clone)]
#[repr(C)]
pub struct LlmResponse {
    pub text: [u8; RESPONSE_CAPACITY],
    pub text_len: usize,
    pub done: bool,
    pub error: bool,
}

impl Default for LlmResponse {
    fn default() -> Self {
        Self {
            text: [0; RESPONSE_CAPACITY],
            text_len: 0,
            done: false,
            error: false,
        }
    }
}

#[derive(Copy, Clone, Default)]
#[repr(C)]
pub struct LlmShared {
    pub request: LlmRequest,
    pub response: LlmResponse,
}

unsafe impl PGRXSharedMemory for LlmRequest {}
unsafe impl PGRXSharedMemory for LlmResponse {}
unsafe impl PGRXSharedMemory for LlmShared {}

/// The single shared slot. Initialized in `_PG_init` via `pg_shmem_init!`.
pub static LLM_SHARED: PgLwLock<LlmShared> = unsafe { PgLwLock::new(c"pg_llm_bgw_shared") };
