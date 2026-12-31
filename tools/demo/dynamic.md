# Trusted dynamic Linux amd64 preview

This source-only experiment runs the existing Rust worker and Go HTTP
service as dynamically linked guests. Use an unprivileged Intel or AMD
Linux KVM account with the [static prerequisites](../../docs/static-quickstart.md),
a verified unpacked rc2 directory in `pkg`, Python 3.11+, curl, bsdtar,
gcc, Go and Rust. Current hardware evidence covers Intel only.
Run from the repository root with a private directory on a local filesystem.

```bash
set -euo pipefail
(cd "$pkg" && ./nanovm local doctor && ./nanovm local setup)
work=$(mktemp -d)
bash tools/demo/prepare-runtime.sh "$work/runtime"
src=tools/demo/apps/static
cp "$src"/{fixture.txt,go.json,rust.json} "$work"
rustc --edition=2021 -C panic=abort -O "$src/worker.rs" -o "$work/worker"
CGO_ENABLED=1 GOOS=linux GOARCH=amd64 go build -trimpath -ldflags '-linkmode external' -o "$work/service" "$src/service.go"
for demo in rust go; do
    python3 -B tools/demo/binary.py run "$work/$demo.json" "$work/out-$demo" \
        --runtime-dir "$work/runtime" --demo "$demo" --forks 3 \
        --kernel "$pkg/guest/kernel" --busybox "$pkg/guest/busybox" \
        --agent "$pkg/guest/nanovm-agent" --bin-dir "$pkg"
done
```

The opt-in flag selects glibc ET_EXEC or PIE with interpreter
`/lib64/ld-linux-x86-64.so.2`. The packer reads program headers and
DT_NEEDED without running ldd or the application. It uses only the pinned
Debian trixie libc6 and libgcc-s1 files, checked against package hashes
from the signed amd64 index and then individual file hashes. No host
library search or download occurs in the packer. Without the flag the
original static ET_EXEC contract applies.

Use trusted binaries only. The check limits direct dependencies to glibc,
the loader, libresolv and libgcc_s. It rejects search paths, audit modules
and filter directives. It cannot infer dlopen dependencies or guarantee
glibc symbol versions. Rebuild against the pinned guest ABI if startup
fails. Keep the runtime private. Any distribution needs a license and
source review. Inspect server.log on failure and retain failed trials.
