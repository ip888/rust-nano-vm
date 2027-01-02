//! Linux mock control plane. No KVM, credentials or TCP listener required.
#![cfg(target_os = "linux")]

use std::{
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn server(socket: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nanovm-control-plane"));
    command
        .env_clear()
        .env("NANOVM_PRIVATE_SOCKET", socket)
        .env("NANOVM_BACKEND", "mock")
        .env("NANOVM_API_TOKENS", "test:fixture@admin")
        .stdin(Stdio::piped());
    command
}

fn request(socket: &Path, token: &str) -> String {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(stream, "GET /v1/vms HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn private_auth_and_parent_eof() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = dir.path().join("private.sock");
    let mut child = server(&socket).spawn().unwrap();
    let limit = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(child.try_wait().unwrap().is_none());
        assert!(Instant::now() < limit);
        thread::sleep(Duration::from_millis(20));
    }
    assert!(request(&socket, "fixture").starts_with("HTTP/1.1 200 "));
    assert!(request(&socket, "invalid").starts_with("HTTP/1.1 401 "));
    drop(child.stdin.take().unwrap());
    let limit = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= limit {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("server survived parent EOF");
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(child.wait().unwrap().success());
}

#[test]
fn reject_unsafe_configuration_before_bind() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("private.sock");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o750)).unwrap();
    assert!(!server(&socket)
        .stdin(Stdio::null())
        .status()
        .unwrap()
        .success());
    assert!(!socket.exists());
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    for (key, value) in [
        ("NANOVM_API_TOKENS", ""),
        ("NANOVM_CONTROL_PLANE_ADDR", "127.0.0.1:0"),
    ] {
        assert!(!server(&socket)
            .env(key, value)
            .stdin(Stdio::null())
            .status()
            .unwrap()
            .success());
        assert!(!socket.exists());
    }
}
