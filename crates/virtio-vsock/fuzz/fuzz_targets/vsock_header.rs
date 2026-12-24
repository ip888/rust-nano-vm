//! Fuzz target: guest-controlled vsock header parsing.
//!
//! Exercises [`VsockHeader::from_bytes`] against arbitrary byte
//! inputs. The parser lives on the critical guest→host path — every
//! rx-queue frame is handed to it — so it must never panic on
//! adversarial input, whatever the length or shape.
//!
//! Run with:
//! ```sh
//! cargo +nightly fuzz run vsock_header
//! ```

#![no_main]

use libfuzzer_sys::fuzz_target;
use virtio_vsock::VsockHeader;

fuzz_target!(|data: &[u8]| {
    // Property: from_bytes never panics on any byte sequence. Errors
    // are expected and fine; panics are bugs.
    let _ = VsockHeader::from_bytes(data);
});
