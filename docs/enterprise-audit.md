# Enterprise audit trail

The control plane ships two independent, best-effort audit outputs:

1. **Local JSONL file** (`NANOVM_AUDIT_LOG`, default build) — one line per
   mutating `/v1/*` call, appended to a filesystem path the operator
   controls. Rotation via `logrotate` with `copytruncate`.
2. **SIEM HTTP webhook sink** (`NANOVM_AUDIT_SINK_URL`, `--features audit-sink` build)
   — the same JSON record POSTed to a customer's Datadog / Splunk HEC /
   generic collector. Records that fail to POST are logged and dropped;
   a slow sink never stalls request threads.

Either or both may be configured. The record shape is identical across
both destinations. In a build with `audit-sink`, a configured sink
receives events even without a local audit file. Check the destination
and retention policy before upgrading. A local append error at runtime
does not cancel delivery to the bounded queue. A full queue drops the
remote copy while local writes continue. Neither output guarantees
delivery, record ordering across outputs or tamper detection.

## Record shape

```json
{
  "ts": "2026-07-21T14:03:12.418Z",
  "method": "POST",
  "path": "/v1/snapshots/42/fork",
  "status": 201,
  "token": "tok-abcd-42",
  "request_id": "0a1b2c3d4e5f"
}
```

- `token` is the non-cryptographic fingerprint `tok-<first4>-<len>`.
  Audit labels are `redacted` for credentials of four characters or fewer.
  Treat the prefix and length as sensitive. Labels can collide.
- `request_id` is present when the request-id middleware ran (default
  in the shipped router).
- Only `POST` / `PUT` / `PATCH` / `DELETE` are recorded — the audit
  value is "who changed what", not "who looked".

## Configuring the file appender

```bash
export NANOVM_AUDIT_LOG=/var/lib/nanovm/audit.jsonl
nanovm-control-plane
```

An unset or empty path disables file output. The server refuses to
start if a configured file cannot be opened. Check the directory,
ownership and write permissions before starting the service. A runtime
write failure is logged and the request can complete.

## Configuring the SIEM sink

Requires a build with `--features audit-sink` (adds `reqwest` as a
dep). The 15 MB binary size cost buys enterprise-grade audit shipping
with no extra sidecars.

```bash
# Datadog HTTP Intake (any region).
export NANOVM_AUDIT_SINK_URL="https://http-intake.logs.datadoghq.com/api/v2/logs"
export NANOVM_AUDIT_SINK_HEADER="DD-API-KEY: <your-datadog-api-key>"

# ... or Splunk HEC:
export NANOVM_AUDIT_SINK_URL="https://splunk.example.com:8088/services/collector/event"
export NANOVM_AUDIT_SINK_HEADER="Authorization: Splunk <hec-token>"

# ... or a generic collector.
export NANOVM_AUDIT_SINK_URL="https://collector.example.com/nanovm-audit"
export NANOVM_AUDIT_SINK_HEADER="Authorization: Bearer <shared-secret>"

nanovm-control-plane
```

Only ONE extra header is supported today; add more via a reverse-proxy
if a collector needs a multi-header handshake (rare).

## Delivery and failure behavior

- The audit middleware attempts delivery for mutating operations that
  reach it. Read-only requests are skipped.
- SIEM queue admission uses a nonblocking bounded channel. File writes
  are synchronous under a mutex and can delay requests on slow storage.
- The outputs can arrive in different orders. Queued records can be
  lost on shutdown. The file appender does not issue an fsync per line.
- There is one POST attempt per queued record. A failure produces a
  warning and drops the remote copy. Check local and remote retention
  independently.

## Observability signals

Today the audit sink surfaces its state through `tracing` only — no
Prometheus counter. The three warn lines an operator watches for:

- `audit sink: channel full, dropping record (sink may be down)` —
  the mpsc channel between `AuditLog::append` and the drain task is
  saturated. Either the collector is slow / down, OR mutating traffic
  spiked past 1024 records in one drain-tick window.
- `audit sink: POST returned non-2xx; dropping record` — the
  collector answered but rejected the record. Check its ingest logs.
- `audit sink: POST failed; dropping record` — network-layer error.
  Check DNS / TLS / reachability.

Promoting these to a Prometheus counter (`nanovm_audit_sink_dropped_total{reason=…}`)
is a scoped follow-up if the log-aggregator answer ever falls short.

## Compliance posture

- **SOC 2 CC7.2** (system operations — monitoring / logging): the
  JSONL file + SIEM sink together satisfy the "capture and retain
  security-relevant events" control.
- **HIPAA 164.312(b)** (audit controls): the record schema captures
  method + path + status + fingerprint + request id. Enough to
  reconstruct "who changed what" without capturing PHI in the URL.
- **ISO 27001 A.12.4** (event logging + protection): the SIEM sink
  externalizes audit to a system with independent write access; the
  local file survives sink outages.
