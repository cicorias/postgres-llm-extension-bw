# `Azure/kimojio-rs` — How and where to use it for async needs

**Query type:** Technical deep-dive — *where* this crate fits and *how* you use it from Rust async code.
**Source:** `Azure/kimojio-rs` · branch `main` · workspace version `0.16.3` · MIT-licensed.

---

## Executive summary

`Azure/kimojio-rs` is a **real, Microsoft-published Rust async runtime** — not a typo, not a transport layer, not built on tokio[^1]. It is a **thread-per-core, cooperatively scheduled async runtime for Linux** in which every awaitable I/O operation is backed by a single `io_uring` SQE/CQE pair[^2]. The published crate is `kimojio` (without `-rs`) on crates.io. It targets one specific use case: **low-latency, I/O-bound server workloads on Linux ≥ 5.15** where you want deterministic per-thread scheduling, no implicit locking, and direct access to `io_uring` features including NVMe passthrough[^3].

Use it for: a Linux-only data-plane process (TCP/TLS server, file shipper, log tailer, NVMe-backed I/O engine) that you'd otherwise build on tokio + io_uring shims. **Don't** use it as a drop-in replacement for tokio when calling Azure / OpenAI / Anthropic SDKs — those crates are tokio-based and there is no compatibility layer[^4]. In the context of this repository's `pg_llm_bgw` extension, kimojio is **not the right tool** for the BGW itself (single-threaded already, blocking HTTP is fine), but could be appropriate for a separate sidecar service.

---

## What it actually is

| Question | Answer |
|---|---|
| Async runtime? | ✅ Yes — `Runtime::new`, `block_on`, cooperative scheduler[^5] |
| Built on tokio? | ❌ No — replaces it; no `tokio` dependency anywhere in the workspace[^1] |
| Uses `futures` crate? | ✅ `futures = "0.3"` for combinator/trait reuse[^6] |
| io_uring? | ✅ All I/O via `rustix` + `rustix-uring`; kernel ≥ 5.15 required[^7] |
| TLS? | ✅ Optional via `kimojio-tls` (OpenSSL); `TlsContext::server/client`[^8] |
| `async`/`await`? | ✅ Including proc-macros `#[kimojio::main]` and `#[kimojio::test]`[^9] |
| Send/Sync? | ❌ Runtime, all primitives are explicitly `!Send + !Sync`; one runtime per thread[^10] |
| Cross-thread comms? | ⚠️ Possible via `RuntimeHandle::open_channel_sync` and `MessagePipe` (the one Send-friendly primitive)[^11] |
| Platforms? | Linux only |

The project's own framing[^12]:

> Kimojio uses a **single-threaded, cooperatively scheduled** runtime. Task scheduling is fast and consistent because **tasks do not migrate between threads**. This design works well for **I/O-bound workloads with fine-grained tasks and minimal CPU-bound work**.
>
> Because Kimojio **does not include automatic load balancing**, developers have full control over concurrency and task distribution. This reduces implicit synchronization overhead but **requires manual handling if multi-threaded execution is needed**.

Key characteristics (verbatim from README)[^12]:
- Single-threaded, cooperative scheduling.
- Consistent task scheduling overhead.
- Asynchronous disk I/O via io_uring.
- Explicit control over concurrency and load balancing.
- No locks, atomics, or other thread synchronization.

---

## Architecture at a glance

```mermaid
graph TD
    A["#[kimojio::main]<br/>async fn main()"] -->|expands to| B["kimojio::run(0, async { … })"]
    B --> C["Runtime::new(thread_index, Configuration)"]
    C --> D["runtime.block_on(main)"]
    D --> E["Event loop:<br/>submit_and_complete_io_all → poll tasks"]

    E -->|all I/O| F[("io_uring<br/>SQ / CQ rings")]
    F -->|kernel ≥ 5.15| G["Linux io_uring"]

    H["TaskState<br/>(thread-local)"] -.uses.- E
    I["VirtualClock<br/>(feature)"] -.uses.- H
    J["RingFuture&lt;T,C&gt;<br/>(one SQE + opt LinkTimeout)"] -.poll.- E

    subgraph "Cross-thread bridge (one of two!Send-friendly paths)"
      K["RuntimeHandle<br/>(Clone, Send)"]
      L["MessagePipe<br/>(OS pipe fds)"]
    end
    K -->|open_channel_sync| D
    L -->|invokes| D

    subgraph "Single-thread async primitives (all !Send)"
      M["AsyncChannel / Sender / Receiver"]
      N["AsyncLock, AsyncSemaphore,<br/>AsyncRWLock, AsyncEvent"]
      O["CancellationToken"]
      P["oneshot, BufferPipe"]
    end
    M & N & O & P -.scheduled by.- E
```

---

## Where you'd actually use it

### Sweet-spot workloads

1. **Low-latency Linux TCP/TLS servers** where per-connection tasks live and die on one thread and you want predictable scheduling without tokio's work-stealing overhead. The shipped `tls-echo-server` example is the canonical template[^13].
2. **NVMe / O_DIRECT data plane** — `pread_polled` / `pwrite_polled` plus `io_uring_cmd` (feature-gated) give direct NVMe passthrough[^14]. The `copyfile` example is a `dd`-like utility built on `FuturesUnordered` with multiple in-flight io_uring ops[^15].
3. **Disk-heavy batch I/O on Linux** — bulk file copy, log shipping, snapshotting. No kernel thread pool for disk I/O; `read`/`write`/`pread`/`pwrite` go straight through io_uring[^16].
4. **Deterministic time-based tests** — the `virtual-clock` feature lets `sleep`, `sleep_until`, `timeout_at`, and `*_with_deadline` complete in microseconds of wall time while exercising minutes of virtual time. Use the idle-advance callback for auto-fast-forwarding[^17].

### Specifically not for

| Use case | Why not |
|---|---|
| Calling Azure / OpenAI / Anthropic SDKs | All Azure-SDK crates use **tokio + reqwest**; no kimojio compatibility layer[^4]. You'd need to bring up a separate tokio runtime alongside kimojio, defeating the point. |
| Cross-platform server | Linux only. No Windows/macOS support. |
| Older kernels | Hard requirement: Linux ≥ 5.15 — `run_with_configuration()` panics on older[^18]. |
| Multi-threaded auto-load-balancing | Explicit non-goal. Spawn N runtimes (one per core) yourself and shard load[^19]. |
| Inside this repo's `pg_llm_bgw` BGW | Postgres background workers are already single-threaded and our HTTP client is intentionally blocking. Bringing in kimojio adds an io_uring runtime to do work the BGW already does synchronously. |

### Where it could fit alongside `pg_llm_bgw`

If you wanted a high-throughput **out-of-process** LLM proxy / batcher that the BGW talks to over a Unix socket (relieving the BGW of blocking on HTTPS), a kimojio-based proxy is a fine fit: TLS over io_uring, per-connection tasks, deterministic latency. The BGW would just `connect_unix` to it. That's a real architectural option separate from anything currently in `pg_llm_bgw`.

---

## How to use it — minimum viable program

From the README[^20]:

```rust
use kimojio::{
    Errno,
    configuration::Configuration,
    operations::{self, OFlags},
};

#[kimojio::main]
async fn main() -> Result<(), Errno> {
    let flags = OFlags::CREATE | OFlags::RDWR;
    let fd = operations::open(c"/tmp/example.txt", flags, 0o644.into()).await?;
    let written = operations::write(&fd, b"hello world").await?;
    assert_eq!(written, 11);
    operations::close(fd).await?;
    Ok(())
}
```

What `#[kimojio::main]` expands to[^21]:

```rust
fn main() {
    match kimojio::run(0, async { /* original body */ }) {
        Some(Ok(output))       => output,
        Some(Err(panic_pl))    => std::panic::resume_unwind(panic_pl),
        None                   => panic!("Runtime shutdown_loop called"),
    }
}
```

The macro enforces at compile time: function must be `async`, must be named `main`, no parameters[^21].

### Cargo bootstrap

```toml
[dependencies]
kimojio = "0.16"             # default features include "tls"

# Test-only deterministic-clock feature
[dev-dependencies]
kimojio = { version = "0.16", features = ["virtual-clock"] }
```

Notable feature flags[^22]:

| Feature | Effect |
|---|---|
| `tls` (default) | Pulls in `kimojio-tls` (OpenSSL) |
| `setup_single_issuer` | Hot-path io_uring optimization; needs Linux ≥ 6.0 |
| `io_uring_cmd` | NVMe direct commands via `UringCmd80` (128-byte SQEs) |
| `virtual-clock` | Deterministic time for tests |
| `fault_injection` | Failure-path testing |
| `enter_stats` | io_uring `enter` syscall counters |

---

## Runtime entry-point reference

### `run` and `run_with_configuration`

```rust
// kimojio/src/lib.rs:167-177
pub fn run<Fut>(thread_index: u8, main: Fut)
    -> Option<Result<Fut::Output, Box<dyn std::any::Any + Send + 'static>>>
where Fut: Future + 'static;

// kimojio/src/lib.rs:223-234
pub fn run_with_configuration<Fut>(thread_index: u8, main: Fut, configuration: Configuration)
    -> Option<Result<Fut::Output, Box<dyn std::any::Any + Send + 'static>>>
where Fut: Future + 'static;
```

Return semantics[^23]:
- `None` → `operations::shutdown_loop()` was called.
- `Some(Err(_))` → the future panicked (payload returned).
- `Some(Ok(out))` → the future completed; `out` is its return value.

### `Runtime` struct + builder pattern

```rust
// kimojio/src/runtime.rs (struct, ~line 220)
pub struct Runtime {
    busy_poll: BusyPoll,
    exit_behavior: ExitBehavior,
    server_pipe: OwnedFd,
    client_pipe: OwnedFd,
    _not_send: std::marker::PhantomData<*const ()>, // explicitly !Send + !Sync
}

// kimojio/src/runtime.rs:~233
pub fn new(thread_index: u8, configuration: Configuration) -> Self;

// kimojio/src/runtime.rs:~253
pub fn get_handle(&self) -> RuntimeHandle;

// kimojio/src/runtime.rs:~257-271
pub fn block_on<Fut>(&mut self, main: Fut)
    -> Option<Result<Fut::Output, Box<dyn std::any::Any + Send + 'static>>>
where Fut: Future + 'static;
```

[^24]

### `Configuration` builder

```rust
// kimojio/src/configuration.rs:~22
#[derive(Default)]
pub struct Configuration { /* trace, busy_poll, exit_behavior */ }

impl Configuration {
    pub fn new() -> Self;
    pub fn set_trace_buffer_manager(self, mgr: Box<dyn TraceConfiguration>) -> Self;
    pub fn set_busy_poll(self, busy_poll: BusyPoll) -> Self;
    pub fn set_exit_behavior(self, exit_behavior: ExitBehavior) -> Self;
}

pub enum BusyPoll { #[default] Never, Always, Until(Duration) }
pub enum ExitBehavior { #[default] WhenEmpty, WhenMainTaskCompletes }
```

[^25]

### Cross-thread injection — `RuntimeHandle`

This is how an external thread (e.g. a tokio worker, or a Postgres backend) can submit work into a running kimojio runtime:

```rust
// kimojio/src/runtime_handle.rs:~72
pub fn open_channel_sync<F, T, R>(&self, f: F)
    -> Result<RuntimeClientPipeSync<T, R>, Errno>
where
    F: AsyncFnMut(T) -> R + 'static + Send + Clone,
    T: Send + 'static,
    R: Send + 'static;

// kimojio/src/runtime_handle.rs:~117
impl<T: Send, R: Send> RuntimeClientPipeSync<T, R> {
    pub fn invoke(&self, value: T) -> Result<R, Errno>;  // BLOCKING call
}
```

`invoke_sync` calls are serialized per channel — for parallelism open multiple channels[^26]. `RuntimeClientPipeSync::Drop` automatically closes.

---

## I/O surface — what you can `await`

Every operation is `Future<Output = Result<T, Errno>>` backed by one io_uring SQE[^27]. Full master table is in the [I/O reference](#io-master-table) below. Highlights:

### Files

`open`, `read`, `read_with_deadline`, `read_with_timeout`, `readv`, `pread`, `pread_polled`, `write`, `write_with_deadline`, `write_with_timeout`, `writev`, `pwrite`, `pwrite_polled`, `close`, `stat`, `fstat`, `fsync`, `sync_file_range`, `fallocate`, `fadvise`, `madvise`, `link`, `symlink`, `mkdir`, `rmdir`, `unlink`, `rename`. All io_uring-backed; no kernel thread pool involved[^16].

### Networking

`socket` (async fn), `bind`/`listen` (sync), `accept`, `connect`, `connect_unix`, `shutdown`, `send`, `recv`, `sendmsg`, `recvmsg`[^28].

Helper layer in `socket_helpers.rs`[^29]:

```rust
pub async fn create_server_socket(port: u16) -> Result<OwnedFd, Errno>;     // SO_REUSEADDR + TCP_NODELAY + listen
pub async fn create_client_socket(sock_addr: &SocketAddr) -> Result<OwnedFd, Errno>; // TCP_NODELAY + keep-alive
pub fn enable_tcp_keep_alive(socket: &OwnedFd, idle: Duration, interval: Duration, probes: u32);
pub fn update_accept_socket(socket: &OwnedFd);  // call on each accepted fd
```

### Streams

```rust
pub trait AsyncStreamRead {
    fn try_read<'a>(&'a mut self, buf: &'a mut [u8], deadline: Option<Instant>)
        -> impl Future<Output = Result<usize, Errno>> + 'a;
    fn read<'a>(&'a mut self, buf: &'a mut [u8], deadline: Option<Instant>)
        -> impl Future<Output = Result<(), Errno>> + 'a;     // read-exact
}

pub trait AsyncStreamWrite {
    fn write(&mut self, buf: &[u8], deadline: Option<Instant>) -> impl Future<…>;
    fn writev(&mut self, bufs: &mut [IoSlice<'_>], deadline: Option<Instant>) -> impl Future<…>;
    fn shutdown(&mut self) -> impl Future<Output = Result<(), Errno>>;
    fn close(&mut self)    -> impl Future<Output = Result<(), Errno>>;
}

pub trait SplittableStream {
    type ReadStream: AsyncStreamRead;
    type WriteStream: AsyncStreamWrite;
    async fn split(self) -> Result<(Self::ReadStream, Self::WriteStream), Errno>;
}

pub struct OwnedFdStream { /* 16 KiB read buffer */ }   // concrete fd-stream wrapper
```

[^30]

### TLS

```rust
let tls = TlsContext::from_openssl(ssl_ctx);
let stream: TlsStream = tls.server(bufsize, socket, deadline).await?;   // also .client(…)
// stream impls AsyncStreamRead + AsyncStreamWrite + SplittableStream
```

[^31]

### Time

```rust
pub fn sleep(duration: Duration)            -> SleepFuture<'static>;
pub fn sleep_until(deadline: Instant)       -> SleepFuture<'static>;
pub async fn timeout_at<F: Future>(deadline: Instant, future: F)
    -> Result<F::Output, TimeoutError>;
pub async fn with_timeout_warning<F: FusedFuture>(fut: F, dur: Duration, warning: impl FnOnce()) -> F::Output;
```

`SleepFuture::cancel(Pin<&mut Self>)` cancels in flight[^32]. With `virtual-clock`, these all respect the virtual time[^17].

### Tasks

```rust
pub fn spawn_task<Fut>(future: Fut) -> TaskHandle<Fut::Output>;   // single-threaded, on current runtime
pub fn yield_io()  -> SetYieldCpuFuture;     // resume after I/O completions
pub fn yield_cpu() -> SetYieldCpuFuture;     // resume after CPU-priority tasks
pub fn shutdown_loop();                       // make run() return None
pub fn nop() -> UnitFuture<'static>;          // io_uring round-trip
```

[^33]

### Raw io_uring & NVMe (feature `io_uring_cmd`)

```rust
pub fn uring_cmd(fd: &impl AsFd, op: u32, cmd: [u8; 80]) -> UringCmdFuture<'_>;
pub fn uring_cmd_polled(fd: &impl AsFd, op: u32, cmd: [u8; 80]) -> UringCmdFuture<'_>;
```

Used against `/dev/ngXnY` NVMe generic fds for direct admin/IO commands[^34].

---

## Synchronization primitives — all `!Send + !Sync`

Eight of nine primitives use `Rc<…>` + `Cell` / `UnsafeCell` and carry `static_assertions::const_assert!(impls!(…: !Send & !Sync))`[^35]. They are designed for tasks within a *single* runtime/thread. The one exception is `MessagePipe`, which is the **intentional cross-thread bridge** built on OS pipe fds and requires `T: Send`[^36].

| Type | Constructor | Use case |
|---|---|---|
| `Sender<T>` / `Receiver<T>` | `async_channel()` | Rendezvous (zero-buffer) MPMC[^37] |
| `SenderUnbounded<T>` / `ReceiverUnbounded<T>` | `async_channel_unbounded()` / `…_with_capacity(n)` | Unbounded MPMC, `send` never blocks; `_with_capacity` is a pre-alloc hint only[^37] |
| `SenderOneshot<T>` / `ReceiverOneshot<T>` | `oneshot()` | Single-use rendezvous (`send` and `recv` consume self)[^38] |
| `AsyncLock<T>` | `AsyncLock::new(value)` | Mutex; `lock().await`, `try_lock`, `lock_with_deadline`, `lock_with_timeout`; guard derefs to `&mut T`[^39] |
| `AsyncReaderWriterLock<T>` | doc-asserted module | Multi-reader / single-writer[^40] |
| `AsyncSemaphore` | — | Counting semaphore |
| `AsyncEvent` | — | Manual-reset signal; `wait_with_deadline`, `wait_with_timeout`, `set_wake_one` |
| `CancellationToken` | — | Propagate cancellation across tasks |
| `MessagePipe<Req, Resp>` | `make_message_pipe…` | **Cross-thread**, typed request/response over pipe fds[^36] |
| `BufferPipe` / `BufferReadStream` / `BufferWriteStream` | — | In-memory buffer pipes for stream-stream connections |

---

## Virtual clock — why deterministic tests are a first-class feature

Behind feature `virtual-clock`. Once enabled, `virtual_clock_enable(true)` swaps `Instant::now()` for a per-thread virtual clock; `sleep`, `sleep_until`, `timeout_at` resolve when virtual time crosses their deadline[^41]. Two patterns:

**Auto-advance (idle callback):**

```rust
use std::time::Duration;
use kimojio::operations;

#[kimojio::test]
async fn retry_backoff_with_virtual_clock() {
    operations::virtual_clock_enable(true);
    operations::virtual_clock_set_idle_advance(|now, next| {
        next.map(|d| d.saturating_duration_since(now))
    });
    // sleep(1s), sleep(2s), sleep(4s) all complete instantly
    let result = retry_with_backoff(/* … */).await;
}
```

**Manual stepping:**

```rust
let mut sleep = std::pin::pin!(operations::sleep(Duration::from_secs(1)));
operations::poll_once(sleep.as_mut()).await;        // register the timer
operations::virtual_clock_advance(Duration::from_secs(1));
sleep.await.unwrap();
```

[^42]

Caveats[^43]:
- Real **io_uring timeouts** (e.g. `read_with_deadline`) are NOT virtualized — kernel still uses real time.
- Single-threaded only; `VirtualClockState` is `!Send + !Sync`.
- Time never advances on its own; tests must call `virtual_clock_advance*` or install the idle callback.
- API list: `virtual_clock_{enable,advance,advance_to,now,epoch,next_deadline,pending_timers,set_idle_advance,clear_idle_advance,has_idle_advance}`.

---

## Real examples shipped in the repo

The workspace ships **four binary examples** plus one `perf/` benchmark[^44]:

| Example | Source | Features required | Demonstrates |
|---|---|---|---|
| `copyfile` | `examples/src/bin/copyfile.rs` | — | `pread_polled`/`pwrite_polled`, `FuturesUnordered`, `io_scope`, O_DIRECT, `#[kimojio::main]` |
| `retry-backoff` | `examples/src/bin/retry_backoff.rs` | `virtual-clock` | `operations::sleep` + virtual clock; both auto-advance and manual-step patterns |
| `tls-echo-server` | `examples/src/bin/tls_echo_server.rs` | `tls` | `accept` loop + `spawn_task` per connection + `TlsContext::server` + `AsyncStreamRead`/`AsyncStreamWrite` |
| `virtual-time` | `examples/src/bin/virtual_time.rs` | `virtual-clock` | `Runtime::new` + `block_on` + sleep loop driven by virtual clock |
| `perf` | `perf/src/main.rs` | — | `run_with_configuration` + `BusyPoll::Always` benchmarking |

### `tls-echo-server` skeleton (what a typical kimojio service looks like)[^13]:

```rust
use kimojio::{
    AsyncStreamRead, AsyncStreamWrite,
    operations::{accept, spawn_task},
    socket_helpers::{create_server_socket, update_accept_socket},
    tlscontext::TlsContext,
};

#[kimojio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let tls = create_tls_context(&args.cert, &args.key, &args.ca_cert)?;
    let listen_fd = create_server_socket(args.port).await?;

    loop {
        let conn = accept(&listen_fd).await?;
        update_accept_socket(&conn)?;
        let tls = tls.clone();
        spawn_task(async move {
            let mut stream = tls.server(16 * 1024, conn, None).await?;
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                let n = stream.try_read(&mut buf, None).await?;
                if n == 0 { break; }
                stream.write(&buf[..n], None).await?;
            }
            Ok::<_, kimojio::Errno>(())
        });
    }
}
```

### `retry-backoff` (deterministic test of exponential backoff)[^17]:

```rust
#[kimojio::test]
async fn retry_backoff_with_virtual_clock() {
    operations::virtual_clock_enable(true);
    let epoch = operations::virtual_clock_epoch();
    operations::virtual_clock_set_idle_advance(|now, next| {
        next.map(|d| d.saturating_duration_since(now))
    });

    let service = FlakyService::new(3);
    let result  = retry_with_backoff(|| service.call(), 5, Duration::from_secs(1)).await;
    assert_eq!(result, Ok("success"));
    assert_eq!(                                  // virtual time: 1 + 2 + 4 = 7s
        operations::virtual_clock_now().duration_since(epoch),
        Duration::from_secs(7),
    );
}
```

---

## Kimojio vs the rest of the Azure-Rust ecosystem

The Azure org publishes **~25 public Rust repos** as of May 2026; the two relevant async stories are completely independent[^45]:

| Crate / Repo | Async stack | Purpose |
|---|---|---|
| `kimojio` / `Azure/kimojio-rs` | Custom io_uring runtime (`rustix-uring`); **no tokio** | Thread-per-core Linux runtime for low-latency I/O |
| `azure_core` / `Azure/azure-sdk-for-rust` | **tokio 1.49** (`rt-multi-thread`) + **reqwest 0.13** + rustls | Foundational HTTP pipeline for every Azure SDK crate |
| `typespec_client_core` (same repo) | tokio + reqwest | TypeSpec-generated client runtime |
| `azure_identity`, `azure_data_cosmos`, `azure_storage_blob`, `azure_messaging_eventhubs`, … | tokio (transitive) | Service SDKs |

**Practical implication:** there is no path from kimojio to the Azure SDK without running a tokio runtime alongside it. For anything that needs to call Azure services, use `azure_core` + tokio. For a kimojio-native data plane, you'd hand-write HTTP/1.1 or HTTP/2 on top of `TlsStream` and `recv`/`send` if you really need it.

---

## Confidence assessment

| Claim | Confidence | Basis |
|---|---|---|
| `Azure/kimojio-rs` exists and is the intended target | High | Repo resolves HTTP 200; README, Cargo.toml, sources all fetched verbatim[^1][^46] |
| API signatures (Runtime, operations, primitives) | High | Reproduced verbatim from `raw.githubusercontent.com` source files with line ranges[^23][^27][^35] |
| Async runtime, not built on tokio | High | Workspace `Cargo.toml` has no tokio dep; `rustix-uring` is the only event source[^1][^6] |
| Linux ≥ 5.15 requirement | High | Quoted from README + verified `run_with_configuration` kernel check[^7][^18] |
| Azure SDK uses tokio + reqwest | High | Multiple Cargo.toml feature lists quoted from the SDK repo[^4] |
| Not suitable for `pg_llm_bgw` BGW itself | Medium-high | Inferred from architectural fit: BGW is single-threaded, our HTTP is blocking, kimojio adds io_uring runtime where none is needed |
| Sidecar/proxy use case is reasonable | Medium | Plausible from feature set (TLS, accept loop, low latency); no example in the repo of this exact integration |
| Crates.io version `0.16.3` | Medium-high | Confirmed from workspace `Cargo.toml`; crates.io HTML returned 403 to research fetch (bot block), so not double-checked there[^46] |
| Examples count (4 bin + 1 perf) | High | Enumerated from `examples/Cargo.toml` `[[bin]]` entries[^44] |
| Whether kimojio currently has stability guarantees / SemVer | Low | No CHANGELOG.md in the repo[^47]; `edition = "2024"`; pre-1.0 (`0.16.x`) suggests "expect breakage" |

**Assumptions made (note for the user):**
- I assumed "for async needs" means async-runtime needs, not async-Azure-SDK needs. If you actually wanted the latter, the answer is "use `azure_core` + tokio," and kimojio is irrelevant.
- I assumed the user's existing context is the `pg_llm_bgw` work in this repository; that drove the "where kimojio does and doesn't fit" framing.
- AAD/Managed-Identity integration was already discussed in the `pg_llm_bgw` README; that's tangential to kimojio itself.

---

## Key repositories summary

| Repo | URL | Purpose |
|---|---|---|
| `Azure/kimojio-rs` | <https://github.com/Azure/kimojio-rs> | The runtime itself (this report's subject) |
| `Azure/azure-sdk-for-rust` | <https://github.com/Azure/azure-sdk-for-rust> | tokio + reqwest based Azure SDK |
| `Azure/typespec-rust` | <https://github.com/Azure/typespec-rust> | Code generator for the SDK |
| `Azure/azure-kusto-rust` | <https://github.com/Azure/azure-kusto-rust> | Kusto client (alpha, runtime-agnostic via `azure_core`) |
| `Azure/tokio-uds-windows`, `Azure/mio-uds-windows`, `Azure/hyperlocal-windows` | (stale 2022) | Historical Windows UDS shims |

---

## Footnotes

[^1]: Workspace `Cargo.toml` (root) — `members = ["kimojio", "kimojio-macros", "kimojio-tls", "perf", "examples"]`. Dependencies include `rustix`, `rustix-uring`, `futures = "0.3"`, `libc`, `intrusive-collections`, `pin-project-lite`, `zerocopy`, `roaring`, `openssl`. Critically, **no `tokio` dependency**. Source: <https://raw.githubusercontent.com/Azure/kimojio-rs/main/Cargo.toml>.
[^2]: `kimojio/src/ring_future.rs:33-42` defines `UnitFuture`, `UsizeFuture`, `OwnedFdFuture`, `UringCmdFuture` — all aliases over `RingFuture<'a, T, C>` which submits one SQE and awaits one CQE.
[^3]: `kimojio/src/lib.rs` — published crate name is `kimojio` (the `-rs` is a repo convention only). MIT-licensed; copyright Microsoft Corporation.
[^4]: `Azure/azure-sdk-for-rust:sdk/core/azure_core/Cargo.toml` — `default = ["reqwest", "reqwest_deflate", "reqwest_gzip", "reqwest_rustls", "tokio"]`. Workspace-level `Cargo.toml` pins `tokio = { version = "1.49", default-features = false, features = ["macros", "time"] }` and `reqwest = "0.13.2"`.
[^5]: `kimojio/src/runtime.rs:~220-271` — `pub struct Runtime`, `Runtime::new(thread_index, configuration)`, `Runtime::block_on<Fut>(&mut self, main: Fut)`.
[^6]: Root `Cargo.toml` workspace dependencies: `futures = "0.3"` and `use futures::Future;` at `kimojio/src/lib.rs:7`. The `lints.rust` block sets `async_fn_in_trait = "allow"`.
[^7]: README — "Kimojio requires Linux Kernel of at least version 5.15 for sufficient I/O uring support."
[^8]: `kimojio/src/tlscontext.rs:18-57` — `TlsContext::from_openssl`, `TlsContext::server(bufsize, socket, deadline)`, `TlsContext::client(…)`.
[^9]: `kimojio-macros/src/lib.rs:~18-38` and `~88-130` — `#[proc_macro_attribute] pub fn main` / `pub fn test`.
[^10]: `kimojio/src/runtime.rs` — `_not_send: std::marker::PhantomData<*const ()>`; `kimojio/src/async_lock.rs:~287` — `static_assertions::const_assert!(impls::impls!(AsyncLock<()>: !Send & !Sync));` (same pattern across all primitives except `MessagePipe`).
[^11]: `kimojio/src/runtime_handle.rs:~56-82` — `RuntimeHandle::open_channel<F,T,R>` (async, for use *within* the runtime) and `RuntimeHandle::open_channel_sync<F,T,R>` (blocking, for any thread). Both require `F: AsyncFnMut(T) -> R + 'static + Send + Clone` and `T, R: Send + 'static`.
[^12]: README.md verbatim — Project Description and Key Characteristics sections. Source: <https://raw.githubusercontent.com/Azure/kimojio-rs/main/README.md>.
[^13]: `examples/src/bin/tls_echo_server.rs` — TLS 1.3 echo server on `TcpListener`-via-`accept` with `spawn_task` per connection. Source: <https://raw.githubusercontent.com/Azure/kimojio-rs/main/examples/src/bin/tls_echo_server.rs>.
[^14]: `kimojio/Cargo.toml` features — `io_uring_cmd = []` (NVMe direct commands via 128-byte SQEs).
[^15]: `examples/src/bin/copyfile.rs` — `pread_polled`/`pwrite_polled`, `FuturesUnordered`, `io_scope`, O_DIRECT, configurable in-flight depth. Source: <https://raw.githubusercontent.com/Azure/kimojio-rs/main/examples/src/bin/copyfile.rs>.
[^16]: README — "Disk I/O in Kimojio is handled through io_uring, allowing asynchronous operations without relying on additional background threads. In some cases, the kernel may introduce a helper thread, but this is not part of the runtime itself."
[^17]: `docs/virtual-clock-guide.md` — full API surface and idle-advance pattern. Source: <https://raw.githubusercontent.com/Azure/kimojio-rs/main/docs/virtual-clock-guide.md>.
[^18]: `kimojio/src/lib.rs:223-234` — `run_with_configuration` validates kernel ≥ 5.15 and panics with a WSL upgrade hint on older.
[^19]: README — "Because Kimojio does not include automatic load balancing, developers have full control over concurrency and task distribution. […] requires manual handling if multi-threaded execution is needed."
[^20]: README hello-world block (verbatim). Source: README.md.
[^21]: `kimojio-macros/src/lib.rs:~75-84` — `quote!` expansion of `#[kimojio::main]`. Compile-time guards: function must be `async`, named `main`, with no parameters.
[^22]: `kimojio/Cargo.toml` `[features]` block.
[^23]: `kimojio/src/lib.rs:167-234` — `pub fn run`, `pub fn run_with_configuration`, with full doc comments on return value semantics.
[^24]: `kimojio/src/runtime.rs` lines as cited; `Runtime::block_on` event loop: `submit_and_complete_io_all → prepare_cohort → poll_task`; exit conditions: empty task set, main complete, or `shutdown_loop`; teardown drops all task futures while io_uring rings are alive so in-flight cancels can drain.
[^25]: `kimojio/src/configuration.rs:~9-72` — `ExitBehavior`, `BusyPoll`, `Configuration`, builder setters. Defaults: `BusyPoll::Never`, `ExitBehavior::WhenEmpty`, no trace buffer.
[^26]: `kimojio/src/runtime_handle.rs:~17-43` — "invoke and invoke_sync calls are serialized. If you need multiple calls to be in parallel, create multiple channels."
[^27]: `kimojio/src/ring_future.rs` overview — every awaitable is one SQE with optional `LinkTimeout` SQE.
[^28]: `kimojio/src/operations.rs:~239-393` for network operations and the synchronous `bind`/`listen` wrappers.
[^29]: `kimojio/src/socket_helpers.rs:14-70` — full file.
[^30]: `kimojio/src/async_stream.rs:14-112` — `AsyncStreamRead`, `AsyncStreamWrite`, `SplittableStream` traits and `OwnedFdStream` concrete impl with 16 KiB read buffer.
[^31]: `kimojio/src/tlsstream.rs:49-110` — `TlsStream` struct, handshake methods, and `AsyncStreamRead`/`AsyncStreamWrite`/`SplittableStream` impls (split halves are `TlsReadStream`/`TlsWriteStream` with `AsyncLock` over the shared fd).
[^32]: `kimojio/src/operations.rs` — `sleep`, `sleep_until`, `timeout_at`, `with_timeout_warning`, `SleepFuture::cancel`.
[^33]: `kimojio/src/operations.rs` — `spawn_task`, `yield_io`, `yield_cpu`, `shutdown_loop`, `nop`.
[^34]: `kimojio/src/operations.rs` — `uring_cmd`, `uring_cmd_polled` (feature `io_uring_cmd`).
[^35]: `kimojio/src/async_channel.rs`, `async_oneshot.rs`, `async_lock.rs`, `async_reader_writer_lock.rs`, `async_semaphore.rs`, `async_event.rs`, `cancellation_token.rs`, `buffer_pipe.rs` — every public type wrapped in `Rc<_>` with `static_assertions::const_assert!(impls!(_: !Send & !Sync))`.
[^36]: `kimojio/src/message_pipe.rs` — the lone cross-thread primitive; backed by OS pipe file descriptors; requires `T: Send`. No `!Send` assertion. Used internally by `RuntimeHandle`.
[^37]: `kimojio/src/async_channel.rs` — `async_channel()` is zero-buffer/rendezvous; `async_channel_unbounded()` is unbounded; `_with_capacity(n)` is a pre-alloc hint, not a cap.
[^38]: `kimojio/src/async_oneshot.rs` — `oneshot()`, `SenderOneshot::send(self, …)` consumes the sender, `ReceiverOneshot::recv(self)` consumes the receiver.
[^39]: `kimojio/src/async_lock.rs:~230-289` — `AsyncLock::new/try_lock/lock/lock_with_deadline/lock_with_timeout`; `AsyncLockRef<'a, T>` derefs to `&mut T`; `Drop` calls `unlocked.set_wake_one()`.
[^40]: `kimojio/src/async_reader_writer_lock.rs` module doc.
[^41]: `docs/virtual-clock-design.md` — design rationale, including "no Clock trait" (mono-behaviour at compile time), "no Rc wrapper around VirtualClockState" (direct storage in `TaskState`), and "operations:: functions instead of a handle".
[^42]: `examples/src/bin/retry_backoff.rs` — both auto-advance and manual-step patterns.
[^43]: `docs/virtual-clock-guide.md` Caveats section — real io_uring timeouts not virtualized; single-threaded only; manual advance required absent the idle callback.
[^44]: `examples/Cargo.toml` enumerates exactly 4 `[[bin]]` targets (`copyfile`, `retry-backoff`, `tls-echo-server`, `virtual-time`); `perf/src/main.rs` is the workspace's separate `perf` member.
[^45]: `Azure/azure-sdk-for-rust:Cargo.toml` (workspace root) and per-crate `Cargo.toml`s; full crate-by-crate table built from the GitHub-org repo list. Notable that `tokio-uds-windows`, `mio-uds-windows`, `hyperlocal-windows` are stale since 2022.
[^46]: `Azure/kimojio-rs/Cargo.toml` (workspace root) — `version = "0.16.3"`, `edition = "2024"`, `license = "MIT"`. crates.io rendered HTML returned 403 to the research fetcher (likely bot protection), so the version is corroborated by the Cargo.toml rather than the registry directly.
[^47]: `CHANGELOG.md` returns HTTP 404 — no changelog file in the repo; sub-crate READMEs (`kimojio/`, `kimojio-tls/`, `kimojio-macros/`) also return 404. The only docs are the root README plus `docs/virtual-clock-{guide,design}.md`.

<a id="io-master-table"></a>
## Appendix — I/O master table

(Reproduced from the I/O-surface investigation; columns: operation, full call, async?, return, category.)

| Operation | Function | Async? | Return | Category |
|---|---|---|---|---|
| open | `operations::open(filename, flags, mode)` | ✅ | `OwnedFdFuture<'_>` | File |
| read | `operations::read(fd, buf)` | ✅ | `UsizeFuture<'a>` | File |
| read w/ deadline | `operations::read_with_deadline(fd, buf, deadline)` | ✅ | `ErrnoOrFuture<UsizeFuture>` | File |
| read w/ timeout | `operations::read_with_timeout(fd, buf, timeout)` | ✅ | `UsizeFuture<'a>` | File |
| readv | `operations::readv(fd, iovec, offset)` | ✅ | `UsizeFuture<'a>` | File |
| pread | `operations::pread(fd, buf, offset)` | ✅ | `UsizeFuture<'a>` | File |
| pread_polled | `operations::pread_polled(fd, buf, offset, polled)` | ✅ | `UsizeFuture<'a>` | File |
| write (+deadline/timeout) | `operations::write*` | ✅ | `UsizeFuture<'a>` / `ErrnoOrFuture<…>` | File |
| writev (+deadline/timeout) | `operations::writev*` | ✅ | as above | File |
| pwrite (+polled) | `operations::pwrite*` | ✅ | `UsizeFuture<'a>` | File |
| close | `operations::close(fd)` | ✅ | `UnitFuture<'static>` | File |
| stat / fstat | `operations::stat(filename)` / `operations::fstat(fd)` | ✅ | `Result<Statx, Errno>` | File |
| fsync / sync_file_range | as named | ✅ | `UnitFuture<'_>` | File |
| fallocate / fadvise / madvise | as named | ✅ | `UnitFuture<'_>` / `UnitFuture<'static>` | File |
| link / symlink / mkdir / rmdir / unlink / rename | as named | ✅ | `UnitFuture<'_>` | File |
| socket | `operations::socket(domain, type, proto)` | ✅ | `Result<OwnedFd, Errno>` | Network |
| bind / listen | as named | ❌ sync | `Result<(), Errno>` | Network |
| accept | `operations::accept(fd)` | ✅ | `OwnedFdFuture<'_>` | Network |
| connect / connect_unix | as named | ✅ | `Result<(), Errno>` | Network |
| shutdown | `operations::shutdown(fd, how)` | ✅ | `UnitFuture<'_>` | Network |
| send / recv / sendmsg / recvmsg | as named (all take optional timeout) | ✅ | `UsizeFuture<'a>` | Network |
| TCP server / client helpers | `socket_helpers::create_*_socket(…)` | ✅ | `Result<OwnedFd, Errno>` | Network |
| sleep / sleep_until | as named | ✅ | `SleepFuture<'static>` | Time |
| timeout_at / with_timeout_warning | as named | ✅ | `Result<…>` / `F::Output` | Time |
| TLS handshake / I/O | `TlsContext::server`, `TlsStream::*` | ✅ | `Result<…>` | TLS |
| nop / uring_cmd / uring_cmd_polled | as named | ✅ | `UnitFuture` / `UringCmdFuture<'_>` | Raw uring |
| spawn_task | `operations::spawn_task(fut)` | ❌ sync (returns handle) | `TaskHandle<T>` | Task |
| yield_io / yield_cpu | as named | ✅ | `SetYieldCpuFuture` | Task |
| shutdown_loop | `operations::shutdown_loop()` | ❌ sync | `()` | Task |
| bipipe / pipe | `pipe::bipipe()` / `pipe::pipe()` | ❌ sync | `(OwnedFd, OwnedFd)` | Pipe |
