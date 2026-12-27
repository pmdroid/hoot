# Sandbox guest daemon and protocol

Hoot talks to `hoot-guestd`, the daemon inside each sandbox VM, over a private virtio-serial port. Interactive work and background Implementer jobs use the same protocol. The model client stays on the host.

- `crates/hoot-sandbox-protocol` holds the message types, the framing and the host client (`client::GuestClient`).
- `crates/hoot-guestd` holds the daemon. The guest image builds and installs only this crate.

## Building and running

Build a static binary for the guest image (`images/guest/build.sh` takes it as `GUESTD`):

```sh
RUSTFLAGS="-C target-feature=+crt-static" cargo build --release --locked \
  -p hoot-guestd --target x86_64-unknown-linux-gnu
```

The image's `/usr/lib/hoot/run` starts it as `hoot-guestd --run-as 1000:1000 --workspace /workspace --home /home/sandbox`. It refuses to start without `--run-as` naming an unprivileged user, and refuses a control port that anyone but root could open.

## Transport

QEMU backs the port `org.hoot.guestd.0` with `guestd.sock` in the VM's private runtime directory, which only the Hoot worker can open (see [sandbox.md](sandbox.md) and `src/sandbox/qemu.rs`, whose `GUESTD_PORT` comes from this crate). QMP keeps its own socket and never carries this protocol.

[Approved outbound HTTPS](sandbox.md#optional-outbound-https) uses the
root-only device `org.hoot.outbound.0` backed by `outbound.sock`. The host
sends byte `0x01` and the guest echoes it to signal readiness. The guest
opens one yamux stream per CONNECT request to its loopback proxy. Ending
the job or handing off to a live preview closes all outbound streams.

Private live previews use a separate root-only device named `org.hoot.preview.0`
backed by `preview.sock`. Neither the control RPC nor QMP carries HTTP traffic.
The host registers a big-endian 16-bit loopback port, a one-byte operation ID
length and the operation ID. The daemon accepts only an unprivileged port whose
listener belongs to that command's process group and workload UID. After a
one-byte success response, Yamux multiplexes up to eight streams. Every stream
targets that listener. The daemon rechecks its inode and sends GoAway when
it disappears. The host terminates HTTP and WebSocket handshakes, checks
membership and owns the deadline. See [Live previews in Slack](sandbox.md#live-previews-in-slack).

Inside the guest the port is `/dev/virtio-ports/org.hoot.guestd.0`. The guest image must keep it owned by root with mode 0600. The daemon runs as root, refuses to start when anyone else could open the device, and runs every command as the unprivileged user given with `--run-as UID:GID`, with no supplementary groups and `no_new_privs` set. The device descriptor is close-on-exec, so commands never inherit it.

## Frames

Each frame is a four-byte big-endian length and that many bytes of JSON, at most 64 KiB. Both sides check the length before reading the body. Unknown fields are refused. A truncated, oversized or malformed frame, or a request ID that does not increase, closes the session. The daemon keeps running and serves the next session.

## Session

1. The host sends `hello` with its version range and the job ID. Its request ID is random, so the client can drop frames a previous connection left on the port before the hello is answered. The daemon picks the highest common version, binds itself to the job on the first hello and answers `hello_ok` with its instance ID and limits. Without a common version, or for another job, it answers an error and closes the session. The client also refuses a `hello_ok` outside its range.
2. `exec` starts a command (argv, optional cwd and environment, deadline, per-stream output limit). With `stream` set, the daemon pushes `output` chunks with contiguous offsets and then one `finished`. Without it, the host reads output with `poll`.
3. `poll` reads retained output from given offsets. An offset past the retained output, an unknown operation or another job is refused. Polling never starts a command again and never moves its deadline.
4. `cancel` stops a running command: SIGTERM to its process group, then SIGKILL after a grace period.

The daemon keeps the port open for its whole life, so data the host sends between sessions waits instead of being dropped. A virtio-serial port does not reliably tell the guest that the host disconnected, so a `hello` inside a session counts as a new connection: the daemon stops the old session's streams, drops their unsent frames and starts counting request IDs again. Commands keep running.

`finished` reports the terminal state (`exited` with its code, `signaled`, `timed_out`, `cancelled` or `spawn_failed`), the elapsed time, and for each stream the bytes kept, the bytes written and whether output was truncated.

## Operations, retries and reruns

Every command has an operation ID that stays the same across transport retries.

- Sending the same ID with the same arguments replays the operation. The daemon answers `accepted` with `replay: true`, streams the retained output from the start, and never runs the command again.
- Reusing an ID with different arguments is refused with `operation_conflict`.
- A deliberate rerun uses a new ID and names the earlier one in `rerun_of`. The arguments must match.
- Each `exec` carries the daemon instance the host expects. A restarted daemon has lost its operations, so it refuses the request with `instance_mismatch` instead of running it. The client checks this before sending a retry.
- The client never resends anything by itself. A connection lost before `accepted` returns `Ambiguous`, and one lost while streaming returns `Interrupted`. The caller decides whether to resume.
- The daemon keeps the output of a bounded number of operations. It remembers the IDs and arguments of older ones and answers `expired` instead of running them again.

## File edits

The protocol has no file operations. An edit is a command: the host runs `/usr/libexec/hoot/hoot-guestd edit --workspace /workspace PATCH` as the workload account, and the helper prints one JSON result (`applied` with the changed paths, `conflict` or `refused`). Because the patch is part of the command, an edit gets the same operation IDs, replays and `rerun_of` as any other command, and a retried edit is never applied twice. The patch types live in `hoot_sandbox_protocol::edit`.

A patch (at most 24 KiB, 32 changes) adds, updates, moves, deletes or writes whole files by path relative to the workspace. A `write` change creates a file or replaces an existing regular file and keeps its mode; `add` refuses a file that exists. An update replaces text by context: each hunk's `old` text must appear exactly once in the file as it stands, so an edit made against a stale copy is a conflict. Files are UTF-8 and at most 1 MiB.

- Both sides refuse absolute paths, `.` and `..`, empty components, control characters, backslashes and two changes to the same file or to a file and its directory.
- The helper walks every path from the workspace one component at a time with `O_NOFOLLOW` and refuses any path that goes through a symbolic link, so an edit never leaves the workspace.
- It checks every change before it writes anything, writes each file through a temporary file and a rename, and puts back what it already wrote if a later write fails. A refused or conflicting patch leaves the workspace as it was.

The host checks the helper's answer against the patch it sent and treats an answer that names other paths as unknown, never as applied.

## File reads and searches

Reads are commands too: the host runs `/usr/libexec/hoot/hoot-guestd fs --workspace /workspace REQUEST` as the workload account, and the helper prints one JSON result (`read`, `glob`, `grep`, `failed` or `refused`) of at most 64 KiB. The request types and limits live in `hoot_sandbox_protocol::fs`.

- `read` returns lines `start_line..=end_line` of one file as `NUMBER<TAB>TEXT`, at most 2000 lines and 48 KiB, with lines over 2000 bytes cut. It gives `total_lines`, `truncated` and `next_line`. Files over 8 MiB and files with NUL bytes are refused.
- `glob` returns workspace-relative paths of regular files matching a pattern (`*` stays inside a directory, `**` crosses them), at most 500 and 48 KiB, with `next_after` to continue.
- `grep` searches for a literal or a regular expression, optionally in one file or directory and only in files matching a glob. It returns at most 100 matches and 48 KiB, each with its line number and up to 5 context lines, with `next_cursor` to continue. Binary files and files over 4 MiB are skipped, and one search reads at most 32 MiB.
- Paths are sorted component by component (`a/b` before `a.txt`), which is the order the helper walks directories in, so a continuation never skips or repeats a path. A walk looks at most 20,000 entries and then stops with a continuation.
- The helper walks every path without following symbolic links, opens only directories and regular files, skips `.git` and never opens a device, socket or pipe.

The host checks every answer against its request (paths inside the workspace and the directory asked for, sorted after the continuation, line numbers that add up) and treats one that does not fit as unknown.

## Commands and edits from a turn

`src/sandbox/ops.rs` holds the operations behind `sandbox_exec` and `sandbox_edit`. They are not offered to a turn yet: that waits for `sandbox_open` (PAS-4559) and the VM lease (PAS-4542, PAS-4543).

- Each operation asks the sandbox policy again (`policy::recheck` with `Exec` or `Edit`) before anything reaches the guest.
- Operations of one sandbox run one at a time, in the order they were asked for.
- A command runs through `/bin/sh -c` in the workspace, or a workspace-relative `cwd`, for the shorter of 120 seconds and what the run has left. Cancelling stops its process group in the guest.
- The report gives the terminal state, exit code, elapsed time and the first and last 6 KiB of each stream, with control characters dropped and truncation counted, and marks the output as untrusted. The guest keeps at most 1 MiB of each stream from the start.
- The caller supplies each operation ID. The same ID with the same arguments replays the result; with other arguments it is refused before the guest. A new ID with the same arguments as an earlier operation is sent as a deliberate rerun. A lost result is reported as lost and never sent again by itself.

### Foreground and background commands

`src/sandbox/shell.rs` holds `shell`, `shell_output` and `shell_stop`, which replace `sandbox_exec` as the model's command tools. `shell` sends the same `/bin/sh -c` command through the same session, policy check, operation IDs and limits, but starts it detached (`stream: false`) and reads it with `poll`, so a command can outlive the call that started it. The daemon needed no change: it already keeps detached operations running and pollable. Registering the tools and keeping each run's session and process table come with `sandbox_start` (PAS-4576).

- A foreground command is waited for up to 30 seconds or its timeout, whichever is shorter, and reported like `sandbox_exec`. One still running after that keeps running, and the result carries a process ID and a cursor. `background: true` returns the process ID at once.
- Every command keeps the deadline it started with: the shorter of its timeout (120 seconds unless the call sets one, at most an hour) and what the run has left. The guest stops it then, and a host read that finds a command more than five seconds past its deadline stops it too.
- `shell_output(process_id, wait_ms?, cursor?)` returns up to 12 KiB of each stream after the cursor (or after the last read), the next cursor and the state: running, completed, failed, timed out or cancelled. `wait_ms` waits at most 30 seconds for new output or the end. Reading is a `poll`: it never starts the command again and never moves its deadline.
- `shell_stop(process_id)` cancels that operation in the guest, which stops its process group, so the command's children stop with it and other commands keep running.
- Process IDs are 128 random bits (`proc_` and 32 hex digits), never the guest's operation ID and never reused. Each belongs to the run that started it; another run's ID reads as `unknown_process`. When the sandbox closes, `Processes::close_all` cancels every running command, and every ID reads as `expired` from then on.
- `Processes::poll_finished` returns each process that ended exactly once, leaving out those whose end a tool result already showed. Completion notifications (PAS-4581) call it.

### Background completion notices

The model learns that a background command ended without asking for it, before its next turn, and never through Slack.

- After each successful tool result in a run with an open sandbox, Hoot calls `Processes::poll_finished` and adds what ended to that result: a `background_finished` field on a JSON result, or a line after any other text. Each notice has the process ID, the end state, the exit code when there is one, the elapsed time and the last 600 bytes of each stream, with control characters dropped, marked as untrusted data. `shell_output` reads the rest.
- Each end is reported once. An end the model already saw in a `shell`, `shell_output` or `shell_stop` result is not reported, and a notice already given is not given again on a retry.
- A `wait` in a run with an open sandbox ends early when a background command ends, so the run can carry on within the lease and budget it already has. The early wake is still charged as the whole wait. Without a sandbox, `wait` is unchanged.
- A stopped or finished sandbox reports nothing. Its process table is closed, so a command that ends after teardown never reaches the run, and no notice starts or extends a run.
- A process that left its process group (with `setsid`, say) is not reached by `shell_stop` or `close_all`; the VM's teardown ends it with the guest.
- The guest has only loopback. Other commands in that guest can reach local servers. A private preview can forward requests to its registered port.

## Workspace file tools

`src/sandbox/files.rs` holds the file tools that the main agent and the Implementer share: `read`, `glob`, `workspace_grep`, `edit`, `write` and `patch`. The turn's repository snapshot tools already use `grep`, `read_file` and `list_dir`, so the workspace search is `workspace_grep`. Registering the tools for a turn comes with `sandbox_start` (PAS-4576).

- Each tool is one guest command in the open session, so it takes the same gate, ordering, operation IDs and replays as `sandbox_exec`. Reads ask the policy with `Read`, changes with `Edit`.
- `read`, `glob` and `workspace_grep` run the `fs` helper above. `edit` is one exact `old` to `new` replacement that must match once. `write` creates a file and replaces an existing one only with `overwrite: true`. `patch` is the multi-file patch of `sandbox_edit`, applied whole or not at all.
- Paths are checked on the host before anything is sent and walked again in the guest. Reports drop control characters and are marked as untrusted data.

## Bounds

The host treats every guest frame as untrusted. Output past the requested limit, offsets out of order, responses for requests that are not pending, wrong operations and inconsistent summaries close the session. The client offers only the protocol's operations and never runs a host command or touches a host path for the guest.

Memory stays bounded on both sides: frames are capped, each command keeps at most its output limit per stream, the daemon retains a fixed number of operations and limits concurrent commands, and a slow host only slows its own stream while the command keeps running and extra output is counted and dropped.

## Checked in a microVM, still to check on KVM

The tests run the daemon and client over in-memory streams and a Unix socket pair. The daemon has also run inside a microVM started with the exact QEMU arguments from `src/sandbox/qemu.rs`, under software emulation (TCG) with an Ubuntu 6.8 kernel and a BusyBox root: the handshake, a streamed fixture with its exit code, output truncation, cancellation, a replay over a new connection, job binding and version refusal all worked, commands ran as uid 65534, and they could not open the control port, which devtmpfs creates as root with mode 0600.

Still open: a run on a KVM host (PAS-4538), the production guest image installing the daemon with a udev rule and service unit (PAS-4540), and the supervisor connecting to `guestd.sock` (PAS-4542).
