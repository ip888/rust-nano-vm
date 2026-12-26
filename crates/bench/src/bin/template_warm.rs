//! `nanovm-template-warm` — produces a **warm snapshot** for a
//! sandbox template, off-line, by driving a running control plane
//! over HTTP.
//!
//! The warm-snapshot story in `docs/templates.md` has operators run
//! this tool on a host with `/dev/kvm` to:
//!
//! 1. Launch a cold boot of a template (`POST /v1/vms
//!    {"template": "<name>"}`), already wired in by
//!    [PR #409](https://github.com/ip888/rust-nano-vm/pull/409).
//! 2. Wait for the agent to reach readiness.
//! 3. Snapshot the VM (`POST /v1/vms/:id/snapshot`).
//! 4. Optionally export the snapshot to the configured durable
//!    `SnapshotStore` (`POST /v1/snapshots/:id/export`).
//! 5. Emit a JSON **template warm pointer** — `template-<name>-warm.json`
//!    — that an operator can paste into their `templates.json` under
//!    a new entry whose `name` is `<name>-warm` and whose
//!    `base_snapshot_id` is the id this tool returned.
//!
//! This binary drives the control plane over HTTP — it does not
//! need `/dev/kvm` in its own process, only in the control plane
//! it talks to. So it builds in CI without the `kvm` feature.
//!
//! See `docs/templates.md` § "Warm templates" for the surrounding
//! design.

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use reqwest::blocking::Client;
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Parser, Debug)]
#[command(
    name = "nanovm-template-warm",
    version,
    about = "Build a warm snapshot for a sandbox template",
    long_about = None,
)]
struct Args {
    /// Base URL of the `nanovm-control-plane` server to drive.
    #[arg(long, default_value = "http://127.0.0.1:8080", env = "NANOVM_SERVER")]
    server: String,

    /// Bearer token for the server (required when
    /// `NANOVM_API_TOKENS` is set on the control plane).
    #[arg(long, env = "NANOVM_TOKEN")]
    token: Option<String>,

    /// Template to warm. Must already exist in the server's registry.
    #[arg(long)]
    template: String,

    /// How long to wait for the VM to transition from `Created` to
    /// `Running` before giving up.
    #[arg(long, default_value_t = 30)]
    ready_timeout_secs: u64,

    /// How long to wait after `Running` for the agent to settle
    /// before snapshotting. Lets JIT warmup / preloaded imports land
    /// in the memory image.
    #[arg(long, default_value_t = 3)]
    settle_secs: u64,

    /// If set, also export the snapshot to the configured
    /// `SnapshotStore`. Fails with a message if the server has no
    /// store configured.
    #[arg(long)]
    export: bool,

    /// Path to write the JSON pointer to (default:
    /// `template-<template>-warm.json` in the current directory).
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Serialize)]
struct WarmPointer {
    template: String,
    source_vm_id: u64,
    snapshot_id: u64,
    snapshot_display: String,
    exported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    server: Option<String>,
    suggested_template_entry: Value,
}

fn main() {
    let args = Args::parse();
    if let Err(e) = run(args) {
        eprintln!("nanovm-template-warm: {e:#}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> Result<()> {
    let client = Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .context("build HTTP client")?;

    let out = args
        .out
        .clone()
        .unwrap_or_else(|| PathBuf::from(format!("template-{}-warm.json", args.template)));

    eprintln!("==> creating VM from template '{}'", args.template);
    let create: Value = post_json(
        &client,
        &args,
        "/v1/vms",
        Some(json!({ "template": args.template })),
    )?;
    let vm_id = create["id"]
        .as_u64()
        .ok_or_else(|| anyhow!("create_vm response missing numeric `id`: {create}"))?;
    let vm_display = create["display"].as_str().unwrap_or("vm-?").to_owned();
    eprintln!("   {vm_display} (id={vm_id})");

    wait_for_running(&client, &args, vm_id)?;

    eprintln!("==> settling for {}s", args.settle_secs);
    thread::sleep(Duration::from_secs(args.settle_secs));

    eprintln!("==> snapshotting {vm_display}");
    let snap: Value = post_json(
        &client,
        &args,
        &format!("/v1/vms/{vm_id}/snapshot"),
        Some(json!({})),
    )?;
    let snap_id = snap["id"]
        .as_u64()
        .ok_or_else(|| anyhow!("snapshot response missing numeric `id`: {snap}"))?;
    let snap_display = snap["display"].as_str().unwrap_or("snap-?").to_owned();
    eprintln!("   {snap_display} (id={snap_id})");

    let exported = if args.export {
        eprintln!("==> exporting snapshot to durable store");
        match post_json(
            &client,
            &args,
            &format!("/v1/snapshots/{snap_id}/export"),
            None,
        ) {
            Ok(_) => {
                eprintln!("   exported");
                true
            }
            Err(e) => {
                eprintln!("   export failed: {e}");
                return Err(e.context("export snapshot"));
            }
        }
    } else {
        false
    };

    let pointer = WarmPointer {
        template: args.template.clone(),
        source_vm_id: vm_id,
        snapshot_id: snap_id,
        snapshot_display: snap_display.clone(),
        exported,
        server: Some(args.server.clone()),
        suggested_template_entry: json!({
            "name": format!("{}-warm", args.template),
            "description": format!("Warm (forked) {}. Base snapshot {}.", args.template, snap_display),
            "visibility": "public",
            "kernel": "<same as the base template>",
            "rootfs": "<same as the base template>",
            "cmdline": "<same as the base template>",
            "base_snapshot_id": snap_id,
            "labels": { "warm": "true", "base": args.template.clone() }
        }),
    };
    let bytes = serde_json::to_vec_pretty(&pointer).context("serialize warm pointer")?;
    let mut f = fs::File::create(&out).with_context(|| format!("create {}", out.display()))?;
    f.write_all(&bytes).context("write pointer")?;
    f.write_all(b"\n").context("write trailing newline")?;
    eprintln!("==> wrote {}", out.display());

    // Best-effort cleanup of the source VM. Snapshot survives.
    if let Err(e) = send(
        &client,
        &args,
        reqwest::Method::DELETE,
        &format!("/v1/vms/{vm_id}"),
        None,
    ) {
        eprintln!("==> warning: failed to destroy {vm_display}: {e}");
    } else {
        eprintln!("==> destroyed {vm_display} (snapshot {snap_display} kept)");
    }

    Ok(())
}

fn wait_for_running(client: &Client, args: &Args, vm_id: u64) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(args.ready_timeout_secs);
    eprintln!(
        "==> waiting up to {}s for vm-{vm_id:016x} to reach Running",
        args.ready_timeout_secs
    );
    loop {
        let state: Value = send(
            client,
            args,
            reqwest::Method::GET,
            &format!("/v1/vms/{vm_id}"),
            None,
        )?;
        let s = state["state"].as_str().unwrap_or("");
        if s.eq_ignore_ascii_case("running") {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("vm-{vm_id:016x} never reached Running (last state: {s:?})");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn post_json(client: &Client, args: &Args, path: &str, body: Option<Value>) -> Result<Value> {
    send(client, args, reqwest::Method::POST, path, body)
}

fn send(
    client: &Client,
    args: &Args,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value> {
    let url = format!("{}{}", args.server, path);
    let method_str = method.as_str().to_owned();
    let mut req = client.request(method, &url);
    if let Some(t) = &args.token {
        req = req.bearer_auth(t);
    }
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req.send().with_context(|| format!("reach {url}"))?;
    let status = resp.status();
    let bytes = resp.bytes().context("read body")?;
    let value: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    if status.is_success() {
        Ok(value)
    } else {
        let code = value["error"]["code"].as_str().unwrap_or("unknown");
        let message = value["error"]["message"]
            .as_str()
            .unwrap_or(&value.to_string())
            .to_owned();
        bail!("{method_str} {url} → {status} {code}: {message}");
    }
}
