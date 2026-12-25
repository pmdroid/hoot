# Sandbox guest daemon and protocol

Hoot talks to `hoot-guestd`, the daemon inside each sandbox VM, over a private virtio-serial port. The guest has no model client, network service or agent of its own. Interactive scratch work and the later Rig Implementer use the same protocol.

- `crates/hoot-sandbox-protocol` holds the message types, the framing and the host client (`client::GuestClient`).
- `crates/hoot-guestd` holds the daemon. The guest image builds and installs only this crate.

## Transport

QEMU backs a named port with a per-VM Unix socket that only the Hoot worker can open. QMP keeps its own socket and never carries this protocol.

```text
-chardev socket,id=hootctl,path=<private dir>/guestd.sock,server=on,wait=off
-device virtio-serial-pci -device virtserialport,chardev=hootctl,name=org.hoot.guestd.0
```

Inside the guest the port is `/dev/virtio-ports/org.hoot.guestd.0`. The guest image must keep it owned by root with mode 0600. The daemon runs as root, refuses to start when anyone else could open the device, and runs every command as the unprivileged user given with `--run-as UID:GID`, with no supplementary groups and `no_new_privs` set. The device descriptor is close-on-exec, so commands never inherit it.

## Frames

Each frame is a four-byte big-endian length and that many bytes of JSON, at most 64 KiB. Both sides check the length before reading the body. Unknown fields are refused. A truncated, oversized or malformed frame, or a request ID that does not increase, closes the session. The daemon keeps running and serves the next session.

## Session

1. The host sends `hello` with its version range and the job ID. The daemon picks the highest common version, binds itself to the job on the first hello and answers `hello_ok` with its instance ID and limits. Without a common version, or for another job, it answers an error and closes the session. The client also refuses a `hello_ok` outside its range.
2. `exec` starts a command (argv, optional cwd and environment, deadline, per-stream output limit). With `stream` set, the daemon pushes `output` chunks with contiguous offsets and then one `finished`. Without it, the host reads output with `poll`.
3. `poll` reads retained output from given offsets. An offset past the retained output, an unknown operation or another job is refused. Polling never starts a command again and never moves its deadline.
4. `cancel` stops a running command: SIGTERM to its process group, then SIGKILL after a grace period.

`finished` reports the terminal state (`exited` with its code, `signaled`, `timed_out`, `cancelled` or `spawn_failed`), the elapsed time, and for each stream the bytes kept, the bytes written and whether output was truncated.

## Operations, retries and reruns

Every command has an operation ID that stays the same across transport retries.

- Sending the same ID with the same arguments replays the operation. The daemon answers `accepted` with `replay: true`, streams the retained output from the start, and never runs the command again.
- Reusing an ID with different arguments is refused with `operation_conflict`.
- A deliberate rerun uses a new ID and names the earlier one in `rerun_of`. The arguments must match.
- Each `exec` carries the daemon instance the host expects. A restarted daemon has lost its operations, so it refuses the request with `instance_mismatch` instead of running it. The client checks this before sending a retry.
- The client never resends anything by itself. A connection lost before `accepted` returns `Ambiguous`, and one lost while streaming returns `Interrupted`. The caller decides whether to resume.
- The daemon keeps the output of a bounded number of operations. It remembers the IDs and arguments of older ones and answers `expired` instead of running them again.

## Bounds

The host treats every guest frame as untrusted. Output past the requested limit, offsets out of order, responses for requests that are not pending, wrong operations and inconsistent summaries close the session. The client offers only the protocol's operations and never runs a host command or touches a host path for the guest.

Memory stays bounded on both sides: frames are capped, each command keeps at most its output limit per stream, the daemon retains a fixed number of operations and limits concurrent commands, and a slow host only slows its own stream while the command keeps running and extra output is counted and dropped.

## Still to check in a real VM

The tests run the daemon and client over in-memory streams and a Unix socket pair. Once the microVM boots (PAS-4538), the readiness handshake and a streamed fixture still need to run through QEMU's virtio-serial port, with the guest image (PAS-4540) installing the daemon, its udev rule for the device and its service unit, and the supervisor (PAS-4542) creating the socket.
