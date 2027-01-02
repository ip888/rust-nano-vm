//! `nanovm-agent` — the in-guest sandbox agent binary.
//!
//! # Scope (M2)
//!
//! Runs inside every sandbox VM and speaks the `agent-sandbox-proto` protocol
//! with the host VMM over `virtio-vsock`. The binary is compiled as a static
//! `x86_64-unknown-linux-musl` binary so it can run inside a minimal
//! initramfs without a full libc.
//!
//! ## M2 transport wiring (not yet landed)
//!
//! In M2 the agent will:
//!
//! 1. Accept a stream from the host over AF_VSOCK.
//! 2. Enter a request loop: read a length-prefixed JSON
//!    [`proto::Request`], dispatch to the handler, write back a
//!    length-prefixed [`proto::Response`].
//!
//! The AF_VSOCK socket open/bind/accept step is still blocked on safe socket
//! integration, but the framed request/response path is already implemented:
//! set `NANOVM_AGENT_FRAMED=1` to make the binary use 4-byte little-endian
//! length prefixes on stdin/stdout. That framing matches the intended vsock
//! transport and is unit-testable without KVM.
//!
//! ## Stdin / stdout mode (current, for local testing without KVM)
//!
//! The agent reads newline-delimited JSON requests from `stdin` and writes
//! newline-delimited JSON responses to `stdout`. This makes it trivially
//! testable without a guest:
//!
//! ```sh
//! echo '{"version":1,"id":{"0":1},"body":{"op":"ping"}}' | cargo run -p guest-agent
//! ```
//!
//! ### Streaming exec in stdin/stdout mode
//!
//! `ExecStart` runs the process to completion and emits three response frames
//! before reading the next request:
//! 1. `ExecStarted { pid }` — the pid of the spawned child.
//! 2. Zero or more `ExecOutput` frames for stdout and stderr chunks.
//! 3. `ExecExited { pid, exit_code, signal, duration_ms }` — terminal frame.
//!
//! This is "pseudo-streaming": the output is buffered internally (via
//! `Child::wait_with_output`) and flushed as frames after the child exits.
//! True streaming (emitting output as it arrives) requires async I/O or
//! threads on top of the vsock transport.
//!
//! `ExecWait` for a pid that completed during a previous `ExecStart` returns
//! `ExecExited` immediately from the cached exit status.
//!
//! `ExecStdin` and `Signal` for any pid reply with `NoSuchProcess` in
//! sequential mode — there is no concurrently running child.

// The RNDRESEEDCRNG ioctl in `handle_reseed_entropy` is the single
// authorised use of `unsafe` in this binary — see its site. Every
// other function must stay safe; the deny-lint catches new unsafe.
#![deny(unsafe_code)]

use std::collections::HashMap;
use std::io::{self, BufRead, Read, Write};
use std::time::{Duration, Instant};

use proto::{ErrorCode, Request, RequestId, Response, ResponseBody, RpcError, PROTOCOL_VERSION};

// ---------------------------------------------------------------------------
// Agent state
// ---------------------------------------------------------------------------

/// Exit info retained after a child finishes so `ExecWait` can respond.
struct ExitInfo {
    exit_code: Option<i32>,
    signal: Option<i32>,
    duration_ms: u64,
}

type ClockSetter = fn(u64) -> Result<(), RpcError>;

/// Mutable state shared across request handlers.
struct AgentState {
    /// pid → exit info for processes that already finished.
    exited: HashMap<u32, ExitInfo>,
    fork_clock: Option<ClockSetter>,
}

impl AgentState {
    fn new() -> Self {
        Self {
            exited: HashMap::new(),
            fork_clock: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// `VMADDR_CID_HOST` — the well-known vsock context id of the host
/// (the VMM). The agent always connects *out* to the host.
const VMADDR_CID_HOST: u32 = 2;
/// Default host port the agent connects to when `NANOVM_AGENT_VSOCK` is
/// set without an explicit port.
const DEFAULT_VSOCK_PORT: u32 = 1024;

fn main() {
    // Route panics to /dev/kmsg so a crash of PID 1 shows up on the
    // host serial console instead of only as the kernel's
    // "Attempted to kill init!" line with no cause. Without this, a
    // `panic!` (including the one `eprintln!` raises when stderr is
    // not wired to a tty, which is the common minimal-initramfs
    // case) kills init silently from the host's point of view.
    std::panic::set_hook(Box::new(|info| {
        kmsg_log(&format!("nanovm-agent: PANIC: {info}\n"));
    }));

    // Defence in depth: the post-fork reseed path opens /dev/urandom
    // and /dev/random. A minimal initramfs may ship without those
    // nodes — build-initramfs.sh now creates them, but other rootfs
    // builders (tenant images, demo scripts) can miss them. Create
    // them best-effort at startup; a real open-failure on reseed
    // still aborts the restore (fail-closed) as before.
    ensure_random_dev_nodes();

    // Tick mode: a busy-spin loop that periodically logs a monotonically
    // increasing counter. Used by the snapshot/restore test as a guest that
    // (a) stays runnable (never HLT-idles, so the VM doesn't stop) and
    // (b) makes forward progress observable on the serial console — a
    // restored snapshot resumes the counter where it froze.
    if std::env::var_os("NANOVM_AGENT_TICK").is_some() {
        run_tick_loop();
    }

    // The host passes `NANOVM_AGENT_VSOCK[=<port>]` on the kernel
    // cmdline when it attaches a vsock device; the Linux init path
    // hands unknown `key=value` cmdline tokens to PID 1 as environment
    // variables, so the agent picks it up here. When present we use the
    // virtio-vsock transport; otherwise we fall back to the stdio modes
    // that make the agent testable without a guest.
    if let Some(port) = vsock_port_from_env() {
        run_vsock_session(port);
    }

    let framed = std::env::var_os("NANOVM_AGENT_FRAMED").is_some();
    log_banner(framed);

    let stdin = io::stdin();
    let stdout = io::stdout();
    if framed {
        run_length_prefixed_session(stdin.lock(), stdout.lock(), None);
    } else {
        run_line_delimited_session(stdin.lock(), stdout.lock());
    }
}

/// Parse the host port from `NANOVM_AGENT_VSOCK`. `None` disables vsock
/// mode. A non-numeric value falls back to [`DEFAULT_VSOCK_PORT`]; a
/// numeric value is used as-is (including small values such as `1`
/// — callers must set this to the real host listener port, which is
/// 1024 for the vm-kvm engine today).
fn vsock_port_from_env() -> Option<u32> {
    let val = std::env::var("NANOVM_AGENT_VSOCK").ok()?;
    Some(val.trim().parse::<u32>().unwrap_or(DEFAULT_VSOCK_PORT))
}

/// Connect to the host over AF_VSOCK and serve the length-prefixed
/// request/response protocol over that stream. Reconnect on every
/// clean session end so the agent survives a
/// `VIRTIO_VSOCK_EVENT_TRANSPORT_RESET` from the host — which the
/// host raises on snapshot/restore (see
/// `docs/vsock-snapshot-design.md`) — without a reboot.
///
/// As the guest's PID 1 the agent must not exit (that panics the
/// kernel), so the function is divergent (`-> !`): a drained
/// connect budget sleeps and retries forever rather than returning
/// or parking, so a snapshot taken while the host listener was
/// briefly unreachable still answers `post_fork_reseed` once the
/// fork's `TRANSPORT_RESET` lands and the retry wakes.
fn run_vsock_session(port: u32) -> ! {
    kmsg_log(&format!(
        "nanovm-agent: vsock mode (proto v{PROTOCOL_VERSION}, host_cid={VMADDR_CID_HOST}, port={port}, pid={})\n",
        std::process::id(),
    ));

    loop {
        let stream = match connect_with_budget(port, /* label */ "connect") {
            Some(s) => s,
            None => {
                // Pre-PR 432 the agent parked here forever, which was
                // fatal in a snapshot/restore flow: a guest whose
                // boot-time connects all failed (e.g. because the
                // host listener wasn't up yet, or the port was wrong)
                // was snapshotted parked, and the restored fork's
                // `TRANSPORT_RESET` had no reconnect loop to deliver
                // into — `post_fork_reseed` then timed out and the
                // fail-closed seal killed every fork. Keep retrying
                // forever at a longer cadence; PID 1 still never
                // exits, and the host listener persists across
                // TRANSPORT_RESET events so a later retry can
                // succeed.
                kmsg_log(
                    "nanovm-agent: vsock connect budget drained; \
                     sleeping 5 s and retrying\n",
                );
                std::thread::sleep(std::time::Duration::from_secs(5));
                continue;
            }
        };

        kmsg_log("nanovm-agent: vsock connected; serving requests\n");
        match stream.try_clone() {
            Ok(reader) => run_length_prefixed_session(
                reader,
                stream,
                (std::env::var("NANOVM_AGENT_FORK_CLOCK").as_deref() == Ok("1"))
                    .then_some(set_guest_clock),
            ),
            Err(e) => kmsg_log(&format!("nanovm-agent: vsock try_clone failed: {e}\n")),
        }
        // The session ended — either the host closed, or
        // `TRANSPORT_RESET` tore the socket down from under us.
        // Loop back and reconnect; the host's listener stays up
        // across a reset (the virtio-vsock event only closes live
        // connections, not listen sockets — see
        // docs/vsock-snapshot-design.md), so the next
        // `VsockStream::connect_with_cid_port` lands on the same
        // port.
        kmsg_log("nanovm-agent: vsock session ended; reconnecting\n");
    }
}

/// Retry `VsockStream::connect_with_cid_port` on the default host
/// CID for up to ~10 s (50 × 200 ms). Returns `None` only if every
/// attempt fails — a transient listener bring-up delay after
/// `TRANSPORT_RESET` must fit inside the budget.
fn connect_with_budget(port: u32, label: &str) -> Option<vsock::VsockStream> {
    use std::time::Duration;
    use vsock::VsockStream;

    for attempt in 1..=50u32 {
        match VsockStream::connect_with_cid_port(VMADDR_CID_HOST, port) {
            Ok(s) => return Some(s),
            Err(e) => {
                if attempt == 1 || attempt % 10 == 0 {
                    kmsg_log(&format!(
                        "nanovm-agent: vsock {label} attempt {attempt} failed: {e}\n"
                    ));
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
    None
}

/// Busy-spin loop that logs `nanovm-tick <n>` to `/dev/kmsg` forever.
///
/// Spins (rather than sleeps) between logs so the vCPU never HLT-idles —
/// an idle guest would exit to the host and stop the VM, which a snapshot
/// target must not do. The counter lives in guest memory and the loop's
/// instruction pointer in vCPU state, so a restored snapshot resumes
/// counting from where it was frozen.
fn run_tick_loop() -> ! {
    kmsg_log("nanovm-agent: tick mode\n");
    let mut n: u64 = 0;
    loop {
        let mut x: u64 = 0;
        for i in 0..300_000_000u64 {
            x = x.wrapping_add(i);
        }
        std::hint::black_box(x);
        kmsg_log(&format!("nanovm-tick {n}\n"));
        n = n.wrapping_add(1);
    }
}

/// Best-effort log line to the kernel ring buffer (reaches the host
/// serial console) and stderr. Never panics — see [`log_banner`].
fn kmsg_log(line: &str) {
    if let Ok(mut kmsg) = std::fs::OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = kmsg.write_all(line.as_bytes());
    }
    let _ = io::stderr().write_all(line.as_bytes());
}

/// Emit the startup banner so the host can confirm the agent
/// launched and learn its protocol version before any request
/// round-trip.
///
/// Routed through `/dev/kmsg` (the kernel ring buffer) first: when
/// the agent runs as the guest's PID 1 in a minimal initramfs, its
/// stdio is often NOT wired to a usable tty, so a plain write to
/// stderr fails — and `eprintln!` *panics* on that failure, which
/// would kill init. Writing to `/dev/kmsg` goes straight through
/// printk to the serial console (the path that reliably reaches the
/// host's serial capture). Both writes are best-effort: a guest
/// without `/dev/kmsg` or a broken stderr must not crash the agent.
fn log_banner(framed: bool) {
    kmsg_log(&format!(
        "nanovm-agent: ready (proto v{}, framed={}, pid={})\n",
        PROTOCOL_VERSION,
        framed,
        std::process::id(),
    ));
}

fn run_line_delimited_session(input: impl BufRead, mut out: impl Write) {
    let mut state = AgentState::new();
    for line in input.lines() {
        let line = match line {
            Ok(l) if l.trim().is_empty() => continue,
            Ok(l) => l,
            Err(e) => {
                kmsg_log(&format!("nanovm-agent: stdin read error: {e}\n"));
                break;
            }
        };

        let req: Request = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                let resp = error_response(
                    RequestId(0),
                    ErrorCode::BadRequest,
                    format!("malformed request: {e}"),
                );
                if write_response(&mut out, &resp).is_err() {
                    break;
                }
                continue;
            }
        };

        if process_request(req, &mut out, &mut state).is_err() {
            break;
        }
    }
}

fn run_length_prefixed_session(
    mut input: impl Read,
    mut out: impl Write,
    fork_clock: Option<ClockSetter>,
) {
    let mut state = AgentState::new();
    state.fork_clock = fork_clock;
    loop {
        let frame = match read_frame(&mut input) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(e) => {
                // `eprintln!` would PANIC here when stderr is not
                // wired to a tty (common in a minimal initramfs
                // where PID 1 is the agent), killing init. Route
                // through `/dev/kmsg` instead. The commonest cause
                // of this path is the host tearing the socket down
                // via `VIRTIO_VSOCK_EVENT_TRANSPORT_RESET` — in
                // which case `run_vsock_session`'s outer loop
                // reconnects immediately after we break.
                kmsg_log(&format!("nanovm-agent: framed read error: {e}\n"));
                break;
            }
        };

        let req: Request = match serde_json::from_slice(&frame) {
            Ok(r) => r,
            Err(e) => {
                let resp = error_response(
                    RequestId(0),
                    ErrorCode::BadRequest,
                    format!("malformed request: {e}"),
                );
                if write_frame(&mut out, &resp).is_err() {
                    break;
                }
                continue;
            }
        };

        let mut output_bytes = Vec::new();
        if process_request(req, &mut output_bytes, &mut state).is_err() {
            break;
        }

        for frame in output_bytes
            .split(|b| *b == b'\n')
            .filter(|part| !part.is_empty())
        {
            let resp: Response = match serde_json::from_slice(frame) {
                Ok(resp) => resp,
                Err(e) => {
                    kmsg_log(&format!(
                        "nanovm-agent: internal framed decode error: {e}\n"
                    ));
                    return;
                }
            };
            if write_frame(&mut out, &resp).is_err() {
                return;
            }
        }
    }
}

fn process_request(req: Request, out: &mut impl Write, state: &mut AgentState) -> Result<(), ()> {
    if req.version != PROTOCOL_VERSION {
        let resp = error_response(
            req.id,
            ErrorCode::VersionMismatch,
            format!(
                "expected protocol version {PROTOCOL_VERSION}, got {}",
                req.version
            ),
        );
        return write_response(out, &resp);
    }
    handle_request(req, out, state)
}

// ---------------------------------------------------------------------------
// Request dispatch
// ---------------------------------------------------------------------------

/// Dispatch one request, writing one or more response frames to `out`.
/// Returns `Err(())` if `out` is broken (the caller should stop the loop).
fn handle_request(req: Request, out: &mut impl Write, state: &mut AgentState) -> Result<(), ()> {
    use proto::RequestBody;
    match req.body {
        RequestBody::ExecStart {
            program,
            args,
            cwd,
            env,
        } => handle_exec_start(req.id, program, args, cwd, env, out, state),
        RequestBody::ExecStdin { pid, .. } => {
            // In sequential stdin/stdout mode there is no concurrently running
            // child to feed: ExecStart blocks until the process exits. Return
            // NoSuchProcess so the host can distinguish "never started" from
            // "still running" (which can't happen here).
            let resp = error_response(
                req.id,
                ErrorCode::NoSuchProcess,
                format!(
                    "no active process {pid}: \
                     ExecStdin is not supported in sequential stdin/stdout mode"
                ),
            );
            write_response(out, &resp)
        }
        RequestBody::ExecWait { pid } => handle_exec_wait(req.id, pid, out, state),
        RequestBody::Signal { pid, .. } => {
            // Same sequencing constraint: no running child to signal.
            let resp = error_response(
                req.id,
                ErrorCode::NoSuchProcess,
                format!(
                    "no active process {pid}: \
                     Signal is not supported in sequential stdin/stdout mode"
                ),
            );
            write_response(out, &resp)
        }
        body => {
            // One-shot handlers: one request → one response.
            let result = dispatch_oneshot(body, state.fork_clock);
            let resp = Response {
                version: PROTOCOL_VERSION,
                id: req.id,
                result,
            };
            write_response(out, &resp)
        }
    }
}

/// Handle `ExecStart`: spawn the process, emit `ExecStarted`, stream output
/// as `ExecOutput` frames, then emit `ExecExited`. Stores the exit status so
/// a subsequent `ExecWait` can respond immediately.
fn handle_exec_start(
    req_id: RequestId,
    program: String,
    args: Vec<String>,
    cwd: Option<String>,
    env: Vec<(String, String)>,
    out: &mut impl Write,
    state: &mut AgentState,
) -> Result<(), ()> {
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(&program);
    cmd.args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // stdin is not wired in sequential mode
        .stdin(Stdio::null());
    strip_agent_transport_env(&mut cmd);
    if let Some(ref dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in &env {
        cmd.env(k, v);
    }

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let resp = error_response(
                req_id,
                ErrorCode::Io,
                format!("failed to spawn {program}: {e}"),
            );
            return write_response(out, &resp);
        }
    };
    let pid = child.id();
    let start = Instant::now();

    // Announce the child pid before we block waiting for it.
    write_response(
        out,
        &Response {
            version: PROTOCOL_VERSION,
            id: req_id,
            result: Ok(ResponseBody::ExecStarted { pid }),
        },
    )?;

    // Block until the child exits, collecting all output.
    let output = match child.wait_with_output() {
        Ok(o) => o,
        Err(e) => {
            let resp = error_response(
                req_id,
                ErrorCode::Io,
                format!("wait_with_output for {program}: {e}"),
            );
            return write_response(out, &resp);
        }
    };
    let duration_ms = start.elapsed().as_millis().min(u64::MAX as u128) as u64;

    // Emit stdout as an ExecOutput frame (skip if empty).
    if !output.stdout.is_empty() {
        write_response(
            out,
            &Response {
                version: PROTOCOL_VERSION,
                id: req_id,
                result: Ok(ResponseBody::ExecOutput {
                    pid,
                    stream: proto::StdStream::Stdout,
                    data: output.stdout,
                }),
            },
        )?;
    }
    // Emit stderr as a separate ExecOutput frame (skip if empty).
    if !output.stderr.is_empty() {
        write_response(
            out,
            &Response {
                version: PROTOCOL_VERSION,
                id: req_id,
                result: Ok(ResponseBody::ExecOutput {
                    pid,
                    stream: proto::StdStream::Stderr,
                    data: output.stderr,
                }),
            },
        )?;
    }

    let exit_code = output.status.code();
    #[cfg(unix)]
    let signal = {
        use std::os::unix::process::ExitStatusExt;
        output.status.signal()
    };
    #[cfg(not(unix))]
    let signal: Option<i32> = None;

    // Cache exit info so ExecWait can respond.
    state.exited.insert(
        pid,
        ExitInfo {
            exit_code,
            signal,
            duration_ms,
        },
    );

    // Terminal frame.
    write_response(
        out,
        &Response {
            version: PROTOCOL_VERSION,
            id: req_id,
            result: Ok(ResponseBody::ExecExited {
                pid,
                exit_code,
                signal,
                duration_ms,
            }),
        },
    )
}

/// Handle `ExecWait`: if the process has already exited (via `ExecStart`
/// in this session) reply with `ExecExited`; otherwise `NoSuchProcess`.
fn handle_exec_wait(
    req_id: RequestId,
    pid: u32,
    out: &mut impl Write,
    state: &mut AgentState,
) -> Result<(), ()> {
    match state.exited.get(&pid) {
        Some(info) => write_response(
            out,
            &Response {
                version: PROTOCOL_VERSION,
                id: req_id,
                result: Ok(ResponseBody::ExecExited {
                    pid,
                    exit_code: info.exit_code,
                    signal: info.signal,
                    duration_ms: info.duration_ms,
                }),
            },
        ),
        None => {
            let resp = error_response(
                req_id,
                ErrorCode::NoSuchProcess,
                format!("pid {pid} not found — it was never started or already reaped"),
            );
            write_response(out, &resp)
        }
    }
}

// ---------------------------------------------------------------------------
// One-shot handlers (one request → one response)
// ---------------------------------------------------------------------------

/// Route a one-shot request body to the appropriate handler. Every variant
/// here produces exactly one `Response`.
fn dispatch_oneshot(
    body: proto::RequestBody,
    fork_clock: Option<ClockSetter>,
) -> Result<ResponseBody, RpcError> {
    use proto::RequestBody;
    match body {
        RequestBody::Ping => Ok(ResponseBody::Pong),
        RequestBody::ReseedEntropy { seed } => match handle_reseed_entropy(seed)? {
            ResponseBody::EntropyMixed { bytes } if fork_clock.is_some() => {
                Ok(ResponseBody::EntropyMixedNeedsClock { bytes })
            }
            result => Ok(result),
        },
        RequestBody::NotifyFork { fork_id } => {
            notify_fork_at(&fork_id_path(), fork_id, fork_clock, None)
        }
        RequestBody::NotifyForkAt { fork_id, unix_ms } => {
            notify_fork_at(&fork_id_path(), fork_id, fork_clock, Some(unix_ms))
        }
        RequestBody::WaitForForkHookDone {
            fork_id,
            timeout_ms,
        } => handle_wait_for_fork_hook_done(fork_id, timeout_ms),
        RequestBody::Exec {
            program,
            args,
            cwd,
            env,
            timeout_ms,
        } => handle_exec(program, args, cwd, env, timeout_ms),
        RequestBody::WriteFile {
            path,
            content,
            mode,
        } => handle_write_file(path, content, mode),
        RequestBody::ReadFile { path } => handle_read_file(path),
        RequestBody::Stat { path } => handle_stat(path),
        // Streaming variants are handled by `handle_request` before reaching
        // here and should never appear in the oneshot path.
        _ => Err(RpcError {
            code: ErrorCode::BadRequest,
            message: "unexpected streaming op in one-shot path".into(),
        }),
    }
}

fn handle_exec(
    program: String,
    args: Vec<String>,
    cwd: Option<String>,
    env: Vec<(String, String)>,
    timeout_ms: Option<u64>,
) -> Result<ResponseBody, RpcError> {
    use std::process::{Command, Stdio};

    let start = Instant::now();

    let mut cmd = Command::new(&program);
    cmd.args(&args).stdin(Stdio::null());
    strip_agent_transport_env(&mut cmd);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }

    let output = cmd.output().map_err(|e| RpcError {
        code: ErrorCode::Io,
        message: format!("failed to spawn {program}: {e}"),
    })?;

    let duration_ms = start.elapsed().as_millis().min(u64::MAX as u128) as u64;

    if let Some(limit) = timeout_ms {
        if duration_ms > limit {
            return Err(RpcError {
                code: ErrorCode::Timeout,
                message: format!("process exceeded {limit}ms"),
            });
        }
    }

    Ok(ResponseBody::ExecResult {
        exit_code: output.status.code(),
        signal: None,
        stdout: output.stdout,
        stderr: output.stderr,
        duration_ms,
    })
}

fn handle_write_file(path: String, content: Vec<u8>, mode: u32) -> Result<ResponseBody, RpcError> {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    let bytes = content.len() as u64;
    fs::write(&path, &content).map_err(|e| RpcError {
        code: ErrorCode::Io,
        message: format!("write {path}: {e}"),
    })?;

    #[cfg(unix)]
    {
        let perms = fs::Permissions::from_mode(mode);
        fs::set_permissions(&path, perms).map_err(|e| RpcError {
            code: ErrorCode::Io,
            message: format!("chmod {path}: {e}"),
        })?;
    }
    #[cfg(not(unix))]
    let _ = mode;

    Ok(ResponseBody::Written { bytes })
}

fn handle_read_file(path: String) -> Result<ResponseBody, RpcError> {
    let content = std::fs::read(&path).map_err(|e| RpcError {
        code: match e.kind() {
            std::io::ErrorKind::NotFound => ErrorCode::NotFound,
            std::io::ErrorKind::PermissionDenied => ErrorCode::Forbidden,
            std::io::ErrorKind::TimedOut => ErrorCode::Timeout,
            _ => ErrorCode::Io,
        },
        message: "guest file read failed".into(),
    })?;
    Ok(ResponseBody::FileContent { content })
}

/// Path the agent writes entropy bytes to. Overridable for tests via
/// `NANOVM_AGENT_URANDOM_PATH`. Writes to `/dev/urandom` mix into the
/// kernel pool without crediting entropy, per `random(4)` — the same
/// mechanism the Linux VMGenID driver uses on resume.
fn urandom_path() -> String {
    std::env::var("NANOVM_AGENT_URANDOM_PATH").unwrap_or_else(|_| "/dev/urandom".to_string())
}

/// Path the agent writes the per-fork identifier to. Overridable for
/// tests via `NANOVM_AGENT_FORK_ID_PATH`.
fn fork_id_path() -> String {
    std::env::var("NANOVM_AGENT_FORK_ID_PATH").unwrap_or_else(|_| "/run/nanovm/fork_id".to_string())
}

/// Path the fork hook writes its "reseed done" ack file to.
/// Overridable for tests via `NANOVM_AGENT_FORK_HOOK_DONE_PATH`.
fn fork_hook_done_path() -> String {
    std::env::var("NANOVM_AGENT_FORK_HOOK_DONE_PATH")
        .unwrap_or_else(|_| "/run/nanovm/fork_hook_done".to_string())
}

fn handle_reseed_entropy(seed: Vec<u8>) -> Result<ResponseBody, RpcError> {
    reseed_entropy_at(&urandom_path(), seed)
}

/// Best-effort creation of `/dev/random` and `/dev/urandom` as
/// character device nodes (major 1, minors 8 and 9). Called from
/// `main` before any reseed can fire. Does nothing when the nodes
/// already exist, when the agent lacks `CAP_MKNOD`, or when `mknod`
/// otherwise fails: the post-fork reseed path will then surface the
/// real reason on its own as an `Err` and the G4 seal aborts the
/// restore, which is the correct fail-closed behaviour.
fn ensure_random_dev_nodes() {
    // (path, major, minor)
    for (path, major, minor) in [
        ("/dev/random\0", 1u32, 8u32),
        ("/dev/urandom\0", 1u32, 9u32),
    ] {
        let path_str = path.trim_end_matches('\0');
        // If a path is already there, only accept the *correct* char
        // device. Anything else — a regular file, a symlink, a char
        // device with the wrong major/minor — would silently bypass
        // the kernel CRNG when the reseed path later `open(2)`s this
        // path. Leave such a file in place and let the reseed `open`
        // + `write` either hit the right node (if we `continue`) or
        // surface the error (if we re-mknod and fail with EEXIST).
        if let Ok(meta) = std::fs::symlink_metadata(path_str) {
            use std::os::unix::fs::FileTypeExt;
            use std::os::unix::fs::MetadataExt;
            let want = libc::makedev(major, minor);
            let is_right_char = meta.file_type().is_char_device() && meta.rdev() == want;
            if is_right_char {
                continue;
            }
            // Wrong kind of file sitting at /dev/urandom — do NOT
            // mknod over it (we can't) and do NOT silently accept it.
            // Logging to /dev/kmsg is the strongest action we can
            // take from here; the fail-closed seal catches the real
            // failure when `reseed_entropy_at` opens this path and
            // the kernel declines our ioctl on a non-CRNG fd.
            kmsg_log(&format!(
                "nanovm-agent: {} exists but is not char {}:{} — \
                 refusing to replace; the reseed step will fail \
                 closed if this path is not a CRNG device\n",
                path_str, major, minor
            ));
            continue;
        }
        let mode = libc::S_IFCHR | 0o666;
        let dev = libc::makedev(major, minor);
        // SAFETY: path is a NUL-terminated C string literal; `mode`
        // and `dev` are POD. `mknod` returns 0 on success and sets
        // errno otherwise; we discard the return because this is
        // best-effort and the reseed path will fail loudly if the
        // node truly cannot be opened.
        #[allow(unsafe_code)]
        let ret = unsafe { libc::mknod(path.as_ptr() as *const _, mode, dev) };
        if ret != 0 {
            let err = std::io::Error::last_os_error();
            kmsg_log(&format!("nanovm-agent: ensure {path_str} skipped: {err}\n"));
        }
    }
}

/// Linux RNDRESEEDCRNG ioctl: `_IO('R', 7)`. Forces the kernel
/// ChaCha20 CRNG to reseed from the input pool now, rather than at
/// the next scheduled reseed interval (~5 minutes). A plain write
/// to `/dev/urandom` only mixes bytes into the input pool; without
/// this ioctl, two forks can keep producing the same `/dev/urandom`
/// output stream until the periodic reseed fires. Introduced in
/// Linux 5.14. Available via `CAP_SYS_ADMIN`, which PID 1 of the
/// guest already has.
const RNDRESEEDCRNG: libc::c_ulong = 0x5207;

/// Best-effort RNDRESEEDCRNG. Returns `Ok(true)` when the kernel
/// reseeded, `Ok(false)` when the ioctl is not supported (older
/// kernels return ENOTTY — treated as a soft failure, the write
/// into the input pool still happened), and `Err` for any other
/// failure.
fn reseed_crng_now(fd: std::os::unix::io::RawFd) -> std::io::Result<bool> {
    // SAFETY: `fd` is a borrowed, valid file descriptor obtained
    // from `File::open`. RNDRESEEDCRNG takes no argument; passing a
    // null pointer (via no vararg) is the kernel's expected calling
    // convention. The call does not read or write user memory.
    #[allow(unsafe_code)]
    let ret = unsafe { libc::ioctl(fd, RNDRESEEDCRNG as _) };
    if ret == 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    if matches!(err.raw_os_error(), Some(libc::ENOTTY) | Some(libc::EINVAL)) {
        return Ok(false);
    }
    Err(err)
}

fn reseed_entropy_at(path: &str, seed: Vec<u8>) -> Result<ResponseBody, RpcError> {
    use std::io::Write as _;
    use std::os::unix::io::AsRawFd as _;
    if seed.is_empty() {
        return Err(RpcError {
            code: ErrorCode::BadRequest,
            message: "reseed_entropy: seed must be non-empty".into(),
        });
    }
    // Cap: the kernel accepts large writes, but a multi-megabyte seed
    // would be a protocol smell. 4 KiB covers every real use (VMGenID
    // ships 16 bytes; Firecracker's entropy device feeds 32-64 at a
    // time).
    const MAX_SEED_BYTES: usize = 4096;
    if seed.len() > MAX_SEED_BYTES {
        return Err(RpcError {
            code: ErrorCode::BadRequest,
            message: format!(
                "reseed_entropy: seed length {} exceeds max {}",
                seed.len(),
                MAX_SEED_BYTES
            ),
        });
    }
    let bytes = seed.len() as u64;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|e| RpcError {
            code: ErrorCode::Io,
            message: format!("reseed_entropy: open {path}: {e}"),
        })?;
    file.write_all(&seed).map_err(|e| RpcError {
        code: ErrorCode::Io,
        message: format!("reseed_entropy: write {path}: {e}"),
    })?;
    // No `sync_all` here: the pool mix takes effect the moment the
    // write returns (the kernel copies the bytes into its input pool
    // from the write syscall itself), and the `RNDRESEEDCRNG` ioctl
    // below is what actually makes the new seed show up on reads
    // from `/dev/urandom`. Flushing to a backing device would only
    // matter for a file-backed test target, and even there the
    // in-process reader sees the bytes without a fsync. Dropping
    // this call shaves several ms off the post-fork reseed hot path
    // on guests with a large dirty page cache.
    // Force the ChaCha20 CRNG to reseed from the input pool now.
    // Without this, writes to /dev/urandom only update the input
    // pool; the output stream of /dev/urandom keeps running on the
    // pre-fork CRNG state until the next scheduled reseed (~5 min).
    // Best-effort — ENOTTY/EINVAL on older kernels or test file
    // targets (a regular file) is fine, the input-pool write still
    // landed.
    let _ = reseed_crng_now(file.as_raw_fd());
    Ok(ResponseBody::EntropyMixed { bytes })
}

// Installed only in explicitly opted-in vsock sessions. Local stdio and
// framed-stdio sessions cannot set the clock, even with the flag present.
fn set_guest_clock(unix_ms: u64) -> Result<(), RpcError> {
    use rustix::time::{clock_settime, ClockId, Timespec};
    let time = Timespec {
        tv_sec: (unix_ms / 1000).try_into().map_err(|_| RpcError {
            code: ErrorCode::BadRequest,
            message: "fork clock out of range".into(),
        })?,
        tv_nsec: ((unix_ms % 1000) * 1_000_000) as _,
    };
    clock_settime(ClockId::Realtime, time).map_err(|e| RpcError {
        code: ErrorCode::Io,
        message: format!("set guest realtime clock: {e}"),
    })
}

fn notify_fork_at(
    path: &str,
    fork_id: String,
    fork_clock: Option<ClockSetter>,
    unix_ms: Option<u64>,
) -> Result<ResponseBody, RpcError> {
    // Sanity-bound the identifier: reject a payload that is obviously
    // not a fork id to keep /run/nanovm small. UUID-length strings are
    // the expected shape, but applications may use their own tokens;
    // allow up to 256 bytes.
    const MAX_FORK_ID_BYTES: usize = 256;
    if fork_id.is_empty() {
        return Err(RpcError {
            code: ErrorCode::BadRequest,
            message: "notify_fork: fork_id must be non-empty".into(),
        });
    }
    if fork_id.len() > MAX_FORK_ID_BYTES {
        return Err(RpcError {
            code: ErrorCode::BadRequest,
            message: format!(
                "notify_fork: fork_id length {} exceeds max {}",
                fork_id.len(),
                MAX_FORK_ID_BYTES
            ),
        });
    }
    match (fork_clock, unix_ms) {
        (Some(set), Some(ms)) => set(ms)?,
        (None, None) => {}
        _ => {
            return Err(RpcError {
                code: ErrorCode::BadRequest,
                message: "notify_fork: clock negotiation mismatch".into(),
            })
        }
    }
    // Atomic replace: write to a sibling temp file, then rename.
    // `rename(2)` on the same filesystem is atomic — watchers get the
    // old-or-new content, never a torn half-write.
    if let Some(parent) = std::path::Path::new(path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| RpcError {
                code: ErrorCode::Io,
                message: format!("notify_fork: create {}: {e}", parent.display()),
            })?;
        }
    }
    let tmp = format!("{path}.new");
    // Write the temp file with O_CREAT | O_EXCL so a pre-planted
    // symlink at `<path>.new` cannot redirect the write. On a
    // re-run where `.new` was left behind by a previous crash,
    // retry once after unlinking.
    use std::io::Write as _;
    let mut attempts = 0;
    let mut file = loop {
        attempts += 1;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(f) => break f,
            Err(e) if attempts == 1 && e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(&tmp);
            }
            Err(e) => {
                return Err(RpcError {
                    code: ErrorCode::Io,
                    message: format!("notify_fork: create {tmp}: {e}"),
                });
            }
        }
    };
    if let Err(e) = file.write_all(fork_id.as_bytes()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(RpcError {
            code: ErrorCode::Io,
            message: format!("notify_fork: write {tmp}: {e}"),
        });
    }
    // No `sync_all` before `rename`: `rename(2)` within a single
    // filesystem is an atomic metadata operation, and `/run` is a
    // tmpfs in every guest we ship, so the write is already visible
    // to any reader on this filesystem. A crash is a non-issue
    // because the reader (`ForkIdWatcher` in the Java hook, the
    // host's own port-proxy readiness probe) lives in the same VM:
    // if we crash, the reader is gone too. Dropping the pre-rename
    // fsync shaves several ms off the hot path on guests with a
    // large dirty page cache.
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(RpcError {
            code: ErrorCode::Io,
            message: format!("notify_fork: rename {tmp} -> {path}: {e}"),
        });
    }
    // Deliberately avoid logging the fork_id itself: a later
    // consumer (JVM shim) may use it as a capability token, and
    // /dev/kmsg is readable to any process with CAP_SYSLOG.
    kmsg_log("nanovm-agent: fork_id updated\n");
    Ok(ResponseBody::ForkNotified)
}

fn handle_wait_for_fork_hook_done(
    fork_id: String,
    timeout_ms: u64,
) -> Result<ResponseBody, RpcError> {
    wait_for_fork_hook_done_at(&fork_hook_done_path(), fork_id, timeout_ms)
}

/// Poll `path` until its trimmed content equals `fork_id`, or until
/// `timeout_ms` has elapsed. Returns [`ResponseBody::ForkHookDone`]
/// on match. Returns [`ErrorCode::Timeout`] on deadline reached.
/// A pre-existing file whose content does NOT match the requested
/// `fork_id` is ignored (it is a stale ack from the parent snapshot),
/// and the poll continues; the `java-fork-hook` library is expected
/// to rewrite the file with the new fork's id after its own
/// `SecureRandomReseeder.onFork` has returned.
///
/// Splitting this out from the public handler lets the tests drive
/// a synthetic path without root or a real `/run/nanovm` tmpfs.
fn wait_for_fork_hook_done_at(
    path: &str,
    fork_id: String,
    timeout_ms: u64,
) -> Result<ResponseBody, RpcError> {
    const MAX_FORK_ID_BYTES: usize = 256;
    // Cap the deadline at a minute to keep a client bug from pinning
    // an agent thread on a `u64::MAX` timeout, and to make
    // `Instant::now().checked_add` on supported platforms return a
    // value instead of saturating. Real phase-4 timeouts sit around
    // a couple of seconds, well under this bound.
    const MAX_TIMEOUT_MS: u64 = 60_000;
    if fork_id.is_empty() {
        return Err(RpcError {
            code: ErrorCode::BadRequest,
            message: "wait_for_fork_hook_done: fork_id must be non-empty".into(),
        });
    }
    if fork_id.len() > MAX_FORK_ID_BYTES {
        return Err(RpcError {
            code: ErrorCode::BadRequest,
            message: format!(
                "wait_for_fork_hook_done: fork_id length {} exceeds max {}",
                fork_id.len(),
                MAX_FORK_ID_BYTES
            ),
        });
    }
    if timeout_ms > MAX_TIMEOUT_MS {
        return Err(RpcError {
            code: ErrorCode::BadRequest,
            message: format!(
                "wait_for_fork_hook_done: timeout_ms {timeout_ms} exceeds max {MAX_TIMEOUT_MS}"
            ),
        });
    }
    // 10 ms poll: cheap, bounds the host-visible gap, and the
    // `nanovm-fork-hook` library's own poll of `/run/nanovm/fork_id`
    // already sets the minimum round-trip at 50 ms by default.
    // TODO(phase-2b): switch to inotify once the engine wait loop
    // lands, so a fast hook does not pay the poll interval.
    const POLL_INTERVAL: Duration = Duration::from_millis(10);
    let deadline = Instant::now()
        .checked_add(Duration::from_millis(timeout_ms))
        .ok_or_else(|| RpcError {
            code: ErrorCode::BadRequest,
            message: format!(
                "wait_for_fork_hook_done: timeout_ms {timeout_ms} overflows monotonic clock"
            ),
        })?;
    loop {
        match std::fs::read_to_string(path) {
            Ok(content) if content.trim() == fork_id => {
                return Ok(ResponseBody::ForkHookDone);
            }
            Ok(_) => {
                // Stale ack (parent's fork_id in a snapshot's tmpfs),
                // or a half-written file. Keep polling.
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Hook has not written the ack yet.
            }
            Err(e) => {
                return Err(RpcError {
                    code: ErrorCode::Io,
                    message: format!("wait_for_fork_hook_done: read {path}: {e}"),
                });
            }
        }
        if Instant::now() >= deadline {
            return Err(RpcError {
                code: ErrorCode::Timeout,
                message: format!(
                    "wait_for_fork_hook_done: no matching ack for fork_id={fork_id} \
                     within {timeout_ms} ms (path={path})"
                ),
            });
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn handle_stat(path: String) -> Result<ResponseBody, RpcError> {
    let meta = std::fs::metadata(&path).map_err(|e| RpcError {
        code: if e.kind() == std::io::ErrorKind::NotFound {
            ErrorCode::NotFound
        } else {
            ErrorCode::Io
        },
        message: format!("stat {path}: {e}"),
    })?;

    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::MetadataExt;
        meta.mode()
    };
    #[cfg(not(unix))]
    let mode: u32 = if meta.permissions().readonly() {
        0o444
    } else {
        0o644
    };

    Ok(ResponseBody::StatResult {
        size: meta.len(),
        mode,
        is_dir: meta.is_dir(),
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Remove the agent's own transport-selection env vars from a child
/// command's environment. Guest processes the agent spawns must not
/// inherit these — otherwise exec'ing the agent binary (or any program
/// that checks them) would re-enter vsock mode and connect back to the
/// host, which is never what the caller wants.
fn strip_agent_transport_env(cmd: &mut std::process::Command) {
    cmd.env_remove("NANOVM_AGENT_VSOCK");
    cmd.env_remove("NANOVM_AGENT_FORK_CLOCK");
    cmd.env_remove("NANOVM_AGENT_FRAMED");
}

fn error_response(id: RequestId, code: ErrorCode, message: String) -> Response {
    Response {
        version: PROTOCOL_VERSION,
        id,
        result: Err(RpcError { code, message }),
    }
}

fn write_response(out: &mut impl Write, resp: &Response) -> Result<(), ()> {
    let json = match serde_json::to_string(resp) {
        Ok(s) => s,
        Err(e) => {
            kmsg_log(&format!("nanovm-agent: serialize error: {e}\n"));
            return Err(());
        }
    };
    writeln!(out, "{json}").map_err(|_| ())?;
    out.flush().map_err(|_| ())
}

fn read_frame(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    /// Maximum allowed length for a single framed request, to prevent an
    /// out-of-memory condition caused by a malicious or corrupted length field.
    const MAX_FRAME_LEN: usize = 16 * 1024 * 1024; // 16 MiB

    let mut len_buf = [0u8; 4];
    match input.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame length {len} exceeds maximum {MAX_FRAME_LEN} bytes"),
        ));
    }
    let mut frame = vec![0u8; len];
    input.read_exact(&mut frame)?;
    Ok(Some(frame))
}

fn write_frame(out: &mut impl Write, resp: &Response) -> Result<(), ()> {
    let json = match serde_json::to_vec(resp) {
        Ok(buf) => buf,
        Err(e) => {
            kmsg_log(&format!("nanovm-agent: serialize error: {e}\n"));
            return Err(());
        }
    };
    let len = u32::try_from(json.len()).map_err(|_| ())?;
    out.write_all(&len.to_le_bytes()).map_err(|_| ())?;
    out.write_all(&json).map_err(|_| ())?;
    out.flush().map_err(|_| ())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use proto::RequestBody;

    fn run_oneshot(body: RequestBody) -> Result<ResponseBody, RpcError> {
        dispatch_oneshot(body, None)
    }

    #[test]
    fn ping_returns_pong() {
        let result = run_oneshot(RequestBody::Ping);
        assert!(matches!(result, Ok(ResponseBody::Pong)));
    }

    #[test]
    fn exec_echo_returns_exit_zero_and_captures_stdout() {
        let result = run_oneshot(RequestBody::Exec {
            program: "echo".into(),
            args: vec!["hello".into()],
            cwd: None,
            env: vec![],
            timeout_ms: None,
        });
        match result {
            Ok(ResponseBody::ExecResult {
                exit_code, stdout, ..
            }) => {
                assert_eq!(exit_code, Some(0));
                assert!(stdout.starts_with(b"hello"));
            }
            other => panic!("expected ExecResult, got {other:?}"),
        }
    }

    #[test]
    fn exec_missing_binary_returns_io_error() {
        let result = run_oneshot(RequestBody::Exec {
            program: "/no/such/binary".into(),
            args: vec![],
            cwd: None,
            env: vec![],
            timeout_ms: None,
        });
        assert!(matches!(
            result,
            Err(RpcError {
                code: ErrorCode::Io,
                ..
            })
        ));
    }

    #[test]
    fn write_then_read_roundtrips() {
        let path = format!("/tmp/nanovm-agent-test-{}", std::process::id());
        let content = b"hello from agent\n".to_vec();

        run_oneshot(RequestBody::WriteFile {
            path: path.clone(),
            content: content.clone(),
            mode: 0o644,
        })
        .unwrap();

        let result = run_oneshot(RequestBody::ReadFile { path: path.clone() });
        match result {
            Ok(ResponseBody::FileContent { content: got }) => assert_eq!(got, content),
            other => panic!("expected FileContent, got {other:?}"),
        }

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reseed_entropy_writes_bytes_to_target() {
        let path = format!(
            "/tmp/nanovm-agent-urandom-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        );
        std::fs::write(&path, b"").unwrap();
        let seed = (0u8..32).collect::<Vec<_>>();
        let result = reseed_entropy_at(&path, seed.clone()).unwrap();
        match result {
            ResponseBody::EntropyMixed { bytes } => assert_eq!(bytes, 32),
            other => panic!("expected EntropyMixed, got {other:?}"),
        }
        // The real /dev/urandom swallows writes without storing them,
        // but our test target is a plain file — verify the write
        // happened.
        let got = std::fs::read(&path).unwrap();
        assert_eq!(got, seed);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reseed_entropy_rejects_empty_seed() {
        let path = format!("/tmp/nanovm-agent-urandom-empty-{}", std::process::id());
        std::fs::write(&path, b"").unwrap();
        let err = reseed_entropy_at(&path, vec![]).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reseed_entropy_rejects_oversize_seed() {
        let path = format!("/tmp/nanovm-agent-urandom-big-{}", std::process::id());
        std::fs::write(&path, b"").unwrap();
        let err = reseed_entropy_at(&path, vec![0u8; 8192]).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reseed_entropy_reports_io_error_for_missing_target() {
        let err = reseed_entropy_at("/no/such/urandom/target", vec![1, 2, 3]).unwrap_err();
        assert_eq!(err.code, ErrorCode::Io);
    }

    #[test]
    fn fork_clock_is_required_only_after_opt_in_and_errors_prevent_publication() {
        fn fail(_: u64) -> Result<(), RpcError> {
            Err(RpcError {
                code: ErrorCode::Io,
                message: "clock refused".into(),
            })
        }
        fn accept(value: u64) -> Result<(), RpcError> {
            assert_eq!(value, 1234);
            Ok(())
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("fork_id");
        let path = file.to_str().unwrap();
        std::fs::write(&file, "old").unwrap();
        assert!(notify_fork_at(path, "new".into(), Some(accept), None).is_err());
        assert!(notify_fork_at(path, "new".into(), None, Some(1234)).is_err());
        assert!(notify_fork_at(path, String::new(), Some(accept), Some(0)).is_err());
        let err = notify_fork_at(path, "new".into(), Some(fail), Some(1234)).unwrap_err();
        assert_eq!(err.code, ErrorCode::Io);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
        notify_fork_at(path, "new".into(), Some(accept), Some(1234)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
    }

    #[test]
    fn stdio_cannot_set_realtime() {
        let err = run_oneshot(RequestBody::NotifyForkAt {
            fork_id: "stdio".into(),
            unix_ms: 1234,
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
    }

    #[test]
    fn notify_fork_writes_id_atomically_and_creates_parent() {
        let dir = format!(
            "/tmp/nanovm-agent-fork-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        );
        let path = format!("{dir}/fork_id");
        let id = "11111111-2222-3333-4444-555555555555".to_string();
        let result = notify_fork_at(&path, id.clone(), None, None).unwrap();
        assert!(matches!(result, ResponseBody::ForkNotified));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), id);
        // Second write should atomically replace.
        let id2 = "66666666-7777-8888-9999-000000000000".to_string();
        notify_fork_at(&path, id2.clone(), None, None).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), id2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn notify_fork_rejects_empty_id() {
        let path = format!("/tmp/nanovm-agent-fork-empty-{}", std::process::id());
        let err = notify_fork_at(&path, String::new(), None, None).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
    }

    #[test]
    fn notify_fork_rejects_oversize_id() {
        let path = format!("/tmp/nanovm-agent-fork-big-{}", std::process::id());
        let err = notify_fork_at(&path, "x".repeat(257), None, None).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
    }

    #[test]
    fn stat_missing_file_returns_not_found() {
        let result = run_oneshot(RequestBody::Stat {
            path: "/no/such/file/for/agent/test".into(),
        });
        assert!(matches!(
            result,
            Err(RpcError {
                code: ErrorCode::NotFound,
                ..
            })
        ));
    }

    #[test]
    fn version_mismatch_surfaces_error_code() {
        let req = Request {
            version: 9999,
            id: proto::RequestId(1),
            body: RequestBody::Ping,
        };
        let json = serde_json::to_string(&req).unwrap();
        let mut buf = json.as_bytes().to_vec();
        buf.push(b'\n');

        let mut out = Vec::new();
        let stdin = io::Cursor::new(buf);
        for line in io::BufRead::lines(stdin) {
            let line = line.unwrap();
            let req: Request = serde_json::from_str(&line).unwrap();
            let result = if req.version != PROTOCOL_VERSION {
                Err(RpcError {
                    code: ErrorCode::VersionMismatch,
                    message: "version mismatch".to_string(),
                })
            } else {
                dispatch_oneshot(req.body, None)
            };
            let resp = Response {
                version: PROTOCOL_VERSION,
                id: req.id,
                result,
            };
            writeln!(out, "{}", serde_json::to_string(&resp).unwrap()).unwrap();
        }
        let resp: Response = serde_json::from_slice(&out).unwrap();
        assert!(matches!(
            resp.result,
            Err(RpcError {
                code: ErrorCode::VersionMismatch,
                ..
            })
        ));
    }

    #[test]
    fn framed_session_roundtrips_ping() {
        let req = Request {
            version: PROTOCOL_VERSION,
            id: RequestId(7),
            body: RequestBody::Ping,
        };
        let payload = serde_json::to_vec(&req).unwrap();
        let mut input = Vec::new();
        input.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        input.extend_from_slice(&payload);

        let mut out = Vec::new();
        run_length_prefixed_session(io::Cursor::new(input), &mut out, None);

        let mut cursor = io::Cursor::new(out);
        let frame = read_frame(&mut cursor).unwrap().unwrap();
        let resp: Response = serde_json::from_slice(&frame).unwrap();
        assert_eq!(resp.id, RequestId(7));
        assert!(matches!(resp.result, Ok(ResponseBody::Pong)));
    }

    #[test]
    fn framed_session_returns_bad_request_for_malformed_json() {
        let bad = b"{ definitely-not-json".to_vec();
        let mut input = Vec::new();
        input.extend_from_slice(&(bad.len() as u32).to_le_bytes());
        input.extend_from_slice(&bad);

        let mut out = Vec::new();
        run_length_prefixed_session(io::Cursor::new(input), &mut out, None);

        let mut cursor = io::Cursor::new(out);
        let frame = read_frame(&mut cursor).unwrap().unwrap();
        let resp: Response = serde_json::from_slice(&frame).unwrap();
        assert!(matches!(
            resp.result,
            Err(RpcError {
                code: ErrorCode::BadRequest,
                ..
            })
        ));
    }

    // ---- Streaming exec -------------------------------------------------

    /// Run `handle_exec_start` against a real command, collect the frames.
    fn exec_start(program: &str, args: &[&str]) -> (Vec<ResponseBody>, AgentState) {
        let mut out = Vec::new();
        let mut state = AgentState::new();
        handle_exec_start(
            proto::RequestId(1),
            program.into(),
            args.iter().map(|s| s.to_string()).collect(),
            None,
            vec![],
            &mut out,
            &mut state,
        )
        .expect("handle_exec_start ok");

        let frames: Vec<ResponseBody> = String::from_utf8(out)
            .unwrap()
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| {
                let r: Response = serde_json::from_str(l).unwrap();
                r.result.unwrap()
            })
            .collect();
        (frames, state)
    }

    #[test]
    fn exec_start_emits_started_output_exited() {
        let (frames, mut state) = exec_start("echo", &["streaming"]);

        // Frame 0: ExecStarted
        let pid = match &frames[0] {
            ResponseBody::ExecStarted { pid } => *pid,
            f => panic!("expected ExecStarted, got {f:?}"),
        };
        assert!(pid > 0);

        // Last frame: ExecExited
        let last = frames.last().unwrap();
        assert!(
            matches!(
                last,
                ResponseBody::ExecExited {
                    exit_code: Some(0),
                    ..
                }
            ),
            "got {last:?}"
        );

        // ExecWait should resolve immediately from the cached state
        let mut dummy_out = Vec::new();
        handle_exec_wait(proto::RequestId(2), pid, &mut dummy_out, &mut state).expect("wait ok");
        let resp: Response = serde_json::from_slice(&dummy_out).unwrap();
        assert!(matches!(
            resp.result,
            Ok(ResponseBody::ExecExited {
                exit_code: Some(0),
                ..
            })
        ));
    }

    #[test]
    fn exec_start_non_zero_exit_reflected_in_exited_frame() {
        let (frames, _) = exec_start("sh", &["-c", "exit 42"]);
        let last = frames.last().unwrap();
        assert!(
            matches!(
                last,
                ResponseBody::ExecExited {
                    exit_code: Some(42),
                    ..
                }
            ),
            "got {last:?}"
        );
    }

    #[test]
    fn exec_start_bad_binary_returns_error_frame() {
        let mut out = Vec::new();
        let mut state = AgentState::new();
        handle_exec_start(
            proto::RequestId(1),
            "/no/such/binary".into(),
            vec![],
            None,
            vec![],
            &mut out,
            &mut state,
        )
        .expect("write ok");

        let resp: Response = serde_json::from_slice(&out).unwrap();
        assert!(matches!(
            resp.result,
            Err(RpcError {
                code: ErrorCode::Io,
                ..
            })
        ));
    }

    #[test]
    fn exec_wait_unknown_pid_returns_no_such_process() {
        let mut out = Vec::new();
        let mut state = AgentState::new();
        handle_exec_wait(proto::RequestId(1), 999_999, &mut out, &mut state).expect("write ok");
        let resp: Response = serde_json::from_slice(&out).unwrap();
        assert!(matches!(
            resp.result,
            Err(RpcError {
                code: ErrorCode::NoSuchProcess,
                ..
            })
        ));
    }

    #[test]
    fn wait_for_fork_hook_done_matches_when_file_has_expected_fork_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fork_hook_done");
        std::fs::write(&path, "abc-123\n").unwrap();
        let resp =
            wait_for_fork_hook_done_at(path.to_str().unwrap(), "abc-123".to_string(), 200).unwrap();
        assert!(matches!(resp, ResponseBody::ForkHookDone));
    }

    #[test]
    fn wait_for_fork_hook_done_matches_after_delayed_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fork_hook_done");
        let writer_path = path.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            std::fs::write(&writer_path, "late-id").unwrap();
        });
        let resp = wait_for_fork_hook_done_at(path.to_str().unwrap(), "late-id".to_string(), 1_000)
            .unwrap();
        handle.join().unwrap();
        assert!(matches!(resp, ResponseBody::ForkHookDone));
    }

    #[test]
    fn wait_for_fork_hook_done_ignores_stale_fork_id_and_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fork_hook_done");
        // Simulate a stale ack left in a parent's snapshot tmpfs.
        std::fs::write(&path, "parent-fork-id").unwrap();
        let err =
            wait_for_fork_hook_done_at(path.to_str().unwrap(), "child-fork-id".to_string(), 80)
                .expect_err("stale ack must not satisfy the wait");
        assert_eq!(err.code, ErrorCode::Timeout);
    }

    #[test]
    fn wait_for_fork_hook_done_times_out_when_file_never_appears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fork_hook_done");
        let err = wait_for_fork_hook_done_at(path.to_str().unwrap(), "anything".to_string(), 50)
            .expect_err("missing file must time out, not succeed");
        assert_eq!(err.code, ErrorCode::Timeout);
    }

    #[test]
    fn wait_for_fork_hook_done_rejects_empty_fork_id() {
        let err = wait_for_fork_hook_done_at("/tmp/ignored", String::new(), 10)
            .expect_err("empty fork_id is a client bug");
        assert_eq!(err.code, ErrorCode::BadRequest);
    }

    #[test]
    fn wait_for_fork_hook_done_rejects_oversized_fork_id() {
        let huge = "x".repeat(257);
        let err = wait_for_fork_hook_done_at("/tmp/ignored", huge, 10)
            .expect_err("oversized fork_id is a client bug");
        assert_eq!(err.code, ErrorCode::BadRequest);
    }

    #[test]
    fn wait_for_fork_hook_done_rejects_oversized_timeout() {
        let err = wait_for_fork_hook_done_at("/tmp/ignored", "ok".to_string(), u64::MAX)
            .expect_err("a huge timeout would otherwise panic on Instant arithmetic");
        assert_eq!(err.code, ErrorCode::BadRequest);
    }

    #[test]
    fn wait_for_fork_hook_done_matches_after_stale_is_rewritten() {
        // Core production scenario: parent's snapshot carries a
        // stale ack in its tmpfs; the Java hook overwrites it with
        // the child's fork_id after `onFork` finishes.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fork_hook_done");
        std::fs::write(&path, "parent-id").unwrap();
        let writer_path = path.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            std::fs::write(&writer_path, "child-id").unwrap();
        });
        let resp =
            wait_for_fork_hook_done_at(path.to_str().unwrap(), "child-id".to_string(), 1_000)
                .unwrap();
        handle.join().unwrap();
        assert!(matches!(resp, ResponseBody::ForkHookDone));
    }

    #[test]
    fn wait_for_fork_hook_done_zero_timeout_times_out_after_one_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fork_hook_done");
        let err = wait_for_fork_hook_done_at(path.to_str().unwrap(), "x".to_string(), 0)
            .expect_err("timeout_ms = 0 means one probe then fail closed");
        assert_eq!(err.code, ErrorCode::Timeout);
    }
}
