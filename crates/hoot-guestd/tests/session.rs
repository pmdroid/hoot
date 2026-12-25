//! The daemon and the host client end to end, over in-memory streams and a
//! Unix socket pair standing in for the virtio-serial port.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hoot_guestd::device::FdStream;
use hoot_guestd::{Daemon, DaemonConfig, SessionEnd};
use hoot_sandbox_protocol::client::{ClientConfig, ClientError, ExecEvent, GuestClient};
use hoot_sandbox_protocol::{
    Bytes, CommandSpec, ErrorCode, ExecRequest, GuestFrame, GuestLimits, HelloOk, HostFrame,
    InstanceId, JobId, MAX_FRAME_BYTES, OperationId, Outcome, OutputChunk, PollRequest, Request,
    Response, StreamKind, encode_frame, read_frame, write_frame,
};
use tokio::io::{AsyncWriteExt, DuplexStream, duplex};
use tokio::task::JoinHandle;

fn workspace() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hoot-guestd-test-{}", uuid_like()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn config(workspace: PathBuf) -> DaemonConfig {
    DaemonConfig {
        workspace,
        home: None,
        run_as: None,
        limits: GuestLimits {
            max_output_limit: 1 << 20,
            max_timeout_ms: 30_000,
            max_concurrent: 4,
        },
        max_retained_ops: 32,
        max_remembered_ops: 64,
        kill_grace: Duration::from_millis(500),
    }
}

fn daemon() -> (Arc<Daemon>, PathBuf) {
    let dir = workspace();
    (Daemon::new(config(dir.clone())), dir)
}

fn job() -> JobId {
    JobId::new("job-1").unwrap()
}

fn op(name: &str) -> OperationId {
    OperationId::new(name).unwrap()
}

fn sh(script: &str, timeout_ms: u64, output_limit: u32) -> CommandSpec {
    CommandSpec {
        argv: vec!["sh".into(), "-c".into(), script.into()],
        cwd: None,
        env: vec![],
        timeout_ms,
        output_limit,
    }
}

fn serve(daemon: &Arc<Daemon>) -> (DuplexStream, JoinHandle<SessionEnd>) {
    let (host, guest) = duplex(64 * 1024);
    let daemon = daemon.clone();
    (host, tokio::spawn(async move { daemon.serve(guest).await }))
}

async fn connect(daemon: &Arc<Daemon>) -> (GuestClient, JoinHandle<SessionEnd>) {
    let (host, session) = serve(daemon);
    let client = GuestClient::connect(host, job(), ClientConfig::default())
        .await
        .unwrap();
    (client, session)
}

async fn send(stream: &mut DuplexStream, id: u64, request: Request) {
    write_frame(stream, &HostFrame { id, request }, MAX_FRAME_BYTES)
        .await
        .unwrap();
}

async fn recv(stream: &mut DuplexStream) -> Option<GuestFrame> {
    read_frame(stream, MAX_FRAME_BYTES).await.unwrap()
}

fn hello(id_job: JobId) -> Request {
    Request::Hello {
        min_version: 1,
        max_version: 1,
        job: id_job,
    }
}

fn error_code(frame: &GuestFrame) -> ErrorCode {
    match &frame.response {
        Response::Error(body) => body.code,
        other => panic!("expected an error, got {other:?}"),
    }
}

#[tokio::test]
async fn handshake_ping_and_streamed_round_trip() {
    let (daemon, _dir) = daemon();
    let (client, _session) = connect(&daemon).await;
    assert_eq!(client.info().version, 1);
    assert_eq!(&client.info().instance, daemon.instance());
    client.ping().await.unwrap();

    let script = "for i in 1 2 3; do echo line$i; done; echo oops >&2; exit 3";
    let output = client
        .run(op("fixture"), sh(script, 5000, 4096))
        .await
        .unwrap();
    assert_eq!(output.stdout, b"line1\nline2\nline3\n");
    assert_eq!(output.stderr, b"oops\n");
    assert_eq!(output.finished.outcome, Outcome::Exited { code: 3 });
    assert!(!output.replay);
    assert!(!output.finished.stdout.truncated);
    assert_eq!(output.finished.stdout.total, 18);
}

#[tokio::test]
async fn works_over_a_socket_pair_like_the_virtio_port() {
    let (daemon, _dir) = daemon();
    let (guest, host) = std::os::unix::net::UnixStream::pair().unwrap();
    let guest = FdStream::new(guest.into()).unwrap();
    host.set_nonblocking(true).unwrap();
    let host = tokio::net::UnixStream::from_std(host).unwrap();
    let session = {
        let daemon = daemon.clone();
        tokio::spawn(async move { daemon.serve(guest).await })
    };
    let client = GuestClient::connect(host, job(), ClientConfig::default())
        .await
        .unwrap();
    let output = client
        .run(op("over-socket"), sh("printf hello", 5000, 64))
        .await
        .unwrap();
    assert_eq!(output.stdout, b"hello");
    drop(client);
    assert_eq!(session.await.unwrap(), SessionEnd::Closed);
}

#[tokio::test]
async fn an_incompatible_host_range_fails_closed() {
    let (daemon, _dir) = daemon();
    let (host, session) = serve(&daemon);
    let config = ClientConfig {
        min_version: 2,
        max_version: 3,
        ..ClientConfig::default()
    };
    let error = GuestClient::connect(host, job(), config).await.unwrap_err();
    assert!(matches!(error, ClientError::Incompatible(_)), "{error:?}");
    let end = session.await.unwrap();
    assert!(
        matches!(&end, SessionEnd::Failed(reason) if reason.contains("versions")),
        "{end:?}"
    );
}

#[tokio::test]
async fn the_client_refuses_a_guest_that_picks_another_version() {
    let (host, mut guest) = duplex(64 * 1024);
    let fake = tokio::spawn(async move {
        let frame: HostFrame = read_frame(&mut guest, MAX_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        let reply = GuestFrame {
            id: frame.id,
            response: Response::HelloOk(HelloOk {
                version: 9,
                instance: InstanceId::new("fake").unwrap(),
                daemon: "fake".into(),
                limits: GuestLimits {
                    max_output_limit: 1,
                    max_timeout_ms: 1,
                    max_concurrent: 1,
                },
            }),
        };
        write_frame(&mut guest, &reply, MAX_FRAME_BYTES)
            .await
            .unwrap();
        // The client closes the session.
        read_frame::<_, HostFrame>(&mut guest, MAX_FRAME_BYTES).await
    });
    let error = GuestClient::connect(host, job(), ClientConfig::default())
        .await
        .unwrap_err();
    assert!(matches!(error, ClientError::Incompatible(_)), "{error:?}");
    assert!(matches!(fake.await.unwrap(), Ok(None)));
}

#[tokio::test]
async fn a_truncated_frame_ends_only_that_session() {
    let (daemon, _dir) = daemon();
    let (mut host, session) = serve(&daemon);
    host.write_all(&[0, 0, 0, 100]).await.unwrap();
    host.write_all(b"{\"id\":1").await.unwrap();
    drop(host);
    assert!(matches!(session.await.unwrap(), SessionEnd::Failed(_)));

    let (client, _session) = connect(&daemon).await;
    client.ping().await.unwrap();
}

#[tokio::test]
async fn an_oversized_frame_is_refused_before_it_is_read() {
    let (daemon, _dir) = daemon();
    let (mut host, session) = serve(&daemon);
    host.write_all(&u32::MAX.to_be_bytes()).await.unwrap();
    let frame = recv(&mut host).await.unwrap();
    assert_eq!(frame.id, 0);
    assert_eq!(error_code(&frame), ErrorCode::FrameTooLarge);
    assert!(recv(&mut host).await.is_none());
    assert!(matches!(session.await.unwrap(), SessionEnd::Failed(_)));
}

#[tokio::test]
async fn a_malformed_frame_closes_the_session() {
    let (daemon, _dir) = daemon();
    let (mut host, session) = serve(&daemon);
    host.write_all(&[0, 0, 0, 5]).await.unwrap();
    host.write_all(b"nope!").await.unwrap();
    let frame = recv(&mut host).await.unwrap();
    assert_eq!(error_code(&frame), ErrorCode::MalformedFrame);
    assert!(matches!(session.await.unwrap(), SessionEnd::Failed(_)));
}

#[tokio::test]
async fn requests_out_of_order_close_the_session() {
    let (daemon, _dir) = daemon();

    let (mut host, session) = serve(&daemon);
    send(&mut host, 1, Request::Ping {}).await;
    assert_eq!(
        error_code(&recv(&mut host).await.unwrap()),
        ErrorCode::NotNegotiated
    );
    assert!(matches!(session.await.unwrap(), SessionEnd::Failed(_)));

    let (mut host, session) = serve(&daemon);
    send(&mut host, 5, hello(job())).await;
    assert!(matches!(
        recv(&mut host).await.unwrap().response,
        Response::HelloOk(_)
    ));
    send(&mut host, 5, Request::Ping {}).await;
    let frame = recv(&mut host).await.unwrap();
    assert_eq!((frame.id, error_code(&frame)), (0, ErrorCode::OutOfOrder));
    assert!(matches!(session.await.unwrap(), SessionEnd::Failed(_)));
}

/// A virtio-serial port may not tell the guest that the host left, so a new
/// connection's hello can arrive inside the old session. It starts over, and
/// nothing from the old connection follows the new hello's answer.
#[tokio::test]
async fn a_hello_inside_a_session_starts_it_over() {
    let (daemon, _dir) = daemon();
    let (mut host, _session) = serve(&daemon);
    send(&mut host, 1, hello(job())).await;
    let Response::HelloOk(first) = recv(&mut host).await.unwrap().response else {
        panic!("no hello");
    };
    let ticker = Request::Exec(ExecRequest {
        job: job(),
        op: op("ticker"),
        instance: first.instance.clone(),
        rerun_of: None,
        command: sh("while :; do echo tick; sleep 0.01; done", 20_000, 1 << 20),
        stream: true,
    });
    send(&mut host, 2, ticker).await;
    // Let output pile up for the old connection.
    tokio::time::sleep(Duration::from_millis(300)).await;
    send(&mut host, 1, hello(job())).await;
    loop {
        let frame = recv(&mut host).await.unwrap();
        if let Response::HelloOk(again) = frame.response {
            assert_eq!(frame.id, 1);
            assert_eq!(again.instance, first.instance);
            break;
        }
        assert_eq!(
            frame.id, 2,
            "only the old stream may come before the answer"
        );
    }
    send(&mut host, 2, Request::Ping {}).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        recv(&mut host).await.unwrap(),
        GuestFrame {
            id: 2,
            response: Response::Pong {}
        }
    );
    // The command kept running and can still be cancelled.
    let cancel = Request::Cancel {
        job: job(),
        op: op("ticker"),
    };
    send(&mut host, 3, cancel).await;
    assert!(matches!(
        recv(&mut host).await.unwrap().response,
        Response::CancelOk {
            already_finished: false,
            ..
        }
    ));
}

#[tokio::test]
async fn the_client_drops_frames_left_from_an_earlier_connection() {
    let (host, mut guest) = duplex(64 * 1024);
    tokio::spawn(async move {
        let frame: HostFrame = read_frame(&mut guest, MAX_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        for stale in [frame.id.wrapping_add(9), 0, 2] {
            reply(&mut guest, stale, output("old", 0, b"old output")).await;
        }
        let hello = Response::HelloOk(HelloOk {
            version: 1,
            instance: InstanceId::new("fake").unwrap(),
            daemon: "fake".into(),
            limits: GuestLimits {
                max_output_limit: 1024,
                max_timeout_ms: 1000,
                max_concurrent: 1,
            },
        });
        reply(&mut guest, frame.id, hello).await;
        let ping: HostFrame = read_frame(&mut guest, MAX_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ping.id, frame.id + 1);
        reply(&mut guest, ping.id, Response::Pong {}).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    let client = GuestClient::connect(host, job(), ClientConfig::default())
        .await
        .unwrap();
    client.ping().await.unwrap();
}

/// A fake guest that answers the hello, reads one more request and then runs
/// `respond` with that request's ID.
async fn fake_guest<F, Fut>(respond: F) -> GuestClient
where
    F: FnOnce(DuplexStream, u64) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send,
{
    let (host, mut guest) = duplex(256 * 1024);
    tokio::spawn(async move {
        let frame: HostFrame = read_frame(&mut guest, MAX_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        let reply = GuestFrame {
            id: frame.id,
            response: Response::HelloOk(HelloOk {
                version: 1,
                instance: InstanceId::new("fake").unwrap(),
                daemon: "fake".into(),
                limits: GuestLimits {
                    max_output_limit: 1 << 20,
                    max_timeout_ms: 30_000,
                    max_concurrent: 1,
                },
            }),
        };
        write_frame(&mut guest, &reply, MAX_FRAME_BYTES)
            .await
            .unwrap();
        if let Ok(Some(frame)) = read_frame::<_, HostFrame>(&mut guest, MAX_FRAME_BYTES).await {
            respond(guest, frame.id).await;
        }
    });
    GuestClient::connect(host, job(), ClientConfig::default())
        .await
        .unwrap()
}

async fn reply(guest: &mut DuplexStream, id: u64, response: Response) {
    write_frame(guest, &GuestFrame { id, response }, MAX_FRAME_BYTES)
        .await
        .unwrap();
}

fn output(name: &str, offset: u64, data: &[u8]) -> Response {
    Response::Output(OutputChunk {
        op: op(name),
        stream: StreamKind::Stdout,
        offset,
        data: Bytes(data.to_vec()),
    })
}

#[tokio::test]
async fn the_client_rejects_output_out_of_order() {
    let client = fake_guest(|mut guest, id| async move {
        let accepted = Response::Accepted {
            op: op("a"),
            replay: false,
        };
        reply(&mut guest, id, accepted).await;
        reply(&mut guest, id, output("a", 5, b"late")).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    })
    .await;
    let mut handle = client.exec(op("a"), sh("true", 1000, 1024)).await.unwrap();
    let error = handle.next().await.unwrap_err();
    assert!(
        matches!(error, ClientError::Interrupted { .. }),
        "{error:?}"
    );
    assert!(matches!(
        client.ping().await,
        Err(ClientError::Untrusted(_))
    ));
}

#[tokio::test]
async fn the_client_rejects_output_over_the_requested_limit() {
    let client = fake_guest(|mut guest, id| async move {
        let accepted = Response::Accepted {
            op: op("a"),
            replay: false,
        };
        reply(&mut guest, id, accepted).await;
        reply(&mut guest, id, output("a", 0, &[b'x'; 8])).await;
        reply(&mut guest, id, output("a", 8, &[b'x'; 8])).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    })
    .await;
    let mut handle = client.exec(op("a"), sh("true", 1000, 10)).await.unwrap();
    assert!(matches!(
        handle.next().await.unwrap(),
        Some(ExecEvent::Output { .. })
    ));
    assert!(handle.next().await.is_err());
    assert!(matches!(
        client.ping().await,
        Err(ClientError::Untrusted(_))
    ));
}

#[tokio::test]
async fn the_client_rejects_answers_it_did_not_ask_for() {
    let client = fake_guest(|mut guest, id| async move {
        reply(&mut guest, id + 7, Response::Pong {}).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    })
    .await;
    assert!(matches!(
        client.ping().await,
        Err(ClientError::Untrusted(_))
    ));

    let client = fake_guest(|mut guest, id| async move {
        let wrong = Response::Accepted {
            op: op("someone-else"),
            replay: false,
        };
        reply(&mut guest, id, wrong).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    })
    .await;
    let error = client
        .exec(op("a"), sh("true", 1000, 10))
        .await
        .unwrap_err();
    assert_eq!(error, ClientError::Ambiguous { op: op("a") });
}

#[tokio::test]
async fn a_lost_connection_before_acceptance_is_ambiguous_and_not_retried() {
    let client = fake_guest(|guest, _id| async move {
        drop(guest);
    })
    .await;
    let error = client
        .exec(op("a"), sh("true", 1000, 10))
        .await
        .unwrap_err();
    assert_eq!(error, ClientError::Ambiguous { op: op("a") });
}

#[tokio::test]
async fn a_slow_consumer_gets_bounded_truncated_output() {
    let (daemon, _dir) = daemon();
    let (client, _session) = connect(&daemon).await;
    let command = sh("head -c 4000000 /dev/zero; echo done >&2", 10_000, 65_536);
    let handle = client.exec(op("flood"), command).await.unwrap();
    // Read nothing while the command writes far more than its limit.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let output = handle.collect().await.unwrap();
    assert_eq!(output.finished.outcome, Outcome::Exited { code: 0 });
    assert_eq!(output.stdout.len(), 65_536);
    assert_eq!(output.finished.stdout.retained, 65_536);
    assert_eq!(output.finished.stdout.total, 4_000_000);
    assert!(output.finished.stdout.truncated);
    assert_eq!(output.stderr, b"done\n");
}

#[tokio::test]
async fn a_disconnect_keeps_the_command_and_replay_never_reruns_it() {
    let (daemon, dir) = daemon();
    let command = sh("echo ran >> counter; sleep 0.5; echo finished", 5000, 1024);

    let (client, session) = connect(&daemon).await;
    let instance = client.info().instance.clone();
    let mut handle = client.exec(op("once"), command.clone()).await.unwrap();
    drop(client);
    let error = handle.next().await.unwrap_err();
    assert!(
        matches!(error, ClientError::Interrupted { .. }),
        "{error:?}"
    );
    assert_eq!(session.await.unwrap(), SessionEnd::Closed);

    let (client, _session) = connect(&daemon).await;
    loop {
        let result = client.poll(op("once"), 0, 0, 1024).await.unwrap();
        if let Some(finished) = result.finished {
            assert_eq!(finished.outcome, Outcome::Exited { code: 0 });
            assert_eq!(result.stdout.data.0, b"finished\n");
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let replay = client
        .resume(op("once"), command.clone(), &instance)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert!(replay.replay);
    assert_eq!(replay.stdout, b"finished\n");
    let counter = || std::fs::read_to_string(dir.join("counter")).unwrap();
    assert_eq!(counter(), "ran\n");

    // The same ID with other arguments is refused.
    let error = client
        .exec(op("once"), sh("echo other", 5000, 1024))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ClientError::Guest {
            code: ErrorCode::OperationConflict,
            ..
        }
    ));

    // A deliberate rerun is a new operation that runs again.
    let rerun = client
        .rerun(op("twice"), op("once"), command.clone())
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert!(!rerun.replay);
    assert_eq!(counter(), "ran\nran\n");

    // A rerun must repeat the same arguments.
    let error = client
        .rerun(op("thrice"), op("once"), sh("echo other", 5000, 1024))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ClientError::Guest {
            code: ErrorCode::InvalidRequest,
            ..
        }
    ));
}

#[tokio::test]
async fn a_restarted_daemon_never_replays_an_ambiguous_command() {
    let (first, dir) = daemon();
    let (client, _session) = connect(&first).await;
    let old_instance = client.info().instance.clone();
    drop(client);

    let second = Daemon::new(config(dir.clone()));
    let (client, _session) = connect(&second).await;
    let command = sh("echo ran >> counter", 5000, 1024);
    let error = client
        .resume(op("lost"), command.clone(), &old_instance)
        .await
        .unwrap_err();
    assert_eq!(error, ClientError::Ambiguous { op: op("lost") });
    assert!(!dir.join("counter").exists());

    // The daemon checks the instance too.
    let (mut host, _session) = serve(&second);
    send(&mut host, 1, hello(job())).await;
    recv(&mut host).await.unwrap();
    let request = Request::Exec(ExecRequest {
        job: job(),
        op: op("lost"),
        instance: old_instance,
        rerun_of: None,
        command,
        stream: false,
    });
    send(&mut host, 2, request).await;
    assert_eq!(
        error_code(&recv(&mut host).await.unwrap()),
        ErrorCode::InstanceMismatch
    );
    assert!(!dir.join("counter").exists());
}

#[tokio::test]
async fn cancel_stops_a_command_while_it_streams() {
    let (daemon, _dir) = daemon();
    let (client, _session) = connect(&daemon).await;
    let command = sh("while :; do echo tick; sleep 0.01; done", 20_000, 1 << 16);
    let mut handle = client.exec(op("ticker"), command).await.unwrap();
    assert!(matches!(
        handle.next().await.unwrap(),
        Some(ExecEvent::Output { .. })
    ));
    assert!(!client.cancel(op("ticker")).await.unwrap());
    let finished = loop {
        match handle.next().await.unwrap() {
            Some(ExecEvent::Finished(finished)) => break finished,
            Some(ExecEvent::Output { .. }) => {}
            None => panic!("no terminal state"),
        }
    };
    assert_eq!(finished.outcome, Outcome::Cancelled);
    assert!(finished.elapsed_ms < 5000);
    assert!(client.cancel(op("ticker")).await.unwrap());
}

#[tokio::test]
async fn the_deadline_ends_a_command_and_polling_cannot_extend_it() {
    let (daemon, _dir) = daemon();
    let (client, _session) = connect(&daemon).await;
    assert!(
        !client
            .start(op("slow"), sh("sleep 10", 600, 64))
            .await
            .unwrap()
    );
    let finished = loop {
        let result = client.poll(op("slow"), 0, 0, 64).await.unwrap();
        if let Some(finished) = result.finished {
            break finished;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(finished.outcome, Outcome::TimedOut);
    assert!(
        (600..3000).contains(&finished.elapsed_ms),
        "{}",
        finished.elapsed_ms
    );

    // A replay through start does not run it again or move the deadline.
    assert!(
        client
            .start(op("slow"), sh("sleep 10", 600, 64))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn stale_and_cross_job_reads_are_refused() {
    let (daemon, _dir) = daemon();
    let (client, _session) = connect(&daemon).await;
    client
        .run(op("short"), sh("printf abc", 5000, 64))
        .await
        .unwrap();
    let error = client.poll(op("short"), 4, 0, 64).await.unwrap_err();
    assert!(matches!(
        error,
        ClientError::Guest {
            code: ErrorCode::InvalidRequest,
            ..
        }
    ));
    let error = client.poll(op("missing"), 0, 0, 64).await.unwrap_err();
    assert!(matches!(
        error,
        ClientError::Guest {
            code: ErrorCode::UnknownOperation,
            ..
        }
    ));
    let partial = client.poll(op("short"), 1, 0, 1).await.unwrap();
    assert_eq!(partial.stdout.data.0, b"b");

    // Another job cannot say hello to this VM.
    let (host, _session) = serve(&daemon);
    let error = GuestClient::connect(host, JobId::new("job-2").unwrap(), ClientConfig::default())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ClientError::Guest {
            code: ErrorCode::JobMismatch,
            ..
        }
    ));

    // Nor read this job's operations from a session of its own.
    let (mut host, _session) = serve(&daemon);
    send(&mut host, 1, hello(job())).await;
    recv(&mut host).await.unwrap();
    let poll = Request::Poll(PollRequest {
        job: JobId::new("job-2").unwrap(),
        op: op("short"),
        stdout_offset: 0,
        stderr_offset: 0,
        max_bytes: 64,
    });
    send(&mut host, 2, poll).await;
    assert_eq!(
        error_code(&recv(&mut host).await.unwrap()),
        ErrorCode::JobMismatch
    );
    // Refusing one request keeps the session open.
    send(&mut host, 3, Request::Ping {}).await;
    assert_eq!(recv(&mut host).await.unwrap().response, Response::Pong {});
}

#[tokio::test]
async fn too_many_running_commands_are_refused() {
    let dir = workspace();
    let mut settings = config(dir);
    settings.limits.max_concurrent = 1;
    let daemon = Daemon::new(settings);
    let (client, _session) = connect(&daemon).await;
    client
        .start(op("first"), sh("sleep 2", 5000, 64))
        .await
        .unwrap();
    let error = client
        .start(op("second"), sh("sleep 2", 5000, 64))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ClientError::Guest {
            code: ErrorCode::Busy,
            ..
        }
    ));
    client.cancel(op("first")).await.unwrap();
}

#[tokio::test]
async fn a_command_that_cannot_start_is_reported_once() {
    let (daemon, _dir) = daemon();
    let (client, _session) = connect(&daemon).await;
    let command = CommandSpec {
        argv: vec!["/nonexistent/program".into()],
        cwd: None,
        env: vec![],
        timeout_ms: 1000,
        output_limit: 64,
    };
    let first = client.run(op("missing"), command.clone()).await.unwrap();
    assert!(matches!(
        first.finished.outcome,
        Outcome::SpawnFailed { .. }
    ));
    let instance = client.info().instance.clone();
    let again = client
        .resume(op("missing"), command, &instance)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert!(again.replay);
    assert_eq!(again.finished, first.finished);
}

#[tokio::test]
async fn dropped_operations_are_never_run_again() {
    let dir = workspace();
    let mut settings = config(dir.clone());
    settings.max_retained_ops = 1;
    let daemon = Daemon::new(settings);
    let (client, _session) = connect(&daemon).await;
    let command = sh("echo ran >> counter", 5000, 64);
    client.run(op("old"), command.clone()).await.unwrap();
    client.run(op("new"), sh("true", 5000, 64)).await.unwrap();
    let error = client.poll(op("old"), 0, 0, 64).await.unwrap_err();
    assert!(matches!(
        error,
        ClientError::Guest {
            code: ErrorCode::Expired,
            ..
        }
    ));
    let instance = client.info().instance.clone();
    let error = client
        .resume(op("old"), command, &instance)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ClientError::Guest {
            code: ErrorCode::Expired,
            ..
        }
    ));
    assert_eq!(
        std::fs::read_to_string(dir.join("counter")).unwrap(),
        "ran\n"
    );
}

#[tokio::test]
async fn commands_get_a_clean_environment_and_the_workspace() {
    let (daemon, dir) = daemon();
    let (client, _session) = connect(&daemon).await;
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let mut command = sh(
        "pwd; echo \"$GREETING\"; echo \"${HOOT_SECRET:-unset}\"",
        5000,
        4096,
    );
    command.cwd = Some("sub".into());
    command.env = vec![hoot_sandbox_protocol::EnvVar {
        name: "GREETING".into(),
        value: "hi".into(),
    }];
    // SAFETY: only this test reads the variable.
    unsafe { std::env::set_var("HOOT_SECRET", "leak") };
    let output = client.run(op("env"), command).await.unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let mut lines = text.lines();
    assert!(lines.next().unwrap().ends_with("/sub"));
    assert_eq!(lines.next(), Some("hi"));
    assert_eq!(lines.next(), Some("unset"));
}

#[test]
fn an_encoded_request_stays_inside_a_frame() {
    let request = HostFrame {
        id: 1,
        request: Request::Exec(ExecRequest {
            job: job(),
            op: op("big"),
            instance: InstanceId::new("i").unwrap(),
            rerun_of: None,
            command: sh(&"x".repeat(30_000), 1000, 64),
            stream: true,
        }),
    };
    assert!(encode_frame(&request, MAX_FRAME_BYTES).is_ok());
}

#[tokio::test]
async fn commands_cannot_gain_privileges() {
    let (daemon, _dir) = daemon();
    let (client, _session) = connect(&daemon).await;
    let output = client
        .run(
            op("nnp"),
            sh("grep NoNewPrivs /proc/self/status", 5000, 256),
        )
        .await
        .unwrap();
    assert_eq!(output.stdout, b"NoNewPrivs:\t1\n");
}

/// Run as root, the daemon drops commands to an unprivileged user, who
/// cannot open a root-only control device.
#[tokio::test]
async fn unprivileged_commands_cannot_open_the_control_device() {
    // SAFETY: getuid has no preconditions.
    if unsafe { libc::getuid() } != 0 {
        eprintln!("skipped: needs root to switch users");
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let dir = workspace();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let device = dir.join("control");
    std::fs::write(&device, b"secret").unwrap();
    std::fs::set_permissions(&device, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut settings = config(dir);
    settings.run_as = Some((65534, 65534));
    let daemon = Daemon::new(settings);
    let (client, _session) = connect(&daemon).await;
    let output = client
        .run(
            op("probe"),
            sh("id -u; id -G; cat control || echo refused", 5000, 1024),
        )
        .await
        .unwrap();
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "65534\n65534\nrefused\n"
    );
}
