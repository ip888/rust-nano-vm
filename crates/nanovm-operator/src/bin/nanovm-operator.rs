use anyhow::Context;
use clap::{Parser, Subcommand};
use nanovm_operator::render::RenderOptions;
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;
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
    /// Address for the plain-HTTP /healthz endpoint.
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

async fn serve_health(addr: String) -> anyhow::Result<()> {
    let listener = TcpListener::bind(&addr)
        .await
        .with_context(|| format!("bind {addr}"))?;
    loop {
        let (mut sock, _) = listener.accept().await?;
        tokio::spawn(async move {
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 3\r\nconnection: close\r\n\r\nok\n")
                .await;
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
    tokio::spawn(serve_health(cli.health_addr));
    let client = kube::Client::try_default()
        .await
        .context("connect to Kubernetes API")?;
    tracing::info!(image = %opts.default_image, namespace = ?cli.watch_namespace, "starting nanovm-operator");
    nanovm_operator::controller::run(client, opts, cli.watch_namespace).await;
    Ok(())
}
