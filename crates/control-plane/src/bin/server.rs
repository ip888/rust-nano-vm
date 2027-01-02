//! `nanovm-control-plane` — REST server binary.
//!
//! Wires a `MockHypervisor` by default so this binary is runnable on any
//! machine without `/dev/kvm`.
//!
//! Environment:
//! - `NANOVM_CONTROL_PLANE_ADDR` — bind address (default `127.0.0.1:8080`).
//! - `NANOVM_API_TOKENS` — comma-separated bearer tokens. **Empty disables
//!   auth** and emits a `WARN` log line on startup.
//! - `NANOVM_AUDIT_LOG` — when set to a filesystem path, mutating `/v1/*`
//!   calls are appended as JSON lines for compliance / forensics.
//! - `NANOVM_WARM_POOL_PER_SNAPSHOT` — target number of pre-restored VMs
//!   to keep ready per source snapshot. Default `0` (disabled).
//! - `NANOVM_SNAPSHOT_STORE` — durable snapshot store URI. Supported
//!   schemes: `file:///abs/path` (always available) and `s3://bucket[/prefix]`
//!   (requires `--features s3`). Unset → `/v1/snapshots/:id/export` and
//!   `/v1/snapshots/import` return 501.
//! - `NANOVM_S3_ENDPOINT` — custom S3 endpoint for MinIO / R2 / Wasabi.
//!   Read by the S3 backend when constructed.
//! - `NANOVM_SNAPSHOT_SIGNING_KEY` — base64-encoded HMAC-SHA256 key
//!   (≥ 32 bytes decoded). When set, every snapshot put signs the
//!   manifest and every get verifies it; unsigned snapshots are
//!   refused. See `docs/signed-releases.md § Snapshot manifest
//!   signing` (threat-model G10). Unset → unsigned, as today.
//! - `NANOVM_LOG_FORMAT` — `text` (default) for human-friendly logs, or
//!   `json` for newline-delimited structured logs aimed at log
//!   aggregators (Loki / Datadog / CloudWatch / OpenSearch). Set to
//!   `json` on every reachable deployment.
//! - `NANOVM_TOKEN_STORE_PATH` — path to a JSON file the control plane
//!   uses to persist runtime-issued API keys (`POST /v1/keys`) across
//!   restarts. Unset → in-memory only (keys are lost on restart, fine
//!   for ephemeral dev). Set to a path on persistent storage for any
//!   production deployment where tenants self-serve their keys.
//! - `STRIPE_SECRET_KEY` / `STRIPE_BILLING_PORTAL_RETURN_URL` /
//!   `NANOVM_SIGNUP_TOKEN` — Stripe billing credentials. When all
//!   three are set (and the binary is built `--features billing`),
//!   `POST /v1/signup` and `GET /v1/billing/portal` go live. Never
//!   commit; wire via `flyctl secrets set` / Helm value / K8s Secret.
//! - `NANOVM_PLAN_TIERS` — map Stripe price ids to named tiers +
//!   fork RPS. Format:
//!   `price_ABC=free:5,price_XYZ=pro:100,price_ENT=enterprise:1000`.
//!   Read at startup; drives `GET /v1/billing/plan` and, since #153,
//!   the per-org fork-quota bucket capacity.
//! - `STRIPE_WEBHOOK_SIGNING_SECRET` — the `whsec_…` value from your
//!   Stripe webhook endpoint. When set, `POST /v1/stripe/webhook`
//!   accepts events with a valid `Stripe-Signature` header
//!   (HMAC-SHA256 of `timestamp.payload`, within a 300 s replay
//!   window). Unset → the webhook endpoint returns 501
//!   `webhook_disabled`.
//! - `RESEND_API_KEY` + `NANOVM_SIGNUP_FROM` — enable real email
//!   delivery via Resend for the self-serve signup magic link.
//!   `NANOVM_SIGNUP_FROM` must be a verified sender on that Resend
//!   workspace (e.g. `"nanovm <verify@your-domain.com>"`). Unset →
//!   the magic link is logged at `info` (dev/self-hosted only —
//!   NEVER expose that build to real customers).
//! - `NANOVM_SIGNUP_VERIFY_URL` — where the magic-link email points
//!   the recipient. The handler appends `?token=<raw>` at send time.
//!   Typically `https://app.your-saas.com/signup/verify`. Defaults to
//!   `http://localhost:8080/v1/signup/verify` (dev only).
//! - `NANOVM_SIGNUP_TOKEN_TTL_SECS` — magic-link lifetime. Default
//!   `900` (15 min).
//! - `NANOVM_CORS_ORIGIN` — comma-separated list of origins allowed
//!   to hit the API from a browser (e.g.
//!   `https://app.your-saas.com,http://localhost:3000`). Special
//!   value `*` allows any origin (credentials are then dropped —
//!   fine for public read-only surfaces). Unset → no CORS headers
//!   emitted (server-to-server calls unaffected; browsers can't
//!   reach the API). Prereq for the web dashboard.
//! - `NANOVM_BILLING_REPORT_SECS` — enable the metered-billing
//!   reporter and set its tick interval. Unset / `0` → disabled (no
//!   background task, no Stripe traffic). Typical prod: `60`. Only
//!   effective when `--features billing` is on AND
//!   `BillingConfig::from_env()` returned `Some`. Reports
//!   `nanovm_forks_total_by_org` deltas to Stripe `usage_records`
//!   with `action=increment`; the primary subscription item id
//!   (`si_…`) comes from the persisted subscription state that the
//!   webhook handler populated.
//! - `NANOVM_DEFAULT_KERNEL_PATH` — absolute path to the kernel image
//!   used as the fallback when `POST /v1/vms` omits `kernel`. Set to
//!   `/usr/local/share/nanovm/vmlinux` by `Dockerfile.kvm` so
//!   `POST /v1/vms {}` boots against the KVM backend out of the box.
//! - `NANOVM_DEFAULT_ROOTFS_PATH` — same for rootfs. Set to
//!   `/usr/local/share/nanovm/rootfs.ext4` by `Dockerfile.kvm`.
//! - `NANOVM_DEFAULT_KERNEL_CMDLINE` — cmdline used when the request's
//!   cmdline is empty. Recommended default (Firecracker kernel): `console=ttyS0
//!   reboot=k panic=1 pci=off root=/dev/vda rw`. Unset → no cmdline.
//! - `NANOVM_OWNERSHIP_STORE` — path to a SQLite file that records
//!   which org owns which VM / snapshot. Unset → in-memory only, and
//!   after any restart every VM/snapshot falls back to the default org
//!   (fine for single-tenant / mock deploys; catastrophic for
//!   multi-tenant SaaS — one customer's VM becomes reachable to every
//!   other). Requires the binary built with `--features sqlite`.
//!   Accepts either `sqlite:///data/nanovm.sqlite` or a bare
//!   `/data/nanovm.sqlite` path.
//! - `NANOVM_RECOVERY_STATE_PATH` — path to an atomically-written JSON
//!   journal that preserves VM/snapshot intent and ownership across a
//!   control-plane restart. Intended for one replica with a persistent
//!   local volume. Unset keeps the historical process-local behaviour.
//! - `NANOVM_BACKEND` — Hypervisor backend to install. Values:
//!     - `mock` (default) — in-process `MockHypervisor`, no /dev/kvm
//!       needed. Right pick for CI, smoke tests, and the "single
//!       binary on Fly.io" deploy shape.
//!     - `fleet` — process-fleet backend (`nanovm-fleet`). Spawns
//!       one `nanovm-jailer` subprocess per VM and forwards
//!       hypervisor methods over IPC. Gives each VM its own cgroup
//!       and its own crash domain. Requires the jailer + worker
//!       binaries on disk; see `NANOVM_FLEET_*` env vars below.
//! - `NANOVM_FLEET_JAILER_BINARY` — absolute path to `nanovm-jailer`
//!   when `NANOVM_BACKEND=fleet`. Default `/usr/local/bin/nanovm-jailer`.
//! - `NANOVM_FLEET_VMM_CHILD_BINARY` — absolute path to
//!   `nanovm-vmm-child`. Default `/usr/local/bin/nanovm-vmm-child`.
//! - `NANOVM_FLEET_SOCKET_DIR` — directory the fleet creates per-VM
//!   Unix sockets in. Default `/var/run/nanovm`.
//! - `NANOVM_FLEET_SNAPSHOT_ROOT` — directory for per-worker
//!   multi-GiB snapshot backing files. Defaults under `/var/tmp`,
//!   independently from the usually-tmpfs socket dir.
//! - `NANOVM_FLEET_WARM_POOL_SIZE` — pre-spawned idle workers the
//!   fleet keeps ready. `0` (default) disables; non-zero pre-pays
//!   the spawn cost so `create_vm` is a socket-pop.
//! - `NANOVM_FLEET_MEMORY_LIMIT_MIB` / `NANOVM_FLEET_CPU_QUOTA_PCT` —
//!   default per-VM caps the jailer writes into the cgroup. Unset =
//!   no cap on that controller.
//! - `NANOVM_FLEET_CGROUP_PARENT` — override the parent cgroup. Unset
//!   = use the control-plane's own cgroup (right under a systemd
//!   `Delegate=memory cpu` unit).

#![forbid(unsafe_code)]

use std::sync::Arc;

use axum::Extension;
use control_plane::{router, ApiTokens, AppState, AuditLog, WarmPool};
use tokio::net::TcpListener;
use tokio::signal;
use tracing::{info, warn};
use vm_mock::MockHypervisor;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    init_logging();

    let addr =
        std::env::var("NANOVM_CONTROL_PLANE_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_string());

    // Every configured persistent directory must be writable before we
    // open the audit log, stores or accept traffic; `/readyz` re-checks them at runtime.
    let readiness = readiness_from_env()?;
    if let Err(failures) = readiness.prepare() {
        for f in &failures {
            tracing::error!(dir = %f.dir.display(), reason = %f.reason, "persistent path not usable");
        }
        return Err(format!(
            "{} configured persistent path(s) are not writable: {}",
            failures.len(),
            failures
                .iter()
                .map(|f| f.to_string())
                .collect::<Vec<_>>()
                .join("; ")
        )
        .into());
    }

    let tokens = Arc::new(ApiTokens::from_env());
    let private = std::env::var_os("NANOVM_PRIVATE_SOCKET");
    if private.is_some()
        && (tokens.is_empty() || std::env::var_os("NANOVM_CONTROL_PLANE_ADDR").is_some())
    {
        return Err("private sessions require authentication and no TCP address".into());
    }
    if tokens.is_empty() {
        // Previously, an empty NANOVM_API_TOKENS silently fell through
        // to anonymous Admin on every endpoint (threat-model G15). A
        // fresh Helm deploy that had not yet set the env var would
        // therefore expose POST /v1/keys, DELETE /v1/snapshots/:id and
        // the billing portal to any unauthenticated caller. The
        // control plane now refuses to start without tokens unless the
        // operator sets NANOVM_ALLOW_ANONYMOUS=1 explicitly — same
        // escape-hatch shape as other fail-closed defaults in this
        // tree. Local dev, unit tests, the Java SDK's embedded mock,
        // and the Testcontainers driver set the flag and keep working.
        let allow_anonymous = std::env::var("NANOVM_ALLOW_ANONYMOUS")
            .ok()
            .is_some_and(|v| !v.trim().is_empty() && v.trim() != "0");
        if !allow_anonymous {
            return Err(
                "NANOVM_API_TOKENS is empty and NANOVM_ALLOW_ANONYMOUS is not set. \
                 Refusing to serve: anonymous callers would otherwise reach every \
                 /v1/* endpoint as role=admin. Set NANOVM_API_TOKENS to a \
                 comma-separated list of bearer tokens, or set \
                 NANOVM_ALLOW_ANONYMOUS=1 to explicitly accept the risk (local \
                 dev / embedded test harness only)."
                    .into(),
            );
        }
        warn!(
            "NANOVM_API_TOKENS is empty and NANOVM_ALLOW_ANONYMOUS=1 — /v1/* is \
             serving unauthenticated callers as role=admin. DO NOT use this \
             configuration on a reachable network."
        );
    } else {
        info!(count = tokens.len(), "bearer-token auth enabled");
    }
    if let Ok(path) = std::env::var("NANOVM_TOKEN_STORE_PATH") {
        if !path.is_empty() {
            info!(path = %path, "runtime token persistence enabled");
        }
    } else {
        info!(
            "runtime token persistence disabled \
             (set NANOVM_TOKEN_STORE_PATH=/var/lib/nanovm/tokens.json to enable)"
        );
    }

    let audit = AuditLog::configured()?;
    if let Some(path) = audit.path() {
        info!(path = %path.display(), "audit log appender enabled");
    } else if std::env::var("NANOVM_AUDIT_LOG").is_ok_and(|v| !v.trim().is_empty()) {
        return Err("NANOVM_AUDIT_LOG is set but the audit file cannot be opened".into());
    }
    if !audit.is_disabled() && tokens.is_empty() {
        warn!(
            "NANOVM_AUDIT_LOG is set but NANOVM_API_TOKENS is empty; \
             audit lines will use the literal token \"anonymous\". \
             Configure tokens before relying on the audit log."
        );
    }
    // SIEM sink: an optional HTTP webhook that receives one JSON POST
    // per audit record (Datadog / Splunk HEC / custom collector). Only
    // pulled in when the binary is built with --features audit-sink.
    // File appender + sink are independent; either or both can be
    // configured. Task handle is dropped intentionally — the sender
    // held by the (Clone) AuditLog keeps the channel alive for the
    // whole process lifetime.
    #[cfg(feature = "audit-sink")]
    let audit = match std::env::var(control_plane::audit_sink::SINK_URL_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
    {
        Some(url) => {
            let header = match std::env::var(control_plane::audit_sink::SINK_HEADER_ENV) {
                Ok(raw) if !raw.trim().is_empty() => {
                    match control_plane::audit_sink::parse_header(&raw) {
                        Ok((name, value)) => {
                            info!(
                                header_name = name.as_str(),
                                "audit sink: extra header configured"
                            );
                            Some((name, value))
                        }
                        Err(e) => {
                            warn!(error = %e, "audit sink: NANOVM_AUDIT_SINK_HEADER malformed; skipping");
                            None
                        }
                    }
                }
                _ => None,
            };
            let sink = control_plane::audit_sink::spawn(url.clone(), header);
            // Log the scheme + host only. A misconfigured URL like
            // `https://user:secret@collector/…?token=abc` would leak
            // credentials into stdout if we printed it verbatim.
            info!(
                sink_host = %sink_host_only(&url),
                "audit sink enabled"
            );
            // Detach the task by dropping the JoinHandle. Tokio tasks
            // keep running after their handle drops; there's no need
            // for `std::mem::forget` (which would leak the handle
            // allocation for the process lifetime).
            drop(sink.task);
            audit.with_sink(sink.sender)
        }
        None => audit,
    };

    let (hypervisor, backend_label) = build_hypervisor()?;
    let warm_pool = WarmPool::from_env(Arc::clone(&hypervisor));
    if warm_pool.is_disabled() {
        info!("warm pool disabled (set NANOVM_WARM_POOL_PER_SNAPSHOT=N to enable)");
    } else {
        info!(per_snapshot = warm_pool.per_snapshot(), "warm pool enabled");
    }

    // Durable snapshot store (S3 / MinIO / R2 / local filesystem).
    // Failing at startup beats failing on the first export — a typo
    // in NANOVM_SNAPSHOT_STORE shouldn't surface as a customer 5xx.
    let snapshot_store = control_plane::snapshot_store::from_env()
        .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;
    match &snapshot_store {
        Some(s) => info!(uri = %s.display(), "durable snapshot store enabled"),
        None => info!("durable snapshot store disabled (set NANOVM_SNAPSHOT_STORE to enable)"),
    }

    // G10: validate NANOVM_SNAPSHOT_SIGNING_KEY at startup so a weak
    // or malformed key fails loudly here rather than on the first
    // snapshot read/write. The snapshot crate itself re-reads the
    // env on each put/get so a rotated key takes effect without a
    // restart.
    match snapshot::signing::env_key().map_err(|e| -> Box<dyn std::error::Error> { e.into() })? {
        Some(key) => info!(
            key_bytes = key.len(),
            "snapshot manifest signing enabled (NANOVM_SNAPSHOT_SIGNING_KEY)"
        ),
        None => info!(
            "snapshot manifest signing disabled \
             (set NANOVM_SNAPSHOT_SIGNING_KEY to a base64-encoded 32+ byte key to enable)"
        ),
    }

    // Persistent ownership map when NANOVM_OWNERSHIP_STORE is set;
    // otherwise stays in-memory (the default). Fail at startup rather
    // than serving one customer's VM to another after a redeploy.
    let ownership = control_plane::OwnershipMap::from_env()
        .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })?;
    let recovery = control_plane::RecoveryStore::from_env()
        .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })?
        .map(Arc::new);
    if let Some(store) = &recovery {
        info!(
            path = %store.path().display(),
            "durable one-node restart recovery enabled"
        );
    } else {
        info!(
            "durable restart recovery disabled (set {}/path/state.json to enable)",
            control_plane::ENV_STATE_PATH
        );
    }

    // Optional Stripe billing context. `None` when the `billing`
    // feature is off OR when any of STRIPE_SECRET_KEY /
    // STRIPE_BILLING_PORTAL_RETURN_URL / NANOVM_SIGNUP_TOKEN is unset.
    // The signup / billing_portal handlers return 503 `billing_disabled`
    // in that case.
    #[cfg(feature = "billing")]
    let billing_ctx = build_billing_ctx();
    #[cfg(feature = "billing")]
    if billing_ctx.is_some() {
        info!("billing enabled: POST /v1/signup + GET /v1/billing/portal live");
    } else {
        info!("billing disabled (set STRIPE_SECRET_KEY + STRIPE_BILLING_PORTAL_RETURN_URL + NANOVM_SIGNUP_TOKEN to enable)");
    }

    // Read `NANOVM_DEFAULT_KERNEL_PATH` / `NANOVM_DEFAULT_ROOTFS_PATH` /
    // `NANOVM_DEFAULT_KERNEL_CMDLINE` once. When set (typically by
    // `Dockerfile.kvm`, which bakes a kernel + rootfs into the image),
    // `POST /v1/vms` with an empty body succeeds against the KVM
    // backend. Unset → the existing "request must supply kernel/rootfs"
    // shape is preserved.
    let vm_defaults = control_plane::VmConfigDefaults::from_env();
    let cmdline_present = vm_defaults.cmdline.is_some();
    match (&vm_defaults.kernel, &vm_defaults.rootfs) {
        (Some(k), Some(r)) => {
            info!(kernel = %k.display(), rootfs = %r.display(), cmdline = cmdline_present, "VmConfig defaults: kernel + rootfs present, empty POST /v1/vms will boot")
        }
        (Some(k), None) => {
            info!(kernel = %k.display(), cmdline = cmdline_present, "VmConfig defaults: kernel-only")
        }
        (None, Some(r)) => {
            info!(rootfs = %r.display(), cmdline = cmdline_present, "VmConfig defaults: rootfs-only")
        }
        (None, None) if cmdline_present => info!(
            "VmConfig defaults: cmdline-only (set NANOVM_DEFAULT_KERNEL_PATH + NANOVM_DEFAULT_ROOTFS_PATH to enable empty-body POST /v1/vms)"
        ),
        (None, None) => info!(
            "VmConfig defaults unset (set NANOVM_DEFAULT_KERNEL_PATH + NANOVM_DEFAULT_ROOTFS_PATH to enable empty-body POST /v1/vms)"
        ),
    }

    // Sandbox templates (optional). `NANOVM_TEMPLATES_PATH` points at
    // a JSON registry file. When set, `NANOVM_TEMPLATE_IMAGE_VERIFY=1`
    // additionally requires every entry to carry kernel+rootfs SHA-256
    // hashes and verifies them on load. Unset → no templates, and
    // `CreateVmRequest.template` resolves to 404 for every name.
    let templates_registry = match std::env::var("NANOVM_TEMPLATES_PATH")
        .ok()
        .filter(|s| !s.is_empty())
    {
        Some(path) => {
            let opts = templates::LoadOptions {
                hash_policy: Some(templates::HashPolicy::Strict),
                require_hashes: std::env::var("NANOVM_TEMPLATE_IMAGE_VERIFY")
                    .ok()
                    .as_deref()
                    == Some("1"),
            };
            match templates::TemplateRegistry::load_from_file(&path, opts) {
                Ok(r) => {
                    info!(path = %path, count = r.len(), "loaded sandbox template registry");
                    Some(Arc::new(r))
                }
                Err(e) => {
                    tracing::error!(path = %path, error = %e, "failed to load sandbox template registry; refusing to start");
                    std::process::exit(1);
                }
            }
        }
        None => None,
    };

    let state = AppState::new(hypervisor)
        .with_warm_pool(warm_pool)
        .with_snapshot_store(snapshot_store)
        .with_backend_label(backend_label)
        .with_ownership_map(Arc::new(ownership))
        .with_vm_defaults(vm_defaults)
        .with_templates(templates_registry);
    let state = if let Some(store) = recovery {
        state.with_recovery_store(store)
    } else {
        state
    };
    #[cfg(feature = "billing")]
    let state = state.with_billing(billing_ctx);

    let recovery_state = state.clone();
    let recovery_report = tokio::task::spawn_blocking(move || recovery_state.reconcile_restart())
        .await
        .map_err(|error| -> Box<dyn std::error::Error> { error.into() })??;
    for outcome in &recovery_report.outcomes {
        match outcome.decision {
            control_plane::RecoveryDecision::Recreated => info!(
                kind = ?outcome.kind,
                previous_id = outcome.previous_id,
                current_id = outcome.current_id,
                reason = %outcome.reason,
                "restart recovery: recreated"
            ),
            control_plane::RecoveryDecision::Expired => warn!(
                kind = ?outcome.kind,
                previous_id = outcome.previous_id,
                reason = %outcome.reason,
                "restart recovery: expired"
            ),
            control_plane::RecoveryDecision::Unrecoverable => warn!(
                kind = ?outcome.kind,
                previous_id = outcome.previous_id,
                reason = %outcome.reason,
                "restart recovery: unrecoverable"
            ),
        }
    }
    info!(
        recreated = recovery_report.recreated(),
        expired = recovery_report.expired(),
        unrecoverable = recovery_report.unrecoverable(),
        "restart recovery reconciliation complete"
    );

    // Metered-billing reporter. Off by default. Enabled when
    // NANOVM_BILLING_REPORT_SECS is set to a positive integer AND
    // BillingCtx is Some. The handle is held for the process lifetime;
    // the graceful-shutdown branch runs first and lets in-flight HTTP
    // finish, then this handle drops, stopping the reporter.
    #[cfg(feature = "billing")]
    let _reporter_handle = spawn_billing_reporter_if_configured(&state);

    // Per-VM wall-clock-age reaper. Off by default. Enabled when
    // NANOVM_MAX_VM_RUNTIME_SECS is a positive integer. The reaper
    // scans the age tracker every NANOVM_REAP_INTERVAL_SECS (default
    // 60 s) and destroys VMs past the cap through the same path the
    // DELETE /v1/vms/:id handler uses. See
    // crates/control-plane/src/vm_runtime_cap.rs for slice-2 plans.
    let runtime_cap = control_plane::vm_runtime_cap::runtime_cap_from_env();
    let reaper_interval = control_plane::vm_runtime_cap::reaper_interval_from_env();
    let reaper_state = state.clone();
    let snapshot_policy = if control_plane::vm_runtime_cap::snapshot_before_reap_from_env() {
        let snap_state = state.clone();
        Some(control_plane::vm_runtime_cap::SnapshotBeforeReap {
            grace: control_plane::vm_runtime_cap::reap_grace_from_env(),
            snapshot: Arc::new(move |vm| snap_state.snapshot_from_reaper(vm)),
        })
    } else {
        None
    };
    let _reaper_handle = control_plane::vm_runtime_cap::spawn_reaper(
        state.vm_age_tracker().clone(),
        runtime_cap,
        reaper_interval,
        move |vm| reaper_state.reap_vm(vm),
        snapshot_policy,
    );

    let app = router()
        .layer(Extension(tokens))
        .layer(Extension(audit))
        .layer(Extension(readiness))
        .with_state(state);

    if let Some(path) = private {
        #[cfg(target_os = "linux")]
        return serve_private(std::path::Path::new(&path), app).await;
        #[cfg(not(target_os = "linux"))]
        {
            drop(path);
            return Err("private guest sessions require Linux".into());
        }
    }
    let listener = TcpListener::bind(&addr).await?;
    info!(%addr, "nanovm-control-plane listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

/// Local package only. Never fall back to a network listener. The parent
/// keeps a dedicated stdin pipe open and owns cleanup of the socket directory.
#[cfg(target_os = "linux")]
async fn serve_private(
    path: &std::path::Path,
    app: axum::Router,
) -> Result<(), Box<dyn std::error::Error>> {
    use hyper_util::{rt::TokioIo, service::TowerToHyperService};
    use std::{io::Read, os::unix::fs::MetadataExt};
    let dir = path
        .parent()
        .ok_or("missing socket directory")?
        .symlink_metadata()?;
    let uid = std::fs::metadata("/proc/self")?.uid();
    if !path.is_absolute() || !dir.is_dir() || dir.uid() != uid || dir.mode() & 0o077 != 0 {
        return Err("expected an absolute socket path in a private directory".into());
    }
    let listener = tokio::net::UnixListener::bind(path)?;
    let (send, mut closed) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read(&mut [0]);
        let _ = send.send(());
    });
    let mut clients = tokio::task::JoinSet::new();
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    info!("nanovm-control-plane listening on private Unix socket");
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            _ = &mut closed => break,
            Some(result) = clients.join_next() => { result?; },
            incoming = listener.accept(), if clients.len() < 16 => {
                let (stream, _) = incoming?;
                if stream.peer_cred()?.uid() != uid {
                    continue;
                }
                let service = TowerToHyperService::new(app.clone());
                clients.spawn(async move {
                    if hyper::server::conn::http1::Builder::new().keep_alive(false)
                        .serve_connection(TokioIo::new(stream), service).await.is_err() {
                        warn!("private API connection closed before completion");
                    }
                });
            }
        }
    }
    drop(listener);
    clients.shutdown().await;
    Ok(())
}

/// Wire the metered-billing reporter if billing is configured AND
/// `NANOVM_BILLING_REPORT_SECS` is set. Returns `None` in every other
/// case (silently — `NANOVM_BILLING_REPORT_SECS` unset is normal for
/// dev / self-hosted).
#[cfg(feature = "billing")]
fn spawn_billing_reporter_if_configured(
    state: &AppState,
) -> Option<control_plane::billing::UsageReporterHandle> {
    let config = control_plane::billing::UsageReporterConfig::from_env()?;
    let ctx = state.billing_ctx_pub()?;
    info!(
        interval_secs = config.interval.as_secs(),
        "metered-billing reporter enabled"
    );
    Some(control_plane::billing::usage_reporter::spawn(
        config,
        Arc::clone(state.metrics()),
        Arc::clone(&ctx.store),
        Arc::clone(&ctx.stripe),
    ))
}

/// `(Hypervisor handle, static backend label)` — the build_hypervisor
/// return shape. Aliased to keep the function signature within
/// clippy's type-complexity threshold.
type BackendChoice = (Arc<dyn vm_core::Hypervisor>, &'static str);

/// Pick a Hypervisor backend based on `NANOVM_BACKEND`.
/// Returns the trait object + the static label used by
/// `GET /v1/health` and the Prometheus exposition.
///
/// - `mock` (default): in-process [`MockHypervisor`]. No /dev/kvm
///   needed; ships in every binary.
/// - `fleet`: [`nanovm_fleet::ProcessFleet`] driven by
///   `NANOVM_FLEET_*` env vars. Spawns one
///   `nanovm-jailer` per VM and forwards methods over IPC.
fn build_hypervisor() -> Result<BackendChoice, Box<dyn std::error::Error>> {
    let backend = std::env::var("NANOVM_BACKEND").unwrap_or_else(|_| "mock".to_string());
    let (hv, default_label): (std::sync::Arc<dyn vm_core::Hypervisor>, &'static str) =
        match backend.as_str() {
            "" | "mock" => {
                info!("backend: mock (in-process MockHypervisor)");
                (std::sync::Arc::new(MockHypervisor::new()), "mock")
            }
            "fleet" => {
                let cfg = fleet_config_from_env()?;
                check_fleet_binaries(&cfg)?;
                prepare_cgroup_for_fleet(&cfg)?;
                info!(
                    jailer = %cfg.jailer_binary.display(),
                    worker = %cfg.vmm_child_binary.display(),
                    socket_dir = %cfg.socket_dir.display(),
                    warm_pool = cfg.warm_pool_size,
                    memory_mib = ?cfg.default_memory_limit_mib,
                    cpu_quota_pct = ?cfg.default_cpu_quota_pct,
                    "backend: fleet (process-fleet via nanovm-jailer)"
                );
                let fleet = if std::env::var_os("NANOVM_PRIVATE_SOCKET").is_some() {
                    nanovm_fleet::ProcessFleet::new_local(cfg)
                } else {
                    nanovm_fleet::ProcessFleet::new(cfg)
                }
                .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })?;
                (std::sync::Arc::new(fleet), "fleet")
            }
            other => {
                return Err(format!(
                    "NANOVM_BACKEND={other:?} is not recognised; valid values: mock, fleet"
                )
                .into());
            }
        };
    // Optional operator override for the label surfaced on `/v1/health`
    // and prometheus `nanovm_up`. Lets `Dockerfile.kvm` advertise itself
    // as `"kvm-fleet"` even though the backend picker only distinguishes
    // `"mock"` / `"fleet"` internally.
    //
    // Leaking a small startup-once String → `&'static str` is fine here:
    // AppState.backend_label needs `&'static str`, and this label lives
    // for the entire process anyway.
    let label: &'static str = match std::env::var("NANOVM_BACKEND_LABEL") {
        Ok(s) if !s.is_empty() => Box::leak(s.into_boxed_str()),
        _ => default_label,
    };
    Ok((hv, label))
}

/// Collect the directories backing every state path the operator has
/// configured through the environment.
fn readiness_from_env() -> Result<control_plane::Readiness, Box<dyn std::error::Error>> {
    use std::path::Path;
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let mut r = control_plane::Readiness::new();
    for name in [
        "NANOVM_AUDIT_LOG",
        "NANOVM_TOKEN_STORE_PATH",
        control_plane::ENV_STATE_PATH,
    ] {
        if let Some(p) = env(name) {
            r.require_parent_of(Path::new(&p));
        }
    }
    if let Some(p) = env("NANOVM_OWNERSHIP_STORE") {
        r.require_parent_of(Path::new(p.strip_prefix("sqlite://").unwrap_or(&p)));
    }
    if let Some(p) = env("NANOVM_SNAPSHOT_STORE") {
        if let Some(dir) = p.strip_prefix("file://") {
            r.require_dir(Path::new(dir));
        }
    }
    if env("NANOVM_BACKEND").as_deref() == Some("fleet") {
        let cfg = fleet_config_from_env()?;
        r.require_dir(&cfg.socket_dir);
        r.require_dir(&cfg.snapshot_root);
    }
    Ok(r)
}

/// Parse an optional numeric env var. Unset / empty → `None`; a value
/// that does not parse is a startup error rather than being ignored, so
/// a typo in a chart value cannot silently disable a resource cap.
fn parse_env_num<T: std::str::FromStr>(name: &str) -> Result<Option<T>, String> {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => v
            .trim()
            .parse::<T>()
            .map(Some)
            .map_err(|_| format!("{name}={v:?} is not a valid number")),
        _ => Ok(None),
    }
}

/// Translate `NANOVM_FLEET_*` env vars into a [`FleetConfig`].
/// Missing values fall back to the [`FleetConfig::default`] shape;
/// malformed numbers are errors.
fn fleet_config_from_env() -> Result<nanovm_fleet::FleetConfig, String> {
    use std::path::PathBuf;
    let mut cfg = nanovm_fleet::FleetConfig::default();
    let path_env = |name: &str| std::env::var(name).ok().filter(|p| !p.is_empty());
    if let Some(p) = path_env("NANOVM_FLEET_JAILER_BINARY") {
        cfg.jailer_binary = PathBuf::from(p);
    }
    if let Some(p) = path_env("NANOVM_FLEET_VMM_CHILD_BINARY") {
        cfg.vmm_child_binary = PathBuf::from(p);
    }
    if let Some(p) = path_env("NANOVM_FLEET_SOCKET_DIR") {
        cfg.socket_dir = PathBuf::from(p);
    }
    if let Some(p) = path_env("NANOVM_FLEET_SNAPSHOT_ROOT") {
        cfg.snapshot_root = PathBuf::from(p);
    }
    if let Some(n) = parse_env_num::<usize>("NANOVM_FLEET_WARM_POOL_SIZE")? {
        cfg.warm_pool_size = n;
    }
    cfg.default_memory_limit_mib = parse_env_num::<u64>("NANOVM_FLEET_MEMORY_LIMIT_MIB")?;
    cfg.default_cpu_quota_pct = parse_env_num::<u32>("NANOVM_FLEET_CPU_QUOTA_PCT")?;
    if let Some(p) = path_env("NANOVM_FLEET_CGROUP_PARENT") {
        cfg.cgroup_parent = Some(PathBuf::from(p));
    }
    Ok(cfg)
}

/// Make the control plane's own cgroup ready to host per-VM cgroups
/// before any jailer runs.
///
/// Under cgroup v2, a non-root cgroup cannot have both direct
/// processes and a non-empty domain-controller `subtree_control`.
/// When the jailer uses the default parent (= its inherited cgroup,
/// which is also ours), the control plane itself stays a direct
/// member of that cgroup — the jailer's own `prepare_delegated_cgroup`
/// can only move the jailer's own PID, so the parent stays populated
/// by us and the kernel refuses to enable `+cpu` / `+memory`. The
/// EBUSY retry loop then times out and every capped VM spawn fails.
///
/// This must run before the tokio runtime starts spawning worker
/// threads and before any long-lived fd under the original cgroup
/// directory is opened: writing our TGID to `cgroup.procs` migrates
/// every thread of the process, and any downstream code that treats
/// `/proc/self/cgroup` as stable would read a different path after
/// this call. The `build_hypervisor` call site is that point —
/// after env parsing, before the server starts accepting traffic.
///
/// Running this once at startup eliminates that race entirely:
/// we self-migrate into `_jailer-init`, enable the controllers,
/// and every subsequent jailer spawn hits the helper's fast path.
///
/// No-ops in three cases:
///
/// * No caps requested (`memory_limit_mib` and `cpu_quota_pct` both
///   `None`) — the jailer won't ask for controllers either.
/// * The operator passed `--cgroup-parent` / set `NANOVM_FLEET_CGROUP_PARENT`
///   — that's their delegation setup, we don't touch it.
/// * The host doesn't expose cgroup v2, our cgroup's controllers
///   don't list memory/cpu, or the subtree_control is already
///   populated — we log and continue. We never fall back to "run
///   the VM without caps"; the jailer still enforces its own
///   fail-closed check before spawning each VM, which is the real
///   guard against silently uncapped guests.
fn prepare_cgroup_for_fleet(
    cfg: &nanovm_fleet::FleetConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::path::PathBuf;
    let mut needed: Vec<&'static str> = Vec::new();
    if cfg.default_memory_limit_mib.is_some() {
        needed.push("memory");
    }
    if cfg.default_cpu_quota_pct.is_some() {
        needed.push("cpu");
    }
    if needed.is_empty() {
        return Ok(());
    }
    if cfg.cgroup_parent.is_some() {
        info!(
            parent = ?cfg.cgroup_parent,
            "cgroup parent explicitly set; skipping self-delegation \
             (operator owns the subtree)"
        );
        return Ok(());
    }
    let own_rel = match nanovm_jailer::own_cgroup_path() {
        Ok(p) => p,
        Err(e) => {
            warn!(error = %e, "cannot read /proc/self/cgroup; skipping \
                              self-delegation — jailer will fail-closed \
                              per-VM if controllers are missing");
            return Ok(());
        }
    };
    let own: PathBuf = if own_rel == "/" {
        PathBuf::from("/sys/fs/cgroup")
    } else {
        PathBuf::from("/sys/fs/cgroup").join(own_rel.trim_start_matches('/'))
    };
    // If an earlier startup under the same systemd unit (or a
    // buggy nested restart) left us inside the init leaf, walk
    // back up to the real delegated parent so every restart
    // converges on the same cgroup.
    let delegated = nanovm_jailer::strip_init_leaf_segments(&own);
    match nanovm_jailer::prepare_delegated_cgroup(&delegated, &needed) {
        Ok(_) => {
            info!(
                delegated = %delegated.display(),
                controllers = ?needed,
                "self-delegated cgroup controllers; jailer spawns \
                 will hit the fast path"
            );
            Ok(())
        }
        Err(nanovm_jailer::JailerError::ControllersMissing { parent, missing }) => {
            // Host isn't a delegated-cgroup setup for us. Common on
            // dev laptops, bare login sessions, or containers that
            // weren't started with memory/cpu controllers available.
            // Don't poke the operator's cgroup; the jailer itself
            // still fails closed per-VM.
            warn!(
                parent = %parent.display(),
                missing = ?missing,
                "cgroup controllers not delegated to this process; \
                 continuing without self-delegation. VMs that request \
                 caps will fail at jailer spawn until delegation is set up."
            );
            Ok(())
        }
        Err(e) => Err(Box::new(e)),
    }
}

/// The fleet backend must not start half-configured: both helper
/// binaries have to exist and be executable before we accept traffic.
fn check_fleet_binaries(cfg: &nanovm_fleet::FleetConfig) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    for (label, path) in [
        ("NANOVM_FLEET_JAILER_BINARY", &cfg.jailer_binary),
        ("NANOVM_FLEET_VMM_CHILD_BINARY", &cfg.vmm_child_binary),
    ] {
        let meta =
            std::fs::metadata(path).map_err(|e| format!("{label}={}: {e}", path.display()))?;
        if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
            return Err(format!(
                "{label}={} is not an executable file",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Bootstrap tracing. Honours `RUST_LOG` for level filtering (default
/// `info`) and `NANOVM_LOG_FORMAT` for shape (`text` default, `json` for
/// aggregator-friendly newline-delimited structured logs). Unknown
/// format values fall back to text and log a single WARN line so the
/// operator notices the typo.
fn init_logging() {
    let filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    let format = std::env::var("NANOVM_LOG_FORMAT").unwrap_or_default();
    match format.as_str() {
        "json" => {
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .json()
                .flatten_event(true)
                .with_current_span(true)
                .with_span_list(false)
                .init();
        }
        "" | "text" => {
            tracing_subscriber::fmt().with_env_filter(filter).init();
        }
        other => {
            tracing_subscriber::fmt().with_env_filter(filter).init();
            warn!(
                format = other,
                "unknown NANOVM_LOG_FORMAT; defaulting to text. \
                 Valid values: text, json"
            );
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c().await.expect("install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    info!("shutdown signal received, draining");
}

/// Compose a [`control_plane::billing::BillingCtx`] from env when all
/// three Stripe vars are set. Returns `None` when billing is not fully
/// configured — the handlers 503 with `billing_disabled` on requests.
///
/// Billing state persists into the same SQLite file the ownership store
/// uses. When `NANOVM_OWNERSHIP_STORE` is unset, falls back to
/// `InMemoryBillingStore` with a loud warning — fine for tests and demos,
/// catastrophic for prod SaaS.
#[cfg(feature = "billing")]
fn build_billing_ctx() -> Option<control_plane::billing::BillingCtx> {
    let cfg = control_plane::billing::BillingConfig::from_env()?;
    let store: std::sync::Arc<dyn control_plane::billing::BillingStore> =
        match std::env::var("NANOVM_OWNERSHIP_STORE")
            .ok()
            .filter(|s| !s.is_empty())
        {
            Some(spec) => {
                let path = spec.strip_prefix("sqlite://").unwrap_or(&spec);
                match control_plane::billing::SqliteBillingStore::open(path) {
                    Ok(s) => std::sync::Arc::new(s),
                    Err(e) => {
                        tracing::error!(
                            error = %e,
                            "billing: SqliteBillingStore::open failed; falling back to in-memory"
                        );
                        std::sync::Arc::new(control_plane::billing::InMemoryBillingStore::default())
                    }
                }
            }
            None => {
                // In-memory billing store + real Stripe credentials is
                // a live-money footgun: every restart loses the
                // org→customer_id map, so already-live subscriptions
                // become orphans that can't be looked up on the next
                // /v1/billing/portal. Opt-out via
                // `NANOVM_ALLOW_INMEMORY_BILLING=1` for tests / demos.
                let allow_inmemory = std::env::var("NANOVM_ALLOW_INMEMORY_BILLING")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .is_some();
                if !allow_inmemory {
                    tracing::error!(
                        "billing: NANOVM_OWNERSHIP_STORE is required when billing is enabled. \
                         An in-memory store would drop every Stripe customer mapping on restart, \
                         orphaning live subscriptions. Set a SQLite path, or opt into the unsafe \
                         in-memory mode with NANOVM_ALLOW_INMEMORY_BILLING=1 (tests only)."
                    );
                    std::process::exit(1);
                }
                tracing::warn!(
                    "billing: running with InMemoryBillingStore because \
                     NANOVM_ALLOW_INMEMORY_BILLING=1 was set. Restart LOSES all \
                     Stripe customer mappings — DO NOT use with a live Stripe key."
                );
                std::sync::Arc::new(control_plane::billing::InMemoryBillingStore::default())
            }
        };
    let stripe = std::sync::Arc::new(control_plane::billing::StripeClient::new(
        cfg.stripe_secret_key.clone(),
    ));
    let tiers = control_plane::billing::PlanTiers::from_env();
    tracing::info!(
        tier_count = tiers.len(),
        "billing: plan tiers configured (NANOVM_PLAN_TIERS)"
    );
    // Email delivery: Resend if `RESEND_API_KEY` + `NANOVM_SIGNUP_FROM`
    // are both set; otherwise fall through to LogEmailSender (dev /
    // self-hosted). The latter logs magic links at info — DO NOT wire
    // in prod without a real provider.
    let email: std::sync::Arc<dyn control_plane::billing::EmailSender> = match (
        std::env::var("RESEND_API_KEY")
            .ok()
            .filter(|s| !s.is_empty()),
        std::env::var("NANOVM_SIGNUP_FROM")
            .ok()
            .filter(|s| !s.is_empty()),
    ) {
        (Some(key), Some(from)) => {
            tracing::info!(
                from = %from,
                "billing: signup emails via Resend (RESEND_API_KEY + NANOVM_SIGNUP_FROM set)"
            );
            std::sync::Arc::new(control_plane::billing::ResendEmailSender::new(key, from))
        }
        _ => {
            tracing::warn!(
                "billing: signup emails will be logged, not sent \
                 (set RESEND_API_KEY + NANOVM_SIGNUP_FROM to enable delivery)"
            );
            std::sync::Arc::new(control_plane::billing::LogEmailSender)
        }
    };
    Some(control_plane::billing::BillingCtx {
        config: cfg,
        store,
        stripe,
        tiers,
        email,
    })
}

/// Redact a sink URL to `scheme://host` — drop userinfo, path, and
/// query. Startup-log context only; the real sink URL still reaches
/// reqwest verbatim inside the drain task. Best-effort: on
/// unparseable input, returns `<redacted>` so operators still see a
/// signal that the sink was configured.
#[cfg(feature = "audit-sink")]
fn sink_host_only(raw: &str) -> String {
    let (scheme, rest) = match raw.split_once("://") {
        Some(sr) => sr,
        None => return "<redacted>".to_string(),
    };
    let host_start = rest.find('@').map(|i| i + 1).unwrap_or(0);
    let host_end = rest[host_start..]
        .find(['/', '?'])
        .map(|i| host_start + i)
        .unwrap_or(rest.len());
    format!("{scheme}://{}", &rest[host_start..host_end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_cgroup_for_fleet_noop_without_caps() {
        // No limits requested → helper must not touch anything, no
        // matter what cgroup we actually run in. This is also the
        // happy path on dev laptops where the process boots from a
        // login shell cgroup that isn't delegated to us.
        let cfg = nanovm_fleet::FleetConfig {
            default_memory_limit_mib: None,
            default_cpu_quota_pct: None,
            ..nanovm_fleet::FleetConfig::default()
        };
        prepare_cgroup_for_fleet(&cfg).expect("no-cap config is a no-op");
    }

    #[test]
    fn prepare_cgroup_for_fleet_noop_when_operator_pins_parent() {
        // Operator explicitly passed `--cgroup-parent`: we trust their
        // delegation setup and don't poke their tree, even if the
        // control plane also has limits configured.
        let cfg = nanovm_fleet::FleetConfig {
            default_memory_limit_mib: Some(256),
            default_cpu_quota_pct: Some(100),
            cgroup_parent: Some(std::path::PathBuf::from("/user.slice/nanovm.slice")),
            ..nanovm_fleet::FleetConfig::default()
        };
        prepare_cgroup_for_fleet(&cfg).expect("explicit parent is a no-op here");
    }
}
