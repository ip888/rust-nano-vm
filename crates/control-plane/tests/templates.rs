//! Integration tests for the sandbox template registry wired into
//! the control plane.
//!
//! Covers the tenancy contract (`org`-scoped templates are invisible
//! to every other org — surfaces as 404, never 403), the explicit
//! resolver precedence (`kernel`/`rootfs` on the request still wins
//! over the template), and the no-registry fall-through (missing
//! `NANOVM_TEMPLATES_PATH` → every `template` resolves to 404).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::Extension;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use control_plane::{router, ApiTokens, AppState};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use templates::{Template, TemplateRegistry, TemplateVisibility};
use tower::ServiceExt;
use vm_mock::MockHypervisor;

fn pub_template(name: &str) -> Template {
    Template {
        name: name.into(),
        description: format!("test template {name}"),
        visibility: TemplateVisibility::Public,
        owner_org: None,
        kernel: PathBuf::from(format!("/img/{name}/vmlinux")),
        kernel_sha256: None,
        rootfs: PathBuf::from(format!("/img/{name}/rootfs.ext4")),
        rootfs_sha256: None,
        rootfs_kind: templates::RootfsKind::Block,
        cmdline: format!("console=ttyS0 template={name}"),
        default_vcpus: None,
        default_memory_mib: None,
        base_snapshot_id: None,
        labels: BTreeMap::new(),
    }
}

fn org_template(name: &str, owner: &str) -> Template {
    Template {
        visibility: TemplateVisibility::Org,
        owner_org: Some(owner.into()),
        ..pub_template(name)
    }
}

fn app_with_registry(reg: Option<Arc<TemplateRegistry>>) -> Router {
    let tokens =
        ApiTokens::from_csv("orgA:tok-a@developer,orgB:tok-b@developer,orgA:admin-a@admin");
    let hv: Arc<dyn vm_core::Hypervisor> = Arc::new(MockHypervisor::new());
    router()
        .layer(Extension(Arc::new(tokens)))
        .with_state(AppState::new(hv).with_templates(reg))
}

async fn send(
    app: Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    bearer: &str,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {bearer}"));
    let req = match body {
        Some(v) => {
            builder = builder.header("content-type", "application/json");
            builder
                .body(Body::from(serde_json::to_vec(&v).unwrap()))
                .unwrap()
        }
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, json)
}

// ---- GET /v1/templates ----------------------------------------------------

#[tokio::test]
async fn list_hides_other_orgs_templates() {
    let reg = Arc::new(
        TemplateRegistry::from_templates(vec![
            pub_template("alpine-base"),
            org_template("secret-a", "orgA"),
            org_template("secret-b", "orgB"),
        ])
        .unwrap(),
    );
    let app = app_with_registry(Some(reg));

    let (status, body) = send(app, Method::GET, "/v1/templates", None, "tok-a").await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<String> = body["templates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    // orgA sees public + its own; never orgB's.
    assert_eq!(names, vec!["alpine-base", "secret-a"]);
}

#[tokio::test]
async fn list_empty_when_no_registry() {
    let app = app_with_registry(None);
    let (status, body) = send(app, Method::GET, "/v1/templates", None, "tok-a").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["templates"].as_array().unwrap().len(), 0);
}

// ---- GET /v1/templates/:name ---------------------------------------------

#[tokio::test]
async fn get_other_orgs_template_returns_404_not_403() {
    let reg =
        Arc::new(TemplateRegistry::from_templates(vec![org_template("secret-a", "orgA")]).unwrap());
    let app = app_with_registry(Some(reg));

    // orgB probes orgA's template — must be 404, never 403, so it
    // cannot tell "exists but forbidden" from "does not exist".
    let (status, body) = send(app, Method::GET, "/v1/templates/secret-a", None, "tok-b").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"].as_str(), Some("template_not_found"));
}

#[tokio::test]
async fn get_own_org_template_returns_200() {
    let reg =
        Arc::new(TemplateRegistry::from_templates(vec![org_template("secret-a", "orgA")]).unwrap());
    let app = app_with_registry(Some(reg));

    let (status, body) = send(app, Method::GET, "/v1/templates/secret-a", None, "tok-a").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"].as_str(), Some("secret-a"));
    assert_eq!(body["visibility"].as_str(), Some("org"));
}

// ---- POST /v1/vms (template resolution on create) ------------------------

#[tokio::test]
async fn create_vm_with_other_orgs_template_returns_404() {
    let reg =
        Arc::new(TemplateRegistry::from_templates(vec![org_template("secret-a", "orgA")]).unwrap());
    let app = app_with_registry(Some(reg));

    let (status, body) = send(
        app,
        Method::POST,
        "/v1/vms",
        Some(json!({ "template": "secret-a" })),
        "tok-b",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"].as_str(), Some("template_not_found"));
}

#[tokio::test]
async fn create_vm_with_unknown_template_returns_404() {
    let reg =
        Arc::new(TemplateRegistry::from_templates(vec![pub_template("alpine-base")]).unwrap());
    let app = app_with_registry(Some(reg));

    let (status, body) = send(
        app,
        Method::POST,
        "/v1/vms",
        Some(json!({ "template": "does-not-exist" })),
        "tok-a",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"].as_str(), Some("template_not_found"));
}

#[tokio::test]
async fn create_vm_with_template_and_no_registry_returns_404() {
    let app = app_with_registry(None);
    let (status, body) = send(
        app,
        Method::POST,
        "/v1/vms",
        Some(json!({ "template": "alpine-base" })),
        "tok-a",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"].as_str(), Some("template_not_found"));
}

#[tokio::test]
async fn create_vm_with_public_template_succeeds() {
    let reg =
        Arc::new(TemplateRegistry::from_templates(vec![pub_template("alpine-base")]).unwrap());
    let app = app_with_registry(Some(reg));

    // MockHypervisor accepts any VmConfig; the handler returning
    // `201 Created` tells us the template resolved and dispatch ran.
    let (status, _) = send(
        app,
        Method::POST,
        "/v1/vms",
        Some(json!({ "template": "alpine-base" })),
        "tok-a",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn request_kernel_overrides_template() {
    // The explicit `kernel`/`rootfs` on the request still wins over
    // the template — that's the documented precedence ("explicit
    // override") in the design.
    let reg =
        Arc::new(TemplateRegistry::from_templates(vec![pub_template("alpine-base")]).unwrap());
    let app = app_with_registry(Some(reg));

    let (status, _) = send(
        app,
        Method::POST,
        "/v1/vms",
        Some(json!({
            "template": "alpine-base",
            "kernel": "/custom/vmlinux",
            "rootfs": "/custom/rootfs.ext4",
        })),
        "tok-a",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn initramfs_is_selected_only_by_the_visible_template() {
    let mut t = org_template("catalogue", "orgA");
    t.rootfs_kind = templates::RootfsKind::Initramfs;
    let app = app_with_registry(Some(Arc::new(
        TemplateRegistry::from_templates(vec![t]).unwrap(),
    )));
    let (_, view) = send(
        app.clone(),
        Method::GET,
        "/v1/templates/catalogue",
        None,
        "tok-a",
    )
    .await;
    assert_eq!(view["rootfs_kind"], "initramfs");
    for field in ["kernel", "rootfs", "snapshot_dir", "cmdline"] {
        let req = json!({"template":"catalogue", (field):"override"});
        for (token, expected) in [
            ("tok-a", StatusCode::BAD_REQUEST),
            ("tok-b", StatusCode::NOT_FOUND),
        ] {
            let (status, _) = send(
                app.clone(),
                Method::POST,
                "/v1/vms",
                Some(req.clone()),
                token,
            )
            .await;
            assert_eq!(status, expected);
        }
    }
    let (status, _) = send(
        app,
        Method::POST,
        "/v1/vms",
        Some(json!({"template":"catalogue"})),
        "tok-a",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn openapi_describes_the_visible_template_responses() {
    let mut hooked = org_template("java", "orgA");
    hooked.rootfs_kind = templates::RootfsKind::HookedInitramfs;
    hooked.default_vcpus = Some(2);
    hooked.default_memory_mib = Some(2048);
    hooked.base_snapshot_id = Some(9);
    hooked.labels.insert("lang".into(), "java".into());
    let registry = TemplateRegistry::from_templates(vec![pub_template("base"), hooked]).unwrap();
    let app = app_with_registry(Some(Arc::new(registry)));
    let spec = control_plane::openapi_spec();
    let paths = &spec["paths"];
    let schemas = &spec["components"]["schemas"];
    for (path, schema) in [
        ("/v1/templates", "TemplateListResponse"),
        ("/v1/templates/{name}", "TemplateView"),
    ] {
        let operation = &paths[path]["get"];
        assert_eq!(operation["security"], json!([{"BearerAuth": []}]));
        assert_eq!(
            operation["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            format!("#/components/schemas/{schema}")
        );
    }
    assert!(paths["/v1/templates/{name}"]["get"]["responses"]["404"].is_object());
    assert_eq!(
        schemas["TemplateListResponse"]["properties"]["templates"]["items"]["$ref"],
        "#/components/schemas/TemplateView"
    );
    let schema = &schemas["TemplateView"];
    let properties = schema["properties"].as_object().unwrap();
    let (status, list) = send(app, Method::GET, "/v1/templates", None, "tok-a").await;
    assert_eq!(status, StatusCode::OK);
    let rows = list["templates"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        for field in schema["required"].as_array().unwrap() {
            assert!(row.get(field.as_str().unwrap()).is_some());
        }
        for field in ["visibility", "rootfs_kind"] {
            assert!(properties[field]["enum"]
                .as_array()
                .unwrap()
                .contains(&row[field]));
        }
        assert!(row
            .as_object()
            .unwrap()
            .keys()
            .all(|k| properties.contains_key(k)));
    }
    assert!(properties
        .keys()
        .all(|k| rows.iter().any(|v| v.get(k).is_some())));
}
