//! Guards `deploy/templates/templates.sample.json` — the one-entry
//! starter registry shipped in-tree for operators to copy — so a
//! typo in that file is a loud CI failure instead of a confusing
//! control-plane startup refusal in production.
//!
//! The test runs without touching the filesystem (hashes are checked
//! only when `verify_images` is called with a real path), so it is
//! KVM-free and portable.

use std::path::PathBuf;

#[test]
fn sample_registry_parses_and_validates() {
    // `CARGO_MANIFEST_DIR` is the `crates/templates/` directory at
    // test time; two `..` lift us to the workspace root.
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("deploy")
        .join("templates")
        .join("templates.sample.json");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let reg = templates::TemplateRegistry::from_json_bytes(&bytes)
        .unwrap_or_else(|e| panic!("parse sample registry: {e}"));
    let entries = reg.list_for(None);
    assert!(!entries.is_empty(), "sample registry must ship ≥1 template");
    // alpine-base is the stable sanity-check entry — keep this
    // invariant so operators have one known-good name to try.
    assert!(
        entries.iter().any(|t| t.name == "alpine-base"),
        "sample registry must still ship an 'alpine-base' entry"
    );
    // Every shipped sample is public (no `owner_org`) — an operator
    // copying the file should not be scoped to an org by accident.
    for t in &entries {
        assert_eq!(
            t.visibility,
            templates::TemplateVisibility::Public,
            "sample template '{}' must be public",
            t.name
        );
        assert!(
            t.owner_org.is_none(),
            "sample template '{}' must not carry owner_org",
            t.name
        );
    }
}
