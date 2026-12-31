//! End-to-end tests for the REST API, driven against a `MockHypervisor`
//! backend via `tower::ServiceExt::oneshot`. No network, no KVM.

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Extension, Router,
};
use control_plane::{router, ApiTokens, AppState, OrgId};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;
use vm_mock::MockHypervisor;

/// Router with auth disabled (empty token set). Most tests use this so they
/// don't need to juggle headers.
fn app() -> Router {
    app_with_tokens(ApiTokens::default())
}

/// Router configured with an explicit token set. Use for auth tests.
fn app_with_tokens(tokens: ApiTokens) -> Router {
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    router()
        .layer(Extension(Arc::new(tokens)))
        .with_state(AppState::new(hv))
}

async fn send(app: Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    send_with(app, method, uri, body, None).await
}

async fn send_with(
    app: Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    bearer: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            // Plain-text body (e.g. `/healthz`).
            Value::String(String::from_utf8_lossy(&bytes).into_owned())
        })
    };
    (status, json)
}

#[tokio::test]
async fn healthz_returns_ok() {
    let (status, body) = send(app(), Method::GET, "/healthz", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, Value::String("ok".into()));
}

#[tokio::test]
async fn status_returns_public_shape_without_auth() {
    let (status, body) = send(app(), Method::GET, "/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], Value::Bool(true));
    assert!(body["uptime_secs"].is_u64());
    assert!(body["started_at"].is_string());
    // Deliberately does NOT leak backend label or crate version
    // (those live behind auth on /v1/health).
    assert!(body.get("backend").is_none());
    assert!(body.get("version").is_none());
}

#[tokio::test]
async fn readyz_ok_without_readiness_and_with_writable_dir() {
    let (status, _) = send(app(), Method::GET, "/readyz", None).await;
    assert_eq!(status, StatusCode::OK);

    let tmp = tempfile::tempdir().unwrap();
    let mut readiness = control_plane::Readiness::new();
    readiness.require_dir(tmp.path());
    let (status, _) = send(
        app().layer(Extension(readiness)),
        Method::GET,
        "/readyz",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn readyz_is_503_when_state_dir_disappears_but_healthz_stays_ok() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    std::fs::create_dir(&dir).unwrap();
    let mut readiness = control_plane::Readiness::new();
    readiness.require_dir(&dir);
    let app = app().layer(Extension(readiness));
    std::fs::remove_dir(&dir).unwrap();

    let (status, body) = send(app.clone(), Method::GET, "/readyz", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.as_str().unwrap().contains("not ready"));
    let (status, _) = send(app, Method::GET, "/healthz", None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn openapi_json_returns_document() {
    let (status, body) = send(app(), Method::GET, "/openapi.json", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["openapi"], "3.1.0");
    assert_eq!(body["info"]["title"], "rust-nano-vm control-plane API");
    assert!(body["paths"]["/v1/vms"].is_object());
    assert!(body["paths"]["/v1/snapshots/{id}/restore"].is_object());
    assert!(body["paths"]["/openapi.json"].is_object());
    for (path, method) in [("/v1/keys", "post"), ("/v1/keys/{id}", "delete")] {
        let limit = &body["paths"][path][method]["responses"]["429"];
        assert_eq!(limit["headers"]["Retry-After"]["schema"]["minimum"], 1);
    }
    assert!(body["components"]["schemas"]["VmHandleDto"].is_object());
}

#[tokio::test]
async fn create_vm_with_defaults_returns_created_handle() {
    let (status, body) = send(app(), Method::POST, "/v1/vms", Some(json!({}))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(body["id"].is_u64());
    assert_eq!(body["state"], "created");
    assert!(body["display"].as_str().unwrap().starts_with("vm-"));
}

#[tokio::test]
async fn create_vm_accepts_explicit_config() {
    let (status, body) = send(
        app(),
        Method::POST,
        "/v1/vms",
        Some(json!({
            "vcpus": 4,
            "memory_mib": 1024,
            "cmdline": "console=ttyS0",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["state"], "created");
}

#[tokio::test]
async fn start_stop_roundtrip_through_state_endpoint() {
    let app = app();

    let (_, handle) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let id = handle["id"].as_u64().unwrap();

    let (status, _) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/start"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, body) = send(app.clone(), Method::GET, &format!("/v1/vms/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "running");

    let (status, _) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/stop"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, body) = send(app.clone(), Method::GET, &format!("/v1/vms/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "stopped");
}

#[tokio::test]
async fn snapshot_then_restore_returns_new_handle() {
    let app = app();

    let (_, handle) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let vm_id = handle["id"].as_u64().unwrap();

    let (status, snap) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/snapshot"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let snap_id = snap["id"].as_u64().unwrap();
    assert!(snap["display"].as_str().unwrap().starts_with("snap-"));

    let (status, restored) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap_id}/restore"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let restored_id = restored["id"].as_u64().unwrap();
    assert_ne!(restored_id, vm_id, "restore must return a fresh VM id");
}

#[tokio::test]
async fn destroy_then_get_is_not_found() {
    let app = app();

    let (_, handle) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let id = handle["id"].as_u64().unwrap();

    let (status, _) = send(app.clone(), Method::DELETE, &format!("/v1/vms/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, body) = send(app.clone(), Method::GET, &format!("/v1/vms/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn get_unknown_vm_returns_structured_error() {
    let (status, body) = send(app(), Method::GET, "/v1/vms/99999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
    // G12: the 404 body is deliberately generic across resources so a
    // caller cannot use it as an existence oracle; the previous assertion
    // on `"vm-<id>"` leaking back is exactly what G12 fixes.
    assert_eq!(body["error"]["message"], "resource not found");
}

#[tokio::test]
async fn double_start_returns_invalid_transition_conflict() {
    let app = app();

    let (_, handle) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let id = handle["id"].as_u64().unwrap();

    let (status, _) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/start"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, body) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/start"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "invalid_transition");
}

#[tokio::test]
async fn restore_unknown_snapshot_is_not_found() {
    let (status, body) = send(app(), Method::POST, "/v1/snapshots/99999/restore", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}

/// G12: resource lookups render the same error envelope across resource
/// kinds, so a caller cannot use the error envelope as an existence
/// oracle for ids on routes they don't own.
#[tokio::test]
async fn unknown_resource_404s_have_identical_json_across_kinds() {
    let (status_v, body_v) = send(app(), Method::GET, "/v1/vms/99999", None).await;
    let (status_s, body_s) = send(app(), Method::POST, "/v1/snapshots/99999/restore", None).await;
    let (status_d, body_d) = send(app(), Method::DELETE, "/v1/snapshots/99999", None).await;
    assert_eq!(status_v, StatusCode::NOT_FOUND);
    assert_eq!(status_s, StatusCode::NOT_FOUND);
    assert_eq!(status_d, StatusCode::NOT_FOUND);
    assert_eq!(body_v, body_s, "VM vs snapshot 404 bodies differ");
    assert_eq!(
        body_s, body_d,
        "snapshot restore vs delete 404 bodies differ"
    );
    assert_eq!(body_v["error"]["code"], "not_found");
    assert_eq!(body_v["error"]["message"], "resource not found");
}

/// G12 (cross-org): a VM owned by another org must render as the
/// same generic 404 body as a VM that does not exist. Otherwise the
/// 403 shape would prove the id is real — exactly the oracle G12 is
/// meant to close.
#[tokio::test]
async fn cross_org_access_404_is_identical_to_unknown_vm() {
    let app = app_with_two_orgs();

    // acme creates a VM that is real on the backend.
    let (s, created) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("acme-token"),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let acme_vm_id = created["id"].as_u64().unwrap();

    // globex probes acme's real id → must look the same as probing a
    // genuinely unknown id.
    let (status_cross, body_cross) = send_with(
        app.clone(),
        Method::GET,
        &format!("/v1/vms/{acme_vm_id}"),
        None,
        Some("globex-token"),
    )
    .await;
    let (status_unknown, body_unknown) = send_with(
        app,
        Method::GET,
        "/v1/vms/99999",
        None,
        Some("globex-token"),
    )
    .await;
    assert_eq!(status_cross, StatusCode::NOT_FOUND);
    assert_eq!(status_unknown, StatusCode::NOT_FOUND);
    assert_eq!(
        body_cross, body_unknown,
        "cross-org vs unknown-id 404 bodies must contain identical JSON (G12)"
    );
}

// --- Listing -----

#[tokio::test]
async fn list_vms_is_empty_initially() {
    let (status, body) = send(app(), Method::GET, "/v1/vms", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["vms"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn list_vms_returns_all_created_vms_with_state() {
    let app = app();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let (_, h) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
        ids.push(h["id"].as_u64().unwrap());
    }
    // Start the second, start+stop the third — first stays Created.
    send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{}/start", ids[1]),
        None,
    )
    .await;
    send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{}/start", ids[2]),
        None,
    )
    .await;
    send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{}/stop", ids[2]),
        None,
    )
    .await;

    let (status, body) = send(app.clone(), Method::GET, "/v1/vms", None).await;
    assert_eq!(status, StatusCode::OK);
    let vms = body["vms"].as_array().unwrap();
    assert_eq!(vms.len(), 3);

    let mut by_id: std::collections::HashMap<u64, String> = std::collections::HashMap::new();
    for vm in vms {
        by_id.insert(
            vm["id"].as_u64().unwrap(),
            vm["state"].as_str().unwrap().to_owned(),
        );
        // Each row carries the geometry pulled via vm_meta.
        assert!(vm["vcpus"].is_u64(), "row missing vcpus: {vm}");
        assert!(vm["memory_mib"].is_u64(), "row missing memory_mib: {vm}");
        assert!(
            vm["kernel_cmdline"].is_string(),
            "row missing kernel_cmdline: {vm}"
        );
    }
    assert_eq!(by_id[&ids[0]], "created");
    assert_eq!(by_id[&ids[1]], "running");
    assert_eq!(by_id[&ids[2]], "stopped");
}

#[tokio::test]
async fn list_vms_metadata_reflects_create_geometry() {
    let app = app();
    let (_, h) = send(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({
            "vcpus": 4,
            "memory_mib": 256,
            "cmdline": "console=ttyS0 panic=1",
        })),
    )
    .await;
    let id = h["id"].as_u64().unwrap();
    let (_, body) = send(app.clone(), Method::GET, "/v1/vms", None).await;
    let vms = body["vms"].as_array().unwrap();
    assert_eq!(vms.len(), 1);
    let vm = &vms[0];
    assert_eq!(vm["id"].as_u64().unwrap(), id);
    assert_eq!(vm["vcpus"], 4);
    assert_eq!(vm["memory_mib"], 256);
    assert_eq!(vm["kernel_cmdline"], "console=ttyS0 panic=1");
    // No snapshot_dir for cold-booted VMs — field omitted from JSON.
    assert!(vm.get("snapshot_dir").is_none() || vm["snapshot_dir"].is_null());
}

#[tokio::test]
async fn list_vms_excludes_destroyed_entries() {
    let app = app();
    let (_, a) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let (_, b) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let a_id = a["id"].as_u64().unwrap();
    let b_id = b["id"].as_u64().unwrap();
    send(
        app.clone(),
        Method::DELETE,
        &format!("/v1/vms/{a_id}"),
        None,
    )
    .await;
    let (_, body) = send(app.clone(), Method::GET, "/v1/vms", None).await;
    let vms = body["vms"].as_array().unwrap();
    assert_eq!(vms.len(), 1);
    assert_eq!(vms[0]["id"].as_u64().unwrap(), b_id);
}

// --- Extractor-rejection paths (must use the same error envelope). -----

#[tokio::test]
async fn malformed_json_body_uses_structured_error_envelope() {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/vms")
        .header("content-type", "application/json")
        .body(Body::from("{not valid json"))
        .unwrap();
    let resp = app().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).expect("error body must be JSON");

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "bad_request");
    assert!(body["error"]["message"].is_string());
}

#[tokio::test]
async fn missing_content_type_on_body_uses_structured_error_envelope() {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/vms")
        .body(Body::from("{}"))
        .unwrap();
    let resp = app().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).expect("error body must be JSON");

    // axum rejects a missing/wrong content-type with 415 Unsupported Media
    // Type via JsonRejection; we just require that our envelope wraps it.
    assert!(status.is_client_error(), "status was {status}");
    assert_eq!(body["error"]["code"], "bad_request");
}

#[tokio::test]
async fn non_numeric_path_segment_uses_structured_error_envelope() {
    let (status, body) = send(app(), Method::GET, "/v1/vms/not-a-number", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "bad_request");
}

// --- Bearer-token auth (`/v1/*` is guarded; `/healthz` is exempt). -----

#[tokio::test]
async fn empty_token_set_disables_auth() {
    let app = app_with_tokens(ApiTokens::default());
    let (status, _) = send(app, Method::POST, "/v1/vms", Some(json!({}))).await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn create_vm_rejects_non_loopback_port_forward() {
    let (status, body) = send(
        app(),
        Method::POST,
        "/v1/vms",
        Some(json!({
            "port_forwards": [{
                "guest_port": 8080,
                "host_address": "0.0.0.0",
                "host_port": 0
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "bad_request");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("loopback"));
}

#[tokio::test]
async fn missing_authorization_header_returns_401() {
    let app = app_with_tokens(ApiTokens::new(["s3cret"]));
    let (status, body) = send(app, Method::POST, "/v1/vms", Some(json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("missing"));
}

#[tokio::test]
async fn wrong_token_returns_401() {
    let app = app_with_tokens(ApiTokens::new(["s3cret"]));
    let (status, body) =
        send_with(app, Method::POST, "/v1/vms", Some(json!({})), Some("nope")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
}

#[tokio::test]
async fn valid_bearer_token_allows_request() {
    let app = app_with_tokens(ApiTokens::new(["s3cret"]));
    let (status, body) = send_with(
        app,
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("s3cret"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["state"], "created");
}

#[tokio::test]
async fn healthz_does_not_require_auth_even_when_tokens_are_set() {
    let app = app_with_tokens(ApiTokens::new(["s3cret"]));
    let (status, body) = send(app, Method::GET, "/healthz", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, Value::String("ok".into()));
}

#[tokio::test]
async fn openapi_json_does_not_require_auth_even_when_tokens_are_set() {
    let app = app_with_tokens(ApiTokens::new(["s3cret"]));
    let (status, body) = send(app, Method::GET, "/openapi.json", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["openapi"], "3.1.0");
}

#[tokio::test]
async fn malformed_authorization_header_returns_401() {
    let app = app_with_tokens(ApiTokens::new(["s3cret"]));
    // Missing the "Bearer " prefix.
    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/vms")
        .header("authorization", "s3cret")
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
}

#[tokio::test]
async fn missing_api_tokens_extension_returns_structured_500() {
    // Mount the router WITHOUT an ApiTokens extension — simulates a library
    // consumer that forgot to `.layer(Extension(...))` before serving.
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    let app: Router = router().with_state(AppState::new(hv));

    let (status, body) = send(app, Method::POST, "/v1/vms", Some(json!({}))).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["error"]["code"], "internal");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("ApiTokens extension is missing"));
}

// --- POST /v1/vms with snapshot_dir ----------------------------------

/// Write a manifest into a fresh temp dir; caller cleans up.
fn snapshot_dir_with_manifest(slug: &str, snapshot_id: u64) -> std::path::PathBuf {
    use std::collections::BTreeMap;
    let dir = std::env::temp_dir().join(format!(
        "rust-nano-vm-cp-{}-{}-{}",
        slug,
        std::process::id(),
        snapshot_id
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut m = snapshot::Manifest::new(snapshot_id, 256 * 1024 * 1024, 4096, 4);
    m.kernel_cmdline = "console=ttyS0".into();
    m.labels = BTreeMap::from([("kind".into(), "test".into())]);
    m.write_to_dir(&dir).expect("write manifest");
    dir
}

#[tokio::test]
async fn create_vm_with_snapshot_dir_returns_created() {
    let dir = snapshot_dir_with_manifest("create-from-snapshot", 1);
    let body = json!({ "snapshot_dir": dir });
    let (status, resp) = send(app(), Method::POST, "/v1/vms", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "got body {resp:?}");
    assert_eq!(resp["state"], "created");
    assert!(resp["id"].is_u64());
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[tokio::test]
async fn create_vm_with_missing_snapshot_dir_returns_backend_500() {
    let body = json!({
        "snapshot_dir": "/nonexistent/rust-nano-vm/snapshot",
    });
    let (status, resp) = send(app(), Method::POST, "/v1/vms", Some(body)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    // Mapped from VmError::Backend(..) per error.rs.
    assert_eq!(resp["error"]["code"], "backend");
    assert!(resp["error"]["message"]
        .as_str()
        .unwrap()
        .contains("snapshot manifest"));
}

// --- GET /v1/snapshots, DELETE /v1/snapshots/:id --------------------

#[tokio::test]
async fn list_snapshots_is_empty_initially() {
    let (status, body) = send(app(), Method::GET, "/v1/snapshots", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["snapshots"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn list_snapshots_returns_each_captured_snapshot() {
    let app = app();
    let (_, h) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let id = h["id"].as_u64().unwrap();
    send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/start"),
        None,
    )
    .await;
    // Capture two snapshots from the same VM.
    let (_, s1) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/snapshot"),
        None,
    )
    .await;
    let (_, s2) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/snapshot"),
        None,
    )
    .await;
    let s1_id = s1["id"].as_u64().unwrap();
    let s2_id = s2["id"].as_u64().unwrap();

    let (status, body) = send(app.clone(), Method::GET, "/v1/snapshots", None).await;
    assert_eq!(status, StatusCode::OK);
    let snaps = body["snapshots"].as_array().unwrap();
    assert_eq!(snaps.len(), 2);
    let mut ids: Vec<u64> = snaps.iter().map(|s| s["id"].as_u64().unwrap()).collect();
    ids.sort();
    let mut want = vec![s1_id, s2_id];
    want.sort();
    assert_eq!(ids, want);
    for s in snaps {
        assert!(s["display"].as_str().unwrap().starts_with("snap-"));
        // Each row carries the geometry pulled via snapshot_meta.
        assert!(s["vcpu_count"].is_u64(), "row missing vcpu_count: {s}");
        assert!(s["memory_bytes"].is_u64(), "row missing memory_bytes: {s}");
        assert!(s["page_size"].is_u64(), "row missing page_size: {s}");
        assert!(
            s["kernel_cmdline"].is_string(),
            "row missing kernel_cmdline: {s}"
        );
    }
}

#[tokio::test]
async fn list_snapshots_metadata_reflects_vm_geometry() {
    let app = app();
    // Create a VM with a recognizable geometry.
    let (_, h) = send(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({
            "vcpus": 4,
            "memory_mib": 64,
            "cmdline": "console=ttyS0 panic=1",
        })),
    )
    .await;
    let id = h["id"].as_u64().unwrap();
    send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/start"),
        None,
    )
    .await;
    send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/snapshot"),
        None,
    )
    .await;

    let (_, body) = send(app.clone(), Method::GET, "/v1/snapshots", None).await;
    let snaps = body["snapshots"].as_array().unwrap();
    assert_eq!(snaps.len(), 1);
    let s = &snaps[0];
    assert_eq!(s["vcpu_count"], 4);
    assert_eq!(s["memory_bytes"].as_u64().unwrap(), 64 * 1024 * 1024);
    assert_eq!(s["page_size"], 4096);
    assert_eq!(s["kernel_cmdline"], "console=ttyS0 panic=1");
}

#[tokio::test]
async fn delete_snapshot_removes_it_and_subsequent_restore_404s() {
    let app = app();
    let (_, h) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let id = h["id"].as_u64().unwrap();
    send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/start"),
        None,
    )
    .await;
    let (_, s) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/snapshot"),
        None,
    )
    .await;
    let snap_id = s["id"].as_u64().unwrap();

    let (status, _) = send(
        app.clone(),
        Method::DELETE,
        &format!("/v1/snapshots/{snap_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Subsequent restore must 404 with the structured envelope.
    let (status, body) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap_id}/restore"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");

    // And the listing now omits it.
    let (_, list) = send(app.clone(), Method::GET, "/v1/snapshots", None).await;
    assert_eq!(list["snapshots"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn delete_unknown_snapshot_returns_structured_404() {
    let (status, body) = send(app(), Method::DELETE, "/v1/snapshots/99999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn snapshot_with_to_dir_persists_a_manifest_round_trip() {
    let app = app();

    // Create + start a VM with a recognizable cmdline so we can verify
    // that the persisted manifest captured it.
    let (_, h) = send(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({
            "vcpus": 4,
            "memory_mib": 64,
            "cmdline": "console=ttyS0 panic=1",
        })),
    )
    .await;
    let id = h["id"].as_u64().unwrap();
    send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/start"),
        None,
    )
    .await;

    let dir = std::env::temp_dir().join(format!(
        "rust-nano-vm-cp-persist-{}-{}",
        std::process::id(),
        id
    ));
    let _ = std::fs::remove_dir_all(&dir);

    let (status, body) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/snapshot"),
        Some(json!({ "to_dir": dir })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "got body {body:?}");
    assert!(body["display"].as_str().unwrap().starts_with("snap-"));
    assert_eq!(
        body["dir"].as_str().unwrap(),
        dir.to_str().unwrap(),
        "response must echo the persisted directory"
    );

    // The persisted manifest must be readable and contain the captured
    // geometry verbatim.
    let manifest = snapshot::Manifest::read_from_dir(&dir).expect("read manifest");
    assert_eq!(manifest.vcpu_count, 4);
    assert_eq!(manifest.memory_bytes, 64 * 1024 * 1024);
    assert_eq!(manifest.page_size, 4096);
    assert_eq!(manifest.kernel_cmdline, "console=ttyS0 panic=1");

    // Round-trip: a fresh `POST /v1/vms` with `snapshot_dir` referring
    // to the directory we just persisted accepts cleanly.
    let (status, _) = send(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({ "snapshot_dir": dir })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[tokio::test]
async fn snapshot_with_empty_body_still_works_legacy_shape() {
    // The old "no body, just capture in memory" shape must keep working
    // so we don't break existing callers.
    let app = app();
    let (_, h) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let id = h["id"].as_u64().unwrap();
    send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/start"),
        None,
    )
    .await;
    let (status, body) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/snapshot"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(body["display"].as_str().unwrap().starts_with("snap-"));
    assert!(body.get("dir").is_none() || body["dir"].is_null());
}

// ---- Guest operations ---------------------------------------------------

/// Create a running VM and return its numeric id.
async fn create_running_vm(app: Router) -> u64 {
    let (_, h) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let id = h["id"].as_u64().unwrap();
    send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/start"),
        None,
    )
    .await;
    id
}

#[tokio::test]
async fn exec_echo_returns_stdout_and_exit_code() {
    let app = app();
    let id = create_running_vm(app.clone()).await;

    let (status, body) = send(
        app,
        Method::POST,
        &format!("/v1/vms/{id}/exec"),
        Some(json!({ "program": "echo", "args": ["hello exec"] })),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "got body {body:?}");
    assert_eq!(body["exit_code"], 0);
    assert!(
        body["stdout"].as_str().unwrap().contains("hello exec"),
        "stdout was {:?}",
        body["stdout"]
    );
}

#[tokio::test]
async fn exec_reflects_non_zero_exit_code() {
    let app = app();
    let id = create_running_vm(app.clone()).await;

    let (status, body) = send(
        app,
        Method::POST,
        &format!("/v1/vms/{id}/exec"),
        Some(json!({ "program": "sh", "args": ["-c", "exit 42"] })),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "got body {body:?}");
    assert_eq!(body["exit_code"], 42);
}

#[tokio::test]
async fn exec_on_created_vm_returns_conflict() {
    let app = app();
    let (_, h) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let id = h["id"].as_u64().unwrap();
    // VM is Created, not Running

    let (status, body) = send(
        app,
        Method::POST,
        &format!("/v1/vms/{id}/exec"),
        Some(json!({ "program": "echo", "args": [] })),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "got body {body:?}");
    assert_eq!(body["error"]["code"], "invalid_transition");
}

#[tokio::test]
async fn exec_unknown_vm_is_not_found() {
    let (status, body) = send(
        app(),
        Method::POST,
        "/v1/vms/99999/exec",
        Some(json!({ "program": "echo", "args": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn exec_missing_program_field_is_bad_request() {
    let app = app();
    let id = create_running_vm(app.clone()).await;

    let (status, body) = send(
        app,
        Method::POST,
        &format!("/v1/vms/{id}/exec"),
        Some(json!({ "args": ["hello"] })), // missing "program"
    )
    .await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "got body {body:?}"
    );
    assert_eq!(body["error"]["code"], "bad_request");
}

#[tokio::test]
async fn write_and_read_file_roundtrip_via_http() {
    let app = app();
    let id = create_running_vm(app.clone()).await;

    let content: Vec<u8> = b"hello from http roundtrip".to_vec();
    let path = format!("/tmp/rust-nano-vm-api-test-{}-{}", std::process::id(), id);

    // Write
    let (status, body) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{id}/files"),
        Some(json!({ "path": path, "content": content, "mode": 0o644u32 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "write: {body:?}");
    assert_eq!(body["bytes"].as_u64().unwrap(), content.len() as u64);

    // Read back
    let (status, body) = send(
        app.clone(),
        Method::GET,
        &format!("/v1/vms/{id}/files?path={path}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "read: {body:?}");
    let got: Vec<u8> = body["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b.as_u64().unwrap() as u8)
        .collect();
    assert_eq!(got, content);

    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn read_file_missing_path_query_is_bad_request() {
    let app = app();
    let id = create_running_vm(app.clone()).await;

    // No `?path=` query parameter
    let (status, body) = send(app, Method::GET, &format!("/v1/vms/{id}/files"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "got {body:?}");
}

#[tokio::test]
async fn read_file_nonexistent_path_returns_backend_error() {
    let app = app();
    let id = create_running_vm(app.clone()).await;

    let (status, body) = send(
        app,
        Method::GET,
        &format!("/v1/vms/{id}/files?path=/no/such/file/api/test"),
        None,
    )
    .await;
    // The mock surfaces a backend error (IO error on the host) which maps to 500.
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "got {body:?}");
    assert_eq!(body["error"]["code"], "backend");
}

// ---- /v1/snapshots/:id/fork + /v1/usage --------------------------------

async fn snapshot_a_fresh_vm(app: &Router, bearer: Option<&str>) -> u64 {
    let (_, vm) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        bearer,
    )
    .await;
    let vm_id = vm["id"].as_u64().unwrap();
    let (status, snap) = send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/snapshot"),
        None,
        bearer,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    snap["id"].as_u64().unwrap()
}

#[tokio::test]
async fn fork_returns_handle_with_latency_and_per_token_count() {
    let app = app_with_tokens(ApiTokens::from_csv("customer-alpha"));
    let snap = snapshot_a_fresh_vm(&app, Some("customer-alpha")).await;

    let (status, body) = send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap}/fork"),
        None,
        Some("customer-alpha"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(body["vm"]["id"].is_u64(), "fork returns a new VM handle");
    assert!(body["fork_ms"].is_u64(), "fork carries latency in ms");
    assert_eq!(body["fork_count"], 1, "first fork bumps the counter to 1");
    assert!(body["fork_total_ms"].is_u64());
}

#[tokio::test]
async fn two_forks_accumulate_per_token() {
    let app = app_with_tokens(ApiTokens::from_csv("customer-alpha"));
    let snap = snapshot_a_fresh_vm(&app, Some("customer-alpha")).await;

    let path = format!("/v1/snapshots/{snap}/fork");
    let (_, a) = send_with(
        app.clone(),
        Method::POST,
        &path,
        None,
        Some("customer-alpha"),
    )
    .await;
    let (_, b) = send_with(
        app.clone(),
        Method::POST,
        &path,
        None,
        Some("customer-alpha"),
    )
    .await;
    assert_eq!(a["fork_count"], 1);
    assert_eq!(b["fork_count"], 2);
    assert!(
        b["fork_total_ms"].as_u64().unwrap() >= a["fork_total_ms"].as_u64().unwrap(),
        "fork_total_ms is monotonic"
    );
}

#[tokio::test]
async fn usage_endpoint_reports_per_token_counts() {
    let app = app_with_tokens(ApiTokens::from_csv("customer-alpha"));
    let snap = snapshot_a_fresh_vm(&app, Some("customer-alpha")).await;

    // Fork twice as alpha.
    let path = format!("/v1/snapshots/{snap}/fork");
    let _ = send_with(
        app.clone(),
        Method::POST,
        &path,
        None,
        Some("customer-alpha"),
    )
    .await;
    let _ = send_with(
        app.clone(),
        Method::POST,
        &path,
        None,
        Some("customer-alpha"),
    )
    .await;

    let (status, usage) = send_with(
        app.clone(),
        Method::GET,
        "/v1/usage",
        None,
        Some("customer-alpha"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(usage["fork_count"], 2);
    assert!(usage["fork_total_ms"].is_u64());
    // Fingerprint never leaks the raw bearer token.
    let token_field = usage["token"].as_str().unwrap();
    assert!(token_field.starts_with("tok-"));
    assert!(!token_field.contains("customer-alpha"));
}

#[tokio::test]
async fn fork_counts_are_isolated_between_tokens() {
    let app = app_with_tokens(ApiTokens::from_csv("alpha,beta"));
    let snap = snapshot_a_fresh_vm(&app, Some("alpha")).await;

    let path = format!("/v1/snapshots/{snap}/fork");
    let _ = send_with(app.clone(), Method::POST, &path, None, Some("alpha")).await;
    let _ = send_with(app.clone(), Method::POST, &path, None, Some("alpha")).await;
    let _ = send_with(app.clone(), Method::POST, &path, None, Some("beta")).await;

    let (_, ua) = send_with(app.clone(), Method::GET, "/v1/usage", None, Some("alpha")).await;
    let (_, ub) = send_with(app.clone(), Method::GET, "/v1/usage", None, Some("beta")).await;
    assert_eq!(ua["fork_count"], 2);
    assert_eq!(ub["fork_count"], 1);
}

#[tokio::test]
async fn usage_without_bearer_returns_unauthorized() {
    // Auth disabled (empty token set) — fork itself works, but /usage still
    // demands a bearer because counts are keyed on it.
    let app = app();
    let snap = snapshot_a_fresh_vm(&app, None).await;
    let (fork_status, _) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap}/fork"),
        None,
    )
    .await;
    assert_eq!(fork_status, StatusCode::CREATED);

    let (usage_status, body) = send(app.clone(), Method::GET, "/v1/usage", None).await;
    assert_eq!(usage_status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
}

// ---- /v1/snapshots/:id/fork quota ---------------------------------------

/// Router with auth on AND a tight fork quota (1 fork burst, ~0 refill).
/// Used by quota tests so the second fork must 429.
fn app_with_tight_quota(tokens: ApiTokens) -> Router {
    use control_plane::ForkQuota;
    use std::sync::Arc as A;
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    let quota = A::new(ForkQuota::new(0.001, 1)); // burst 1, ~no refill in test window
    control_plane::router()
        .layer(Extension(Arc::new(tokens)))
        .with_state(AppState::with_fork_quota(hv, quota))
}

async fn send_with_headers(
    app: Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    bearer: Option<&str>,
) -> (StatusCode, Value, axum::http::HeaderMap) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    (status, json, headers)
}

#[tokio::test]
async fn fork_returns_429_with_retry_after_when_quota_exhausted() {
    let app = app_with_tight_quota(ApiTokens::from_csv("alpha"));
    let snap = snapshot_a_fresh_vm(&app, Some("alpha")).await;
    let path = format!("/v1/snapshots/{snap}/fork");

    // First fork burns the burst.
    let (s1, _) = send_with(app.clone(), Method::POST, &path, None, Some("alpha")).await;
    assert_eq!(s1, StatusCode::CREATED);

    // Second fork in the same tick should be throttled.
    let (s2, body, headers) =
        send_with_headers(app.clone(), Method::POST, &path, None, Some("alpha")).await;
    assert_eq!(s2, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"]["code"], "fork_quota_exceeded");
    let retry = headers
        .get("retry-after")
        .expect("Retry-After header on 429")
        .to_str()
        .unwrap()
        .parse::<u64>()
        .expect("Retry-After parses as u64 seconds");
    assert!(retry >= 1, "Retry-After is at least 1 second");
}

#[tokio::test]
async fn fork_quota_org_bucket_is_shared_across_tokens_of_the_same_org() {
    // Two tokens for the SAME org must share the per-org bucket —
    // otherwise a customer could just mint more tokens to bypass their
    // plan-tier fork ceiling. Alpha exhausts the org bucket (burst=1);
    // beta then hits 429 even though its per-token bucket is untouched.
    let app = app_with_tight_quota(ApiTokens::from_csv("alpha,beta"));
    let snap = snapshot_a_fresh_vm(&app, Some("alpha")).await;
    let path = format!("/v1/snapshots/{snap}/fork");

    let (sa, _) = send_with(app.clone(), Method::POST, &path, None, Some("alpha")).await;
    assert_eq!(sa, StatusCode::CREATED);

    // beta shares the default org bucket — that's now empty.
    let (sb, _) = send_with(app.clone(), Method::POST, &path, None, Some("beta")).await;
    assert_eq!(sb, StatusCode::TOO_MANY_REQUESTS);

    // alpha is also throttled (both by its per-token bucket and the org bucket).
    let (sa2, _) = send_with(app.clone(), Method::POST, &path, None, Some("alpha")).await;
    assert_eq!(sa2, StatusCode::TOO_MANY_REQUESTS);
}

// Cross-org isolation of the per-org bucket is covered by unit tests
// in fork_quota.rs (`org_buckets_are_isolated_between_orgs`) — an
// integration equivalent would need a separate snapshot per org
// (ownership prevents cross-org fork), which adds no coverage.

#[tokio::test]
async fn fork_with_disabled_quota_passes_through() {
    use control_plane::ForkQuota;
    use std::sync::Arc as A;
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    let quota = A::new(ForkQuota::new(0.0, 0)); // disabled
    let app = control_plane::router()
        .layer(Extension(Arc::new(ApiTokens::from_csv("alpha"))))
        .with_state(AppState::with_fork_quota(hv, quota));
    let snap = snapshot_a_fresh_vm(&app, Some("alpha")).await;
    let path = format!("/v1/snapshots/{snap}/fork");

    // 50 forks back-to-back, no throttling.
    for _ in 0..50 {
        let (status, _) = send_with(app.clone(), Method::POST, &path, None, Some("alpha")).await;
        assert_eq!(status, StatusCode::CREATED);
    }
}

// ---- /metrics ----------------------------------------------------------

#[tokio::test]
async fn metrics_endpoint_serves_prometheus_text_without_auth() {
    let app = app_with_tokens(ApiTokens::from_csv("alpha"));
    let (status, body, headers) =
        send_with_headers(app.clone(), Method::GET, "/metrics", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let ctype = headers.get("content-type").unwrap().to_str().unwrap();
    assert!(ctype.starts_with("text/plain"), "got {ctype}");
    // Body is the rendered Prometheus text; even with no activity we get
    // the heartbeat gauge and zero-valued latency lines.
    let text = match body {
        Value::String(s) => s,
        other => panic!("expected plain-text body, got JSON: {other}"),
    };
    assert!(text.contains("nanovm_up 1"));
    assert!(text.contains("nanovm_fork_latency_ms_count 0"));
}

#[tokio::test]
async fn metrics_records_successful_fork_per_token() {
    let app = app_with_tokens(ApiTokens::from_csv("alpha"));
    let snap = snapshot_a_fresh_vm(&app, Some("alpha")).await;
    let _ = send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap}/fork"),
        None,
        Some("alpha"),
    )
    .await;

    let (status, body, _) = send_with_headers(app, Method::GET, "/metrics", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let text = match body {
        Value::String(s) => s,
        other => panic!("expected plain-text body: {other}"),
    };
    assert!(
        text.contains("nanovm_forks_total{token=\"tok-alph-5\"} 1"),
        "missing per-token fork counter:\n{text}"
    );
    assert!(text.contains("nanovm_fork_latency_ms_count 1"));
}

#[tokio::test]
async fn metrics_records_throttled_attempts() {
    let app = app_with_tight_quota(ApiTokens::from_csv("alpha"));
    let snap = snapshot_a_fresh_vm(&app, Some("alpha")).await;
    let path = format!("/v1/snapshots/{snap}/fork");

    // First fork drains the burst; second throttles.
    let _ = send_with(app.clone(), Method::POST, &path, None, Some("alpha")).await;
    let _ = send_with(app.clone(), Method::POST, &path, None, Some("alpha")).await;

    let (_, body, _) = send_with_headers(app, Method::GET, "/metrics", None, None).await;
    let text = match body {
        Value::String(s) => s,
        other => panic!("expected plain-text body: {other}"),
    };
    assert!(
        text.contains("nanovm_fork_quota_throttled_total{token=\"tok-alph-5\"} 1"),
        "missing throttle counter:\n{text}"
    );
    assert!(text.contains("nanovm_forks_total{token=\"tok-alph-5\"} 1"));
}

// ---- audit log -----------------------------------------------------------

/// Test-app builder that installs an [`AuditLog`] extension. The bearer-
/// token set is whatever the caller passes; pass `ApiTokens::default()` for
/// auth-disabled mode.
fn app_with_audit(tokens: ApiTokens, audit: control_plane::AuditLog) -> Router {
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    router()
        .layer(Extension(Arc::new(tokens)))
        .layer(Extension(audit))
        .with_state(AppState::new(hv))
}

fn read_audit(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[tokio::test]
async fn audit_logs_authenticated_post_with_full_path() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let audit = control_plane::AuditLog::open(tmp.path()).unwrap();
    let tokens = ApiTokens::new(["secret-token"]);
    let app = app_with_audit(tokens, audit);

    let (status, _) = send_with(
        app,
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("secret-token"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let log = read_audit(tmp.path());
    let line = log.lines().next().expect("at least one audit line");
    let parsed: Value = serde_json::from_str(line).expect("audit line parses as JSON");
    assert_eq!(parsed["method"], "POST");
    assert_eq!(parsed["path"], "/v1/vms");
    assert_eq!(parsed["status"], 201);
    assert_eq!(parsed["token"], "tok-secr-12");
    assert!(parsed["ts"].as_str().unwrap().ends_with('Z'));
}

#[tokio::test]
async fn audit_skips_get_requests() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let audit = control_plane::AuditLog::open(tmp.path()).unwrap();
    let tokens = ApiTokens::new(["t"]);
    let app = app_with_audit(tokens, audit);

    let (status, _) = send_with(app, Method::GET, "/v1/vms", None, Some("t")).await;
    assert_eq!(status, StatusCode::OK);

    let log = read_audit(tmp.path());
    assert!(log.is_empty(), "GETs must not be recorded; got: {log:?}");
}

#[tokio::test]
async fn audit_never_writes_raw_bearer_token() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let audit = control_plane::AuditLog::open(tmp.path()).unwrap();
    let raw = "very-secret-bearer-value"; // first4 = "very", len = 24
    let tokens = ApiTokens::new([raw]);
    let app = app_with_audit(tokens, audit);

    for _ in 0..3 {
        let _ = send_with(
            app.clone(),
            Method::POST,
            "/v1/vms",
            Some(json!({})),
            Some(raw),
        )
        .await;
    }

    let log = read_audit(tmp.path());
    assert!(
        !log.contains(raw),
        "raw bearer must never appear in audit log:\n{log}"
    );
    let expected_fp = format!("\"tok-very-{}\"", raw.len());
    assert_eq!(
        log.matches(&expected_fp).count(),
        3,
        "expected 3 fingerprinted lines (looking for {expected_fp}):\n{log}"
    );
}

#[tokio::test]
async fn audit_passes_through_when_extension_missing() {
    // No AuditLog extension installed; default `app()` helper.
    let (status, body) = send(app(), Method::POST, "/v1/vms", Some(json!({}))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(body["id"].is_u64());
}

#[tokio::test]
async fn audit_logs_unauthorized_attempt_is_rejected_before_audit() {
    // Auth on, audit on, wrong token. Auth rejects FIRST (outer layer), so
    // the audit file stays empty — that's the design.
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let audit = control_plane::AuditLog::open(tmp.path()).unwrap();
    let tokens = ApiTokens::new(["good-token"]);
    let app = app_with_audit(tokens, audit);

    let (status, _) = send_with(
        app,
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("bad-token"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let log = read_audit(tmp.path());
    assert!(
        log.is_empty(),
        "auth-rejected requests must not appear in the audit log:\n{log:?}"
    );
}

#[tokio::test]
async fn audit_records_delete_and_status_code() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let audit = control_plane::AuditLog::open(tmp.path()).unwrap();
    let tokens = ApiTokens::new(["t"]);
    let app = app_with_audit(tokens, audit);

    // VmId::next() is a process-global counter, so the actual id of the
    // VM we create depends on what other parallel tests have done. Extract
    // it from the response rather than hard-coding 1.
    let (create_status, create_body) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("t"),
    )
    .await;
    assert_eq!(create_status, StatusCode::CREATED);
    let vm_id = create_body["id"].as_u64().expect("create returned id");
    let delete_path = format!("/v1/vms/{vm_id}");

    let (status, _) = send_with(app, Method::DELETE, &delete_path, None, Some("t")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let log = read_audit(tmp.path());
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2, "expected 2 audit lines, got: {log}");
    let first: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(first["method"], "POST");
    assert_eq!(first["status"], 201);
    let second: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(second["method"], "DELETE");
    assert_eq!(second["path"], delete_path);
    assert_eq!(second["status"], 204);
}

// ---- request-id ----------------------------------------------------------

#[tokio::test]
async fn request_id_is_minted_when_absent() {
    let app = app();
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let header = resp
        .headers()
        .get("x-request-id")
        .expect("response must carry x-request-id")
        .to_str()
        .unwrap()
        .to_owned();
    assert!(header.starts_with("nanovm-"), "got {header}");
}

#[tokio::test]
async fn request_id_echoes_valid_inbound_header() {
    let app = app();
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .header("x-request-id", "client-supplied.id_1-OK")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let echoed = resp
        .headers()
        .get("x-request-id")
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(echoed, "client-supplied.id_1-OK");
}

#[tokio::test]
async fn request_id_replaces_malicious_inbound_header() {
    let app = app();
    // CRLF injection would be a classic response-splitting attempt.
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .header("x-request-id", "evil; X-Injected: yes")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let echoed = resp
        .headers()
        .get("x-request-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        echoed.starts_with("nanovm-"),
        "malicious id must be replaced with a freshly minted one, got: {echoed}"
    );
    // The attacker-controlled header value never appears in any other
    // response header.
    assert!(resp.headers().get("x-injected").is_none());
}

#[tokio::test]
async fn audit_record_includes_request_id() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let audit = control_plane::AuditLog::open(tmp.path()).unwrap();
    let tokens = ApiTokens::new(["t"]);
    let app = app_with_audit(tokens, audit);

    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/vms")
        .header("authorization", "Bearer t")
        .header("content-type", "application/json")
        .header("x-request-id", "audit-corr-1")
        .body(Body::from("{}"))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(
        resp.headers()
            .get("x-request-id")
            .unwrap()
            .to_str()
            .unwrap(),
        "audit-corr-1"
    );

    let log = read_audit(tmp.path());
    let line = log.lines().next().expect("at least one audit line");
    let parsed: Value = serde_json::from_str(line).expect("audit line parses as JSON");
    assert_eq!(parsed["request_id"], "audit-corr-1");
    assert_eq!(parsed["method"], "POST");
    assert_eq!(parsed["path"], "/v1/vms");
}

// ---- pagination ----------------------------------------------------------

/// Create `n` VMs and return them in id order. Helper so the pagination
/// tests don't repeat the boilerplate.
async fn seed_vms(app: Router, n: usize) -> Vec<u64> {
    let mut ids = Vec::with_capacity(n);
    for _ in 0..n {
        let (_, body) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
        ids.push(body["id"].as_u64().unwrap());
    }
    ids.sort();
    ids
}

#[tokio::test]
async fn list_vms_default_limit_caps_response() {
    let app = app();
    // Default limit is 100; seed 105 so we know the cap kicks in.
    let ids = seed_vms(app.clone(), 105).await;
    let (status, body) = send(app, Method::GET, "/v1/vms", None).await;
    assert_eq!(status, StatusCode::OK);
    let vms = body["vms"].as_array().unwrap();
    assert_eq!(vms.len(), 100, "default limit must be 100");
    let next = body["next"]
        .as_u64()
        .expect("next must be set when more remain");
    // `next` should be the id of the last returned VM, which is the 100th
    // newly-created VM (in id-sorted order over THIS test's seeds — global
    // counter shared with other tests may include older VMs too).
    assert!(ids.contains(&next), "next must be one of the seeded ids");
}

#[tokio::test]
async fn list_vms_explicit_limit_is_honored() {
    let app = app();
    seed_vms(app.clone(), 7).await;
    let (status, body) = send(app, Method::GET, "/v1/vms?limit=3", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["vms"].as_array().unwrap().len(), 3);
    assert!(body["next"].is_u64(), "next must be set when more remain");
}

#[tokio::test]
async fn list_vms_after_cursor_skips_lower_ids() {
    let app = app();
    let ids = seed_vms(app.clone(), 4).await;
    // After the 2nd id, we should see only the 3rd and 4th (relative to
    // this test's seeds; older VMs from other tests are filtered out too).
    let after = ids[1];
    let (status, body) = send(
        app,
        Method::GET,
        &format!("/v1/vms?after={after}&limit=2"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let returned: Vec<u64> = body["vms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_u64().unwrap())
        .collect();
    assert!(
        returned.iter().all(|id| *id > after),
        "every returned id must be > {after}, got {returned:?}"
    );
}

#[tokio::test]
async fn list_vms_zero_limit_is_bad_request() {
    let (status, body) = send(app(), Method::GET, "/v1/vms?limit=0", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "bad_request");
}

#[tokio::test]
async fn list_vms_overlarge_limit_is_bad_request() {
    let (status, body) = send(app(), Method::GET, "/v1/vms?limit=10000", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "bad_request");
}

#[tokio::test]
async fn list_vms_cursor_roundtrip_walks_the_set() {
    let app = app();
    // Seed enough that we paginate at least 3 times with limit=2.
    let seeded = seed_vms(app.clone(), 5).await;
    let lowest = seeded[0];

    let mut after = lowest.saturating_sub(1); // start from before our first id
    let mut collected = Vec::<u64>::new();
    for _ in 0..10 {
        // safety bound — 10 iterations is more than enough for 5 items
        let (_, body) = send(
            app.clone(),
            Method::GET,
            &format!("/v1/vms?after={after}&limit=2"),
            None,
        )
        .await;
        let page: Vec<u64> = body["vms"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_u64().unwrap())
            .collect();
        // Only keep ids we seeded (other tests may have created VMs too).
        for id in &page {
            if seeded.contains(id) {
                collected.push(*id);
            }
        }
        match body["next"].as_u64() {
            Some(n) => after = n,
            None => break,
        }
    }
    // Should have collected every seeded id exactly once, in order.
    let mut expected = seeded.clone();
    expected.sort();
    assert_eq!(
        collected, expected,
        "cursor walk must visit each seeded id exactly once in order"
    );
}

#[tokio::test]
async fn list_vms_no_next_field_when_page_holds_the_tail() {
    // Use a unique-by-construction "after" id so we know the page holds
    // the tail of our slice: take the largest seeded id minus a small
    // window to capture just the tail, and use a large enough limit that
    // there's nothing beyond.
    let app = app();
    let ids = seed_vms(app.clone(), 3).await;
    let after = ids[1]; // skip past first two
    let (_, body) = send(
        app,
        Method::GET,
        &format!("/v1/vms?after={after}&limit=100"),
        None,
    )
    .await;
    assert!(
        body["next"].is_null(),
        "next must be omitted when the page is the tail; got {body}"
    );
}

#[tokio::test]
async fn list_snapshots_supports_pagination() {
    let app = app();
    // Create a VM and capture several snapshots from it.
    let (_, vm) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let vm_id = vm["id"].as_u64().unwrap();
    let _ = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/start"),
        None,
    )
    .await;
    let mut snap_ids = Vec::new();
    for _ in 0..4 {
        let (_, body) = send(
            app.clone(),
            Method::POST,
            &format!("/v1/vms/{vm_id}/snapshot"),
            None,
        )
        .await;
        snap_ids.push(body["id"].as_u64().unwrap());
    }
    snap_ids.sort();

    // limit=2 → 2 entries + next cursor present.
    let (status, body) = send(app.clone(), Method::GET, "/v1/snapshots?limit=2", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["snapshots"].as_array().unwrap().len(), 2);
    assert!(body["next"].is_u64());

    // Pagination by `after`.
    let after = snap_ids[1];
    let (_, body) = send(
        app,
        Method::GET,
        &format!("/v1/snapshots?after={after}&limit=10"),
        None,
    )
    .await;
    let returned: Vec<u64> = body["snapshots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_u64().unwrap())
        .collect();
    assert!(
        returned.iter().all(|id| *id > after),
        "every returned snapshot id must be > {after}, got {returned:?}"
    );
}

// ---- /v1/health ----------------------------------------------------------

#[tokio::test]
async fn v1_health_returns_structured_detail() {
    let (status, body) = send(app(), Method::GET, "/v1/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["backend"], "mock", "default backend label is mock");
    assert_eq!(
        body["version"].as_str().unwrap(),
        env!("CARGO_PKG_VERSION"),
        "version field must match the crate version"
    );
    assert!(body["uptime_secs"].is_u64());
    let started = body["started_at"].as_str().expect("started_at is a string");
    assert!(
        started.ends_with('Z') && started.len() == 24,
        "started_at must be a 24-char RFC 3339 stamp, got {started:?}"
    );
}

#[tokio::test]
async fn v1_health_requires_auth_when_tokens_configured() {
    let app = app_with_tokens(ApiTokens::new(["good"]));
    let (status, body) = send(app, Method::GET, "/v1/health", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
}

#[tokio::test]
async fn v1_health_passes_with_valid_token() {
    let app = app_with_tokens(ApiTokens::new(["good"]));
    let (status, body) = send_with(app, Method::GET, "/v1/health", None, Some("good")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
}

#[tokio::test]
async fn legacy_healthz_unchanged() {
    // /healthz must keep returning plain-text "ok" with no auth — it's the
    // load-balancer liveness probe surface.
    let (status, body) = send(app(), Method::GET, "/healthz", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!("ok"));
}

// ---- exec stream (SSE) --------------------------------------------------

/// Drive an SSE endpoint to completion and return the full text body.
/// MockHypervisor's stream is bounded — child exits, the producer
/// emits an `exit` event, the channel closes, the body ends.
async fn drain_sse(app: Router, uri: &str, body: Value) -> (StatusCode, String) {
    let req = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn decode_b64(s: &str) -> Vec<u8> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    B64.decode(s.trim()).expect("valid base64")
}

#[tokio::test]
async fn exec_stream_emits_stdout_then_exit_events() {
    let app = app();
    let id = create_running_vm(app.clone()).await;

    let (status, body) = drain_sse(
        app,
        &format!("/v1/vms/{id}/exec/stream"),
        json!({
            "program": "sh",
            "args": ["-c", "printf hello-stream; exit 0"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // SSE blocks parse as: blank-line-separated records, each with one
    // or more "event:" / "data:" fields.
    let mut events: Vec<(String, String)> = Vec::new();
    for block in body.split("\n\n") {
        if block.trim().is_empty() {
            continue;
        }
        let mut name = String::new();
        let mut payload = String::new();
        for line in block.lines() {
            if let Some(rest) = line.strip_prefix("event:") {
                name = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("data:") {
                if !payload.is_empty() {
                    payload.push('\n');
                }
                payload.push_str(rest.trim_start_matches(' '));
            }
        }
        events.push((name, payload));
    }

    // Filter keep-alives (event: "" with empty data).
    let events: Vec<_> = events.into_iter().filter(|(n, _)| !n.is_empty()).collect();

    let mut stdout_acc = Vec::new();
    let mut saw_exit = false;
    let mut exit_code: Option<i64> = None;
    for (name, data) in &events {
        match name.as_str() {
            "stdout" => stdout_acc.extend_from_slice(&decode_b64(data)),
            "exit" => {
                saw_exit = true;
                let v: Value = serde_json::from_str(data).expect("exit json");
                exit_code = v["exit_code"].as_i64();
                // Exit must be the LAST event.
            }
            other => panic!("unexpected event {other:?} body={body:?}"),
        }
    }
    assert_eq!(stdout_acc, b"hello-stream");
    assert!(saw_exit, "missing exit event in:\n{body}");
    assert_eq!(exit_code, Some(0));
    assert_eq!(
        events.last().map(|(n, _)| n.as_str()),
        Some("exit"),
        "exit must be terminal"
    );
}

#[tokio::test]
async fn exec_stream_on_created_vm_returns_conflict_before_streaming() {
    let app = app();
    let (_, h) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let id = h["id"].as_u64().unwrap();
    // VM is in Created — preflight should reject with 409 before any
    // SSE response is opened.

    let (status, body) = send(
        app,
        Method::POST,
        &format!("/v1/vms/{id}/exec/stream"),
        Some(json!({ "program": "true" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "got body {body:?}");
    assert_eq!(body["error"]["code"], "invalid_transition");
}

#[tokio::test]
async fn exec_stream_on_unknown_vm_returns_not_found_before_streaming() {
    let app = app();
    let (status, body) = send(
        app,
        Method::POST,
        "/v1/vms/4242424242/exec/stream",
        Some(json!({ "program": "true" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "got body {body:?}");
    assert_eq!(body["error"]["code"], "not_found");
}

// ---- warm pool ----------------------------------------------------------

/// Router with auth disabled and the warm pool enabled at `per_snapshot`.
fn app_with_warm_pool(per_snapshot: usize) -> Router {
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    router()
        .layer(Extension(Arc::new(ApiTokens::default())))
        .with_state(AppState::new(hv).with_warm_pool_size(per_snapshot))
}

async fn fetch_metrics_text(app: Router) -> String {
    let req = Request::builder()
        .method(Method::GET)
        .uri("/metrics")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_pool_second_fork_hits_warm_path() {
    let app = app_with_warm_pool(2);
    let snap = snapshot_a_fresh_vm(&app, None).await;

    // First fork: pool is cold, must miss and kick a refill.
    let (status, _) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap}/fork"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // MockHypervisor.restore is sub-millisecond; 100 ms is generous
    // headroom for the refill task to land a child on the queue.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // Second fork: must hit the warm path.
    let (status, _) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap}/fork"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let text = fetch_metrics_text(app.clone()).await;
    assert!(
        text.contains("nanovm_warm_pool_hits_total 1"),
        "expected one warm hit, got:\n{text}"
    );
    assert!(
        text.contains("nanovm_warm_pool_misses_total 1"),
        "expected one warm miss, got:\n{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_pool_disabled_by_default_always_misses() {
    let app = app(); // default AppState: pool disabled
    let snap = snapshot_a_fresh_vm(&app, None).await;

    for _ in 0..3 {
        let (status, _) = send(
            app.clone(),
            Method::POST,
            &format!("/v1/snapshots/{snap}/fork"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let text = fetch_metrics_text(app).await;
    assert!(
        text.contains("nanovm_warm_pool_hits_total 0"),
        "disabled pool should record zero hits, got:\n{text}"
    );
    assert!(
        text.contains("nanovm_warm_pool_misses_total 3"),
        "every fork should record a miss when the pool is disabled, got:\n{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_pool_drains_on_snapshot_delete() {
    let app = app_with_warm_pool(3);
    let snap = snapshot_a_fresh_vm(&app, None).await;

    // One fork warms the pool. Wait for refill to settle.
    let _ = send(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap}/fork"),
        None,
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    // Delete the snapshot — drain must run before delete_snapshot,
    // and the request must succeed.
    let (status, _) = send(
        app.clone(),
        Method::DELETE,
        &format!("/v1/snapshots/{snap}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Subsequent fork against the gone snapshot must surface
    // UnknownSnapshot — proving the snapshot really was deleted and
    // didn't get held alive by leftover warm children.
    let (status, body) = send(
        app,
        Method::POST,
        &format!("/v1/snapshots/{snap}/fork"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "got {body:?}");
}

// ===================== multi-tenant org scoping ========================
//
// Two orgs share one control plane. Each org has its own token. We
// verify: each org sees only its own VMs and snapshots, and any
// cross-org operation (start/stop/destroy/fork/exec/file ops on a
// foreign id) returns 404 `not_found` rather than leaking existence.
// G12: cross-org access renders as 404 on the wire so the body
// doesn't prove the id exists; the detailed `cross_org` reason stays
// in server logs via `error.rs`'s `detail_*` fields.

fn app_with_two_orgs() -> Router {
    let tokens = ApiTokens::with_orgs([
        ("acme-token", OrgId::new("acme")),
        ("globex-token", OrgId::new("globex")),
    ]);
    app_with_tokens(tokens)
}

#[tokio::test]
async fn multi_tenant_create_vm_records_owning_org() {
    let app = app_with_two_orgs();

    let (status, body) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("acme-token"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    let vm_id = body["id"].as_u64().unwrap();

    // acme can read its own VM.
    let (s, _) = send_with(
        app.clone(),
        Method::GET,
        &format!("/v1/vms/{vm_id}"),
        None,
        Some("acme-token"),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // globex cannot.
    let (s, b) = send_with(
        app,
        Method::GET,
        &format!("/v1/vms/{vm_id}"),
        None,
        Some("globex-token"),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(b["error"]["code"], "not_found");
}

#[tokio::test]
async fn multi_tenant_list_vms_is_scoped_to_caller_org() {
    let app = app_with_two_orgs();

    // acme creates 2 VMs.
    for _ in 0..2 {
        let _ = send_with(
            app.clone(),
            Method::POST,
            "/v1/vms",
            Some(json!({})),
            Some("acme-token"),
        )
        .await;
    }
    // globex creates 1.
    let _ = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("globex-token"),
    )
    .await;

    let (_, acme_list) = send_with(
        app.clone(),
        Method::GET,
        "/v1/vms",
        None,
        Some("acme-token"),
    )
    .await;
    let (_, globex_list) = send_with(app, Method::GET, "/v1/vms", None, Some("globex-token")).await;

    assert_eq!(acme_list["vms"].as_array().unwrap().len(), 2);
    assert_eq!(globex_list["vms"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn multi_tenant_cross_org_destroy_is_forbidden() {
    let app = app_with_two_orgs();

    let (_, h) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("acme-token"),
    )
    .await;
    let vm_id = h["id"].as_u64().unwrap();

    let (status, body) = send_with(
        app,
        Method::DELETE,
        &format!("/v1/vms/{vm_id}"),
        None,
        Some("globex-token"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn multi_tenant_snapshot_inherits_creator_org() {
    let app = app_with_two_orgs();

    // acme: create + start + snapshot.
    let (_, h) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("acme-token"),
    )
    .await;
    let vm_id = h["id"].as_u64().unwrap();
    send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/start"),
        None,
        Some("acme-token"),
    )
    .await;
    let (_, snap) = send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/snapshot"),
        None,
        Some("acme-token"),
    )
    .await;
    let snap_id = snap["id"].as_u64().unwrap();

    // acme can fork; globex cannot.
    let (s, _) = send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap_id}/fork"),
        None,
        Some("acme-token"),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);

    let (s, b) = send_with(
        app,
        Method::POST,
        &format!("/v1/snapshots/{snap_id}/fork"),
        None,
        Some("globex-token"),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(b["error"]["code"], "not_found");
}

#[tokio::test]
async fn multi_tenant_list_keys_is_scoped_to_caller_org() {
    // Acme mints two runtime tokens, globex mints one. Each org's
    // `GET /v1/keys` must return only its own tokens. The caller's
    // bearer presented is the Admin env token, so `issue_key` passes
    // the role check.
    let tokens = ApiTokens::with_orgs([
        ("acme-admin", OrgId::new("acme")),
        ("globex-admin", OrgId::new("globex")),
    ]);
    let app = app_with_tokens(tokens);

    for _ in 0..2 {
        let (s, _) = send_with(
            app.clone(),
            Method::POST,
            "/v1/keys",
            Some(json!({})),
            Some("acme-admin"),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
    }
    let (s, _) = send_with(
        app.clone(),
        Method::POST,
        "/v1/keys",
        Some(json!({})),
        Some("globex-admin"),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);

    let (sa, body_a) = send_with(
        app.clone(),
        Method::GET,
        "/v1/keys",
        None,
        Some("acme-admin"),
    )
    .await;
    assert_eq!(sa, StatusCode::OK);
    assert_eq!(
        body_a["keys"].as_array().unwrap().len(),
        2,
        "acme sees own 2"
    );

    let (sg, body_g) = send_with(app, Method::GET, "/v1/keys", None, Some("globex-admin")).await;
    assert_eq!(sg, StatusCode::OK);
    assert_eq!(
        body_g["keys"].as_array().unwrap().len(),
        1,
        "globex sees own 1"
    );
}

#[tokio::test]
async fn multi_tenant_revoke_cross_org_key_is_404() {
    // Acme mints a runtime token; globex captures its id (somehow —
    // e.g. by reading a shared log) and tries to revoke. The handler
    // must return 404 `unknown_key`, matching an id that doesn't
    // exist, so globex cannot even confirm the id's existence.
    let tokens = ApiTokens::with_orgs([
        ("acme-admin", OrgId::new("acme")),
        ("globex-admin", OrgId::new("globex")),
    ]);
    let app = app_with_tokens(tokens);

    let (_, mint) = send_with(
        app.clone(),
        Method::POST,
        "/v1/keys",
        Some(json!({})),
        Some("acme-admin"),
    )
    .await;
    let acme_key_id = mint["id"].as_str().unwrap().to_owned();

    // Globex-admin tries to revoke acme's key id.
    let (s, body) = send_with(
        app.clone(),
        Method::DELETE,
        &format!("/v1/keys/{acme_key_id}"),
        None,
        Some("globex-admin"),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "got body {body:?}");
    assert_eq!(body["error"]["code"], "not_found");

    // Acme's token still works after the attempted revoke.
    let (s_list, body_list) =
        send_with(app, Method::GET, "/v1/keys", None, Some("acme-admin")).await;
    assert_eq!(s_list, StatusCode::OK);
    assert_eq!(body_list["keys"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn multi_tenant_cross_org_exec_is_forbidden() {
    // Acme creates and starts a VM; globex tries to exec in it.
    // Cross-org access to /v1/vms/:id/exec must be refused before
    // the hypervisor is touched.
    let app = app_with_two_orgs();

    let (_, h) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("acme-token"),
    )
    .await;
    let vm_id = h["id"].as_u64().unwrap();
    send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/start"),
        None,
        Some("acme-token"),
    )
    .await;

    let (s, body) = send_with(
        app,
        Method::POST,
        &format!("/v1/vms/{vm_id}/exec"),
        Some(json!({ "program": "echo", "args": ["pwn"] })),
        Some("globex-token"),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "got body {body:?}");
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn multi_tenant_cross_org_write_file_is_forbidden() {
    // Same shape for the write_file endpoint: a tenant with a VM id
    // from another org cannot push bytes into that VM's filesystem.
    let app = app_with_two_orgs();

    let (_, h) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("acme-token"),
    )
    .await;
    let vm_id = h["id"].as_u64().unwrap();
    send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/start"),
        None,
        Some("acme-token"),
    )
    .await;

    let (s, body) = send_with(
        app,
        Method::POST,
        &format!("/v1/vms/{vm_id}/files"),
        Some(json!({ "path": "/tmp/pwn", "content": "owned" })),
        Some("globex-token"),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "got body {body:?}");
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn multi_tenant_forked_vm_belongs_to_forker_org() {
    let app = app_with_two_orgs();

    // acme creates the snapshot.
    let (_, h) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("acme-token"),
    )
    .await;
    let vm_id = h["id"].as_u64().unwrap();
    send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/start"),
        None,
        Some("acme-token"),
    )
    .await;
    let (_, snap) = send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/snapshot"),
        None,
        Some("acme-token"),
    )
    .await;
    let snap_id = snap["id"].as_u64().unwrap();

    // acme forks → acme owns the child too.
    let (_, fork) = send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap_id}/fork"),
        None,
        Some("acme-token"),
    )
    .await;
    let forked_vm_id = fork["vm"]["id"].as_u64().unwrap();

    // globex can't touch it — G12 renders as 404 not 403.
    let (s, _) = send_with(
        app,
        Method::GET,
        &format!("/v1/vms/{forked_vm_id}"),
        None,
        Some("globex-token"),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

// ===================== POST /v1/sandbox/invoke ========================
//
// Single-endpoint action dispatch. Each test snapshots a running mock
// VM, then exercises the sandbox endpoint with `snapshot` in the body
// (the env-var fallback is covered by unit tests in the sandbox
// module — pulling NANOVM_SANDBOX_SNAPSHOT_ID into integration tests
// would race with the harness's other env tests).

async fn create_snapshot(app: Router) -> u64 {
    let id = create_running_vm(app.clone()).await;
    let (_, snap) = send(app, Method::POST, &format!("/v1/vms/{id}/snapshot"), None).await;
    snap["id"].as_u64().unwrap()
}

#[tokio::test]
async fn sandbox_invoke_execute_shell_returns_envelope() {
    let app = app();
    let snap = create_snapshot(app.clone()).await;

    let (status, body) = send(
        app,
        Method::POST,
        "/v1/sandbox/invoke",
        Some(json!({
            "snapshot": snap,
            "action": "execute_shell",
            "command": "echo hello-sandbox"
        })),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "got body {body:?}");
    assert_eq!(body["exit_code"], 0);
    assert!(
        body["stdout"].as_str().unwrap().contains("hello-sandbox"),
        "stdout was {:?}",
        body["stdout"]
    );
    // cold_start must be present and (for an unwarmed pool) true.
    assert_eq!(body["cold_start"], true);
    assert!(body["duration_ms"].is_u64());
}

#[tokio::test]
async fn sandbox_invoke_respects_fork_quota() {
    // Sandbox fork is as metered as /snapshots/:id/fork — otherwise a
    // tenant could bypass tier limits by preferring /sandbox/invoke.
    // The per-token bucket here has burst 1 and effectively no refill,
    // so the second call in the same tick must be throttled.
    use control_plane::ForkQuota;
    use std::sync::Arc as A;
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    let quota = A::new(ForkQuota::new(0.001, 1));
    let app = control_plane::router()
        .layer(Extension(Arc::new(ApiTokens::from_csv("alpha"))))
        .with_state(AppState::with_fork_quota(hv, quota));
    let snap = create_snapshot_as(app.clone(), "alpha").await;

    let (s1, _) = send_with(
        app.clone(),
        Method::POST,
        "/v1/sandbox/invoke",
        Some(json!({
            "snapshot": snap,
            "action": "execute_shell",
            "command": "true"
        })),
        Some("alpha"),
    )
    .await;
    assert_eq!(s1, StatusCode::OK);

    let (s2, body) = send_with(
        app,
        Method::POST,
        "/v1/sandbox/invoke",
        Some(json!({
            "snapshot": snap,
            "action": "execute_shell",
            "command": "true"
        })),
        Some("alpha"),
    )
    .await;
    assert_eq!(s2, StatusCode::TOO_MANY_REQUESTS, "got body {body:?}");
    assert_eq!(body["error"]["code"], "fork_quota_exceeded");
}

async fn create_snapshot_as(app: Router, bearer: &str) -> u64 {
    let (_, vm) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some(bearer),
    )
    .await;
    let vm_id = vm["id"].as_u64().unwrap();
    let _ = send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/start"),
        None,
        Some(bearer),
    )
    .await;
    let (_, snap) = send_with(
        app,
        Method::POST,
        &format!("/v1/vms/{vm_id}/snapshot"),
        None,
        Some(bearer),
    )
    .await;
    snap["id"].as_u64().unwrap()
}

#[tokio::test]
async fn sandbox_invoke_execute_shell_non_zero_exit_propagates() {
    let app = app();
    let snap = create_snapshot(app.clone()).await;

    let (status, body) = send(
        app,
        Method::POST,
        "/v1/sandbox/invoke",
        Some(json!({
            "snapshot": snap,
            "action": "execute_shell",
            "command": "exit 7"
        })),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "got body {body:?}");
    assert_eq!(body["exit_code"], 7);
}

#[tokio::test]
async fn sandbox_invoke_write_file_succeeds() {
    let app = app();
    let snap = create_snapshot(app.clone()).await;

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp
        .path()
        .join("sandbox.txt")
        .to_string_lossy()
        .into_owned();

    let (status, body) = send(
        app,
        Method::POST,
        "/v1/sandbox/invoke",
        Some(json!({
            "snapshot": snap,
            "action": "write_file",
            "path": path,
            "content": "hello"
        })),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "got body {body:?}");
    assert_eq!(body["exit_code"], 0);
    assert!(
        body["stdout"]
            .as_str()
            .unwrap()
            .starts_with("bytes_written="),
        "stdout was {:?}",
        body["stdout"]
    );
}

#[tokio::test]
async fn sandbox_invoke_rejects_when_snapshot_unset() {
    let app = app();

    // No `snapshot` in body, no env var set in this process.
    let (status, body) = send(
        app,
        Method::POST,
        "/v1/sandbox/invoke",
        Some(json!({
            "action": "execute_shell",
            "command": "true"
        })),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "got body {body:?}");
    assert_eq!(body["error"]["code"], "bad_request");
}

#[tokio::test]
async fn sandbox_invoke_unknown_snapshot_is_404() {
    let app = app();

    let (status, body) = send(
        app,
        Method::POST,
        "/v1/sandbox/invoke",
        Some(json!({
            "snapshot": 999999_u64,
            "action": "execute_shell",
            "command": "true"
        })),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "got body {body:?}");
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn sandbox_invoke_rejects_malformed_action() {
    let app = app();
    let snap = create_snapshot(app.clone()).await;

    let (status, body) = send(
        app,
        Method::POST,
        "/v1/sandbox/invoke",
        Some(json!({
            "snapshot": snap,
            "action": "rm_rf",
            "path": "/"
        })),
    )
    .await;

    // Tagged-union mismatch → axum's JsonRejection → 422 with a
    // structured error envelope (same shape as any other malformed
    // body in the API).
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "got body {body:?}"
    );
    assert_eq!(body["error"]["code"], "bad_request");
}

// ---- durable snapshot export/import ----------------------------------

fn app_with_fs_store(root: &std::path::Path) -> Router {
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    let store: Arc<dyn snapshot::SnapshotStore> = Arc::new(snapshot::FsSnapshotStore::new(root));
    router()
        .layer(Extension(Arc::new(ApiTokens::default())))
        .with_state(AppState::new(hv).with_snapshot_store(Some(store)))
}

#[tokio::test]
async fn export_then_import_round_trips_via_fs_store() {
    let root = std::env::temp_dir().join(format!(
        "rust-nano-vm-store-rt-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);

    let app = app_with_fs_store(&root);

    let snap = snapshot_a_fresh_vm(&app, None).await;

    let (status, body) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap}/export"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "got body {body:?}");
    assert_eq!(body["snapshot_id"], snap);
    assert!(
        body["uri"].as_str().unwrap().starts_with("file://"),
        "uri = {:?}",
        body["uri"]
    );
    // Files must actually be on disk under the store root.
    assert!(root
        .join(format!("snap-{snap}"))
        .join("manifest.json")
        .exists());

    let (status, body) = send(
        app.clone(),
        Method::POST,
        "/v1/snapshots/import",
        Some(json!({ "snapshot_id": snap })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "got body {body:?}");
    let imported_id = body["snapshot_id"].as_u64().unwrap();
    assert_ne!(imported_id, snap, "import must assign a fresh local id");
    assert!(body["source_uri"].as_str().unwrap().starts_with("file://"));

    // The imported snapshot is usable for fork/restore.
    let (status, body) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{imported_id}/restore"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "got body {body:?}");
    assert!(body["id"].is_u64());

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn export_without_store_returns_501() {
    let app = app(); // no SnapshotStore configured
    let snap = snapshot_a_fresh_vm(&app, None).await;

    let (status, body) = send(
        app,
        Method::POST,
        &format!("/v1/snapshots/{snap}/export"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "got body {body:?}");
    assert_eq!(body["error"]["code"], "storage_unsupported");
}

/// Two-org router with a shared FS-backed snapshot store and a
/// recovery journal. Lets a test act as "tenant A" and "tenant B"
/// against the same durable bucket, which is the shape the import
/// endpoint needs its cross-org gate to defend.
fn app_two_orgs_with_fs_store_and_recovery(
    root: &std::path::Path,
    state_path: &std::path::Path,
) -> Router {
    use control_plane::RecoveryStore;
    let tokens = ApiTokens::with_orgs([
        ("acme-token", OrgId::new("acme")),
        ("globex-token", OrgId::new("globex")),
    ]);
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    let store: Arc<dyn snapshot::SnapshotStore> = Arc::new(snapshot::FsSnapshotStore::new(root));
    let recovery = Arc::new(RecoveryStore::open(state_path).unwrap());
    router().layer(Extension(Arc::new(tokens))).with_state(
        AppState::new(hv)
            .with_snapshot_store(Some(store))
            .with_recovery_store(recovery),
    )
}

#[tokio::test]
async fn import_refuses_cross_org_durable_snapshot() {
    // Shared durable store + shared recovery journal. Tenant A
    // exports a snapshot whose RAM holds secrets; tenant B must
    // not be able to pull it by guessing or enumerating the id.
    let unique = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let root = std::env::temp_dir().join(format!("rust-nano-vm-cross-org-{unique}"));
    let state_dir = std::env::temp_dir().join(format!("rust-nano-vm-cross-org-rec-{unique}"));
    std::fs::create_dir_all(&state_dir).unwrap();
    let state_path = state_dir.join("recovery.json");
    let _ = std::fs::remove_dir_all(&root);

    let app = app_two_orgs_with_fs_store_and_recovery(&root, &state_path);

    // Acme creates and exports a snapshot. Acme holds a Developer
    // token (seeded via with_orgs, which defaults to Admin — fine).
    let snap = snapshot_a_fresh_vm(&app, Some("acme-token")).await;
    let (status, _) = send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap}/export"),
        Some(json!({})),
        Some("acme-token"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Globex now tries to adopt the same durable id. The handler
    // must refuse with the generic not-found envelope so the
    // existence of acme's snapshot is not leaked.
    let (status, body) = send_with(
        app.clone(),
        Method::POST,
        "/v1/snapshots/import",
        Some(json!({ "snapshot_id": snap })),
        Some("globex-token"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "got body {body:?}");
    // G12: cross-tenant lookups render as the generic 404 so the
    // existence of acme's snapshot is not leaked on the wire.
    assert_eq!(body["error"]["code"], "not_found");

    // Acme can still import its own snapshot — the gate is about
    // ownership, not about blocking the legitimate path.
    let (status, body) = send_with(
        app,
        Method::POST,
        "/v1/snapshots/import",
        Some(json!({ "snapshot_id": snap })),
        Some("acme-token"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "got body {body:?}");

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&state_dir);
}

#[tokio::test]
async fn import_missing_snapshot_returns_404() {
    let root = std::env::temp_dir().join(format!(
        "rust-nano-vm-store-miss-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let app = app_with_fs_store(&root);

    let (status, body) = send(
        app,
        Method::POST,
        "/v1/snapshots/import",
        Some(json!({ "snapshot_id": 999_999 })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "got body {body:?}");
    assert_eq!(body["error"]["code"], "not_found");

    let _ = std::fs::remove_dir_all(&root);
}

// ===================== per-org metering & /v1/usage/by-org ============

#[tokio::test]
async fn metrics_endpoint_exposes_per_org_fork_series() {
    let app = app_with_two_orgs();

    let (_, vh) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("acme-token"),
    )
    .await;
    let vm = vh["id"].as_u64().unwrap();
    send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm}/start"),
        None,
        Some("acme-token"),
    )
    .await;
    let (_, sh) = send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm}/snapshot"),
        None,
        Some("acme-token"),
    )
    .await;
    let snap = sh["id"].as_u64().unwrap();
    for _ in 0..2 {
        send_with(
            app.clone(),
            Method::POST,
            &format!("/v1/snapshots/{snap}/fork"),
            None,
            Some("acme-token"),
        )
        .await;
    }

    let (status, body) = send(app, Method::GET, "/metrics", None).await;
    assert_eq!(status, StatusCode::OK);
    let text = body.as_str().unwrap_or_default();
    assert!(
        text.contains("nanovm_forks_total_by_org{org=\"acme\"} 2"),
        "expected per-org series in /metrics; got:\n{text}"
    );
    assert!(text.contains("nanovm_fork_latency_ms_sum_by_org{org=\"acme\"}"));
}

#[tokio::test]
async fn usage_by_org_returns_callers_own_org_by_default() {
    let app = app_with_two_orgs();

    let (_, vh) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("acme-token"),
    )
    .await;
    let vm = vh["id"].as_u64().unwrap();
    send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm}/start"),
        None,
        Some("acme-token"),
    )
    .await;
    let (_, sh) = send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm}/snapshot"),
        None,
        Some("acme-token"),
    )
    .await;
    let snap = sh["id"].as_u64().unwrap();
    send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap}/fork"),
        None,
        Some("acme-token"),
    )
    .await;

    let (status, body) = send_with(
        app.clone(),
        Method::GET,
        "/v1/usage/by-org",
        None,
        Some("acme-token"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let orgs = body["orgs"].as_array().unwrap();
    assert_eq!(orgs.len(), 1);
    assert_eq!(orgs[0]["org_id"], "acme");
    assert_eq!(orgs[0]["fork_count"], 1);

    let (_, body) = send_with(
        app,
        Method::GET,
        "/v1/usage/by-org",
        None,
        Some("globex-token"),
    )
    .await;
    assert_eq!(body["orgs"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn usage_by_org_all_view_is_operator_scoped() {
    // Auth-disabled router → caller is the default-org (operator surface).
    let app = app();
    let (_, vh) = send(app.clone(), Method::POST, "/v1/vms", Some(json!({}))).await;
    let vm = vh["id"].as_u64().unwrap();
    send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm}/start"),
        None,
    )
    .await;
    let (_, sh) = send(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm}/snapshot"),
        None,
    )
    .await;
    let snap = sh["id"].as_u64().unwrap();
    send(
        app.clone(),
        Method::POST,
        &format!("/v1/snapshots/{snap}/fork"),
        None,
    )
    .await;

    let (status, body) = send(app, Method::GET, "/v1/usage/by-org?all=true", None).await;
    assert_eq!(status, StatusCode::OK);
    let orgs = body["orgs"].as_array().unwrap();
    assert!(!orgs.is_empty());
    assert_eq!(orgs[0]["org_id"], "default");
}

// ----- /v1/keys self-serve API key issuance ------------------------------------

/// Helper: build a router whose token set is shared with the test so it
/// can mint runtime keys against the SAME store the middleware reads.
/// Returns `(app, tokens)`. Use `tokens.org_for(...)` to peek under the
/// hood (only used to confirm a freshly issued token authenticates).
fn app_with_shared_tokens(tokens: Arc<ApiTokens>) -> Router {
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    router()
        .layer(Extension(tokens))
        .with_state(AppState::new(hv))
}

#[tokio::test]
async fn keys_post_issues_a_usable_bearer_for_callers_org() {
    // Two bootstrap env tokens, one per org. Both can call /v1/keys.
    let tokens = Arc::new(ApiTokens::from_csv(
        "acme:acme-bootstrap,globex:globex-bootstrap",
    ));
    let app = app_with_shared_tokens(Arc::clone(&tokens));

    let (status, body) = send_with(
        app.clone(),
        Method::POST,
        "/v1/keys",
        None,
        Some("acme-bootstrap"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let new_token = body["token"].as_str().unwrap().to_owned();
    let new_id = body["id"].as_str().unwrap();
    assert_eq!(body["org"], "acme");
    assert!(body["created_at"].as_str().is_some());
    assert!(new_token.starts_with("nv_"));
    assert!(new_id.starts_with("nvk_"));

    // The new token authenticates against the same router.
    let (status, _body) = send_with(app, Method::GET, "/v1/vms", None, Some(&new_token)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn keys_get_lists_only_callers_org_runtime_keys() {
    let tokens = Arc::new(ApiTokens::from_csv("acme:acme-bs,globex:globex-bs"));
    let app = app_with_shared_tokens(Arc::clone(&tokens));

    // Issue two keys for acme and one for globex.
    let (s, _) = send_with(app.clone(), Method::POST, "/v1/keys", None, Some("acme-bs")).await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, _) = send_with(app.clone(), Method::POST, "/v1/keys", None, Some("acme-bs")).await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, gx_issue) = send_with(
        app.clone(),
        Method::POST,
        "/v1/keys",
        None,
        Some("globex-bs"),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let gx_id = gx_issue["id"].as_str().unwrap().to_owned();

    // acme sees exactly its 2 runtime keys, never globex's, never the
    // env bootstrap token.
    let (status, body) =
        send_with(app.clone(), Method::GET, "/v1/keys", None, Some("acme-bs")).await;
    assert_eq!(status, StatusCode::OK);
    let acme_keys = body["keys"].as_array().unwrap();
    assert_eq!(acme_keys.len(), 2);
    for k in acme_keys {
        assert_eq!(k["org"], "acme");
        assert!(k["id"].as_str().unwrap().starts_with("nvk_"));
        // Plaintext token MUST NOT appear in the list payload.
        assert!(k.get("token").is_none());
    }

    // globex sees only its single key.
    let (_, body) = send_with(app, Method::GET, "/v1/keys", None, Some("globex-bs")).await;
    let gx_keys = body["keys"].as_array().unwrap();
    assert_eq!(gx_keys.len(), 1);
    assert_eq!(gx_keys[0]["id"], gx_id);
}

#[tokio::test]
async fn keys_delete_revokes_runtime_token_and_subsequent_use_401s() {
    let tokens = Arc::new(ApiTokens::from_csv("acme:bs"));
    let app = app_with_shared_tokens(Arc::clone(&tokens));

    // Issue, then revoke, then assert the revoked token is rejected.
    let (_, issued) = send_with(app.clone(), Method::POST, "/v1/keys", None, Some("bs")).await;
    let token = issued["token"].as_str().unwrap().to_owned();
    let id = issued["id"].as_str().unwrap().to_owned();

    // Sanity: token works before revoke.
    let (status, _) = send_with(app.clone(), Method::GET, "/v1/vms", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK);

    // Revoke by id.
    let (status, _) = send_with(
        app.clone(),
        Method::DELETE,
        &format!("/v1/keys/{id}"),
        None,
        Some("bs"),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Now the issued token is no longer accepted.
    let (status, body) = send_with(app, Method::GET, "/v1/vms", None, Some(&token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
}

#[tokio::test]
async fn keys_delete_other_orgs_id_returns_404() {
    let tokens = Arc::new(ApiTokens::from_csv("acme:acme-bs,globex:globex-bs"));
    let app = app_with_shared_tokens(Arc::clone(&tokens));

    // acme issues a key; globex tries to revoke it.
    let (_, issued) = send_with(app.clone(), Method::POST, "/v1/keys", None, Some("acme-bs")).await;
    let acme_id = issued["id"].as_str().unwrap();
    let acme_token = issued["token"].as_str().unwrap().to_owned();

    let (status, body) = send_with(
        app.clone(),
        Method::DELETE,
        &format!("/v1/keys/{acme_id}"),
        None,
        Some("globex-bs"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");

    // acme's token still works.
    let (status, _) = send_with(app, Method::GET, "/v1/vms", None, Some(&acme_token)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn keys_delete_unknown_id_returns_404() {
    let tokens = Arc::new(ApiTokens::from_csv("acme:bs"));
    let app = app_with_shared_tokens(tokens);
    let (status, body) = send_with(
        app,
        Method::DELETE,
        "/v1/keys/nvk_does-not-exist",
        None,
        Some("bs"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn keys_endpoints_require_auth() {
    let tokens = Arc::new(ApiTokens::from_csv("acme:bs"));
    let app = app_with_shared_tokens(tokens);
    let (status, _) = send(app.clone(), Method::POST, "/v1/keys", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(app.clone(), Method::GET, "/v1/keys", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(app, Method::DELETE, "/v1/keys/nvk_anything", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ----- Cross-org isolation: sibling handlers (sandbox / exec-stream) ----------
//
// PR-A2 wired OrgId checks into the main `/v1/vms/:id/*` and
// `/v1/snapshots/:id/*` handlers, but sandbox-invoke and
// exec-stream still went straight to the backend without checking
// the ownership map. These tests cover the follow-up sweep.

#[tokio::test]
async fn sandbox_invoke_rejects_cross_org_snapshot() {
    let tokens = Arc::new(ApiTokens::from_csv("acme:acme-tok,globex:globex-tok"));
    let app = app_with_shared_tokens(tokens);

    // acme creates a snapshot...
    let (_, vm) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("acme-tok"),
    )
    .await;
    let vm_id = vm["id"].as_u64().unwrap();
    send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/start"),
        None,
        Some("acme-tok"),
    )
    .await;
    let (_, snap) = send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/snapshot"),
        None,
        Some("acme-tok"),
    )
    .await;
    let snap_id = snap["id"].as_u64().unwrap();

    // ...globex tries to sandbox-fork from it.
    let (status, body) = send_with(
        app,
        Method::POST,
        "/v1/sandbox/invoke",
        Some(json!({
            "snapshot": snap_id,
            "action": "execute_shell",
            "command": "echo hi"
        })),
        Some("globex-tok"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn exec_stream_rejects_cross_org_vm() {
    let tokens = Arc::new(ApiTokens::from_csv("acme:acme-tok,globex:globex-tok"));
    let app = app_with_shared_tokens(tokens);

    // acme owns the VM.
    let (_, vm) = send_with(
        app.clone(),
        Method::POST,
        "/v1/vms",
        Some(json!({})),
        Some("acme-tok"),
    )
    .await;
    let vm_id = vm["id"].as_u64().unwrap();
    send_with(
        app.clone(),
        Method::POST,
        &format!("/v1/vms/{vm_id}/start"),
        None,
        Some("acme-tok"),
    )
    .await;

    // globex tries to attach an SSE exec stream to it.
    let (status, body) = send_with(
        app,
        Method::POST,
        &format!("/v1/vms/{vm_id}/exec/stream"),
        Some(json!({"program": "echo", "args": ["hi"]})),
        Some("globex-tok"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}

// -------- CORS -----------------------------------------------------

#[tokio::test]
async fn cors_default_is_off_no_allow_origin_header() {
    // This test asserts the "opt-in" posture: an operator who does
    // nothing gets no CORS behavior. That claim only holds when
    // NANOVM_CORS_ORIGIN is unset in the process env — which is
    // normal for CI + `cargo test` but NOT guaranteed on a
    // contributor's shell (or a CI matrix that injects it). Skip
    // rather than false-fail when the env is polluted.
    if std::env::var("NANOVM_CORS_ORIGIN")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .is_some()
    {
        eprintln!(
            "skipping cors_default_is_off_no_allow_origin_header: \
             NANOVM_CORS_ORIGIN is set in this shell"
        );
        return;
    }
    let app = app();
    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/healthz")
        .header("origin", "https://evil.example")
        .header("access-control-request-method", "GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert!(
        resp.headers().get("access-control-allow-origin").is_none(),
        "CORS must be off by default"
    );
}

#[tokio::test]
async fn cors_layer_with_wildcard_echoes_any_origin() {
    // Build a router with an explicit wildcard-CORS layer via the
    // `cors_layer_from` helper (bypasses env). Confirm a preflight
    // gets the wildcard.
    use control_plane::cors_layer_from;
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    let app = router()
        .layer(Extension(Arc::new(ApiTokens::default())))
        .with_state(AppState::new(hv))
        .layer(cors_layer_from("*"));
    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/healthz")
        .header("origin", "https://any.example")
        .header("access-control-request-method", "GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let allow = resp
        .headers()
        .get("access-control-allow-origin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert_eq!(allow, "*", "wildcard config should emit `*`");
}

#[tokio::test]
async fn cors_layer_with_explicit_origin_defaults_to_no_credentials() {
    // Default (env-off) behaviour: an explicit origin list must not
    // emit `Access-Control-Allow-Credentials: true`. The API uses
    // the `Authorization` header, not cookies, and adding the flag
    // widens the attack surface for any browser extension or XSS
    // on an allow-listed origin. The opt-in form
    // (`cors_layer_from_with_credentials(…, true)`) still emits it.
    use control_plane::{cors_layer_from, cors_layer_from_with_credentials};
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());

    let app = router()
        .layer(Extension(Arc::new(ApiTokens::default())))
        .with_state(AppState::new(hv.clone()))
        .layer(cors_layer_from("https://app.nanovm.app"));
    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/healthz")
        .header("origin", "https://app.nanovm.app")
        .header("access-control-request-method", "GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert!(
        resp.headers()
            .get("access-control-allow-credentials")
            .is_none(),
        "default CORS must NOT emit Allow-Credentials"
    );

    let app = router()
        .layer(Extension(Arc::new(ApiTokens::default())))
        .with_state(AppState::new(hv))
        .layer(cors_layer_from_with_credentials(
            "https://app.nanovm.app",
            true,
        ));
    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/healthz")
        .header("origin", "https://app.nanovm.app")
        .header("access-control-request-method", "GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(
        resp.headers()
            .get("access-control-allow-credentials")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
        "true",
        "opt-in form must emit Allow-Credentials"
    );
}

#[tokio::test]
async fn cors_layer_with_explicit_origin_echoes_that_origin_only() {
    use control_plane::cors_layer_from;
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    let app = router()
        .layer(Extension(Arc::new(ApiTokens::default())))
        .with_state(AppState::new(hv))
        .layer(cors_layer_from("https://app.nanovm.app"));
    // Allowed origin — preflight succeeds with echoed value.
    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/healthz")
        .header("origin", "https://app.nanovm.app")
        .header("access-control-request-method", "GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        resp.headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
        "https://app.nanovm.app"
    );
    // Different origin — layer must NOT emit an
    // Access-Control-Allow-Origin, so the browser blocks the request.
    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/healthz")
        .header("origin", "https://evil.example")
        .header("access-control-request-method", "GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert!(
        resp.headers().get("access-control-allow-origin").is_none(),
        "non-listed origin must NOT be echoed"
    );
}

// ---- G13: admin rate limit ------------------------------------------------

/// Build a router with a tight admin-rate-limit bucket so the test can
/// exhaust it in a handful of requests without waiting a wall-clock
/// second.
fn app_with_tight_admin_rate_limit(tokens: ApiTokens, rps: f64, burst: u32) -> Router {
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    let state = AppState::new(hv)
        .with_admin_rate_limit(Arc::new(control_plane::AdminRateLimit::new(rps, burst)));
    router()
        .layer(Extension(Arc::new(tokens)))
        .with_state(state)
}

#[tokio::test]
async fn admin_rate_limit_caps_burst_of_key_issuance() {
    // G13: a leaked admin bearer must not be able to mint runtime
    // tokens at line rate. A bucket of (0.01 rps, burst 2) lets the
    // first two POSTs through; the third hits 429.
    let tokens = ApiTokens::from_csv("acme:acme-bs");
    let app = app_with_tight_admin_rate_limit(tokens, 0.01, 2);

    let (s, _) = send_with(app.clone(), Method::POST, "/v1/keys", None, Some("acme-bs")).await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, _) = send_with(app.clone(), Method::POST, "/v1/keys", None, Some("acme-bs")).await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, body, headers) =
        send_with_headers(app, Method::POST, "/v1/keys", None, Some("acme-bs")).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
    let delay = headers["retry-after"]
        .to_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!((1..=100).contains(&delay));
    assert_eq!(body["error"]["code"], "admin_rate_limited");
}

#[tokio::test]
async fn admin_rate_limit_is_per_org_not_shared() {
    // G13: one org exhausting its admin bucket must not block another.
    let tokens = ApiTokens::from_csv("acme:acme-bs,globex:globex-bs");
    let app = app_with_tight_admin_rate_limit(tokens, 0.01, 1);

    let (s, _) = send_with(app.clone(), Method::POST, "/v1/keys", None, Some("acme-bs")).await;
    assert_eq!(s, StatusCode::CREATED);
    // acme is empty now.
    let (s, _) = send_with(app.clone(), Method::POST, "/v1/keys", None, Some("acme-bs")).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
    // globex is still full.
    let (s, _) = send_with(app, Method::POST, "/v1/keys", None, Some("globex-bs")).await;
    assert_eq!(s, StatusCode::CREATED);
}

#[tokio::test]
async fn admin_rate_limit_also_covers_delete_key() {
    // G13: revokes share the bucket so an attacker can't issue+revoke
    // in a loop to drain the audit log without hitting the rate cap.
    let tokens = ApiTokens::from_csv("acme:acme-bs");
    let app = app_with_tight_admin_rate_limit(tokens, 0.01, 1);

    // Burn the single token with an issue.
    let (s, _) = send_with(app.clone(), Method::POST, "/v1/keys", None, Some("acme-bs")).await;
    assert_eq!(s, StatusCode::CREATED);
    // Delete now also 429s even though it targets a (bogus) id.
    let (s, body) = send_with(
        app,
        Method::DELETE,
        "/v1/keys/nvk_bogus",
        None,
        Some("acme-bs"),
    )
    .await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"]["code"], "admin_rate_limited");
}
