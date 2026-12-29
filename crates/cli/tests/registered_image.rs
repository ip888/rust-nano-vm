//! Exercise the public CLI through an isolated loopback catalogue.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn run(matches: usize, start: bool) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let image = format!(
        "[::ffff:192.0.2.128]:5000/org/app@sha256:{}",
        "a".repeat(64)
    );
    let templates: Vec<_> = (0..matches)
        .map(|i| json!({"name":format!("app-{i}"), "rootfs_kind":"initramfs","labels":{"oci.image":image}}))
        .collect();
    let mut command = Command::new(env!("CARGO_BIN_EXE_nanovm"));
    command.args([
        "run",
        "--image",
        &image,
        "--memory-mib",
        "384",
        "--port",
        "8080",
    ]);
    if !start {
        command.arg("--no-start");
    }
    let mut child = command
        .env(
            "NANOVM_SERVER",
            format!("http://{}", listener.local_addr().unwrap()),
        )
        .env("NANOVM_TOKEN", "test")
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut requests = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("CLI request deadline exceeded");
        }
        let mut stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(e) => panic!("{e}"),
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let headers: Vec<_> = reader
            .by_ref()
            .lines()
            .map(Result::unwrap)
            .take_while(|h| !h.is_empty())
            .map(|h| h.to_ascii_lowercase())
            .collect();
        assert!(headers.iter().any(|h| h == "authorization: bearer test"));
        let len = headers
            .iter()
            .find_map(|h| h.strip_prefix("content-length: "))
            .unwrap_or("0")
            .parse()
            .unwrap();
        let mut body = vec![0; len];
        reader.read_exact(&mut body).unwrap();
        let response = if requests.is_empty() {
            json!({"templates":templates})
        } else {
            json!({"id":7})
        }
        .to_string();
        requests.push((line.trim().to_owned(), body));
        write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{response}",response.len()).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(i32::from(matches != 1)),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        requests.len(),
        if matches == 1 {
            2 + usize::from(start)
        } else {
            1
        }
    );
    assert_eq!(requests[0].0, "GET /v1/templates HTTP/1.1");
    if matches == 1 {
        assert_eq!(requests[1].0, "POST /v1/vms HTTP/1.1");
        assert_eq!(
            serde_json::from_slice::<Value>(&requests[1].1).unwrap(),
            json!({"template":"app-0","vcpus":1,"memory_mib":384,"port_forwards":[{"guest_port":8080}]})
        );
        if start {
            assert_eq!(requests[2].0, "POST /v1/vms/7/start HTTP/1.1");
        }
    }
}

#[test]
fn only_a_unique_image_creates_a_vm() {
    for count in 0..=2 {
        run(count, true);
    }
}

#[test]
fn no_start_only_registers_the_resolved_vm() {
    run(1, false);
}
