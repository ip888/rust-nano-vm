// SPDX-License-Identifier: Apache-2.0 OR MIT
//
// Test-only helper for `g4_fork_entropy_seal_boot::two_forks_see_different_urandom_bytes`.
// Reads 64 bytes from /dev/urandom and prints them as 128 lowercase hex
// characters (no spaces, no newline). Only used inside the forked guest
// through the agent's exec RPC, so the agent image doesn't need to carry
// a shell just for the one `head|od|tr` pipeline the test needs.
//
// Shipped in the `agent-fork-test` initramfs variant only. The real
// `agent` image stays minimal: agent binary + /dev + /init.

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

enum { N = 64 };

int main(void) {
    int fd = open("/dev/urandom", O_RDONLY);
    if (fd < 0) {
        fprintf(stderr, "urandom-hex: open /dev/urandom: %s\n", strerror(errno));
        return 1;
    }
    unsigned char buf[N];
    ssize_t got = 0;
    while (got < (ssize_t)sizeof buf) {
        ssize_t n = read(fd, buf + got, sizeof buf - got);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0) {
            fprintf(stderr, "urandom-hex: read: %s\n", strerror(errno));
            close(fd);
            return 1;
        }
        if (n == 0) {
            // /dev/urandom cannot EOF; if it does, something is
            // seriously wrong — report distinctly rather than
            // printing `strerror(0)` which is "Success".
            fprintf(stderr, "urandom-hex: unexpected EOF on /dev/urandom\n");
            close(fd);
            return 1;
        }
        got += n;
    }
    close(fd);
    char out[2 * N + 1];
    static const char hex[] = "0123456789abcdef";
    for (int i = 0; i < N; i++) {
        out[2 * i] = hex[buf[i] >> 4];
        out[2 * i + 1] = hex[buf[i] & 0xF];
    }
    out[2 * N] = '\0';
    // stdout only; no trailing newline so the test can compare strings
    // without a trim.
    if (fputs(out, stdout) == EOF) return 1;
    return 0;
}
