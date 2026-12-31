# Digest-selected local OCI scratch images

Use a trusted, local [OCI image layout](https://specs.opencontainers.org/image-spec/image-layout/)
with a known manifest SHA-256 obtained independently. This experiment reads
two kinds of files into memory, an executable and its named data fixtures.
It never extracts an image filesystem, runs the application on the host,
invokes Docker or uses a registry. The restricted profile is unsuitable
for general container images.

- Supply oci-layout version 1.0.0 and index.json with one matching
  linux/amd64 descriptor. Metadata is limited to 64 KiB per object.
  Only SHA-256 descriptors with exact lengths are accepted.
- Use 1–8 [uncompressed layers](https://specs.opencontainers.org/image-spec/layer/)
  totaling at most 40 MiB. Each layer accepts up to 64 POSIX ustar entries.
  Only app, data and data/NAME plus corresponding whiteouts are allowed.
  Whiteouts and opaque markers remove lower entries before same-layer writes.
  Links, devices, special modes, traversal, PAX extensions and compressed
  layers fail. A file called app must be executable and readable by others.
  The final view must match the local manifest exactly.
- Provide [configuration](https://specs.opencontainers.org/image-spec/config/)
  with only architecture, os, rootfs and config. Require ordered diff_ids.
  Use Entrypoint starting with /app, optional Cmd, WorkingDir /tmp and
  User "65534". Arguments must equal the locally approved literal argv.
  The guest runs without inherited environment. No image-specific hooks,
  other user settings, annotations, environment or mounts are accepted.

Example for the Rust worker in a prepared layout containing app and
data/fixture.txt. Follow the [dynamic setup](dynamic.md) first. Set
`layout` to the directory and `digest` to the complete sha256: value.
Omit the runtime flag for a [static binary](../../docs/static-quickstart.md).

```bash
printf '%s\n' '{"binary":"app","fixtures":["fixture.txt"],"memory_mib":192,"ready_file":"ready","fork_ack":true}' >"$work/oci-rust.json"
python3 -B tools/demo/binary.py run "$work/oci-rust.json" "$work/oci-run" \
    --oci-layout "$layout" --oci-digest "$digest" --runtime-dir "$work/runtime" \
    --kernel "$pkg/guest/kernel" --busybox "$pkg/guest/busybox" \
    --agent "$pkg/guest/nanovm-agent" --bin-dir "$pkg" --demo rust --forks 3
```

Use `python3 -B -m unittest discover -s tools/demo` to exercise synthetic
two-layer fixtures and refusal cases without KVM. The same binary checks
apply to local files and image bytes. Digest checks establish integrity
relative to the supplied digest. They do not establish trust in the author.
