# Private KVM preset trial

This experimental console serves one operator on the same trusted Linux
x86-64 workstation. It accepts only the bundled Rust WarmSeed sample from
the verified 0.0.4-rc2 archive. It never accepts uploads, paths, VM IDs,
shell text, extra worker counts or external credentials from a browser.

1. Follow the [local setup](../../docs/local.md) for the real rc2 bundle.
   Verify the downloaded archive, unpack it in a private directory, then run
   `./nanovm local doctor` and `./nanovm local setup` there.
2. Set `pkg` to that directory. Use an unprivileged private terminal at
   the source checkout with Linux KVM and /usr/bin/python3 version 3.11+.
3. Run `python3 -B tools/private-console/console.py "$pkg"`. Open the
   printed 127.0.0.1 URL in a private window. Enter the one-use code, then
   choose **Run trial**. Keep the terminal private. Never forward the port.
4. Check that three distinct workers each return counter 1. Press **Stop
   and close** or Ctrl+C. Wait for the terminal to report cleaned=true.
   If blocked or interrupted, verify that the owned processes, sockets,
   guest directories and KVM handles are gone before restarting.

The process admits one browser session and one trial, with a single
snapshot and three sequential workers. Concurrent launches in the same
network namespace contend for a single Linux abstract socket. A session
expires 120 seconds after launch or after 30 seconds without contact once
claimed. Stop revokes access. The current bounded CLI operation can finish
during shutdown. A missing cleanup acknowledgment fails the run.

Host, origin, bearer and anti-CSRF checks protect the loopback API. Session
credentials stay in page memory. The controller stages digest-checked files
in a private directory and the CLI creates its own authenticated local
control plane. The page exposes opaque display IDs and timings from the
verified fixture only. Retain redacted results yourself if needed.
Do not use on a shared or hostile workstation or behind a proxy. This is
a developer trial without a multi-tenant security assessment.

Run `python3 -B -m unittest discover -s tools/private-console` to check
authentication, origin, expiry, quotas and refusal cases without KVM.

The console requires an active systemd user manager with support for
transient services. Each authenticated worker request has its own
idempotency key. The page sends the next request only after seeing the
previous result. Before launch and each fork the controller requires
1350 MiB available RAM, 1750 MiB free on /var/tmp and full memory
pressure avg10 below 1%. The pinned CLI also runs its own doctor checks.

Each per-trial service has a 140-second maximum lifetime and a five-second
stop timeout. The service includes the engine and workers even when they
start new sessions. An unconfirmed shutdown leaves a marker at
`/var/tmp/nanovm-private-<uid>.pending`. Stop and inspect the named
user unit with `systemctl --user status` and `systemctl --user stop`.
Verify the marker owner and unit identity first. Check for leftover
private work directories and sockets in /var/tmp, and inspect
`fuser /dev/kvm`. Remove only your own marker after reconciling those
resources. A blocked run or wrong result exits unsuccessfully even if
the CLI performed cleanup. The console keeps no result history on disk.
