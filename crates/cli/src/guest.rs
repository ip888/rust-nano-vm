//! Reference guest diagnostics through the authenticated control plane.
use super::{parse_id, Client, Http};
use reqwest::blocking::Response;
use reqwest::StatusCode;
use serde_json::json;
use std::io::Read;
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn vm_id(value: &str) -> Result<u64, String> {
    parse_id(value, "vm")
}

fn endpoint(value: &str) -> Result<String, String> {
    if !value.starts_with('/')
        || value.starts_with("//")
        || value.split('/').any(|p| p == "." || p == "..")
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-._~".contains(&b))
    {
        return Err("expected an absolute guest path without dot segments or query".into());
    }
    Ok(value.to_owned())
}

#[derive(Debug, clap::Args)]
pub(super) struct Wait {
    #[arg(value_parser = vm_id)]
    id: u64,
    /// Forwarded guest port.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: u16,
    #[arg(long, default_value = "/", value_parser = endpoint)]
    path: String,
    #[arg(long, default_value_t = 45, value_parser = clap::value_parser!(u32).range(1..))]
    timeout_secs: u32,
    /// Run the trusted catalogue guest's /nanovm/clock helper before probing.
    #[arg(long)]
    catalogue_clock: bool,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum Source {
    Catalogue,
    Petclinic,
}

#[derive(Debug, clap::Args)]
pub(super) struct Logs {
    #[arg(value_parser = vm_id)]
    id: u64,
    #[arg(long, value_enum, default_value = "catalogue")]
    source: Source,
    #[arg(long, default_value_t = 40, value_parser = clap::value_parser!(u16).range(1..=1000))]
    lines: u16,
}

fn http() -> Result<Http, String> {
    Http::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())
}

fn read_json<T: serde::de::DeserializeOwned>(response: Response, max: u64) -> Result<T, String> {
    let response = response.error_for_status().map_err(|e| e.to_string())?;
    if response.status() != StatusCode::OK {
        return Err(format!("unexpected HTTP {}", response.status()));
    }
    decode_json(response, max)
}

fn decode_json<T: serde::de::DeserializeOwned>(reader: impl Read, max: u64) -> Result<T, String> {
    let mut bytes = Vec::new();
    reader
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > max {
        return Err("guest response exceeds size limit".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

fn remaining(deadline: Instant) -> Result<Duration, String> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| "readiness deadline exceeded".to_owned())
}

fn sync_clock(client: &Client, http: &Http, id: u64, deadline: Instant) -> Result<(), String> {
    #[derive(serde::Deserialize)]
    struct Exec {
        exit_code: i32,
        stdout: String,
    }
    let exec = |program: &str, arg: &str, retry: bool| -> Result<String, String> {
        let response = loop {
            let request = http
                .post(client.url(&format!("/v1/vms/{id}/exec")))
                .timeout(remaining(deadline)?)
                .json(&json!({"program":program, "args":[arg], "timeout_ms":3000}));
            let response = client.auth(request).send().map_err(|e| e.to_string())?;
            if !retry || !response.status().is_server_error() {
                break response;
            }
            drop(response);
            std::thread::sleep(remaining(deadline)?.min(Duration::from_millis(300)));
        };
        let reply: Exec = read_json(response, 8192)?;
        if reply.exit_code != 0 {
            return Err(format!("{program} exited with {}", reply.exit_code));
        }
        Ok(reply.stdout)
    };
    let epoch = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|t| t.as_secs())
            .map_err(|e| e.to_string())
    };
    // Wait for the agent before sampling host time.
    exec("/nanovm/busybox", "true", true)?;
    let sample = exec("/nanovm/clock", &epoch()?.to_string(), false)?;
    let now = epoch()?;
    if sample
        .trim()
        .parse::<u64>()
        .map_or(true, |v| v.abs_diff(now) > 2)
    {
        return Err("catalogue clock check failed".into());
    }
    Ok(())
}

fn proxy_route(id: u64, port: u16, path: &str) -> String {
    // The API maps the bare port route to /. Its wildcard route needs
    // a nonempty suffix and does not match a lone trailing slash.
    let suffix = if path == "/" { "" } else { path };
    format!("/v1/vms/{id}/ports/{port}{suffix}")
}

fn probe(client: &Client, args: &Wait) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(args.timeout_secs.into());
    let http = http()?;
    if args.catalogue_clock {
        sync_clock(client, &http, args.id, deadline)?;
    }
    let url = client.url(&proxy_route(args.id, args.port, &args.path));
    loop {
        let response = client
            .auth(http.get(&url).timeout(remaining(deadline)?))
            .send()
            .map_err(|e| e.to_string())?;
        let status = response.status();
        drop(response);
        remaining(deadline)?;
        if status == StatusCode::OK {
            return Ok(());
        }
        // The warmup file is absent until Petclinic finishes its warmup.
        if status != StatusCode::NOT_FOUND && !status.is_server_error() {
            return Err(format!("unexpected HTTP {status}"));
        }
        std::thread::sleep(remaining(deadline)?.min(Duration::from_millis(300)));
    }
}

pub(super) fn wait(client: &Client, args: Wait) -> ExitCode {
    match probe(client, &args) {
        Ok(()) => {
            println!("vm-{:016x} port {} HTTP 200", args.id, args.port);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("nanovm wait: {error}");
            ExitCode::FAILURE
        }
    }
}

fn tail(bytes: &[u8], count: u16) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut selected: Vec<_> = text.lines().rev().take(count as usize).collect();
    selected.reverse();
    selected
        .join("\n")
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect()
}

fn read_log(client: &Client, args: &Logs) -> Result<String, String> {
    #[derive(serde::Deserialize)]
    struct File {
        content: Vec<u8>,
    }
    let path = match args.source {
        Source::Catalogue => "/run/nanovm/app.log",
        Source::Petclinic => "/tmp/petclinic.log",
    };
    let url = client.url(&format!("/v1/vms/{}/files?path={path}", args.id));
    let request = http()?.get(url).timeout(Duration::from_secs(15));
    let file: File = read_json(
        client.auth(request).send().map_err(|e| e.to_string())?,
        4 * 1024 * 1024,
    )?;
    Ok(tail(&file.content, args.lines))
}

pub(super) fn logs(client: &Client, args: Logs) -> ExitCode {
    match read_log(client, &args) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("nanovm logs: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn accepts_guest_paths_only() {
        assert_eq!(proxy_route(7, 8080, "/"), "/v1/vms/7/ports/8080");
        assert_eq!(
            proxy_route(7, 8081, "/nanovm-ready"),
            "/v1/vms/7/ports/8081/nanovm-ready"
        );
        assert!(endpoint("/nanovm-ready").is_ok());
        for invalid in [
            "//example.com",
            "/../files",
            "/%2e%2e",
            "/a?x",
            "http://server",
        ] {
            assert!(endpoint(invalid).is_err());
        }
    }

    #[test]
    fn log_tail_strips_terminal_controls() {
        assert_eq!(tail(b"skip\nx\x1b[0m\ny\r\n", 2), "x[0m\ny");
        assert_eq!(tail(b"", 1), "");
    }

    #[test]
    fn rejects_oversize_before_decoding() {
        let ok: Vec<u8> = decode_json(&b"[1]"[..], 3).unwrap();
        assert_eq!(ok, vec![1]);
        let error = decode_json::<Vec<u8>>(&b"[10]"[..], 3).unwrap_err();
        assert!(error.contains("size limit"));
    }

    #[test]
    fn only_retries_transient_agent_startup_errors() {
        // The final status must be returned immediately, not retried.
        assert!(check_requests(&[500, 503, 401], Some("echo"))
            .unwrap_err()
            .contains("401"));
        assert!(check_requests(&[400], Some("echo"))
            .unwrap_err()
            .contains("400"));
    }

    fn check_statuses(statuses: &'static [u16]) -> Result<(), String> {
        check_requests(statuses, None)
    }

    #[test]
    fn sets_and_checks_guest_epoch_before_http() {
        check_requests(&[500, 200, 200, 200], Some("echo")).unwrap();
        for bad in ["", "0", "-1", "not a time", "18446744073709551616"] {
            let error = check_requests(&[200, 200], Some(bad)).unwrap_err();
            assert!(error.contains("catalogue clock check failed"), "{error}");
        }
    }

    fn check_requests(
        statuses: &'static [u16],
        sample: Option<&'static str>,
    ) -> Result<(), String> {
        let clock = sample.is_some();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::new(
            format!("http://{}", listener.local_addr().unwrap()),
            Some("test".into()),
        );
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(7);
            let mut execs = 0;
            for status in statuses {
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            std::thread::sleep(Duration::from_millis(10))
                        }
                        Err(e) => panic!("missing probe: {e}"),
                    }
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let is_exec = clock && execs < 2;
                let expected = if is_exec {
                    "POST /v1/vms/42/exec HTTP/1.1"
                } else {
                    "GET /v1/vms/42/ports/8080/ready HTTP/1.1"
                };
                assert_eq!(first.trim(), expected);
                let headers: Vec<_> = reader
                    .by_ref()
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|l| !l.is_empty())
                    .map(|l| l.to_ascii_lowercase())
                    .collect();
                assert!(headers.iter().any(|l| l == "authorization: bearer test"));
                let mut reply = String::new();
                if is_exec {
                    let len = headers
                        .iter()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .unwrap();
                    let mut body = vec![0; len.parse().unwrap()];
                    reader.read_exact(&mut body).unwrap();
                    let command: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(command["args"].as_array().unwrap().len(), 1);
                    let arg = command["args"][0].as_str().unwrap();
                    let stdout = if execs == 0 {
                        assert_eq!(command["program"], "/nanovm/busybox");
                        assert_eq!(arg, "true");
                        ""
                    } else {
                        assert_eq!(command["program"], "/nanovm/clock");
                        let epoch = arg.parse::<u64>().unwrap();
                        let now = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap()
                            .as_secs();
                        assert!(epoch.abs_diff(now) <= 2);
                        match sample.unwrap() {
                            "echo" => arg,
                            bad => bad,
                        }
                    };
                    if *status == 200 {
                        execs += 1;
                        reply = json!({"exit_code": 0, "stdout": stdout}).to_string();
                    }
                }
                write!(socket, "HTTP/1.1 {status} Response\r\nLocation: /other\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",reply.len()).unwrap();
            }
        });
        let result = probe(
            &client,
            &Wait {
                id: 42,
                port: 8080,
                path: "/ready".into(),
                timeout_secs: 5,
                catalogue_clock: clock,
            },
        );
        server.join().unwrap();
        result
    }

    #[test]
    fn waits_for_http_200() {
        check_statuses(&[503, 404, 200]).unwrap();
        assert!(remaining(Instant::now()).is_err());
    }

    #[test]
    fn refuses_redirects_and_auth_failures() {
        assert!(check_statuses(&[302]).unwrap_err().contains("302"));
        assert!(check_statuses(&[401]).unwrap_err().contains("401"));
    }
}
