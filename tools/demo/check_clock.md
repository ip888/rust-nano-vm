# Check the guest clock after a restore

Use the Python catalogue and kernel prepared in [the demo guide](README.md).
This check requires a worker and a guest agent that support the timed
fork notification. Rebuild the guest archive with the updated agent.
For the Node catalogue, use the Node archive and its OCI kernel profile.

Run on an idle Linux x86-64 KVM host. The registry, server, kernel and
guest archive must all be trusted. Use a fresh output path for each trial.

```sh
timeout -k 25s 160s python3 -B tools/demo/check_clock.py "$work/clock" python \
  --kernel tools/kernel/cache/bzImage-jvm --archive "$work/python.cpio.gz" \
  --server target/release/nanovm-control-plane \
  --worker target/release/nanovm-vmm-child --jailer target/release/nanovm-jailer
```

The test adds `NANOVM_AGENT_FORK_CLOCK=1` to this private template's
kernel command line. These reference guests pass that variable to the
agent. Other init systems may discard it. The seed still needs normal
boot-time clock initialization.

The test captures the seed, removes it and waits six seconds before
restoring two children sequentially. Each child must have a new fork
ID, an advancing wall clock within two seconds of the host, and a valid
HTTP 200 response with the captured counter. The first clock sample
comes before the HTTP probe. No client command sets the children's time.
The evidence is in whole seconds. It cannot establish clock accuracy at
the first resumed instruction.

If the guest clock is stale, check that both binaries were updated and
that the image passes the flag to the agent. Keep the default mandatory
entropy seal enabled. An older worker will reject an opted-in agent.
An older agent can ignore the flag, which the aged-snapshot check helps
detect.
