//! HTTP handlers and router wiring.
//!
//! The REST surface intentionally mirrors the [`Hypervisor`] trait one-for-one,
//! so the mental model is stable and the control plane stays a thin shell.
//!
//! | Method | Path                                | Trait method      |
//! |--------|-------------------------------------|-------------------|
//! | POST   | `/v1/vms`                           | `create_vm`       |
//! | GET    | `/v1/vms`                           | `list_vms`        |
//! | GET    | `/v1/vms/:id`                       | `state`           |
//! | POST   | `/v1/vms/:id/start`                 | `start`           |
//! | POST   | `/v1/vms/:id/stop`                  | `stop`            |
//! | POST   | `/v1/vms/:id/snapshot`              | `snapshot`        |
//! | DELETE | `/v1/vms/:id`                       | `destroy`         |
//! | GET    | `/v1/snapshots`                     | `list_snapshots`  |
//! | DELETE | `/v1/snapshots/:id`                 | `delete_snapshot` |
//! | POST   | `/v1/snapshots/:id/restore`         | `restore`         |
//! | GET    | `/healthz`                          | —                 |
//! | GET    | `/readyz`                           | —                 |
//!
//! Hypervisor calls are synchronous and cheap for `vm-mock` so we call them
//! directly from async handlers. Real backends (M1+) should wrap expensive
//! operations in `tokio::task::spawn_blocking`.

use std::sync::Arc;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{
        rejection::{JsonRejection, PathRejection},
        Extension, OriginalUri, Path, Query, State,
    },
    http::{HeaderMap, Request, Response, StatusCode},
    middleware,
    routing::{get, post},
    Json, Router,
};
use futures_util::StreamExt;
use tower_http::trace::TraceLayer;
use vm_core::{Hypervisor, SnapshotId, VmConfig, VmEndpoint, VmId, VmState};

use crate::api::{
    openapi_spec, CreateVmRequest, ExecRequest, ExecResponse, FilePathQuery, FileReadResponse,
    FileWriteRequest, FileWrittenResponse, ForkResponseDto, HealthResponse, ListQuery, SnapshotDto,
    SnapshotListEntry, SnapshotListResponse, SnapshotRequest, UsageResponseDto, VmHandleDto,
    VmListEntry, VmListResponse, VmStateResponse,
};
use crate::audit;
use crate::auth;
use crate::auth::{require_role, OrgId, Role};
use crate::error::ApiError;
use crate::metrics::ForkUsage;
use crate::ownership::OwnershipMap;
use crate::request_id;
use crate::time::rfc3339_now;
use crate::warm_pool::WarmPool;

#[derive(Clone)]
struct VmEndpointState {
    endpoints: Vec<VmEndpoint>,
    active: bool,
    cancel: Arc<tokio_util::sync::CancellationToken>,
    operation: Arc<tokio::sync::Mutex<()>>,
}

/// Shared state plumbed into every handler.
#[derive(Clone)]
pub struct AppState {
    hypervisor: Arc<dyn Hypervisor>,
    /// Per-token fork counters keyed by bearer-token. Locked briefly per call.
    fork_usage: Arc<Mutex<HashMap<String, ForkUsage>>>,
    /// Per-token fork rate limiter. Shared `Arc` so handlers can poll
    /// without contending on `AppState`'s clone.
    fork_quota: Arc<crate::ForkQuota>,
    /// Per-org leaky bucket for admin writes (`POST /v1/keys`,
    /// `DELETE /v1/keys/:id`). Closes G13 from `docs/threat-model.md`:
    /// a leaked admin token can no longer mint runtime tokens at
    /// line rate. Defaults come from `NANOVM_ADMIN_RPS` /
    /// `NANOVM_ADMIN_BURST` (see [`crate::AdminRateLimit`]).
    pub(crate) admin_rate_limit: Arc<crate::AdminRateLimit>,
    /// VM endpoints returned by the backend. These remain process-local and
    /// are rebuilt from fresh backend handles during restart reconciliation;
    /// persisted host ports are never trusted across a process boundary.
    vm_endpoints: Arc<Mutex<HashMap<VmId, VmEndpointState>>>,
    /// Serializes snapshot export/delete/restore/fork so a backend mutation
    /// and its journal commit appear as one control-plane operation.
    snapshot_operations: Arc<Mutex<HashMap<SnapshotId, Arc<tokio::sync::Mutex<()>>>>>,
    /// Client used to forward external HTTP through the VM's loopback proxy.
    http_client: reqwest::Client,
    /// Prometheus counters exposed at `/metrics`.
    metrics: Arc<crate::Metrics>,
    /// Pre-warmed fork pool. Default is a disabled pool (every fork
    /// takes the cold path); callers opt in via
    /// [`with_warm_pool_size`](Self::with_warm_pool_size).
    warm_pool: Arc<WarmPool>,
    /// Durable snapshot store (S3 / filesystem). `None` means no
    /// `/v1/snapshots/:id/export` or `/v1/snapshots/import` endpoint
    /// is reachable; default to `None` so existing deployments
    /// don't change behaviour.
    snapshot_store: Option<Arc<dyn snapshot::SnapshotStore>>,
    /// Per-org ownership of VMs and snapshots. Populated as
    /// resources are created; consulted on every `/v1/vms/:id/*` and
    /// `/v1/snapshots/:id/*` access. Single-tenant deployments
    /// (default-org only) keep working without touching this map.
    ownership: Arc<OwnershipMap>,
    /// Optional one-node durable intent journal used to reconcile process
    /// restarts. `None` preserves the historical ephemeral-control-plane
    /// behaviour for local development and tests.
    recovery: Option<Arc<crate::RecoveryStore>>,
    /// Process start time (monotonic clock) — used to compute uptime
    /// reported on `GET /v1/health`. Set once when the first `AppState`
    /// is constructed and shared across clones.
    start_instant: Instant,
    /// Wall-clock boot time as a RFC 3339 string — surfaced on
    /// `GET /v1/health`. Frozen at AppState construction so subsequent
    /// system clock changes don't drift the reported boot time.
    started_at: String,
    /// Human-readable backend label surfaced on `GET /v1/health`
    /// (e.g. `"mock"`, `"kvm"`). Defaults to `"mock"` in `new()`.
    backend_label: &'static str,
    /// Optional Stripe billing context. `Some` when the binary was
    /// built with `--features billing` AND
    /// `BillingConfig::from_env()` returned `Some` at startup. The
    /// `POST /v1/signup` and `GET /v1/billing/portal` handlers 503
    /// with `code: "billing_disabled"` when this is `None`.
    #[cfg(feature = "billing")]
    billing: Option<crate::billing::BillingCtx>,
    /// Server-side fallbacks applied to a [`crate::api::CreateVmRequest`]
    /// when its `kernel` / `rootfs` / `cmdline` fields are unset.
    /// Read once at startup from `NANOVM_DEFAULT_*` env vars. Empty by
    /// default so existing tests + mock deploys keep working.
    vm_defaults: crate::api::VmConfigDefaults,
    /// Per-org hard caps (concurrent VMs). Read from env at startup
    /// via [`crate::org_limits::OrgLimits::from_env`]; default is
    /// unlimited so existing deployments keep working byte-for-byte.
    org_limits: crate::org_limits::OrgLimits,
    /// Named sandbox templates, loaded at startup from
    /// `NANOVM_TEMPLATES_PATH`. `None` means `/v1/templates` returns an
    /// empty list and `CreateVmRequest.template` resolves to a 404 for
    /// every name; the legacy `kernel` / `rootfs` fields still work.
    templates: Option<Arc<templates::TemplateRegistry>>,
    /// Wall-clock-age tracker, feeds the per-VM runtime cap reaper
    /// (see [`crate::vm_runtime_cap`]). In-memory only; a restart
    /// resets every VM's clock and the reaper rediscovers them
    /// through the next tick.
    vm_age: crate::vm_runtime_cap::VmAgeTracker,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("hypervisor", &"<dyn Hypervisor>")
            .field("fork_usage", &"<Arc<Mutex<HashMap>>>")
            .finish()
    }
}

impl AppState {
    /// Construct a new [`AppState`] wrapping the given hypervisor. The
    /// fork quota defaults to the values from
    /// [`ForkQuota::from_env`](crate::ForkQuota::from_env); use
    /// [`with_fork_quota`](Self::with_fork_quota) for an explicit override.
    /// Backend label defaults to `"mock"`; real backends should call
    /// [`with_backend_label`](Self::with_backend_label).
    pub fn new(hypervisor: Arc<dyn Hypervisor>) -> Self {
        Self::with_fork_quota(hypervisor, Arc::new(crate::ForkQuota::from_env()))
    }

    /// Construct an [`AppState`] with an explicit [`ForkQuota`]. Useful
    /// in tests that want a tight bucket without env juggling.
    pub fn with_fork_quota(
        hypervisor: Arc<dyn Hypervisor>,
        fork_quota: Arc<crate::ForkQuota>,
    ) -> Self {
        let warm_pool = WarmPool::disabled(Arc::clone(&hypervisor));
        Self {
            hypervisor,
            fork_usage: Arc::new(Mutex::new(HashMap::new())),
            fork_quota,
            admin_rate_limit: Arc::new(crate::AdminRateLimit::from_env()),
            vm_endpoints: Arc::new(Mutex::new(HashMap::new())),
            snapshot_operations: Arc::new(Mutex::new(HashMap::new())),
            http_client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("construct control-plane HTTP client"),
            metrics: Arc::new(crate::Metrics::new()),
            warm_pool,
            snapshot_store: None,
            ownership: Arc::new(OwnershipMap::default()),
            recovery: None,
            start_instant: Instant::now(),
            started_at: rfc3339_now(),
            backend_label: "mock",
            #[cfg(feature = "billing")]
            billing: None,
            vm_defaults: crate::api::VmConfigDefaults::default(),
            org_limits: crate::org_limits::OrgLimits::from_env(),
            templates: None,
            vm_age: crate::vm_runtime_cap::VmAgeTracker::default(),
        }
    }

    /// Install the sandbox template registry. Reached from
    /// `create_vm` when a request sets `template`, and from
    /// `GET /v1/templates`. Default is `None` (no templates).
    pub fn with_templates(mut self, registry: Option<Arc<templates::TemplateRegistry>>) -> Self {
        self.templates = registry;
        self
    }

    /// Borrow the installed template registry, if any.
    pub fn templates(&self) -> Option<&Arc<templates::TemplateRegistry>> {
        self.templates.as_ref()
    }

    /// Install `NANOVM_DEFAULT_*` server-side fallbacks. The
    /// `create_vm` handler applies these when the request omits
    /// `kernel` / `rootfs` / `cmdline` so `POST /v1/vms {}` succeeds
    /// on a KVM image with bundled kernel + rootfs.
    pub fn with_vm_defaults(mut self, defaults: crate::api::VmConfigDefaults) -> Self {
        self.vm_defaults = defaults;
        self
    }

    /// Install per-org hard caps (concurrent VMs). Default is
    /// unlimited; use this in tests to avoid env juggling.
    pub fn with_org_limits(mut self, limits: crate::org_limits::OrgLimits) -> Self {
        self.org_limits = limits;
        self
    }

    pub(crate) fn record_endpoints(&self, handle: &vm_core::VmHandle) {
        let mut endpoints = self
            .vm_endpoints
            .lock()
            .expect("vm endpoints mutex poisoned");
        let state = endpoints
            .entry(handle.id)
            .or_insert_with(|| VmEndpointState {
                endpoints: Vec::new(),
                active: false,
                cancel: Arc::new(tokio_util::sync::CancellationToken::new()),
                operation: Arc::new(tokio::sync::Mutex::new(())),
            });
        state.endpoints = handle.endpoints.clone();
        state.active = handle.state == VmState::Running;
        state.cancel = Arc::new(tokio_util::sync::CancellationToken::new());
        drop(endpoints);
        // Age tracker piggybacks on every VM-landing handler so the
        // reaper sees the VM before its first reap tick. Adoption on
        // recovery takes the same path via record_recovered_endpoints
        // and resets the clock, which is the documented behaviour
        // (in-memory, restart-safe).
        self.vm_age.record(handle.id);
    }

    /// Borrow the per-VM age tracker. The reaper reads this to find
    /// VMs past their runtime cap.
    pub fn vm_age_tracker(&self) -> &crate::vm_runtime_cap::VmAgeTracker {
        &self.vm_age
    }

    /// Destroy `vm` through the hypervisor and clean up the
    /// control-plane's local state for it (endpoint rows, age
    /// tracker entry). Used by the runtime-cap reaper. Logs on
    /// failure and does not panic — the reaper retries on its next
    /// tick. `UnknownVm` is treated as success (the backend already
    /// forgot the VM; we just drop our bookkeeping).
    ///
    /// Serialises with every other mutating handler through the
    /// per-VM `lifecycle_operation` mutex that `DELETE /v1/vms/:id`,
    /// `snapshot_vm`, `stop_vm` and restart-recovery hold. If the
    /// lock is contended (a handler is mid-snapshot / mid-restore),
    /// the reaper defers to its next tick rather than block the
    /// runtime — that keeps a long-running operation from being
    /// torn down mid-flight.
    pub fn reap_vm(&self, vm: VmId) {
        let lifecycle = self.lifecycle_operation(vm);
        let Ok(_guard) = lifecycle.try_lock_owned() else {
            tracing::debug!(
                vm = vm.0,
                "vm_runtime_cap: lifecycle operation in flight, deferring reap"
            );
            return;
        };
        match self.hypervisor.destroy(vm) {
            Ok(()) => self.forget_endpoint_state(vm),
            Err(vm_core::VmError::UnknownVm(_)) => self.forget_endpoint_state(vm),
            Err(error) => tracing::warn!(
                vm = vm.0,
                error = %error,
                "vm_runtime_cap: destroy failed; will retry next reap tick"
            ),
        }
    }

    /// Snapshot `vm` from the reaper. Returns `true` on success,
    /// `false` on any failure (log-and-retry-next-tick). Must not
    /// be called concurrently with another lifecycle operation on
    /// the same VM; the reaper takes `lifecycle_operation(vm)`
    /// around this.
    ///
    /// Mirrors the handler-side `snapshot_vm` route minus the role
    /// check, the admission caps (the reaper's snapshot is
    /// defensive customer-work preservation, not a billable
    /// admission) and the HTTP response. Ownership and the
    /// recovery journal are written the same way.
    ///
    /// **Not yet validated on real KVM.** The vsock-quiescent
    /// snapshot that landed in PR #392 needs the laptop
    /// acceptance checks in `docs/fork-entropy-design.md` and
    /// `docs/vsock-snapshot-design.md` to confirm the restore
    /// side works end-to-end. Until those pass, keep
    /// `NANOVM_SNAPSHOT_BEFORE_REAP` off in prod.
    pub fn snapshot_from_reaper(&self, vm: VmId) -> bool {
        let lifecycle = self.lifecycle_operation(vm);
        let Ok(_guard) = lifecycle.try_lock_owned() else {
            tracing::debug!(
                vm = vm.0,
                "vm_runtime_cap: lifecycle operation in flight, deferring snapshot-before-reap"
            );
            return false;
        };
        let snap = match self.hypervisor.snapshot(vm) {
            Ok(snap) => snap,
            Err(error) => {
                tracing::warn!(
                    vm = vm.0,
                    error = %error,
                    "vm_runtime_cap: pre-reap snapshot failed"
                );
                return false;
            }
        };
        // The reaper has no per-request OrgId, so attribute the
        // snapshot to the VM's recorded owner. A VM that somehow
        // has no owner (default org, single-tenant mode) gets the
        // same default-org attribution the handlers use.
        let org = self.ownership.vm_owner(vm);
        self.ownership.record_snapshot(snap, org.clone());
        if let Some(recovery) = self.recovery_store() {
            if let Err(error) = recovery.record_snapshot(snap, &org) {
                // Journal write failed: roll the hypervisor-side
                // snapshot back and treat the pre-reap snapshot
                // as failed, so the caller destroys this tick.
                if let Err(rollback) = self.hypervisor.delete_snapshot(snap) {
                    tracing::warn!(
                        vm = vm.0,
                        error = %error,
                        rollback_error = %rollback,
                        "vm_runtime_cap: recovery journal write failed and snapshot cleanup also failed"
                    );
                } else {
                    self.ownership.forget_snapshot(snap);
                    tracing::warn!(
                        vm = vm.0,
                        error = %error,
                        "vm_runtime_cap: recovery journal write failed; snapshot rolled back"
                    );
                }
                return false;
            }
        }
        tracing::info!(
            vm = vm.0,
            snapshot = snap.0,
            "vm_runtime_cap: pre-reap snapshot captured; entering grace window"
        );
        true
    }

    pub(crate) fn record_recovered_endpoints(&self, handle: &vm_core::VmHandle) {
        self.record_endpoints(handle);
    }

    pub(crate) fn deactivate_endpoints(&self, id: VmId) {
        if let Some(state) = self
            .vm_endpoints
            .lock()
            .expect("vm endpoints mutex poisoned")
            .get_mut(&id)
        {
            state.active = false;
            state.cancel.cancel();
        }
    }

    pub(crate) fn reactivate_endpoints(&self, id: VmId) {
        if let Some(state) = self
            .vm_endpoints
            .lock()
            .expect("vm endpoints mutex poisoned")
            .get_mut(&id)
        {
            state.active = true;
            state.cancel = Arc::new(tokio_util::sync::CancellationToken::new());
        }
    }

    pub(crate) fn forget_endpoint_state(&self, id: VmId) {
        self.vm_endpoints
            .lock()
            .expect("vm endpoints mutex poisoned")
            .remove(&id);
        // The age tracker is paired with endpoint state: one entry
        // per live VM. Clear it here so a destroyed VM doesn't leak
        // into the reaper's expired-set.
        self.vm_age.forget(id);
    }

    pub(crate) fn lifecycle_operation(&self, id: VmId) -> Arc<tokio::sync::Mutex<()>> {
        let mut endpoints = self
            .vm_endpoints
            .lock()
            .expect("vm endpoints mutex poisoned");
        Arc::clone(
            &endpoints
                .entry(id)
                .or_insert_with(|| VmEndpointState {
                    endpoints: Vec::new(),
                    active: false,
                    cancel: Arc::new(tokio_util::sync::CancellationToken::new()),
                    operation: Arc::new(tokio::sync::Mutex::new(())),
                })
                .operation,
        )
    }

    pub(crate) fn snapshot_operation(&self, id: SnapshotId) -> Arc<tokio::sync::Mutex<()>> {
        let mut operations = self
            .snapshot_operations
            .lock()
            .expect("snapshot operations mutex poisoned");
        operations
            .entry(id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub(crate) fn forget_snapshot_operation(&self, id: SnapshotId) {
        self.snapshot_operations
            .lock()
            .expect("snapshot operations mutex poisoned")
            .remove(&id);
    }

    fn endpoint_for_request(
        &self,
        id: VmId,
        guest_port: u16,
    ) -> Option<(VmEndpoint, Arc<tokio_util::sync::CancellationToken>)> {
        let state = self
            .vm_endpoints
            .lock()
            .expect("vm endpoints mutex poisoned")
            .get(&id)?
            .clone();
        if !state.active {
            return None;
        }
        let endpoint = state
            .endpoints
            .iter()
            .find(|endpoint| endpoint.guest_port == guest_port)?
            .clone();
        Some((endpoint, state.cancel))
    }

    /// Install the Stripe billing context. `None` disables
    /// `POST /v1/signup` + `GET /v1/billing/portal` (they return
    /// 503 `billing_disabled`). Only present when the `billing`
    /// feature is compiled in.
    #[cfg(feature = "billing")]
    pub fn with_billing(mut self, billing: Option<crate::billing::BillingCtx>) -> Self {
        self.billing = billing;
        self
    }

    /// Borrow the billing context, if configured. Used by the two
    /// billing handlers to reach into Stripe + the billing store.
    #[cfg(feature = "billing")]
    pub(crate) fn billing_ctx(&self) -> Option<&crate::billing::BillingCtx> {
        self.billing.as_ref()
    }

    /// External accessor for the billing context — used by the binary
    /// to spawn the metered-usage reporter. Guarded by the same
    /// `billing` feature flag as the field itself.
    #[cfg(feature = "billing")]
    pub fn billing_ctx_pub(&self) -> Option<&crate::billing::BillingCtx> {
        self.billing.as_ref()
    }

    /// Borrow the per-org ownership map. Used by sibling modules
    /// (`sandbox`, `snapshot_export`, `exec_stream`) that need to
    /// record/check resource ownership outside the main handlers in
    /// this file.
    pub(crate) fn ownership(&self) -> &Arc<OwnershipMap> {
        &self.ownership
    }

    /// Install a durable snapshot store. Enables the
    /// `/v1/snapshots/:id/export` and `/v1/snapshots/import`
    /// endpoints. Passing `None` leaves them disabled (503).
    pub fn with_snapshot_store(mut self, store: Option<Arc<dyn snapshot::SnapshotStore>>) -> Self {
        self.snapshot_store = store;
        self
    }

    /// Borrow the durable snapshot store. Used by sibling modules
    /// implementing the export/import endpoints.
    pub(crate) fn snapshot_store(&self) -> Option<&Arc<dyn snapshot::SnapshotStore>> {
        self.snapshot_store.as_ref()
    }

    /// Install a durable one-node restart journal. Lifecycle and snapshot
    /// mutations are persisted atomically after the backend operation.
    pub fn with_recovery_store(mut self, store: Arc<crate::RecoveryStore>) -> Self {
        self.recovery = Some(store);
        self
    }

    pub(crate) fn recovery_store(&self) -> Option<&Arc<crate::RecoveryStore>> {
        self.recovery.as_ref()
    }

    /// Reconcile persisted VM and snapshot intent against a fresh hypervisor.
    ///
    /// Call once during control-plane startup, before accepting traffic. The
    /// report deliberately continues past per-resource failures so operators
    /// can see all `expired` and `unrecoverable` items in a single restart.
    pub fn reconcile_restart(&self) -> Result<crate::RecoveryReport, crate::RecoveryError> {
        let Some(store) = &self.recovery else {
            return Ok(crate::RecoveryReport::default());
        };
        crate::recovery::reconcile(self, store)
    }

    /// Override the backend label surfaced on `GET /v1/health`. Real
    /// backends (e.g. the KVM binary) call this with `"kvm"` so
    /// monitoring can tell at a glance which backend a process is
    /// running.
    pub fn with_backend_label(mut self, label: &'static str) -> Self {
        self.backend_label = label;
        self
    }

    /// Replace the per-org admin rate limit (G13). Useful in tests that
    /// want a tight bucket without juggling env vars.
    pub fn with_admin_rate_limit(mut self, limit: Arc<crate::AdminRateLimit>) -> Self {
        self.admin_rate_limit = limit;
        self
    }

    /// Install a pre-built [`OwnershipMap`] (typically a
    /// SQLite-backed store from
    /// [`OwnershipMap::from_env`](crate::ownership::OwnershipMap::from_env)).
    /// Defaults to an in-memory map when this isn't called, so unit
    /// tests that construct `AppState` inline continue to work without
    /// touching the filesystem.
    pub fn with_ownership_map(mut self, ownership: Arc<OwnershipMap>) -> Self {
        self.ownership = ownership;
        self
    }

    /// Enable the warm-fork pool with `per_snapshot` pre-restored VMs
    /// per source snapshot. `0` is a no-op (keeps the default disabled
    /// pool). The pool shares this state's hypervisor `Arc`.
    pub fn with_warm_pool_size(mut self, per_snapshot: usize) -> Self {
        if per_snapshot > 0 {
            self.warm_pool = WarmPool::new(Arc::clone(&self.hypervisor), per_snapshot);
        }
        self
    }

    /// Install a pre-built [`WarmPool`]. Lets the server binary
    /// construct the pool once from env and hand it in.
    pub fn with_warm_pool(mut self, pool: Arc<WarmPool>) -> Self {
        self.warm_pool = pool;
        self
    }

    /// Borrow the metrics collector. Test-only API for asserting on
    /// recorded counters without going through `/metrics`.
    #[doc(hidden)]
    pub fn metrics(&self) -> &Arc<crate::Metrics> {
        &self.metrics
    }

    /// Borrow the fork-quota handle. Used by sibling modules
    /// (`sandbox`) that mirror the fork path's throttling.
    pub(crate) fn fork_quota(&self) -> &Arc<crate::ForkQuota> {
        &self.fork_quota
    }

    /// Borrow the warm pool. Test/observability helper.
    #[doc(hidden)]
    pub fn warm_pool(&self) -> &Arc<WarmPool> {
        &self.warm_pool
    }

    /// Borrow the hypervisor handle. Used by sibling modules
    /// (`exec_stream`) that need to call the backend directly.
    pub(crate) fn hypervisor(&self) -> &Arc<dyn Hypervisor> {
        &self.hypervisor
    }
}

/// Build the REST router. The returned [`Router`] is parameterised over
/// [`AppState`]; callers bind a concrete state with `.with_state(...)`
/// before serving. Keeping state late-bound lets callers layer middleware
/// or compose this router into a larger app without constructing the
/// hypervisor backend first.
///
/// ```no_run
/// # use std::sync::Arc;
/// # use axum::Router;
/// # use control_plane::{router, AppState};
/// # use vm_mock::MockHypervisor;
/// let state = AppState::new(Arc::new(MockHypervisor::new()));
/// let app: Router = router().with_state(state);
/// # let _ = app;
/// ```
pub fn router() -> Router<AppState> {
    // `/v1/*` is guarded by [`auth::require_token`]. `/healthz` is
    // intentionally exempt so external liveness probes don't carry secrets.
    // The middleware reads `Arc<ApiTokens>` from request extensions; callers
    // install it via `.layer(Extension(Arc::new(tokens)))` before serving.
    let v1 = Router::new()
        .route("/vms", get(list_vms).post(create_vm))
        .route("/vms/:id", get(get_vm).delete(destroy_vm))
        .route("/vms/:id/start", post(start_vm))
        .route("/vms/:id/stop", post(stop_vm))
        .route(
            "/vms/:id/ports/:port",
            axum::routing::any(proxy_vm_http),
        )
        .route(
            "/vms/:id/ports/:port/*path",
            axum::routing::any(proxy_vm_http),
        )
        .route("/vms/:id/snapshot", post(snapshot_vm))
        .route("/vms/:id/exec", post(exec_vm))
        .route(
            "/vms/:id/exec/stream",
            post(crate::exec_stream::exec_vm_stream),
        )
        .route("/vms/:id/files", get(read_file).post(write_file))
        .route(
            "/sandbox/invoke",
            post(crate::sandbox::sandbox_invoke),
        )
        .route("/snapshots", get(list_snapshots))
        .route("/snapshots/:id", axum::routing::delete(delete_snapshot))
        .route("/snapshots/:id/restore", post(restore_snapshot))
        // `/fork` is the metered, customer-facing form of `/restore`: same op
        // under the hood (CoW fork from the snapshot), plus per-token usage
        // accounting so we can bill on fork count + latency.
        .route("/snapshots/:id/fork", post(fork_snapshot))
        // Durable storage round-trip. Both endpoints 501 when no
        // SnapshotStore is configured at startup.
        .route(
            "/snapshots/:id/export",
            post(crate::snapshot_export::export_snapshot),
        )
        .route(
            "/snapshots/import",
            post(crate::snapshot_export::import_snapshot),
        )
        .route("/usage", get(usage))
        .route("/usage/by-org", get(usage_by_org))
        .route("/keys", get(crate::keys::list_keys).post(crate::keys::issue_key))
        .route("/keys/:id", axum::routing::delete(crate::keys::revoke_key))
        // Multi-client (hosted-cloud) data-purge endpoint. Only
        // compiled into the binary when the `tenancy` feature is
        // on; Java-release builds with `--no-default-features` drop
        // the route entirely rather than returning 404, so the
        // public OpenAPI never advertises it.
        .route("/templates", get(list_templates))
        .route("/templates/:name", get(get_template))
        .route("/health", get(health));
    #[cfg(feature = "tenancy")]
    let v1 = v1.route(
        // Per-org hard-delete of all VMs and snapshots. Admin-only,
        // scoped to the caller's own org (no org id in the path).
        "/orgs/me/data",
        axum::routing::delete(crate::org_purge::purge_my_org),
    );
    // Billing portal is inside the tenant-auth layer — the caller is a
    // known tenant asking to manage their own subscription.
    #[cfg(feature = "billing")]
    let v1 = v1.route(
        "/billing/portal",
        get(crate::billing::billing_portal_handler),
    );
    // Plan resolution — same auth layer; the caller sees their own
    // plan only.
    #[cfg(feature = "billing")]
    let v1 = v1.route("/billing/plan", get(crate::billing::plan_handler));
    let v1 = v1
        // route_layer is bottom-up: the LAST `.route_layer` runs FIRST.
        // require_audit must see *authenticated* calls only, so register
        // it INNER (here) and require_token OUTER (after this).
        .route_layer(middleware::from_fn(audit::require_audit))
        .route_layer(middleware::from_fn(auth::require_token));
    // Signup is *outside* the tenant-auth layer — the caller is
    // provisioning a fresh org and doesn't have a tenant token yet.
    // The handler self-authenticates against NANOVM_SIGNUP_TOKEN.
    #[cfg(feature = "billing")]
    let v1 = v1.route("/signup", post(crate::billing::signup_handler));
    // Self-serve signup: request → email magic link → verify → API key.
    // Also outside tenant auth (the caller has no tenant token yet).
    // Security posture:
    //   (a) hash the token with SHA-256 before storing,
    //   (b) 15-min expiry enforced both at take-time and by the GC pass,
    //   (c) opaque response body on request → no address enumeration,
    //   (d) rate-limiting is expected UPSTREAM (reverse proxy / load
    //       balancer per-IP) today. An in-process limiter is a scoped
    //       follow-up; today's shape assumes the deploy env caps
    //       abusive callers before they reach this router.
    #[cfg(feature = "billing")]
    let v1 = v1
        .route(
            "/signup/request",
            post(crate::billing::signup_request_handler),
        )
        .route(
            "/signup/verify",
            post(crate::billing::signup_verify_handler),
        );
    // Stripe webhook — also outside tenant auth. The caller is Stripe;
    // authentication is HMAC-SHA256 of the payload against
    // STRIPE_WEBHOOK_SIGNING_SECRET, verified inside the handler.
    //
    // Per-route body-size limit is critical here: the endpoint is
    // unauthenticated (only HMAC-verified *after* the body is fully
    // buffered) and the handler eagerly loads the payload into
    // `axum::body::Bytes`. Without a cap, an attacker could send an
    // arbitrarily large body and force the server to allocate it before
    // the HMAC check ever runs. 64 KiB is orders of magnitude larger
    // than any real Stripe event payload (largest known invoice event
    // is ~10 KiB); tune up only if a legitimate event trips the limit.
    #[cfg(feature = "billing")]
    let v1 = v1.route(
        "/stripe/webhook",
        post(crate::billing::stripe_webhook_handler)
            .layer(axum::extract::DefaultBodyLimit::max(64 * 1024)),
    );
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/status", get(status))
        .route("/openapi.json", get(openapi))
        // /metrics is on the outer router (no auth). Operators that don't
        // want it publicly reachable should bind to 127.0.0.1 or restrict
        // at the reverse proxy — same convention as Prometheus exporters.
        .route("/metrics", get(metrics_text))
        .nest("/v1", v1)
        // OUTERMOST so /healthz, /metrics, /openapi.json, /v1/* all get a
        // request id. The audit appender reads RequestId out of
        // extensions; tracing logs inherit the id via the span.
        .layer(middleware::from_fn(request_id::with_request_id))
        .layer(TraceLayer::new_for_http())
        // CORS goes OUTSIDE the request-id layer so a browser preflight
        // (OPTIONS with no bearer) doesn't allocate a request-id it
        // never uses. When `NANOVM_CORS_ORIGIN` is unset (default), the
        // returned layer is a no-op — same behaviour as before.
        .layer(cors_layer_from_env())
}

/// Build a `CorsLayer` from `NANOVM_CORS_ORIGIN`. Accepts:
///
/// - **unset** or empty → returns a permissive-nothing layer that
///   does not touch the response (effectively disabled). Same shape
///   as pre-CORS builds.
/// - **comma-separated list of origins** (e.g. `https://app.nanovm.app,
///   http://localhost:3000`) → each origin is allow-listed
///   individually. Credentials (cookies, `Authorization` header) are
///   **not** sent by default; set `NANOVM_CORS_ALLOW_CREDENTIALS=1`
///   when the browser flow needs cookies for the allow-listed origins.
///   Preflight cache is 1 hour.
/// - the sentinel `*` → allow any origin. Only sensible for
///   fully-public read APIs; `Authorization: Bearer …` requests will
///   still work because credentials are NOT sent under `*`.
///
/// Entries that aren't valid HTTP header values (control chars, etc.)
/// are logged at `warn` and skipped so one bad entry doesn't tear
/// down the whole config. We do NOT validate URL shape — CORS just
/// needs the string to match the browser's `Origin` header byte-for-byte,
/// so a syntactically-off "URL" that a browser will nonetheless send
/// still works.
fn cors_layer_from_env() -> tower_http::cors::CorsLayer {
    let raw = std::env::var("NANOVM_CORS_ORIGIN").unwrap_or_default();
    let credentials = matches!(
        std::env::var("NANOVM_CORS_ALLOW_CREDENTIALS")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    );
    cors_layer_from_with_credentials(&raw, credentials)
}

/// Same as [`cors_layer_from_env`] but takes the raw config value
/// directly. Split out so tests can exercise the parser without
/// mutating process env (workspace forbids `unsafe`). Credentials
/// default to **off** — a cross-origin bearer token travels in a
/// header, not a cookie, so the `Authorization` header allow does
/// not need `Access-Control-Allow-Credentials`, and leaving it off
/// avoids widening the attack surface for any browser extension or
/// XSS primitive on an allow-listed origin. Call
/// [`cors_layer_from_with_credentials`] for the opt-in form.
pub fn cors_layer_from(raw: &str) -> tower_http::cors::CorsLayer {
    cors_layer_from_with_credentials(raw, false)
}

/// Same as [`cors_layer_from`] with the credentials flag spelled
/// explicitly. Used by [`cors_layer_from_env`] when the operator
/// opts in via `NANOVM_CORS_ALLOW_CREDENTIALS`.
pub fn cors_layer_from_with_credentials(
    raw: &str,
    allow_credentials: bool,
) -> tower_http::cors::CorsLayer {
    use axum::http::{HeaderValue, Method};
    use tower_http::cors::{AllowOrigin, CorsLayer};

    let raw = raw.trim();
    if raw.is_empty() {
        return CorsLayer::new(); // no-op
    }
    let base = CorsLayer::new()
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::AUTHORIZATION,
            axum::http::header::CONTENT_TYPE,
            axum::http::header::ACCEPT,
        ])
        .max_age(std::time::Duration::from_secs(3600));
    if raw == "*" {
        // `Any` origin + credentials is a CORS spec violation — a
        // browser drops the response. Deliberately allow the origin
        // without credentials so public GETs (like /openapi.json) work
        // from any tab.
        return base.allow_origin(AllowOrigin::any());
    }
    let mut origins: Vec<HeaderValue> = Vec::new();
    for entry in raw.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        match HeaderValue::from_str(entry) {
            Ok(v) => origins.push(v),
            Err(e) => tracing::warn!(
                error = %e,
                origin = entry,
                "NANOVM_CORS_ORIGIN: skipping malformed origin"
            ),
        }
    }
    if origins.is_empty() {
        return CorsLayer::new(); // all entries were malformed
    }
    let layer = base.allow_origin(AllowOrigin::list(origins));
    if allow_credentials {
        layer.allow_credentials(true)
    } else {
        layer
    }
}

async fn healthz() -> &'static str {
    "ok"
}

/// `GET /status` — unauthenticated public-status surface. Returns a
/// stable, non-fingerprinting JSON shape a public status page or
/// uptime monitor can consume without a bearer. No crate version,
/// no backend label — those live under `/v1/health` behind auth.
/// Covers production-readiness.md §5.5 at the API layer; the
/// static page that renders this lives in web/ and is not part of
/// the control plane.
async fn status(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "uptime_secs": state.start_instant.elapsed().as_secs(),
        "started_at": state.started_at,
    }))
}

/// `GET /readyz` — readiness. Unauthenticated like `/healthz`. Returns
/// 503 with the failing paths when a configured persistent directory
/// stops being writable; 200 when none are configured (or all pass).
async fn readyz(req: axum::extract::Request) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Some(readiness) = req.extensions().get::<crate::Readiness>().cloned() else {
        return (StatusCode::OK, "ready\n").into_response();
    };
    match tokio::task::spawn_blocking(move || readiness.check()).await {
        Ok(Ok(())) => (StatusCode::OK, "ready\n").into_response(),
        Ok(Err(failures)) => {
            let body = failures
                .iter()
                .map(|f| f.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("not ready\n{body}\n"),
            )
                .into_response()
        }
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "not ready\n").into_response(),
    }
}

async fn openapi() -> Json<serde_json::Value> {
    Json(openapi_spec())
}

/// `GET /metrics` — Prometheus text exposition. Unauthenticated by design
/// so scrapers don't carry secrets.
async fn metrics_text(
    State(state): State<AppState>,
) -> ([(&'static str, &'static str); 1], String) {
    (
        [("content-type", "text/plain; version=0.0.4; charset=utf-8")],
        state.metrics.render_text(),
    )
}

// Each handler takes extractors as `Result<Extractor, Rejection>` and `?`s the
// rejection into `ApiError`. This keeps extractor failures (malformed JSON,
// non-numeric path segment, wrong content-type) in the same structured error
// envelope as hypervisor errors, instead of leaking axum's plain-text defaults.

/// Minimal, serde-safe view of a template surfaced on
/// `GET /v1/templates` and resolved into the concrete overrides
/// `create_vm` uses. Kept separate from the on-disk struct so wire
/// shape and on-disk shape can evolve independently.
#[derive(Debug, Clone, serde::Serialize)]
struct TemplateView {
    name: String,
    description: String,
    visibility: templates::TemplateVisibility,
    kernel: std::path::PathBuf,
    rootfs: std::path::PathBuf,
    rootfs_kind: templates::RootfsKind,
    cmdline: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_vcpus: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_memory_mib: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_snapshot_id: Option<u64>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    labels: std::collections::BTreeMap<String, String>,
}

impl From<&templates::Template> for TemplateView {
    fn from(t: &templates::Template) -> Self {
        Self {
            name: t.name.clone(),
            description: t.description.clone(),
            visibility: t.visibility,
            kernel: t.kernel.clone(),
            rootfs: t.rootfs.clone(),
            rootfs_kind: t.rootfs_kind,
            cmdline: t.cmdline.clone(),
            default_vcpus: t.default_vcpus,
            default_memory_mib: t.default_memory_mib,
            base_snapshot_id: t.base_snapshot_id,
            labels: t.labels.clone(),
        }
    }
}

/// Resolve `req.template` to a concrete (kernel, rootfs, cmdline)
/// override, honouring tenancy: an org-scoped template whose owner
/// does not match the caller's org, and an unknown name, both
/// surface as 404 — never 403, so callers cannot probe other orgs'
/// template inventories. Returns `None` when the request did not
/// name a template.
fn resolve_template(
    state: &AppState,
    req: &crate::api::CreateVmRequest,
    org: &OrgId,
) -> Result<Option<templates::Template>, ApiError> {
    let Some(name) = req.template.as_deref() else {
        return Ok(None);
    };
    let not_found = || ApiError::NotFound {
        code: "template_not_found",
        message: format!("template '{name}' not found"),
    };
    let registry = state.templates.as_ref().ok_or_else(not_found)?;
    let template = registry
        .get_for(name, Some(org.as_str()))
        .ok_or_else(not_found)?;
    Ok(Some(template.clone()))
}

async fn list_templates(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
) -> Json<serde_json::Value> {
    let templates: Vec<TemplateView> = match state.templates.as_ref() {
        Some(r) => r
            .list_for(Some(org.as_str()))
            .into_iter()
            .map(Into::into)
            .collect(),
        None => Vec::new(),
    };
    Json(serde_json::json!({ "templates": templates }))
}

async fn get_template(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Path(name): Path<String>,
) -> Result<Json<TemplateView>, ApiError> {
    let not_found = || ApiError::NotFound {
        code: "template_not_found",
        message: format!("template '{name}' not found"),
    };
    let registry = state.templates.as_ref().ok_or_else(not_found)?;
    let template = registry
        .get_for(&name, Some(org.as_str()))
        .ok_or_else(not_found)?;
    Ok(Json(TemplateView::from(template)))
}

fn apply_template(cfg: &mut vm_core::VmConfig, t: templates::Template) -> Result<(), ApiError> {
    match t.rootfs_kind {
        templates::RootfsKind::Initramfs | templates::RootfsKind::HookedInitramfs => {
            // Keep the verified boot artifacts and init command together.
            if cfg.kernel.is_some()
                || cfg.rootfs.is_some()
                || cfg.snapshot_dir.is_some()
                || !cfg.cmdline.is_empty()
            {
                return Err(ApiError::Bad(
                    "initramfs templates cannot override kernel, rootfs, snapshot_dir or cmdline"
                        .into(),
                ));
            }
            cfg.kernel = Some(t.kernel);
            cfg.initrd = Some(t.rootfs);
            cfg.cmdline = if t.cmdline.is_empty() {
                "rdinit=/init".into()
            } else {
                t.cmdline
            };
            cfg.vsock_cid.get_or_insert(3);
            if t.rootfs_kind == templates::RootfsKind::HookedInitramfs {
                // Match the Java demo. The VMM waits for the guest to
                // acknowledge this specific fork after entropy reseeding.
                cfg.expect_fork_hook = true;
                cfg.fork_hook_timeout = std::time::Duration::from_secs(60);
            }
        }
        templates::RootfsKind::Block => {
            cfg.kernel.get_or_insert(t.kernel);
            cfg.rootfs.get_or_insert(t.rootfs);
            if cfg.cmdline.is_empty() {
                cfg.cmdline = t.cmdline;
            }
        }
    }
    Ok(())
}

async fn create_vm(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Extension(role): Extension<Role>,
    body: Result<Json<CreateVmRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<VmHandleDto>), ApiError> {
    require_role(role, Role::Developer)?;
    let _vm_slot = state.org_limits.enforce_vm_cap(&state.ownership, &org)?;
    let _budget = state.org_limits.enforce_monthly_fork_budget(&org)?;
    let Json(req) = body?;
    // Resolve the named template, if any, into concrete kernel /
    // rootfs / cmdline overrides. The request's own `kernel` /
    // `rootfs` still wins over the template (explicit override); the
    // template then wins over server-side env defaults.
    let template_override = resolve_template(&state, &req, &org)?;
    // Server-side defaults (from `NANOVM_DEFAULT_*`) fill any field the
    // request left unset. For `kernel`/`rootfs` a set field wins over
    // the default; for `cmdline` an empty string is treated as "unset"
    // (the wire type can't tell "omitted" from "explicit empty") and
    // falls through to the default. See `VmConfigDefaults::apply_to`.
    // This is what makes `POST /v1/vms {}` succeed on a KVM image with
    // bundled kernel + rootfs.
    let mut cfg = VmConfig::try_from(req).map_err(ApiError::Bad)?;
    if let Some(t) = template_override {
        apply_template(&mut cfg, t)?;
    }
    state.vm_defaults.apply_to(&mut cfg);
    let handle = state.hypervisor.create_vm(&cfg)?;
    state.ownership.record_vm(handle.id, org.clone());
    _vm_slot.consume();
    state.record_endpoints(&handle);
    if let Some(recovery) = state.recovery_store() {
        if let Err(error) = recovery.record_cold_vm(handle.id, cfg, handle.state, &org) {
            return Err(match state.hypervisor.destroy(handle.id) {
                Ok(()) => {
                    state.forget_endpoint_state(handle.id);
                    state.ownership.forget_vm(handle.id);
                    ApiError::InternalDyn(error.to_string())
                }
                Err(rollback) => ApiError::InternalDyn(format!(
                    "recovery journal write failed: {error}; VM cleanup also failed: {rollback}"
                )),
            });
        }
    }
    _budget.consume();
    Ok((StatusCode::CREATED, Json(handle.into())))
}

async fn list_vms(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Query(query): Query<ListQuery>,
) -> Result<Json<VmListResponse>, ApiError> {
    let limit = query.validated_limit()?;
    let after = query.after.unwrap_or(0);

    // Fetch all ids first, sort by id, drop everything <= after, then
    // enrich only the rows we keep. Enriching the dropped rows would
    // turn a 100-row page over a 100k-VM hypervisor into 100k vm_meta
    // calls — which would defeat the point of pagination.
    //
    // Org filter: hide VMs the caller's org doesn't own. The default
    // org sees every VM that has no recorded owner (the legacy
    // single-tenant fall-through). Multi-tenant deployments where the
    // operator wants strict isolation should run with explicit per-org
    // token wiring so no resource lives in the default-org bucket.
    let mut handles = state.hypervisor.list_vms()?;
    handles.retain(|h| {
        let owner = state.ownership.vm_owner(h.id);
        owner == org
    });
    handles.sort_by_key(|h| h.id.0);
    let mut filtered: Vec<_> = handles.into_iter().filter(|h| h.id.0 > after).collect();
    let has_more = filtered.len() > limit as usize;
    filtered.truncate(limit as usize);

    let mut vms = Vec::with_capacity(filtered.len());
    for handle in filtered {
        // Best-effort metadata enrichment — same degrade-gracefully
        // pattern as list_snapshots: Unsupported (backend can't
        // surface geometry) or UnknownVm (raced with destroy) → id-
        // only row. Other backend errors propagate as 5xx.
        let entry = match state.hypervisor.vm_meta(handle.id) {
            Ok(meta) => VmListEntry::from_meta(meta),
            Err(vm_core::VmError::Unsupported(_)) | Err(vm_core::VmError::UnknownVm(_)) => {
                VmListEntry::id_only(handle)
            }
            Err(e) => return Err(ApiError::from(e)),
        };
        vms.push(entry);
    }

    let next = has_more.then(|| vms.last().map(|e| e.id)).flatten();
    Ok(Json(VmListResponse { vms, next }))
}

async fn get_vm(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    id: Result<Path<u64>, PathRejection>,
) -> Result<Json<VmStateResponse>, ApiError> {
    let Path(id) = id?;
    let vm_id = VmId(id);
    state.ownership.require_vm_access(vm_id, &org)?;
    let vm_state = state.hypervisor.state(vm_id)?;
    Ok(Json(VmStateResponse::new(vm_id, vm_state)))
}

async fn start_vm(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    id: Result<Path<u64>, PathRejection>,
) -> Result<StatusCode, ApiError> {
    let Path(id) = id?;
    let vm_id = VmId(id);
    state.ownership.require_vm_access(vm_id, &org)?;
    let lifecycle = state.lifecycle_operation(vm_id);
    let _guard = lifecycle.lock_owned().await;
    state.hypervisor.start(vm_id)?;
    if let Ok(handles) = state.hypervisor.list_vms() {
        if let Some(handle) = handles.into_iter().find(|handle| handle.id == vm_id) {
            state.record_endpoints(&handle);
        } else {
            state.reactivate_endpoints(vm_id);
        }
    } else {
        state.reactivate_endpoints(vm_id);
    }
    if let Some(recovery) = state.recovery_store() {
        recovery
            .set_vm_state(vm_id, VmState::Running)
            .map_err(|error| ApiError::InternalDyn(error.to_string()))?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn stop_vm(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    id: Result<Path<u64>, PathRejection>,
) -> Result<StatusCode, ApiError> {
    let Path(id) = id?;
    let vm_id = VmId(id);
    state.ownership.require_vm_access(vm_id, &org)?;
    let lifecycle = state.lifecycle_operation(vm_id);
    let _guard = lifecycle.lock_owned().await;
    state.deactivate_endpoints(vm_id);
    if let Err(error) = state.hypervisor.stop(vm_id) {
        state.reactivate_endpoints(vm_id);
        return Err(error.into());
    }
    if let Some(recovery) = state.recovery_store() {
        recovery
            .set_vm_state(vm_id, VmState::Stopped)
            .map_err(|error| ApiError::InternalDyn(error.to_string()))?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Deserialize)]
struct VmPortPath {
    id: u64,
    port: u16,
}

fn guest_proxy_url(
    endpoint: &VmEndpoint,
    suffix: &str,
    query: Option<&str>,
) -> Result<String, ApiError> {
    let address: std::net::IpAddr = endpoint
        .host_address
        .parse()
        .map_err(|error| ApiError::InternalDyn(format!("invalid VM endpoint address: {error}")))?;
    let socket = std::net::SocketAddr::new(address, endpoint.host_port);
    let mut url = format!("http://{socket}{suffix}");
    if let Some(query) = query {
        url.push('?');
        url.push_str(query);
    }
    Ok(url)
}

/// Proxy an arbitrary HTTP request through one guest port exposed by the VM.
/// The internal listener remains loopback-only; callers reach it through the
/// authenticated `/v1` boundary, so dynamic container ports never need to be
/// published through Docker or Kubernetes.
async fn proxy_vm_http(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    OriginalUri(uri): OriginalUri,
    path: Result<Path<VmPortPath>, PathRejection>,
    request: Request<Body>,
) -> Result<Response<Body>, ApiError> {
    let Path(VmPortPath {
        id,
        port: guest_port,
    }) = path?;
    let vm_id = VmId(id);
    state.ownership.require_vm_access(vm_id, &org)?;
    let (endpoint, cancel) = state
        .endpoint_for_request(vm_id, guest_port)
        .ok_or_else(|| ApiError::NotFound {
            code: "vm_port_not_forwarded",
            message: format!("VM {id} does not forward guest TCP port {guest_port}"),
        })?;
    if state.hypervisor.state(vm_id)? != VmState::Running {
        state.deactivate_endpoints(vm_id);
        return Err(ApiError::NotFound {
            code: "vm_port_not_running",
            message: format!("VM {id} is not running"),
        });
    }

    let prefix = format!("/v1/vms/{id}/ports/{guest_port}");
    let suffix = uri.path().strip_prefix(&prefix).ok_or_else(|| {
        ApiError::InternalDyn("proxy request path did not match registered route".to_owned())
    })?;
    let suffix = if suffix.is_empty() { "/" } else { suffix };
    let url = guest_proxy_url(&endpoint, suffix, uri.query())?;

    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 16 * 1024 * 1024)
        .await
        .map_err(|e| ApiError::Bad(format!("proxy request body: {e}")))?;
    let mut headers = HeaderMap::new();
    for (name, value) in &parts.headers {
        if !matches!(
            name.as_str(),
            "authorization"
                | "proxy-authorization"
                | "host"
                | "connection"
                | "proxy-connection"
                | "keep-alive"
                | "transfer-encoding"
                | "upgrade"
                | "te"
                | "content-length"
        ) {
            headers.append(name.clone(), value.clone());
        }
    }

    let send = state
        .http_client
        .request(parts.method, url)
        .headers(headers)
        .body(body)
        .send();
    let upstream = tokio::select! {
        result = send => result.map_err(|e| ApiError::InternalDyn(format!("guest HTTP proxy: {e}")))?,
        _ = cancel.cancelled() => {
            return Err(ApiError::NotFound {
                code: "vm_port_stopped",
                message: format!("VM {id} stopped during the request"),
            });
        }
    };
    let status = upstream.status();
    let response_headers = upstream.headers().clone();
    let cancellation = Arc::clone(&cancel);
    let upstream_stream = Box::pin(upstream.bytes_stream());
    let stream = futures_util::stream::unfold(
        (upstream_stream, cancellation, false),
        |(mut upstream_stream, cancellation, ended)| async move {
            if ended {
                return None;
            }
            tokio::select! {
                _ = cancellation.cancelled() => {
                    let error = std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "VM stopped before the guest response completed",
                    );
                    Some((Err(error), (upstream_stream, cancellation, true)))
                }
                item = upstream_stream.next() => match item {
                    Some(Ok(bytes)) => Some((
                        Ok(bytes),
                        (upstream_stream, cancellation, false),
                    )),
                    Some(Err(error)) => Some((
                        Err(std::io::Error::other(error)),
                        (upstream_stream, cancellation, true),
                    )),
                    None => None,
                },
            }
        },
    );
    let mut response = Response::builder().status(status);
    for (name, value) in &response_headers {
        if !matches!(
            name.as_str(),
            "connection"
                | "proxy-connection"
                | "keep-alive"
                | "transfer-encoding"
                | "upgrade"
                | "te"
                | "content-length"
        ) {
            response = response.header(name, value);
        }
    }
    response
        .body(Body::from_stream(stream))
        .map_err(|e| ApiError::InternalDyn(format!("build guest HTTP response: {e}")))
}

async fn destroy_vm(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Extension(role): Extension<Role>,
    id: Result<Path<u64>, PathRejection>,
) -> Result<StatusCode, ApiError> {
    require_role(role, Role::Developer)?;
    let Path(id) = id?;
    let vm_id = VmId(id);
    state.ownership.require_vm_access(vm_id, &org)?;
    let lifecycle = state.lifecycle_operation(vm_id);
    let _guard = lifecycle.lock_owned().await;
    if let Some(recovery) = state.recovery_store() {
        recovery
            .begin_vm_delete(vm_id)
            .map_err(|error| ApiError::InternalDyn(error.to_string()))?;
    }
    state.deactivate_endpoints(vm_id);
    match state.hypervisor.destroy(vm_id) {
        Ok(()) => {}
        Err(vm_core::VmError::UnknownVm(_)) if state.recovery_store().is_some() => {}
        Err(error) => {
            state.reactivate_endpoints(vm_id);
            return Err(error.into());
        }
    }
    state.forget_endpoint_state(vm_id);
    if let Some(recovery) = state.recovery_store() {
        recovery
            .mark_vm_delete_done(vm_id)
            .map_err(|error| ApiError::InternalDyn(error.to_string()))?;
        state
            .ownership
            .try_forget_vm(vm_id)
            .map_err(|error| ApiError::InternalDyn(error.to_string()))?;
        if let Err(error) = recovery.finalize_vm_delete(vm_id) {
            let _ = state.ownership.try_record_vm(vm_id, &org);
            return Err(ApiError::InternalDyn(error.to_string()));
        }
    } else {
        state.ownership.forget_vm(vm_id);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn snapshot_vm(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Extension(role): Extension<Role>,
    id: Result<Path<u64>, PathRejection>,
    body: Bytes,
) -> Result<(StatusCode, Json<SnapshotDto>), ApiError> {
    require_role(role, Role::Developer)?;
    let Path(id) = id?;
    let vm_id = VmId(id);
    state.ownership.require_vm_access(vm_id, &org)?;
    let _snap_slot = state
        .org_limits
        .enforce_snapshot_cap(&state.ownership, &org)?;
    // Byte-level storage cap. The sum of the caller's existing
    // snapshot sizes must be below `NANOVM_MAX_BYTES_PER_ORG`
    // before admitting a new one. The closure is only called when
    // a cap is configured, so unlimited orgs don't walk the store
    // on every snapshot.
    if let Some(store) = state.snapshot_store().cloned() {
        let ownership = state.ownership.clone();
        let org_for_bytes = org.clone();
        state.org_limits.enforce_bytes_cap(|| {
            let ids = ownership.snapshots_owned_by(&org_for_bytes);
            let mut total: u64 = 0;
            for sid in ids {
                // A missing size (snapshot gone, store transient
                // error) counts as zero: an admission check should
                // fail-open on a soft read error, not deny a legit
                // snapshot. Real cap breaches are caught the next
                // time the store answers.
                if let Ok(bytes) = store.size_bytes(sid.0) {
                    total = total.saturating_add(bytes);
                }
            }
            total
        })?;
    }
    // Body is optional. Empty (legacy callers) → default request.
    // Otherwise must parse as SnapshotRequest JSON, mirroring the
    // BadJson envelope shape used by the rest of the API.
    let req = if body.is_empty() {
        SnapshotRequest::default()
    } else {
        serde_json::from_slice::<SnapshotRequest>(&body)
            .map_err(|e| ApiError::Bad(format!("snapshot body: {e}")))?
    };
    let lifecycle = state.lifecycle_operation(vm_id);
    let _guard = lifecycle.lock_owned().await;
    let snap = state.hypervisor.snapshot(vm_id)?;
    let mut dto: SnapshotDto = snap.into();
    if let Some(dir) = req.to_dir {
        // Pull the captured geometry from the backend, render it as a
        // snapshot::Manifest, and persist alongside the directory.
        // Errors here surface as Backend(...) — same envelope shape as
        // any other backend failure.
        let meta = state.hypervisor.snapshot_meta(snap)?;
        let mut manifest = snapshot::Manifest::new(
            meta.id.0,
            meta.memory_bytes,
            meta.page_size,
            meta.vcpu_count,
        );
        manifest.kernel_cmdline = meta.kernel_cmdline;
        if let Err(error) = manifest.write_to_dir(&dir) {
            return Err(match state.hypervisor.delete_snapshot(snap) {
                Ok(()) => vm_core::VmError::Backend(format!("snapshot persist: {error}")).into(),
                Err(rollback) => ApiError::InternalDyn(format!(
                    "snapshot persist failed: {error}; snapshot cleanup also failed: {rollback}"
                )),
            });
        }
        dto.dir = Some(dir);
    }
    state.ownership.record_snapshot(snap, org.clone());
    if let Some(recovery) = state.recovery_store() {
        if let Err(error) = recovery.record_snapshot(snap, &org) {
            return Err(match state.hypervisor.delete_snapshot(snap) {
                Ok(()) => {
                    state.ownership.forget_snapshot(snap);
                    ApiError::InternalDyn(error.to_string())
                }
                Err(rollback) => ApiError::InternalDyn(format!(
                    "recovery journal write failed: {error}; snapshot cleanup also failed: \
                     {rollback}"
                )),
            });
        }
    }
    _snap_slot.consume();
    Ok((StatusCode::CREATED, Json(dto)))
}

async fn restore_snapshot(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Extension(role): Extension<Role>,
    id: Result<Path<u64>, PathRejection>,
) -> Result<(StatusCode, Json<VmHandleDto>), ApiError> {
    require_role(role, Role::Developer)?;
    let Path(id) = id?;
    let snap_id = SnapshotId(id);
    state.ownership.require_snapshot_access(snap_id, &org)?;
    let _vm_slot = state.org_limits.enforce_vm_cap(&state.ownership, &org)?;
    let _budget = state.org_limits.enforce_monthly_fork_budget(&org)?;
    let operation = state.snapshot_operation(snap_id);
    let _guard = operation.lock_owned().await;
    let handle = state.hypervisor.restore(snap_id)?;
    state.ownership.record_vm(handle.id, org.clone());
    _vm_slot.consume();
    state.record_endpoints(&handle);
    if let Some(recovery) = state.recovery_store() {
        if let Err(error) = recovery.record_snapshot_vm(handle.id, snap_id, handle.state, &org) {
            return Err(match state.hypervisor.destroy(handle.id) {
                Ok(()) => {
                    state.forget_endpoint_state(handle.id);
                    state.ownership.forget_vm(handle.id);
                    ApiError::InternalDyn(error.to_string())
                }
                Err(rollback) => ApiError::InternalDyn(format!(
                    "recovery journal write failed: {error}; restored VM cleanup also failed: \
                     {rollback}"
                )),
            });
        }
    }
    _budget.consume();
    Ok((StatusCode::CREATED, Json(handle.into())))
}

/// `POST /v1/snapshots/:id/fork` — the metered customer-facing form of
/// restore. Same operation under the hood, but the response carries the
/// per-fork latency (the headline product number) and per-token usage is
/// accumulated for billing. Auth-off mode (no bearer) still serves the
/// fork; only the usage counter is skipped.
async fn fork_snapshot(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Extension(role): Extension<Role>,
    id: Result<Path<u64>, PathRejection>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<ForkResponseDto>), ApiError> {
    require_role(role, Role::Developer)?;
    let Path(id) = id?;
    let snap_id = SnapshotId(id);
    state.ownership.require_snapshot_access(snap_id, &org)?;
    let operation = state.snapshot_operation(snap_id);
    let _guard = operation.lock_owned().await;
    // Dunning enforcement: past_due / unpaid / canceled past the
    // grace window returns 402 with an upgrade_endpoint hint. Runs
    // before the fork itself so we don't burn a warm-pool slot on an
    // account that can't be billed.
    check_dunning_or_402(&state, &org)?;
    let bearer = extract_bearer(&headers);
    // Gate before doing any work — quota exhaustion is the common bad-day
    // signal, so it should be cheap to surface.
    //
    // Two independent buckets: per-token (runaway-key safety net) and
    // per-org (tier enforcement). Either failing throttles the request.
    // We check per-token first because it's a pure HashMap-lookup +
    // arithmetic; only if that passes do we consult BillingStore for
    // the tier lookup. That way a runaway key exhausting its bucket
    // returns 429 without hitting the billing store on every request.
    if let Err(retry_after_secs) = state.fork_quota.try_acquire(bearer.as_deref()) {
        let fp = bearer
            .as_deref()
            .map(token_fingerprint)
            .unwrap_or_else(|| "anonymous".to_owned());
        state.metrics.record_throttled(&fp, org.as_str());
        return Err(ApiError::TooManyRequests {
            code: "fork_quota_exceeded",
            message: format!("fork quota exceeded; retry after {retry_after_secs} second(s)"),
            retry_after_secs,
        });
    }
    let (tier_rps, tier_burst) = resolve_tier_limits(&state, &org);
    if let Err(retry_after_secs) =
        state
            .fork_quota
            .try_acquire_org(org.as_str(), tier_rps, tier_burst)
    {
        let fp = bearer
            .as_deref()
            .map(token_fingerprint)
            .unwrap_or_else(|| "anonymous".to_owned());
        state.metrics.record_throttled(&fp, org.as_str());
        return Err(ApiError::TooManyRequests {
            code: "fork_quota_exceeded",
            message: format!("org fork quota exceeded; retry after {retry_after_secs} second(s)"),
            retry_after_secs,
        });
    }
    // Concurrent-VM cap runs AFTER dunning and the fork-quota so a
    // past-due org at the cap gets the more informative 402, and a
    // runaway bearer gets 429 from the per-token bucket (cheaper
    // than the ownership-map count) before any cap lookup.
    let _vm_slot = state.org_limits.enforce_vm_cap(&state.ownership, &org)?;
    // Monthly fork budget runs after the concurrency cap so we
    // only burn budget on calls that would otherwise have been
    // admitted. The returned token refunds the increment on drop
    // unless `.consume()` is called after the fork actually lands.
    let _budget = state.org_limits.enforce_monthly_fork_budget(&org)?;
    let started = Instant::now();
    // Try the warm pool first — sub-millisecond pop when populated.
    // Disabled / empty pool falls straight through to the cold path,
    // which preserves prior behaviour for callers that never opted in.
    let mut from_warm_pool = false;
    let handle = if let Some(h) = state.warm_pool.take(snap_id) {
        state.metrics.record_warm_hit();
        from_warm_pool = true;
        h
    } else {
        state.metrics.record_warm_miss();
        state.hypervisor.restore(snap_id)?
    };
    state.ownership.record_vm(handle.id, org.clone());
    _vm_slot.consume();
    state.record_endpoints(&handle);
    if let Some(recovery) = state.recovery_store() {
        if let Err(error) = recovery.record_snapshot_vm(handle.id, snap_id, handle.state, &org) {
            return Err(match state.hypervisor.destroy(handle.id) {
                Ok(()) => {
                    state.forget_endpoint_state(handle.id);
                    state.ownership.forget_vm(handle.id);
                    ApiError::InternalDyn(error.to_string())
                }
                Err(rollback) => ApiError::InternalDyn(format!(
                    "recovery journal write failed: {error}; fork cleanup also failed: {rollback}"
                )),
            });
        }
    }
    let fork_ms = started.elapsed().as_millis() as u64;
    _budget.consume();

    let mut fork_count = 1u64;
    let mut fork_total_ms = fork_ms;
    let fp = bearer
        .as_deref()
        .map(token_fingerprint)
        .unwrap_or_else(|| "anonymous".to_owned());
    state.metrics.record_fork(&fp, org.as_str(), fork_ms);
    if !from_warm_pool {
        state.metrics.record_cold_fork_latency(fork_ms);
    }
    if let Some(token) = bearer {
        let mut usage = state
            .fork_usage
            .lock()
            .map_err(|_| ApiError::Internal("fork_usage mutex poisoned"))?;
        let entry = usage.entry(token).or_default();
        entry.record(fork_ms);
        fork_count = entry.count;
        fork_total_ms = entry.total_ms;
    }

    Ok((
        StatusCode::CREATED,
        Json(ForkResponseDto {
            vm: handle.into(),
            fork_ms,
            fork_count,
            fork_total_ms,
        }),
    ))
}

/// `GET /v1/usage` — the caller's fork-usage counters. The token is
/// reported as a non-cryptographic fingerprint so the response is safe to
/// log / show to the caller, never the raw bearer.
async fn usage(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<UsageResponseDto>, ApiError> {
    let token = extract_bearer(&headers)
        .ok_or_else(|| ApiError::Unauthorized("missing bearer for usage query".into()))?;
    let entry = state
        .fork_usage
        .lock()
        .map_err(|_| ApiError::Internal("fork_usage mutex poisoned"))?
        .get(&token)
        .copied()
        .unwrap_or_default();
    Ok(Json(UsageResponseDto {
        token: token_fingerprint(&token),
        fork_count: entry.count,
        fork_total_ms: entry.total_ms,
    }))
}

/// `GET /v1/usage/by-org` — caller's per-org fork totals. Returns
/// the caller's own org by default; an operator-scoped token can
/// pass `?all=1` to receive every org's totals (used by the billing
/// pipeline to push monthly invoices).
///
/// Response shape:
/// ```json
/// { "orgs": [{ "org_id": "acme", "fork_count": 1234, "fork_total_ms": 56789 }, …] }
/// ```
async fn usage_by_org(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Query(query): Query<UsageByOrgQuery>,
) -> Result<Json<UsageByOrgResponse>, ApiError> {
    let snapshot = state.metrics.forks_by_org_snapshot();
    let want_all = query.all.unwrap_or(false);
    // Operator-scoped tokens (i.e. members of the default-or-explicit
    // operator org) can request the full view. We treat the
    // [`OrgId::default_org()`] as the operator org for now — same
    // convention as the audit log defaults to. A dedicated "admin"
    // scope lands once we have a richer token model.
    let is_operator = org == OrgId::default_org();
    let orgs: Vec<OrgUsageEntry> = snapshot
        .into_iter()
        .filter(|(org_id, _, _)| want_all && is_operator || org_id == org.as_str())
        .map(|(org_id, fork_count, fork_total_ms)| OrgUsageEntry {
            org_id,
            fork_count,
            fork_total_ms,
        })
        .collect();
    Ok(Json(UsageByOrgResponse { orgs }))
}

/// Query parameters for `/v1/usage/by-org`.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct UsageByOrgQuery {
    /// When `Some(true)`, an operator-scoped caller receives every
    /// org's totals instead of their own.
    pub all: Option<bool>,
}

/// Response body for `/v1/usage/by-org`.
#[derive(Debug, serde::Serialize)]
pub(crate) struct UsageByOrgResponse {
    pub orgs: Vec<OrgUsageEntry>,
}

/// One row in [`UsageByOrgResponse`].
#[derive(Debug, serde::Serialize)]
pub(crate) struct OrgUsageEntry {
    pub org_id: String,
    pub fork_count: u64,
    pub fork_total_ms: u64,
}

/// `GET /v1/health` — structured health endpoint with backend label,
/// crate version, uptime, and the wall-clock boot time. Auth-gated
/// (lives under `/v1/*`) so the version disclosure isn't a free
/// fingerprinting surface; lightweight liveness probes should keep using
/// `/healthz`.
async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        backend: state.backend_label,
        version: env!("CARGO_PKG_VERSION"),
        uptime_secs: state.start_instant.elapsed().as_secs(),
        started_at: state.started_at.clone(),
    })
}

/// Look up the caller's tier-scoped rate + burst overrides for the
/// per-org fork bucket. Returns `(None, None)` when billing isn't
/// compiled in, or when the caller has no configured tier — the
/// per-org bucket then uses the env default (same shape as pre-tier).
///
/// The lookup is three cheap store hits + a HashMap probe. Not
/// cached: subscription state changes flow through the webhook
/// handler and land in the store, and re-reading here means a tier
/// upgrade is enforced on the next fork without a restart.
/// Enforce dunning on fork routes. Returns `Ok(())` when the caller
/// may fork (billing feature off, no subscription, active/trialing,
/// or delinquent-but-inside-grace). Returns `Err(ApiError::PaymentRequired)`
/// with a client-safe message + `upgrade_endpoint` when a real block
/// applies.
///
/// The billing store lookup is two cheap probe reads; grace-window
/// comparison is a string compare. Runs before quota to keep 402s
/// cheaper than 429s (the more common bad-day signal is quota).
pub(crate) fn check_dunning_or_402(state: &AppState, org: &OrgId) -> Result<(), ApiError> {
    #[cfg(feature = "billing")]
    {
        if let Some(ctx) = state.billing_ctx() {
            let grace = crate::billing::dunning_grace_hours();
            if let Err(v) = crate::billing::check_dunning(ctx.store.as_ref(), org, grace) {
                state
                    .metrics()
                    .record_dunning_block(org.as_str(), &v.status);
                return Err(ApiError::PaymentRequired {
                    code: "subscription_delinquent",
                    message: format!(
                        "subscription is {} (since {}, past the {}-hour grace window); \
                         resolve via the billing portal",
                        v.status, v.updated_at, v.grace_hours
                    ),
                    upgrade_endpoint: "/v1/billing/portal",
                });
            }
        }
    }
    let _ = (state, org); // silence unused warnings on non-billing builds
    Ok(())
}

pub(crate) fn resolve_tier_limits(state: &AppState, org: &OrgId) -> (Option<f64>, Option<u32>) {
    #[cfg(feature = "billing")]
    {
        if let Some(ctx) = state.billing_ctx() {
            let plan = crate::billing::resolve_plan(&ctx.tiers, ctx.store.as_ref(), org);
            if let Some(tier) = plan.plan {
                // Burst mirrors rps by default — same shape as
                // `NANOVM_FORK_BURST` fallback in `ForkQuota::from_env`.
                return (Some(f64::from(tier.rps)), Some(tier.rps.max(1)));
            }
        }
    }
    let _ = (state, org); // silence unused warnings on non-billing builds
    (None, None)
}

/// Pull the bearer token out of the `Authorization: Bearer …` header, if
/// present. Returns `None` for missing / malformed headers (auth-off mode
/// or unauthenticated probes).
pub(crate) fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(|s| s.to_owned())
}

/// Non-cryptographic fingerprint of a token: `tok-<first4>-<len>`. Lets
/// operators correlate audit/usage entries without ever logging the raw
/// secret. Same shape the audit log uses.
pub(crate) fn token_fingerprint(token: &str) -> String {
    let head: String = token.chars().take(4).collect();
    format!("tok-{head}-{}", token.len())
}

async fn list_snapshots(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Query(query): Query<ListQuery>,
) -> Result<Json<SnapshotListResponse>, ApiError> {
    let limit = query.validated_limit()?;
    let after = query.after.unwrap_or(0);

    // Same filter-then-enrich shape as `list_vms`: snapshot_meta() can
    // be expensive (file-system reads for the KVM backend), so only
    // call it for rows we actually return. Org filter applies upstream
    // so we never enrich a row we'd then drop.
    let mut ids = state.hypervisor.list_snapshots()?;
    ids.retain(|s| state.ownership.snapshot_owner(*s) == org);
    ids.sort_by_key(|s| s.0);
    let mut filtered: Vec<_> = ids.into_iter().filter(|s| s.0 > after).collect();
    let has_more = filtered.len() > limit as usize;
    filtered.truncate(limit as usize);

    let mut snapshots = Vec::with_capacity(filtered.len());
    for id in filtered {
        // Best-effort metadata enrichment. Two failure modes are
        // expected and we degrade gracefully:
        // - Unsupported: the backend can't surface geometry. Keep the
        //   entry with id + display so the listing never silently
        //   swallows snapshots that exist.
        // - UnknownSnapshot: a concurrent delete raced with our list.
        //   Same handling — id-only row.
        // Any other error means the backend is unhealthy; bubble it up
        // as a 5xx so the caller learns rather than getting a partial
        // list with no signal.
        let entry = match state.hypervisor.snapshot_meta(id) {
            Ok(meta) => SnapshotListEntry::from_meta(meta),
            Err(vm_core::VmError::Unsupported(_)) | Err(vm_core::VmError::UnknownSnapshot(_)) => {
                SnapshotListEntry::id_only(id)
            }
            Err(e) => return Err(ApiError::from(e)),
        };
        snapshots.push(entry);
    }

    let next = has_more.then(|| snapshots.last().map(|e| e.id)).flatten();
    Ok(Json(SnapshotListResponse { snapshots, next }))
}

async fn delete_snapshot(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Extension(role): Extension<Role>,
    id: Result<Path<u64>, PathRejection>,
) -> Result<StatusCode, ApiError> {
    require_role(role, Role::Developer)?;
    let Path(id) = id?;
    let snap_id = SnapshotId(id);
    state.ownership.require_snapshot_access(snap_id, &org)?;
    let operation = state.snapshot_operation(snap_id);
    let _guard = operation.lock_owned().await;
    if let Some(recovery) = state.recovery_store() {
        recovery
            .begin_snapshot_delete(snap_id)
            .map_err(|error| ApiError::InternalDyn(error.to_string()))?;
    }
    // Drain warm children FIRST so their parent doesn't disappear out
    // from under them. Drain is idempotent — safe even if the snapshot
    // turns out to be unknown to the hypervisor.
    state.warm_pool.drain(snap_id);
    match state.hypervisor.delete_snapshot(snap_id) {
        Ok(()) => {}
        Err(vm_core::VmError::UnknownSnapshot(_)) if state.recovery_store().is_some() => {}
        Err(error) => return Err(error.into()),
    }
    if let Some(recovery) = state.recovery_store() {
        recovery
            .mark_snapshot_delete_done(snap_id)
            .map_err(|error| ApiError::InternalDyn(error.to_string()))?;
        state
            .ownership
            .try_forget_snapshot(snap_id)
            .map_err(|error| ApiError::InternalDyn(error.to_string()))?;
        if let Err(error) = recovery.finalize_snapshot_delete(snap_id) {
            let _ = state.ownership.try_record_snapshot(snap_id, &org);
            return Err(ApiError::InternalDyn(error.to_string()));
        }
    } else {
        state.ownership.forget_snapshot(snap_id);
    }
    state.forget_snapshot_operation(snap_id);
    Ok(StatusCode::NO_CONTENT)
}

async fn exec_vm(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    id: Result<Path<u64>, PathRejection>,
    body: Result<Json<ExecRequest>, JsonRejection>,
) -> Result<Json<ExecResponse>, ApiError> {
    let Path(id) = id?;
    let vm_id = VmId(id);
    state.ownership.require_vm_access(vm_id, &org)?;
    let Json(req) = body?;
    let result = state.hypervisor.exec_in_guest(vm_id, req.into())?;
    Ok(Json(result.into()))
}

async fn write_file(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    id: Result<Path<u64>, PathRejection>,
    body: Result<Json<FileWriteRequest>, JsonRejection>,
) -> Result<Json<FileWrittenResponse>, ApiError> {
    let Path(id) = id?;
    let vm_id = VmId(id);
    state.ownership.require_vm_access(vm_id, &org)?;
    let Json(req) = body?;
    let bytes = state
        .hypervisor
        .write_file(vm_id, req.path, req.content, req.mode)?;
    Ok(Json(FileWrittenResponse { bytes }))
}

async fn read_file(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    id: Result<Path<u64>, PathRejection>,
    query: Result<Query<FilePathQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<FileReadResponse>, ApiError> {
    let Path(id) = id?;
    let vm_id = VmId(id);
    state.ownership.require_vm_access(vm_id, &org)?;
    let Query(q) = query.map_err(|e| ApiError::Bad(e.to_string()))?;
    let content = state
        .hypervisor
        .read_file(vm_id, q.path)
        .map_err(|error| match error {
            vm_core::VmError::GuestFile(kind) if q.probe_v1 => ApiError::ReadProbe(kind),
            vm_core::VmError::Backend(_) if q.probe_v1 => {
                ApiError::ReadProbe(vm_core::GuestFileError::Unknown)
            }
            other => ApiError::Vm(other),
        })?;
    Ok(Json(FileReadResponse { content }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tower::ServiceExt;
    use vm_core::VmConfig;

    #[test]
    fn initramfs_uses_verified_archive_without_inheriting_default_disk() {
        let template = serde_json::from_value(serde_json::json!({
            "name": "catalogue", "visibility": "public", "kernel": "/kernel",
            "rootfs": "/image.cpio.gz", "rootfs_kind": "initramfs"
        }))
        .unwrap();
        let request = serde_json::from_str::<CreateVmRequest>("{}").unwrap();
        let mut cfg = VmConfig::try_from(request).unwrap();
        apply_template(&mut cfg, template).unwrap();
        crate::api::VmConfigDefaults {
            kernel: Some("/other".into()),
            rootfs: Some("/default.ext4".into()),
            cmdline: Some("root=/dev/vda".into()),
        }
        .apply_to(&mut cfg);
        assert_eq!(cfg.initrd, Some("/image.cpio.gz".into()));
        assert_eq!(cfg.kernel, Some("/kernel".into()));
        assert_eq!(cfg.rootfs, None);
        assert_eq!(cfg.cmdline, "rdinit=/init");
        assert_eq!(cfg.vsock_cid, Some(3));
        assert!(cfg.require_fork_entropy_seal);
        assert!(!cfg.expect_fork_hook);
    }

    #[test]
    fn hooked_initramfs_enforces_ack_despite_request_flags() {
        let template = serde_json::from_value(serde_json::json!({
            "name": "petclinic", "visibility": "public", "kernel": "/kernel",
            "rootfs": "/image.cpio.gz", "rootfs_kind": "initramfs+fork-hook"
        }))
        .unwrap();
        let request = serde_json::from_value::<CreateVmRequest>(serde_json::json!({
            "expect_fork_hook": false, "require_fork_entropy_seal": false,
            "fork_hook_timeout": 0
        }))
        .unwrap();
        let mut cfg = VmConfig::try_from(request).unwrap();
        apply_template(&mut cfg, template).unwrap();
        assert_eq!(cfg.initrd, Some("/image.cpio.gz".into()));
        assert_eq!(cfg.vsock_cid, Some(3));
        assert!(cfg.require_fork_entropy_seal);
        assert!(cfg.expect_fork_hook);
        assert_eq!(cfg.fork_hook_timeout, Duration::from_secs(60));
    }

    #[tokio::test]
    async fn proxy_vm_http_preserves_path_query_method_and_body() {
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind upstream");
        let upstream_port = upstream.local_addr().expect("upstream address").port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = upstream.accept().await.expect("accept upstream");
            let mut request = vec![0; 4096];
            let n = stream
                .read(&mut request)
                .await
                .expect("read upstream request");
            let request = String::from_utf8_lossy(&request[..n]);
            assert!(request.starts_with("POST /hello?x=1 HTTP/1.1"));
            assert!(request.contains("proxy-body"));
            assert!(!request.to_ascii_lowercase().contains("authorization"));
            stream
                .write_all(
                    b"HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: 8\r\nconnection: close\r\n\r\n{\"ok\":1}",
                )
                .await
                .expect("write upstream response");
        });

        let hypervisor = Arc::new(vm_mock::MockHypervisor::new());
        let mut handle = hypervisor
            .create_vm(&VmConfig::default())
            .expect("create VM");
        hypervisor.start(handle.id).expect("start VM");
        handle.state = VmState::Running;
        let state = AppState::new(hypervisor);
        let org = OrgId::default_org();
        state.ownership.record_vm(handle.id, org.clone());
        state.record_endpoints(&vm_core::VmHandle {
            id: handle.id,
            state: handle.state,
            endpoints: vec![VmEndpoint {
                guest_port: 8080,
                host_address: "127.0.0.1".into(),
                host_port: upstream_port,
            }],
        });

        let uri: axum::http::Uri = format!("/v1/vms/{}/ports/8080/hello?x=1", handle.id.0)
            .parse()
            .expect("parse proxy URI");
        let request = Request::builder()
            .method("POST")
            .uri(uri.clone())
            .header("content-type", "text/plain")
            .header("authorization", "Bearer control-plane-secret")
            .body(Body::from("proxy-body"))
            .expect("build request");
        let app = router()
            .layer(Extension(Arc::new(crate::ApiTokens::default())))
            .with_state(state);
        let response = app.oneshot(request).await.expect("proxy request");
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(
            response
                .headers()
                .get("content-type")
                .expect("content type"),
            "application/json"
        );
        let body = to_bytes(response.into_body(), 1024)
            .await
            .expect("read proxy response");
        assert_eq!(&body[..], br#"{"ok":1}"#);
        server.await.expect("upstream task");
    }

    #[test]
    fn guest_proxy_url_brackets_ipv6_loopback() {
        let endpoint = VmEndpoint {
            guest_port: 8080,
            host_address: "::1".into(),
            host_port: 49152,
        };
        assert_eq!(
            guest_proxy_url(&endpoint, "/health", Some("full=1")).unwrap(),
            "http://[::1]:49152/health?full=1"
        );
    }

    #[tokio::test]
    async fn stop_cancels_a_long_lived_guest_response_without_waiting() {
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind upstream");
        let upstream_port = upstream.local_addr().expect("upstream address").port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = upstream.accept().await.expect("accept upstream");
            let mut request = vec![0; 2048];
            let n = stream.read(&mut request).await.expect("read request");
            assert!(n > 0);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n5\r\nhello\r\n")
                .await
                .expect("write streaming response");
            tokio::time::sleep(Duration::from_secs(60)).await;
        });

        let hypervisor = Arc::new(vm_mock::MockHypervisor::new());
        let mut handle = hypervisor
            .create_vm(&VmConfig::default())
            .expect("create VM");
        hypervisor.start(handle.id).expect("start VM");
        handle.state = VmState::Running;
        handle.endpoints.push(VmEndpoint {
            guest_port: 8080,
            host_address: "127.0.0.1".into(),
            host_port: upstream_port,
        });
        let state = AppState::new(hypervisor);
        let org = OrgId::default_org();
        state.ownership.record_vm(handle.id, org.clone());
        state.record_endpoints(&handle);
        let app = router()
            .layer(Extension(Arc::new(crate::ApiTokens::default())))
            .with_state(state.clone());
        let request = Request::builder()
            .uri(format!("/v1/vms/{}/ports/8080/events", handle.id.0))
            .body(Body::empty())
            .expect("build request");
        let response = app.oneshot(request).await.expect("streaming response");
        let body = tokio::spawn(async move { to_bytes(response.into_body(), 1024).await });

        tokio::time::timeout(
            Duration::from_secs(1),
            stop_vm(State(state.clone()), Extension(org), Ok(Path(handle.id.0))),
        )
        .await
        .expect("stop must not wait for the response")
        .expect("stop VM");
        let body_result = tokio::time::timeout(Duration::from_secs(1), body)
            .await
            .expect("body cancellation must finish")
            .expect("body task");
        assert!(
            body_result.is_err(),
            "VM cancellation must abort rather than silently truncate the response"
        );
        server.abort();
    }
}
