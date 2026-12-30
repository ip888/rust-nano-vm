# NanoVM demo 0.1.0-rc1

This is an offline simulation. Nothing runs inside a VM. The executable uses
NanoVM's Rust Hypervisor interface and its mock backend for real lifecycle
transitions. The mock saves configuration and lifecycle state in memory.
The demo copies a small counter and fixture separately. Workers run in
sequence. There is no guest code, isolation, disk snapshot or timing result.
Use the Linux x86-64 KVM bundle separately to run a trusted application.

After verifying the archive checksum and extracting it, open a terminal in
this folder. On Windows use PowerShell and replace `./nanovm-demo` with
`.\nanovm-demo.exe`. Respect your system's download and signing policies.

1. Run `./nanovm-demo doctor` to check the OS, architecture and version.
2. Run `./nanovm-demo run --workers 2`. Expect two different fork IDs
   within the session, both with counter 1. Look for backend "simulation".
3. Stop is automatic. Expect cleaned true and exit 0. Delete the folder
   when finished. There is no service to uninstall.

For interactive use, start `./nanovm-demo session`. Type these lines, one at
a time. The same steps also work with the Linux bundle's local session.

```text
prepare
snapshot
scale
scale --workers 2
status
stop
```

Look for three forks, zero remaining guests and one snapshot before stop.
IDs are session-local. Use 1, 2 or 4 workers. End of input also cleans up.
Type cancel to stop with a nonzero exit in the simulator. Invalid commands
fail closed and end the session. Ctrl-C ends the process and discards RAM.
No files or processes are created by the sample.

`./nanovm-demo plan --workers 2` prints session commands only. Inspect them
before using them on an authorized Linux x86-64 host. No connection is made.
