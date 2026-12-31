//! Acceptance exchange for the pinned single-CPU board, independent of KVM.
use proto::{frame, Request, RequestBody, RequestId, ResponseBody, PROTOCOL_VERSION};
use std::time::Instant;

/// Pinned guest-agent vsock port.
pub const PORT: u32 = 1024;
/// One reply per request. Reject extra messages and oversized output.
pub const MAX_REPLY: usize = 4096;

/// Perform the three fixture RPCs and return the verified boot identifier.
/// The transport must enforce the supplied absolute deadline across connect,
/// write and read, buffering at most MAX_REPLY bytes per framed response.
/// It must discard the connection on any failure. No retry resets the budget.
pub fn verify(
    deadline: Instant,
    mut exchange: impl FnMut(u32, &[u8], Instant) -> Result<Vec<u8>, &'static str>,
) -> Result<String, &'static str> {
    let mut call = |id, body| {
        let mut bytes = Vec::new();
        let req = Request {
            version: PROTOCOL_VERSION,
            id: RequestId(id),
            body,
        };
        frame::encode_request(&req, &mut bytes).map_err(|_| "request encoding")?;
        if Instant::now() >= deadline {
            return Err("deadline");
        }
        let reply = exchange(PORT, &bytes, deadline)?;
        if Instant::now() >= deadline {
            return Err("deadline");
        }
        if reply.len() > MAX_REPLY {
            return Err("oversized reply");
        }
        let (response, used) = frame::decode_response(&reply).map_err(|_| "invalid frame")?;
        if used != reply.len() || response.version != req.version || response.id != req.id {
            return Err("unexpected reply");
        }
        response.result.map_err(|_| "agent RPC error")
    };
    if call(1, RequestBody::Ping)? != ResponseBody::Pong {
        return Err("missing pong");
    }
    let mut cat = |id, path: &str| {
        let body = RequestBody::Exec {
            program: "/bin/busybox".into(),
            args: vec!["cat".into(), path.into()],
            cwd: None,
            env: vec![],
            timeout_ms: Some(2000),
        };
        match call(id, body)? {
            ResponseBody::ExecResult {
                exit_code: Some(0),
                signal: None,
                stdout,
                stderr,
                ..
            } if stderr.is_empty() => Ok(stdout),
            _ => Err("fixture command failed"),
        }
    };
    let line = cat(2, "/proc/sys/kernel/random/boot_id")?;
    let id = line.strip_suffix(b"\n").ok_or("missing boot ID newline")?;
    if id.len() != 36
        || !id.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            14 => *b == b'4',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => b.is_ascii_hexdigit() && !b.is_ascii_uppercase(),
        })
    {
        return Err("invalid boot ID");
    }
    if cat(3, "/sample")? != b"NanoVM ARM64 fixture v1\n" {
        return Err("sample mismatch");
    }
    String::from_utf8(id.to_vec()).map_err(|_| "invalid boot ID")
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::Response;
    use std::time::Duration;
    const ID: &str = "12345678-0123-4567-89ab-0123456789ab";
    fn exec(data: &[u8]) -> ResponseBody {
        ResponseBody::ExecResult {
            exit_code: Some(0),
            signal: None,
            stdout: data.to_vec(),
            stderr: vec![],
            duration_ms: 1,
        }
    }
    fn encode(id: u64, version: u32, body: ResponseBody) -> Vec<u8> {
        let mut frame = vec![];
        frame::encode_response(
            &Response {
                version,
                id: RequestId(id),
                result: Ok(body),
            },
            &mut frame,
        )
        .unwrap();
        frame
    }
    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }
    #[test]
    fn check_commands_and_shared_deadline() {
        let end = deadline();
        let mut n = 0;
        let result = verify(end, |port, bytes, until| {
            n += 1;
            assert_eq!((port, until), (1024, end));
            let (req, len) = frame::decode_request(bytes).unwrap();
            assert_eq!((len, req.version, req.id), (bytes.len(), 1, RequestId(n)));
            let body = match (n, req.body) {
                (1, RequestBody::Ping) => ResponseBody::Pong,
                (
                    2 | 3,
                    RequestBody::Exec {
                        program,
                        args,
                        cwd: None,
                        env,
                        timeout_ms: Some(2000),
                    },
                ) => {
                    assert_eq!(program, "/bin/busybox");
                    assert!(env.is_empty());
                    assert_eq!(
                        args,
                        [
                            "cat",
                            if n == 2 {
                                "/proc/sys/kernel/random/boot_id"
                            } else {
                                "/sample"
                            }
                        ]
                    );
                    if n == 2 {
                        exec(format!("{ID}\n").as_bytes())
                    } else {
                        exec(b"NanoVM ARM64 fixture v1\n")
                    }
                }
                _ => panic!("unexpected command"),
            };
            Ok(encode(n, 1, body))
        });
        assert_eq!(result.unwrap(), ID);
        assert_eq!(n, 3);
    }
    #[test]
    fn expired_and_failed_transports_stop() {
        assert_eq!(verify(Instant::now(), |_, _, _| panic!()), Err("deadline"));
        assert_eq!(
            verify(deadline(), |_, _, _| Err("disconnected")),
            Err("disconnected")
        );
    }
    #[test]
    fn reject_malformed_and_out_of_sequence() {
        let pong = encode(1, 1, ResponseBody::Pong);
        for bad in [
            vec![0; MAX_REPLY + 1],
            pong[..pong.len() - 1].to_vec(),
            pong.repeat(2),
            encode(1, 2, ResponseBody::Pong),
            encode(2, 1, ResponseBody::Pong),
            encode(1, 1, exec(b"")),
        ] {
            let mut once = Some(bad);
            assert!(verify(deadline(), |_, _, _| Ok(once.take().unwrap())).is_err());
        }
    }
    #[test]
    fn reject_bad_guest_results() {
        let mut failed = exec(b"NanoVM ARM64 fixture v1\n");
        if let ResponseBody::ExecResult { exit_code, .. } = &mut failed {
            *exit_code = Some(1)
        }
        let id = exec(format!("{ID}\n").as_bytes());
        for (boot, sample, error) in [
            (
                exec(b"00000000-0000-0000-0000-000000000000\n"),
                exec(b""),
                "invalid boot ID",
            ),
            (id.clone(), failed, "fixture command failed"),
            (id, exec(b"wrong"), "sample mismatch"),
        ] {
            let mut replies = [
                encode(1, 1, ResponseBody::Pong),
                encode(2, 1, boot),
                encode(3, 1, sample),
            ]
            .into_iter();
            assert_eq!(
                verify(deadline(), |_, _, _| Ok(replies.next().unwrap())),
                Err(error)
            );
        }
    }
}
