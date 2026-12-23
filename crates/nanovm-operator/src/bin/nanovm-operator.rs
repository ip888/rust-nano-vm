use anyhow::Context;
use clap::{Parser, Subcommand};
use nanovm_operator::metrics::OperatorMetrics;
use nanovm_operator::render::RenderOptions;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(
    name = "nanovm-operator",
    version,
    about = "Kubernetes operator for rust-nano-vm"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// Image for NanoVMDeployments that do not set one. Must name a registry
    /// host; point at a private mirror for air-gapped clusters.
    #[arg(long, env = "NANOVM_OPERATOR_DEFAULT_IMAGE")]
    default_image: Option<String>,
    /// Watch a single namespace instead of the whole cluster.
    #[arg(long, env = "NANOVM_OPERATOR_WATCH_NAMESPACE")]
    watch_namespace: Option<String>,
    /// Address for the plain-HTTP /healthz and /metrics endpoints.
    #[arg(
        long,
        env = "NANOVM_OPERATOR_HEALTH_ADDR",
        default_value = "0.0.0.0:8081"
    )]
    health_addr: String,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print the CRDs (or write one file each into --out-dir).
    Crds {
        #[arg(long)]
        out_dir: Option<PathBuf>,
    },
}

/// Tiny hand-rolled HTTP server for `/healthz` and `/metrics`.
///
/// Scope-limited to GETs on those two paths; anything else gets a 404.
/// Hand-rolled rather than reaching for axum because the operator's
/// only HTTP surface is these two endpoints — the framework cost
/// would dwarf the code it would save.
async fn serve_http(addr: String, metrics: Arc<OperatorMetrics>) -> anyhow::Result<()> {
    let listener = TcpListener::bind(&addr)
        .await
        .with_context(|| format!("bind {addr}"))?;
    loop {
        let (mut sock, _) = listener.accept().await?;
        let metrics = metrics.clone();
        tokio::spawn(async move {
            // Read enough of the request line to classify the path.
            // The buffer is small on purpose: a legitimate scrape or
            // health check fits in well under 1 KiB, and we only need
            // the method + path + first blank line to answer.
            let mut buf = [0u8; 1024];
            let n = match sock.read(&mut buf).await {
                Ok(n) if n > 0 => n,
                _ => return,
            };
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req.split_whitespace().nth(1).unwrap_or("/");
            let body = match path {
                p if p == "/metrics" || p.starts_with("/metrics?") => metrics.render_text(),
                p if p == "/healthz" || p.starts_with("/healthz?") || p == "/" => "ok\n".to_owned(),
                _ => {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                        .await;
                    return;
                }
            };
            let content_type = if path.starts_with("/metrics") {
                "text/plain; version=0.0.4"
            } else {
                "text/plain"
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                content_type,
                body.len()
            );
            let _ = sock.write_all(header.as_bytes()).await;
            let _ = sock.write_all(body.as_bytes()).await;
        });
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if let Some(Cmd::Crds { out_dir }) = cli.cmd {
        let crds = nanovm_operator::manifests::crds();
        match out_dir {
            Some(dir) => {
                for (name, yaml) in crds {
                    std::fs::write(dir.join(name), yaml)?;
                }
            }
            None => {
                for (_, yaml) in crds {
                    print!("---\n{yaml}");
                }
            }
        }
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let mut opts = RenderOptions::default();
    if let Some(img) = cli.default_image {
        anyhow::ensure!(
            nanovm_operator::validate::image_has_registry(&img),
            "--default-image {img:?} must include a registry host"
        );
        opts.default_image = img;
    }
    let metrics = Arc::new(OperatorMetrics::new());
    tokio::spawn(serve_http(cli.health_addr, metrics.clone()));
    let client = kube::Client::try_default()
        .await
        .context("connect to Kubernetes API")?;
    tracing::info!(image = %opts.default_image, namespace = ?cli.watch_namespace, "starting nanovm-operator");
    nanovm_operator::controller::run(client, opts, cli.watch_namespace, metrics).await;
    Ok(())
}
