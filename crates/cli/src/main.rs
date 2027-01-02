//! `nanovm` — the rust-nano-vm command-line driver.
//!
//! Talks to a running `nanovm-control-plane` server over HTTP. Set
//! `--server` (or `NANOVM_SERVER`) to the base URL, and `--token` (or
//! `NANOVM_TOKEN`) when the server has bearer-token auth enabled.
//!
//! ```sh
//! nanovm run /path/to/kernel.bin
//! nanovm run --template web --port 8080 --memory-mib 384
//! nanovm run --snapshot-dir /var/lib/nanovm/snap-001
//! nanovm ps
//! nanovm snapshot vm-0000000000000001
//! nanovm fork snap-0000000000000001 --count 4
//! ```
//!
//! Failures from the server are surfaced via the structured error
//! envelope produced by the control plane.

#![forbid(unsafe_code)]

mod doctor;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use reqwest::blocking::{Client as Http, RequestBuilder};
use reqwest::Method;
use serde_json::{json, Value};

mod guest;

// ---------------------------------------------------------------------------
// Copy endpoint helpers
// ---------------------------------------------------------------------------

/// A cp endpoint: either a local path or a guest path (`<vm-id>:/path`).
enum CpEndpoint {
    Local(String),
    Guest { vm_id: u64, path: String },
}

fn parse_cp_endpoint(s: &str) -> Result<CpEndpoint, String> {
    // Match `<prefix>:/rest-of-path`. Split on the *first* colon followed by
    // a slash so we don't split on `C:\` on Windows or bare colons inside a
    // path.
    if let Some(colon_pos) = s.find(":/") {
        let id_part = &s[..colon_pos];
        let path = &s[colon_pos + 1..]; // keep the leading '/'
        let vm_id =
            parse_id(id_part, "vm").map_err(|e| format!("bad guest endpoint `{s}`: {e}"))?;
        return Ok(CpEndpoint::Guest {
            vm_id,
            path: path.to_owned(),
        });
    }
    Ok(CpEndpoint::Local(s.to_owned()))
}

mod analyze;

/// Prepare and run isolated Linux workloads in microVMs.
#[derive(Debug, Parser)]
#[command(name = "nanovm", version, about, long_about = None)]
struct Cli {
    /// Increase log verbosity. Repeat for more detail.
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    verbose: u8,

    /// Base URL of the `nanovm-control-plane` server.
    #[arg(
        long,
        global = true,
        default_value = "http://127.0.0.1:8080",
        env = "NANOVM_SERVER"
    )]
    server: String,

    /// Bearer token presented to the server's `/v1/*` routes. Required
    /// when the server has `NANOVM_API_TOKENS` set; harmless otherwise.
    #[arg(long, global = true, env = "NANOVM_TOKEN")]
    token: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Local apps on Linux KVM. Try ./nanovm app setup and ./nanovm app run sample.
    #[command(disable_help_flag = true)]
    App {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Try a trusted workload from the Linux x86-64 release. See local --help.
    #[command(disable_help_flag = true)]
    Local {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Boot a sandbox from a kernel, a named template, a registered image or a snapshot.
    Run(RunArgs),
    /// Execute a command inside an already-running sandbox.
    Exec {
        /// Target sandbox id (raw u64 or `vm-...` display form).
        id: String,
        /// Command + args to run inside the guest.
        #[arg(trailing_var_arg = true, required = true)]
        argv: Vec<String>,
    },
    /// Compare paired, verified CI trials locally and report measured break-even.
    Analyze {
        /// JSON evidence file in the format described in docs/analyze.md.
        input: std::path::PathBuf,
        /// Estimate both batches at this rate in millionths of one currency unit per hour.
        #[arg(long)]
        runner_micros_per_hour: Option<std::num::NonZeroU64>,
        /// Round each complete batch up to this many seconds before estimating cost.
        #[arg(long, requires = "runner_micros_per_hour")]
        billing_seconds: Option<std::num::NonZeroU32>,
    },
    /// Copy a file into or out of a sandbox.
    Cp {
        /// Source (either local path or `<id>:/path`).
        src: String,
        /// Destination (either local path or `<id>:/path`).
        dst: String,
    },
    /// Take a snapshot of a running sandbox. Prints the new snapshot id.
    Snapshot {
        /// Target sandbox id (raw u64 or `vm-...` display form).
        id: String,
        /// Persist the captured snapshot to this directory as a
        /// `snapshot::Manifest`. The directory is created if missing
        /// and is suitable as input to `nanovm run --snapshot-dir`.
        #[arg(long)]
        to: Option<String>,
    },
    /// Fork one or more new sandboxes from a snapshot. Prints each
    /// resulting VM id on its own line.
    Fork {
        /// Snapshot id (raw u64 or `snap-...` display form).
        snapshot: String,
        /// Number of children to spawn.
        #[arg(long, default_value_t = 1)]
        count: u32,
    },
    /// List sandboxes (requires a running nanovm-control-plane).
    Ps,
    /// Print the current state of a sandbox. Equivalent to
    /// `GET /v1/vms/:id`.
    Inspect {
        /// Target sandbox id (raw u64 or `vm-...` display form).
        id: String,
    },
    /// Start a sandbox that is in the `Created` or `Stopped` state.
    /// Equivalent to `POST /v1/vms/:id/start`.
    Start {
        /// Target sandbox id (raw u64 or `vm-...` display form).
        id: String,
    },
    /// Stop a running sandbox. Equivalent to `POST /v1/vms/:id/stop`.
    /// The VM stays in the `Stopped` state and can be re-started or
    /// snapshotted afterwards.
    Stop {
        /// Target sandbox id (raw u64 or `vm-...` display form).
        id: String,
    },
    /// Destroy a sandbox. After this returns, the VM id is invalid and
    /// subsequent lookups return HTTP 404.
    RmVm {
        /// Target sandbox id (raw u64 or `vm-...` display form).
        id: String,
    },
    /// List captured snapshots.
    Snapshots,
    /// Delete a snapshot. After this returns, `nanovm fork <id>` on it
    /// fails with HTTP 404.
    RmSnap {
        /// Snapshot id (raw u64 or `snap-...` display form).
        snapshot: String,
    },
    /// Wait for a guest endpoint to return HTTP 200 through the control plane.
    Wait(guest::Wait),
    /// Print a bounded tail of the reference guest's application log.
    Logs(guest::Logs),
    /// Browse the control plane's sandbox template registry.
    Templates {
        #[command(subcommand)]
        action: TemplatesAction,
    },
    /// Check this machine's KVM API and headroom without starting a VM.
    Doctor(doctor::Options),
}

#[derive(Debug, Subcommand)]
enum TemplatesAction {
    /// List templates the caller can see (public + their own org).
    List,
    /// Show one template by name. Returns 404 for a template the
    /// caller's org cannot see — the same shape as the HTTP API, so
    /// the message is the one an SDK would surface.
    Show {
        /// Template name (e.g. `alpine-base`, `python-3-12`).
        name: String,
    },
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn check_local_bundle() -> std::io::Result<bool> {
    use std::fs::{metadata, symlink_metadata};
    use std::os::unix::fs::MetadataExt;

    // Require an explicit working directory containing this same executable.
    // Never infer a directory of executable helpers from argv[0] or a symlink.
    let exe = metadata("/proc/self/exe")?;
    let bundled = symlink_metadata("nanovm")?;
    let owner = metadata("/proc/self")?.uid();
    if (exe.dev(), exe.ino()) != (bundled.dev(), bundled.ino()) || bundled.nlink() != 1 {
        return Ok(false);
    }
    for path in [".", "local", "local/session.py", "nanovm"] {
        let entry = symlink_metadata(path)?;
        if entry.uid() != owner || entry.mode() & 0o022 != 0 || entry.is_symlink() {
            return Ok(false);
        }
    }
    Ok(symlink_metadata("local/session.py")?.is_file())
}

fn local(args: Vec<std::ffi::OsString>) -> ExitCode {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        use std::os::unix::process::CommandExt;
        if check_local_bundle().unwrap_or(false) {
            // Replace this process so cancellation reaches the session controller.
            let err = std::process::Command::new("python3")
                .args(["-I", "-S", "-B"])
                .arg("local/session.py")
                .args(args)
                .env_remove("NANOVM_TOKEN")
                .env_remove("NANOVM_SERVER")
                .exec();
            eprintln!("Cannot launch Python 3.11+ for the local session ({err})");
            return ExitCode::FAILURE;
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    drop(args);
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        eprintln!("Local KVM requires Linux x86-64. The portable demo is a simulation. Native ARM64 and remote execution are not verified.");
        return ExitCode::FAILURE;
    }
    eprintln!("Run ./nanovm local inside your complete Linux x86-64 release directory. Extract privately with umask 077.");
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let log_level = match cli.verbose {
        0 => "warn",
        1 => "info",
        2 => "debug",
        _ => "trace",
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| log_level.into()),
        )
        .try_init();

    // Local diagnostics must also work without a configured HTTP client.
    let client = std::cell::LazyCell::new(|| Client::new(cli.server, cli.token));
    match cli.command {
        Command::App { mut args } => {
            args.insert(0, "--app".into());
            local(args)
        }
        Command::Local { args } => local(args),
        Command::Run(args) => cmd_run(&client, args),
        Command::Exec { id, argv } => cmd_exec(&client, &id, argv),
        Command::Analyze {
            input,
            runner_micros_per_hour,
            billing_seconds,
        } => analyze::run(
            &input,
            runner_micros_per_hour.map(|micros_per_hour| analyze::RunnerRate {
                micros_per_hour,
                billing_seconds,
            }),
        ),
        Command::Cp { src, dst } => cmd_cp(&client, &src, &dst),
        Command::Snapshot { id, to } => cmd_snapshot(&client, &id, to),
        Command::Fork { snapshot, count } => cmd_fork(&client, &snapshot, count),
        Command::Doctor(options) => doctor::run(&options),
        Command::Ps => cmd_ps(&client),
        Command::Inspect { id } => cmd_inspect(&client, &id),
        Command::Start { id } => cmd_start(&client, &id),
        Command::Stop { id } => cmd_stop(&client, &id),
        Command::RmVm { id } => cmd_rm_vm(&client, &id),
        Command::Snapshots => cmd_snapshots(&client),
        Command::RmSnap { snapshot } => cmd_rm_snap(&client, &snapshot),
        Command::Wait(args) => guest::wait(&client, args),
        Command::Logs(args) => guest::logs(&client, args),
        Command::Templates { action } => match action {
            TemplatesAction::List => cmd_templates_list(&client),
            TemplatesAction::Show { name } => cmd_templates_show(&client, &name),
        },
    }
}

// ---------------------------------------------------------------------------
// HTTP client wrapper
// ---------------------------------------------------------------------------

struct Client {
    base: String,
    token: Option<String>,
    http: Http,
}

impl Client {
    fn new(base: String, token: Option<String>) -> Self {
        Self {
            base,
            token,
            http: Http::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn auth(&self, mut req: RequestBuilder) -> RequestBuilder {
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        req
    }

    fn send(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value, CliError> {
        let url = self.url(path);
        let mut req = self.http.request(method, &url);
        req = self.auth(req);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req
            .send()
            .map_err(|e| CliError::Network(format!("could not reach {}: {e}", self.base)))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        // The control-plane returns JSON for both success and error
        // envelopes; capture the body bytes and try to parse so we
        // surface the structured `code` / `message` even on 4xx/5xx.
        let bytes = resp
            .bytes()
            .map_err(|e| CliError::Network(format!("read body: {e}")))?;
        let value: Value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        if status.is_success() {
            Ok(value)
        } else {
            let code = value["error"]["code"]
                .as_str()
                .unwrap_or("unknown")
                .to_owned();
            let message = value["error"]["message"]
                .as_str()
                .unwrap_or(&value.to_string())
                .to_owned();
            Err(CliError::Http {
                status: status.as_u16(),
                code,
                message,
            })
        }
    }

    fn get(&self, path: &str) -> Result<Value, CliError> {
        self.send(Method::GET, path, None)
    }
    fn post(&self, path: &str, body: Option<Value>) -> Result<Value, CliError> {
        self.send(Method::POST, path, body)
    }
    fn delete(&self, path: &str) -> Result<Value, CliError> {
        self.send(Method::DELETE, path, None)
    }
}

#[derive(Debug)]
enum CliError {
    Network(String),
    Http {
        status: u16,
        code: String,
        message: String,
    },
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CliError::Network(s) => write!(f, "{s}"),
            CliError::Http {
                status,
                code,
                message,
            } => write!(f, "server returned HTTP {status} ({code}): {message}"),
        }
    }
}

fn fail(cmd: &str, err: &CliError) -> ExitCode {
    eprintln!("nanovm {cmd}: {err}");
    if matches!(err, CliError::Network(_)) {
        eprintln!("  Is nanovm-control-plane running? Start it with:");
        eprintln!("    cargo run -p control-plane --bin nanovm-control-plane");
    }
    ExitCode::from(1)
}

// ---------------------------------------------------------------------------
// ID parsing
// ---------------------------------------------------------------------------

/// Accept either a raw u64 (`42`, `0x42`) or the `vm-XXXX` / `snap-XXXX`
/// display form produced by the control plane and return the raw u64
/// the URL path expects.
fn parse_id(input: &str, expected_prefix: &str) -> Result<u64, String> {
    if let Some(hex) = input.strip_prefix(&format!("{expected_prefix}-")) {
        return u64::from_str_radix(hex, 16)
            .map_err(|e| format!("bad {expected_prefix}-id hex `{input}`: {e}"));
    }
    if let Some(hex) = input.strip_prefix("0x") {
        return u64::from_str_radix(hex, 16).map_err(|e| format!("bad hex id `{input}`: {e}"));
    }
    input
        .parse::<u64>()
        .map_err(|e| format!("bad id `{input}`: {e}"))
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[derive(Debug, clap::Args)]
struct RunArgs {
    /// Kernel path on the server.
    #[arg(required_unless_present_any = ["snapshot_dir", "template", "image"])]
    kernel: Option<String>,
    /// Exact repository@sha256:digest from one visible initramfs template's oci.image label.
    #[arg(long, conflicts_with_all = ["kernel", "snapshot_dir", "template"], value_parser = pinned_image)]
    image: Option<String>,
    /// Name from nanovm templates list. The server selects the boot files.
    #[arg(long, conflicts_with_all = ["kernel", "snapshot_dir"], value_parser = clap::builder::NonEmptyStringValueParser::new())]
    template: Option<String>,
    /// Restore from a saved snapshot directory.
    #[arg(long)]
    snapshot_dir: Option<String>,
    /// Guest TCP port to forward on an ephemeral loopback port. Repeat for multiple ports.
    #[arg(long = "port", value_parser = clap::value_parser!(u16).range(1..), conflicts_with = "snapshot_dir")]
    ports: Vec<u16>,
    /// Memory in MiB. Ignored for a snapshot.
    #[arg(long, default_value_t = 256)]
    memory_mib: u64,
    /// Virtual CPUs. Ignored for a snapshot.
    #[arg(long, default_value_t = 1)]
    vcpus: u32,
    /// Create without starting.
    #[arg(long)]
    no_start: bool,
}

impl RunArgs {
    fn request(&self) -> Value {
        let mut body = json!({"vcpus": self.vcpus, "memory_mib": self.memory_mib});
        for (field, value) in [
            ("kernel", &self.kernel),
            ("snapshot_dir", &self.snapshot_dir),
            ("template", &self.template),
        ] {
            if let Some(value) = value {
                body[field] = json!(value);
            }
        }
        if !self.ports.is_empty() {
            body["port_forwards"] = Value::Array(
                self.ports
                    .iter()
                    .map(|port| json!({"guest_port": port}))
                    .collect(),
            );
        }
        body
    }
}

// Distribution name and optional tag grammar. Keep the supplied spelling:
// the registry label is an exact lookup key, never a reference to pull.
// https://github.com/distribution/reference/blob/main/regexp.go
fn valid_repository(input: &str) -> bool {
    use regex_lite::Regex;
    use std::sync::LazyLock;
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        let host = r"[a-zA-Z0-9](?:[a-zA-Z0-9-]*[a-zA-Z0-9])?";
        let part = r"[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*";
        Regex::new(&format!(
            r"^(?:(?:{host}(?:\.{host})*|\[([0-9a-fA-F:.]+)\])(?::[0-9]+)?/)?({part}(?:/{part})*)(?::[a-zA-Z0-9_][a-zA-Z0-9_.-]{{0,127}})?$"
        )).expect("valid repository syntax")
    });
    let Some(parts) = NAME.captures(input) else {
        return false;
    };
    parts[2].len() <= 255
        && parts
            .get(1)
            .is_none_or(|ip| ip.as_str().parse::<std::net::Ipv6Addr>().is_ok())
}

fn pinned_image(value: &str) -> Result<String, String> {
    if let Some((repository, digest)) = value.split_once("@sha256:") {
        if valid_repository(repository)
            && digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Ok(value.to_owned());
        }
    }
    Err("expected repository@sha256: followed by 64 lowercase hex digits".into())
}

fn image_template<'a>(catalogue: &'a Value, image: &str) -> Result<&'a str, &'static str> {
    let mut matches = catalogue["templates"]
        .as_array()
        .ok_or("invalid template list")?
        .iter()
        .filter(|t| t["labels"]["oci.image"].as_str() == Some(image));
    let entry = matches.next().ok_or("no visible template for this image")?;
    if matches.next().is_some() {
        return Err("image has multiple visible templates, use --template to select one");
    }
    if !matches!(
        entry["rootfs_kind"].as_str(),
        Some("initramfs" | "initramfs+fork-hook")
    ) {
        return Err("image requires a registered initramfs template");
    }
    entry["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("missing template name")
}

fn cmd_run(client: &Client, mut args: RunArgs) -> ExitCode {
    if let Some(image) = &args.image {
        let catalogue = match client.get("/v1/templates") {
            Ok(value) => value,
            Err(e) => return fail("run --image", &e),
        };
        match image_template(&catalogue, image) {
            Ok(name) => args.template = Some(name.to_owned()),
            Err(reason) => {
                eprintln!("nanovm run --image: {reason}");
                return ExitCode::FAILURE;
            }
        }
    }
    let body = args.request();
    let created = match client.post("/v1/vms", Some(body)) {
        Ok(v) => v,
        Err(e) => return fail("run", &e),
    };
    let id = match created["id"].as_u64() {
        Some(n) => n,
        None => {
            eprintln!("nanovm run: server returned unexpected response shape: {created}");
            return ExitCode::from(1);
        }
    };
    let display = created["display"].as_str().unwrap_or("?");

    if args.no_start {
        println!("{display} created");
        return ExitCode::SUCCESS;
    }

    if let Err(e) = client.post(&format!("/v1/vms/{id}/start"), None) {
        eprintln!("nanovm run: created {display} but start failed: {e}");
        return ExitCode::from(1);
    }
    println!("{display} running");
    ExitCode::SUCCESS
}

fn cmd_snapshot(client: &Client, id: &str, to: Option<String>) -> ExitCode {
    let vm_id = match parse_id(id, "vm") {
        Ok(n) => n,
        Err(e) => {
            eprintln!("nanovm snapshot: {e}");
            return ExitCode::from(2);
        }
    };
    let body = to.as_ref().map(|p| json!({ "to_dir": p }));
    let snap = match client.post(&format!("/v1/vms/{vm_id}/snapshot"), body) {
        Ok(v) => v,
        Err(e) => return fail("snapshot", &e),
    };
    let display = snap["display"].as_str().unwrap_or("?");
    if let Some(dir) = snap["dir"].as_str() {
        println!("{display} → {dir}");
    } else {
        println!("{display}");
    }
    ExitCode::SUCCESS
}

fn cmd_fork(client: &Client, snapshot: &str, count: u32) -> ExitCode {
    if count == 0 {
        eprintln!("nanovm fork: --count must be at least 1");
        return ExitCode::from(2);
    }
    let snap_id = match parse_id(snapshot, "snap") {
        Ok(n) => n,
        Err(e) => {
            eprintln!("nanovm fork: {e}");
            return ExitCode::from(2);
        }
    };
    for i in 0..count {
        let restored = match client.post(&format!("/v1/snapshots/{snap_id}/restore"), None) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("nanovm fork: child {} of {count} failed: {e}", i + 1);
                return ExitCode::from(1);
            }
        };
        let display = restored["display"].as_str().unwrap_or("?");
        println!("{display}");
    }
    ExitCode::SUCCESS
}

fn cmd_snapshots(client: &Client) -> ExitCode {
    let body = match client.get("/v1/snapshots") {
        Ok(v) => v,
        Err(e) => return fail("snapshots", &e),
    };
    let snaps = match body["snapshots"].as_array() {
        Some(a) => a,
        None => {
            eprintln!("nanovm snapshots: unexpected response shape: {body}");
            return ExitCode::from(1);
        }
    };
    if snaps.is_empty() {
        println!("no snapshots");
        return ExitCode::SUCCESS;
    }
    println!("{:<24} {:>4} {:>10}  CMDLINE", "ID", "VCPU", "MEM");
    for s in snaps {
        let display = s["display"].as_str().unwrap_or("?");
        let vcpu = s["vcpu_count"]
            .as_u64()
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".into());
        let mem = match s["memory_bytes"].as_u64() {
            Some(b) => format_size(b),
            None => "-".into(),
        };
        let cmdline = s["kernel_cmdline"].as_str().unwrap_or("");
        println!("{display:<24} {vcpu:>4} {mem:>10}  {cmdline}");
    }
    ExitCode::SUCCESS
}

/// Render `bytes` as `<n> MiB` / `GiB` for the snapshot listing.
/// Approximate is fine — this is a CLI display helper, not an API.
fn format_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{} MiB", bytes / MIB)
    } else if bytes >= KIB {
        format!("{} KiB", bytes / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn cmd_rm_snap(client: &Client, snapshot: &str) -> ExitCode {
    let snap_id = match parse_id(snapshot, "snap") {
        Ok(n) => n,
        Err(e) => {
            eprintln!("nanovm rm-snap: {e}");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = client.delete(&format!("/v1/snapshots/{snap_id}")) {
        return fail("rm-snap", &e);
    }
    println!("snap-{snap_id:016x} deleted");
    ExitCode::SUCCESS
}

fn cmd_stop(client: &Client, id: &str) -> ExitCode {
    let vm_id = match parse_id(id, "vm") {
        Ok(n) => n,
        Err(e) => {
            eprintln!("nanovm stop: {e}");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = client.post(&format!("/v1/vms/{vm_id}/stop"), None) {
        return fail("stop", &e);
    }
    println!("vm-{vm_id:016x} stopped");
    ExitCode::SUCCESS
}

fn cmd_start(client: &Client, id: &str) -> ExitCode {
    let vm_id = match parse_id(id, "vm") {
        Ok(n) => n,
        Err(e) => {
            eprintln!("nanovm start: {e}");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = client.post(&format!("/v1/vms/{vm_id}/start"), None) {
        return fail("start", &e);
    }
    println!("vm-{vm_id:016x} running");
    ExitCode::SUCCESS
}

fn cmd_inspect(client: &Client, id: &str) -> ExitCode {
    let vm_id = match parse_id(id, "vm") {
        Ok(n) => n,
        Err(e) => {
            eprintln!("nanovm inspect: {e}");
            return ExitCode::from(2);
        }
    };
    let body = match client.get(&format!("/v1/vms/{vm_id}")) {
        Ok(v) => v,
        Err(e) => return fail("inspect", &e),
    };
    let display = body["display"].as_str().unwrap_or("?");
    let state = body["state"].as_str().unwrap_or("?");
    println!("{display:<24} {state}");
    ExitCode::SUCCESS
}

fn cmd_rm_vm(client: &Client, id: &str) -> ExitCode {
    let vm_id = match parse_id(id, "vm") {
        Ok(n) => n,
        Err(e) => {
            eprintln!("nanovm rm-vm: {e}");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = client.delete(&format!("/v1/vms/{vm_id}")) {
        return fail("rm-vm", &e);
    }
    println!("vm-{vm_id:016x} destroyed");
    ExitCode::SUCCESS
}

fn cmd_ps(client: &Client) -> ExitCode {
    let body = match client.get("/v1/vms") {
        Ok(v) => v,
        Err(e) => return fail("ps", &e),
    };
    let vms = match body["vms"].as_array() {
        Some(a) => a,
        None => {
            eprintln!("nanovm ps: unexpected response shape: {body}");
            return ExitCode::from(1);
        }
    };
    if vms.is_empty() {
        println!("no VMs");
        return ExitCode::SUCCESS;
    }
    println!(
        "{:<24} {:<8} {:>4} {:>10}  CMDLINE",
        "ID", "STATE", "VCPU", "MEM"
    );
    for vm in vms {
        let display = vm["display"].as_str().unwrap_or("?");
        let state = vm["state"].as_str().unwrap_or("?");
        let vcpu = vm["vcpus"]
            .as_u64()
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".into());
        let mem = match vm["memory_mib"].as_u64() {
            Some(mib) => format_size(mib.saturating_mul(1024 * 1024)),
            None => "-".into(),
        };
        let cmdline = vm["kernel_cmdline"].as_str().unwrap_or("");
        println!("{display:<24} {state:<8} {vcpu:>4} {mem:>10}  {cmdline}");
    }
    ExitCode::SUCCESS
}

fn cmd_exec(client: &Client, id: &str, argv: Vec<String>) -> ExitCode {
    let vm_id = match parse_id(id, "vm") {
        Ok(n) => n,
        Err(e) => {
            eprintln!("nanovm exec: {e}");
            return ExitCode::from(2);
        }
    };
    if argv.is_empty() {
        eprintln!("nanovm exec: at least one argument (the program) is required");
        return ExitCode::from(2);
    }
    let body = json!({
        "program": argv[0],
        "args": &argv[1..],
    });
    let result = match client.post(&format!("/v1/vms/{vm_id}/exec"), Some(body)) {
        Ok(v) => v,
        Err(e) => return fail("exec", &e),
    };

    if let Some(stdout) = result["stdout"].as_str() {
        if !stdout.is_empty() {
            print!("{stdout}");
        }
    }
    if let Some(stderr) = result["stderr"].as_str() {
        if !stderr.is_empty() {
            eprint!("{stderr}");
        }
    }

    // Mirror the guest's exit code (clamped to u8 range).
    let exit_code = result["exit_code"].as_i64().unwrap_or(0);
    ExitCode::from(exit_code.clamp(0, 255) as u8)
}

fn cmd_cp(client: &Client, src: &str, dst: &str) -> ExitCode {
    let src_ep = match parse_cp_endpoint(src) {
        Ok(ep) => ep,
        Err(e) => {
            eprintln!("nanovm cp: {e}");
            return ExitCode::from(2);
        }
    };
    let dst_ep = match parse_cp_endpoint(dst) {
        Ok(ep) => ep,
        Err(e) => {
            eprintln!("nanovm cp: {e}");
            return ExitCode::from(2);
        }
    };

    match (src_ep, dst_ep) {
        // host → guest
        (CpEndpoint::Local(local), CpEndpoint::Guest { vm_id, path }) => {
            let content = match std::fs::read(&local) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("nanovm cp: read {local}: {e}");
                    return ExitCode::from(1);
                }
            };
            let body = json!({
                "path": path,
                "content": content,
                "mode": 0o644u32,
            });
            match client.post(&format!("/v1/vms/{vm_id}/files"), Some(body)) {
                Ok(_) => ExitCode::SUCCESS,
                Err(e) => fail("cp", &e),
            }
        }
        // guest → host
        (CpEndpoint::Guest { vm_id, path }, CpEndpoint::Local(local)) => {
            let result = match client.get(&format!(
                "/v1/vms/{vm_id}/files?path={}",
                urlenc_path(&path)
            )) {
                Ok(v) => v,
                Err(e) => return fail("cp", &e),
            };
            let arr = match result["content"].as_array() {
                Some(a) => a,
                None => {
                    eprintln!("nanovm cp: unexpected response shape: {result}");
                    return ExitCode::from(1);
                }
            };
            let bytes: Vec<u8> = arr
                .iter()
                .filter_map(|b| b.as_u64())
                .map(|b| b as u8)
                .collect();
            match std::fs::write(&local, &bytes) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("nanovm cp: write {local}: {e}");
                    ExitCode::from(1)
                }
            }
        }
        // guest → guest: not supported
        (CpEndpoint::Guest { .. }, CpEndpoint::Guest { .. }) => {
            eprintln!(
                "nanovm cp: guest-to-guest copy is not supported; \
                 copy to a local path first, then copy to the second guest"
            );
            ExitCode::from(2)
        }
        // local → local: shell is better at this
        (CpEndpoint::Local(_), CpEndpoint::Local(_)) => {
            eprintln!("nanovm cp: both src and dst are local paths; use `cp` instead");
            ExitCode::from(2)
        }
    }
}

/// Percent-encode a guest path for use as a query parameter value.
/// '/' is encoded so the path is unambiguous when embedded in a URL
/// query string (`?path=/some/nested/path` could be parsed incorrectly
/// by some HTTP middleware; `?path=%2Fsome%2Fnested%2Fpath` is safe).
fn urlenc_path(path: &str) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        // RFC 3986 unreserved characters — safe to leave unencoded in
        // a query value.  '/' is intentionally excluded so nested paths
        // are unambiguous when embedded as a query parameter.
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            let encoded = c.encode_utf8(&mut buf);
            for byte in encoded.bytes() {
                let _ = write!(&mut out, "%{byte:02X}");
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
// Templates
// ---------------------------------------------------------------------------

fn cmd_templates_list(client: &Client) -> ExitCode {
    let body = match client.get("/v1/templates") {
        Ok(v) => v,
        Err(e) => return fail("templates list", &e),
    };
    let templates = match body["templates"].as_array() {
        Some(a) => a,
        None => {
            eprintln!("nanovm templates list: unexpected response shape: {body}");
            return ExitCode::from(1);
        }
    };
    if templates.is_empty() {
        println!("no templates (is NANOVM_TEMPLATES_PATH set on the server?)");
        return ExitCode::SUCCESS;
    }
    println!(
        "{:<24} {:<8} {:>6} {:>8}  DESCRIPTION",
        "NAME", "VIS", "VCPU", "MEM"
    );
    for t in templates {
        let name = t["name"].as_str().unwrap_or("?");
        let vis = t["visibility"].as_str().unwrap_or("?");
        let vcpu = t["default_vcpus"]
            .as_u64()
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".into());
        let mem = t["default_memory_mib"]
            .as_u64()
            .map(|m| format!("{m} MiB"))
            .unwrap_or_else(|| "-".into());
        let desc = t["description"].as_str().unwrap_or("");
        println!("{name:<24} {vis:<8} {vcpu:>6} {mem:>8}  {desc}");
    }
    ExitCode::SUCCESS
}

fn cmd_templates_show(client: &Client, name: &str) -> ExitCode {
    let body = match client.get(&format!("/v1/templates/{name}")) {
        Ok(v) => v,
        Err(e) => return fail("templates show", &e),
    };
    // Pretty-print the raw JSON so operators get every field,
    // including `kernel` / `rootfs` paths and declared SHA-256s.
    match serde_json::to_string_pretty(&body) {
        Ok(s) => println!("{s}"),
        Err(e) => {
            eprintln!("nanovm templates show: format response: {e}");
            return ExitCode::from(1);
        }
    }
    ExitCode::SUCCESS
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_requires_an_exact_unique_visible_archive() {
        let image = format!("registry:5000/org/app@sha256:{}", "a".repeat(64));
        let entry = json!({"name":"app", "rootfs_kind":"initramfs", "labels":{"oci.image":image}});
        for kind in ["initramfs", "initramfs+fork-hook"] {
            let mut current = entry.clone();
            current["rootfs_kind"] = json!(kind);
            let catalogue = json!({"templates":[{"name":"unrelated"}, current]});
            assert_eq!(image_template(&catalogue, &image), Ok("app"));
        }
        for catalogue in [
            json!({}),
            json!({"templates":[]}),
            json!({"templates":[entry, entry]}),
            json!({"templates":[{"name":"legacy","labels":{"oci.image":image}}]}),
            json!({"templates":[{"name":"disk","rootfs_kind":"block","labels":{"oci.image":image}}]}),
            json!({"templates":[{"rootfs_kind":"initramfs","labels":{"oci.image":image}}]}),
        ] {
            assert!(image_template(&catalogue, &image).is_err());
        }
        assert!(image_template(
            &json!({"templates":[entry]}),
            &image.replace("app", "other")
        )
        .is_err());
    }

    #[test]
    fn image_reference_preserves_valid_names_and_rejects_bad_paths() {
        for repo in [
            "[2001:db8::1]:5000/team/app",
            "[::1]/app",
            "server:5000/a__b/x---y:v1.2",
            "team/service",
            "node:22",
            "example.org/name:RC_3",
        ] {
            let value = format!("{repo}@sha256:{}", "a".repeat(64));
            assert_eq!(pinned_image(&value).unwrap(), value);
        }
        for repo in [
            "team//app",
            "team/../app",
            "/app",
            "team/app/",
            "team/UPPER",
            "team/image:",
            "team/img___a",
            "server:bad/team/app",
            "[:::1]/x",
            "[::ffff:192.0.2.300]/repo",
            "[::1]noport/x",
            "user@host/org/app",
            "https://example.org/app",
            &"a".repeat(256),
            &format!("app:{}", "a".repeat(129)),
        ] {
            assert!(!valid_repository(repo), "{repo}");
        }
    }

    #[test]
    fn image_is_exclusive_and_digest_pinned() {
        let image = format!("org/app@sha256:{}", "a".repeat(64));
        let argv = ["nanovm", "run", "--image", &image];
        assert!(Cli::try_parse_from(argv).is_ok());
        for extra in [
            vec!["kernel"],
            vec!["--snapshot-dir", "saved"],
            vec!["--template", "other"],
        ] {
            assert!(Cli::try_parse_from(argv.into_iter().chain(extra)).is_err());
        }
        for bad in [
            "org/app:latest",
            "org/app@sha256:abc",
            &image.to_uppercase(),
            &format!("{image}0"),
        ] {
            assert!(Cli::try_parse_from(["nanovm", "run", "--image", bad]).is_err());
        }
    }

    #[test]
    fn template_run_omits_boot_overrides_and_uses_server_loopback_defaults() {
        let cli = Cli::try_parse_from([
            "nanovm",
            "run",
            "--template",
            "petclinic",
            "--port",
            "8080",
            "--port",
            "8081",
            "--memory-mib",
            "2048",
        ])
        .unwrap();
        let Command::Run(args) = cli.command else {
            panic!()
        };
        assert_eq!(
            args.request(),
            json!({"template":"petclinic", "memory_mib":2048,
            "vcpus":1, "port_forwards":[{"guest_port":8080}, {"guest_port":8081}]})
        );
    }

    #[test]
    fn reject_ambiguous_template_or_invalid_port_before_sending() {
        for args in [
            vec!["--template", "web", "kernel"],
            vec!["--template", "web", "--snapshot-dir", "saved"],
            vec!["--template", ""],
            vec!["--template", "web", "--port", "0"],
            vec!["--template", "web", "--port", "65536"],
            vec!["--port", "8080"],
        ] {
            assert!(Cli::try_parse_from(["nanovm", "run"].into_iter().chain(args)).is_err());
        }
    }

    #[test]
    fn preserve_kernel_and_snapshot_run_requests() {
        for (args, field) in [
            (vec!["file"], "kernel"),
            (vec!["--snapshot-dir", "file"], "snapshot_dir"),
        ] {
            let cli = Cli::try_parse_from(["nanovm", "run"].into_iter().chain(args)).unwrap();
            let Command::Run(run) = cli.command else {
                panic!()
            };
            assert_eq!(
                run.request(),
                json!({(field):"file", "memory_mib":256, "vcpus":1})
            );
        }
    }

    #[test]
    fn parse_id_accepts_raw_u64() {
        assert_eq!(parse_id("42", "vm").unwrap(), 42);
    }

    #[test]
    fn parse_id_accepts_display_form_for_vm() {
        assert_eq!(parse_id("vm-0000000000000042", "vm").unwrap(), 0x42);
        assert_eq!(parse_id("vm-00000000deadbeef", "vm").unwrap(), 0xdead_beef);
    }

    #[test]
    fn parse_id_accepts_display_form_for_snap() {
        assert_eq!(parse_id("snap-0000000000000007", "snap").unwrap(), 7);
    }

    #[test]
    fn parse_id_accepts_0x_hex() {
        assert_eq!(parse_id("0xff", "vm").unwrap(), 255);
    }

    #[test]
    fn parse_id_rejects_garbage() {
        assert!(parse_id("not-a-number", "vm").is_err());
        assert!(parse_id("vm-zzzz", "vm").is_err());
    }

    #[test]
    fn parse_id_with_wrong_prefix_falls_through_to_raw() {
        // Expecting "vm-..." but got "snap-..." → tries to parse the whole
        // string as u64, which fails. Good — caller sees an error.
        assert!(parse_id("snap-0000000000000001", "vm").is_err());
    }
}
