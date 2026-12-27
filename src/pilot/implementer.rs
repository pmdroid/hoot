//! The background Implementer end to end against PostgreSQL: chat tools,
//! admission, the Rig run loop with a scripted model in a sandbox that runs
//! the real guest daemon in process, Slack controls, delivery and restart.
use super::*;
use crate::agent::implementer as tools;
use crate::implementer::controls::{self, Click};
use crate::implementer::jobs::{self, Refusal, State};
use crate::implementer::run;
use crate::sandbox::ops::{EDIT_HELPER, Guest, GuestRun};
use crate::sandbox::tools::{Lifecycle, Owner, Start, Started};
use hoot_guestd::{Daemon, DaemonConfig};
use hoot_sandbox_protocol::client::{ClientConfig, ClientError, ExecEvent, GuestClient};
use hoot_sandbox_protocol::{
    CommandSpec, Finished, GuestLimits, OperationId, Outcome, PollResult, StreamKind, StreamSummary,
};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

const ROOT: &str = "100.000001";

/// The real daemon for commands, and the daemon's own edit code in process
/// for the edit helper, which the guest image has and the host does not.
struct Daemonized {
    client: GuestClient,
    dir: PathBuf,
}

struct Canned(std::vec::IntoIter<ExecEvent>);

#[async_trait::async_trait]
impl GuestRun for Canned {
    fn replay(&self) -> bool {
        false
    }
    async fn next(&mut self) -> Result<Option<ExecEvent>, ClientError> {
        Ok(self.0.next())
    }
}

#[async_trait::async_trait]
impl Guest for Daemonized {
    fn limits(&self) -> GuestLimits {
        self.client.info().limits
    }
    async fn start(
        &self,
        op: OperationId,
        rerun_of: Option<OperationId>,
        command: CommandSpec,
    ) -> Result<Box<dyn GuestRun>, ClientError> {
        if command.argv[0] == EDIT_HELPER {
            let (code, text) = match command.argv[1].as_str() {
                "edit" => {
                    let outcome = hoot_guestd::edit::run(&self.dir, &command.argv[4]);
                    (
                        hoot_guestd::edit::exit_code(&outcome) as i32,
                        serde_json::to_vec(&outcome).unwrap(),
                    )
                }
                hoot_sandbox_protocol::fs::EXPORT_COMMAND => {
                    match hoot_guestd::fs::export(&self.dir, &command.argv[4]) {
                        Some(bytes) => (0, bytes),
                        None => (1, vec![]),
                    }
                }
                _ => unreachable!("unexpected guest helper"),
            };
            let summary = |n: usize| StreamSummary {
                retained: n as u64,
                total: n as u64,
                truncated: false,
            };
            return Ok(Box::new(Canned(
                vec![
                    ExecEvent::Output {
                        stream: StreamKind::Stdout,
                        data: text.clone(),
                    },
                    ExecEvent::Finished(Finished {
                        op,
                        outcome: Outcome::Exited { code },
                        elapsed_ms: 1,
                        stdout: summary(text.len()),
                        stderr: summary(0),
                    }),
                ]
                .into_iter(),
            )));
        }
        Guest::start(&self.client, op, rerun_of, command).await
    }
    async fn cancel(&self, op: OperationId) -> Result<bool, ClientError> {
        Guest::cancel(&self.client, op).await
    }
    async fn start_detached(
        &self,
        op: OperationId,
        rerun_of: Option<OperationId>,
        command: CommandSpec,
    ) -> Result<bool, ClientError> {
        Guest::start_detached(&self.client, op, rerun_of, command).await
    }
    async fn poll(
        &self,
        op: OperationId,
        stdout_offset: u64,
        stderr_offset: u64,
        max_bytes: u32,
    ) -> Result<PollResult, ClientError> {
        Guest::poll(&self.client, op, stdout_offset, stderr_offset, max_bytes).await
    }
}

/// Boots the real guest daemon in process for each start, one empty
/// directory per VM, and records starts and stops.
#[derive(Default)]
struct Supervisor {
    starts: Mutex<usize>,
    stops: Mutex<Vec<String>>,
    running: Mutex<HashMap<String, PathBuf>>,
}

#[async_trait::async_trait]
impl Lifecycle for Supervisor {
    async fn start(&self, start: &Start, owner: Option<Owner<'_>>) -> anyhow::Result<Started> {
        let key = owner
            .expect("a start belongs to a chat or Implementer lease")
            .key();
        assert_eq!((key.run, key.token), (start.run, start.token));
        *self.starts.lock().unwrap() += 1;
        let workspace = std::env::temp_dir().join(format!("hoot-implementer-{}", start.disk));
        std::fs::create_dir_all(&workspace)?;
        let daemon = Daemon::new(DaemonConfig {
            workspace: workspace.clone(),
            home: None,
            run_as: None,
            limits: GuestLimits {
                max_output_limit: 1 << 20,
                max_timeout_ms: 120_000,
                max_concurrent: 4,
            },
            max_retained_ops: 32,
            max_remembered_ops: 64,
            kill_grace: Duration::from_millis(300),
        });
        let (host, end) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move { daemon.serve(end).await });
        let client = GuestClient::connect(
            host,
            hoot_sandbox_protocol::JobId::new("job-1")?,
            ClientConfig::default(),
        )
        .await?;
        let vm = format!("vm-{}", start.disk);
        self.running
            .lock()
            .unwrap()
            .insert(vm.clone(), workspace.clone());
        Ok(Started {
            repository: None,
            vm,
            guest: Arc::new(Daemonized {
                client,
                dir: workspace,
            }),
            provisioned: Default::default(),
            outbound: false,
            downloads: std::sync::Arc::new(1.into()),
            runtimes: BTreeMap::new(),
        })
    }

    async fn stop(&self, vm: &str) -> anyhow::Result<()> {
        self.stops.lock().unwrap().push(vm.to_owned());
        if let Some(dir) = self.running.lock().unwrap().remove(vm) {
            let _ = std::fs::remove_dir_all(dir);
        }
        Ok(())
    }
}

impl Supervisor {
    fn starts(&self) -> usize {
        *self.starts.lock().unwrap()
    }
    fn stops(&self) -> usize {
        self.stops.lock().unwrap().len()
    }
    fn running(&self) -> usize {
        self.running.lock().unwrap().len()
    }
}

struct Setup {
    p: Pilot,
    vms: Arc<Supervisor>,
}

/// A pilot with the sandbox on in C1 at revision 1, a supervisor and the
/// Implementer runner enabled.
async fn setup(db: PgPool) -> Result<Setup> {
    let p = Pilot::new(db).await?;
    sqlx::query("UPDATE channel_settings SET sandbox=true, sandbox_revision=1 WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    let vms = Arc::new(Supervisor::default());
    assert!(p.app.sandboxes.install(vms.clone()));
    p.app.implementer.enable();
    Ok(Setup { p, vms })
}

/// A chat turn of U2 in the thread, as the worker holds it.
async fn turn(app: &App, ts: &str, actor: &str) -> Result<Arc<(App, Job)>> {
    let (scope, model, model_revision): (i64, String, i64) = sqlx::query_as(
        "SELECT c.scope_revision, w.model, w.model_revision FROM channel_settings c
         JOIN workspace w USING (team_id, generation) WHERE c.channel='C1'",
    )
    .fetch_one(&app.db)
    .await?;
    let mut job = fixtures::job(ROOT);
    job.ts = ts.into();
    job.actor = actor.into();
    job.scope_revision = scope;
    job.model = model;
    job.model_revision = model_revision;
    job.stage = Stage::Read;
    Ok(Arc::new((app.clone(), job)))
}

fn call(id: &str, name: &str, args: Value) -> Value {
    json!({"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{
        "id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}})
}

fn sandbox_plan() -> Value {
    call(
        "plan",
        "update_plan",
        json!({"title":"Build and verify the result","tasks":[
            {"id":"build","title":"Build in the sandbox","status":"in_progress"},
            {"id":"check","title":"Check the result","status":"pending"}
        ]}),
    )
}

fn answer(text: &str) -> Value {
    json!({"finish_reason":"stop","message":{"role":"assistant","content":text}})
}

async fn start(host: &tools::Host, task: &str) -> Value {
    host.call(tools::START, json!({"task": task})).await
}

fn job_id(result: &Value) -> uuid::Uuid {
    uuid::Uuid::parse_str(result["job"]["job_id"].as_str().unwrap()).unwrap()
}

async fn state(app: &App, id: uuid::Uuid) -> Result<State> {
    Ok(jobs::stored(app, id).await?.unwrap().state)
}

/// The result posts: every plan post whose metadata marks a result.
fn results(slack: &FakeSlack) -> Vec<String> {
    slack
        .plan_posts
        .lock()
        .unwrap()
        .iter()
        .filter(|body| body["metadata"]["event_type"] == "hoot_implementer_result")
        .map(|body| {
            body["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b["text"]["text"].as_str().unwrap().to_owned())
                .collect::<String>()
        })
        .collect()
}

/// The model requests the Implementer made, by its system prompt.
fn implementer_requests(providers: &FakeProviders) -> Vec<Value> {
    providers
        .prompts
        .lock()
        .unwrap()
        .iter()
        .filter(|r| {
            r["messages"][0]["content"]
                .to_string()
                .contains("You are Hoot's background Implementer")
        })
        .cloned()
        .collect()
}

async fn tool_calls(app: &App, id: uuid::Uuid) -> i32 {
    sqlx::query_scalar("SELECT tool_calls FROM implementer_jobs WHERE id=$1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap_or(0)
}

/// Hold the next model call at a gate, so a test can act while the run
/// waits on the model. `pass` calls go through first.
fn hold(providers: &FakeProviders, pass: usize) -> Arc<tokio::sync::Notify> {
    let gate = Arc::new(tokio::sync::Notify::new());
    for _ in 0..pass.min(1) {
        gate.notify_one();
    }
    *providers.chat_gate.lock().unwrap() = Some(gate.clone());
    gate
}

/// Let the held call and every later one through.
fn release(providers: &FakeProviders, gate: &tokio::sync::Notify) {
    *providers.chat_gate.lock().unwrap() = None;
    gate.notify_one();
}

async fn claim_and_run(app: &App) -> Result<()> {
    let lease = jobs::claim(app).await?.expect("a queued job");
    run::run(app, lease).await;
    Ok(())
}

async fn until(what: &str, mut check: impl AsyncFnMut() -> bool) {
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

fn stop_click(job: uuid::Uuid, actor: &str, message: &str) -> Value {
    stop_click_in(job, actor, message, ROOT)
}

/// A press of Stop on `message` in the thread `root`, as Slack sends it.
fn stop_click_in(job: uuid::Uuid, actor: &str, message: &str, root: &str) -> Value {
    json!({
        "type":"block_actions","team":{"id":"T1"},"api_app_id":"A1","user":{"id":actor},
        "container":{"type":"message","channel_id":"C1","message_ts":message,"thread_ts":root},
        "message":{"user":"UHOOT","ts":message,"thread_ts":root},
        "actions":[{"type":"button","action_id":controls::STOP_ACTION,
            "block_id":format!("implementer:{job}:actions"),"value":job.to_string()}]
    })
}

fn draw_sample() -> Result<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.add_text_chunk("Comment".into(), "draft metadata".into())?;
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&[7, 8, 9])?;
        writer.finish()?;
    }
    Ok(format!(
        "printf one > draft1.txt; printf two > draft2.txt; printf %s '{}' | base64 -d > result.png",
        STANDARD.encode(png)
    ))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn private_previews_recheck_the_route_in_chat_and_background(db: PgPool) -> Result<()> {
    use crate::providers::openrouter::vision;
    use std::sync::atomic::Ordering;
    let Setup { p, vms } = setup(db).await?;
    p.providers.offer_vision.store(true, Ordering::Relaxed);
    sqlx::query("UPDATE workspace SET model='openai/gpt-4o'")
        .execute(&p.app.db)
        .await?;
    let command = draw_sample()?;
    for (n, background, revoked) in [
        (1, false, false),
        (2, true, false),
        (3, false, true),
        (4, true, true),
    ] {
        p.providers.revoke_vision.store(revoked, Ordering::Relaxed);
        p.providers.prompts.lock().unwrap().clear();
        let mut choices = if background {
            vec![
                call("start", tools::START, json!({"task":"Inspect the image"})),
                answer("Started."),
            ]
        } else {
            vec![sandbox_plan(), call("open", "sandbox_start", json!({}))]
        };
        choices.extend([
            call(
                "draw",
                if background { run::EXEC } else { "shell" },
                json!({"command":command}),
            ),
            call("inspect", "view_image", json!({"path":"result.png"})),
            answer(if revoked {
                "Visual inspection unavailable."
            } else {
                "Inspected the image."
            }),
        ]);
        p.providers.choices.lock().unwrap().extend(choices);
        let run = p.ask(n, "U2", "Inspect the image privately").await?;
        // Pilot::ask calls process directly, outside the worker lease wrapper.
        assert_eq!(p.app.sandboxes.finish(run).await, 0);
        if background {
            claim_and_run(&p.app).await?;
        }
        assert_eq!(vms.running(), 0);
        assert!(p.slack.shared.lock().unwrap().is_empty());
        let prompts = p.providers.prompts.lock().unwrap();
        assert_eq!(
            prompts.iter().filter(|r| vision::has_image(r)).count(),
            usize::from(!revoked)
        );
        let last = prompts.last().unwrap();
        let result = last["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(result["tool_call_id"], "inspect");
        if revoked {
            assert_eq!(result["content"], vision::UNAVAILABLE);
        } else {
            assert!(vision::image(result));
        }
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn sandbox_length_retry_keeps_tools_and_discards_incomplete_text(db: PgPool) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    let mut cut = answer("PLANTED-TRUNCATED <atem:invoke name=\"send_file\">");
    cut["finish_reason"] = json!("length");
    p.providers.choices.lock().unwrap().extend([
        sandbox_plan(),
        call("open", "sandbox_start", json!({})),
        call(
            "build",
            "shell",
            json!({"command":"printf once >> result.txt"}),
        ),
        cut,
        call("send", "send_file", json!({"path":"result.txt"})),
        answer("The result is ready."),
    ]);
    p.ask(1, "U2", "Build and send the result").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let retry = &prompts[4];
    assert!(retry["tools"] == prompts[3]["tools"]);
    assert_ne!(retry["tool_choice"], "none");
    assert!(retry["max_tokens"].as_u64() > prompts[3]["max_tokens"].as_u64());
    assert!(!retry.to_string().contains("PLANTED-TRUNCATED"));
    assert_eq!(vms.running(), 0);
    let shared = p.slack.shared.lock().unwrap();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].2, b"once");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_selected_snapshot_survives_teardown_but_not_revocation(db: PgPool) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    let command = draw_sample()?;
    for n in [1, 2] {
        p.providers.choices.lock().unwrap().extend([
            sandbox_plan(),
            call("open", "sandbox_start", json!({})),
            call("drafts", "shell", json!({"command":command})),
            call("pick", "send_file", json!({"path":"result.png"})),
            call(
                "change",
                "shell",
                json!({"command":"printf changed > result.png"}),
            ),
            answer("The requested result is ready."),
        ]);
        let mut event = question(n, "U2", "Make two drafts and send result.png");
        event.mention = true;
        event.ts = format!("300.{n:06}");
        assert!(queue::admit(&p.app, &event).await?);
        let read = p.take(Stage::Read).await?;
        worker::process(&p.app, &read).await?;
        assert_eq!(vms.running(), 0);
        assert_eq!(crate::files::waiting(&p.app, read.id).await?, 1);
        if n == 2 {
            sqlx::query("UPDATE channel_settings SET sandbox_revision=sandbox_revision+1 WHERE channel='C1'")
                .execute(&p.app.db).await?;
        }
        p.step(Stage::Send).await?;
        let shared = p.slack.shared.lock().unwrap();
        assert_eq!(shared.len(), 1);
        let (root, name, bytes) = &shared[0];
        assert_eq!((root.as_str(), name.as_str()), (ROOT, "result.png"));
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info()?;
        assert_eq!(
            reader.info().uncompressed_latin1_text[0].text,
            "draft metadata"
        );
        let mut pixel = [0; 4];
        reader.next_frame(&mut pixel)?;
        assert_eq!(&pixel[..3], &[7, 8, 9]);
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_follow_up_can_deliver_a_screenshot_without_repeating_the_request(
    db: PgPool,
) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    let command = format!("{} && mv result.png dashboard-desktop.png", draw_sample()?);
    p.providers.choices.lock().unwrap().extend([
        answer("The dashboard is ready."),
        sandbox_plan(),
        call("open", "sandbox_start", json!({})),
        call("render", "shell", json!({"command":command})),
        call("pick", "send_file", json!({"path":"dashboard-desktop.png"})),
        answer("The requested screenshot is ready."),
    ]);
    p.ask(1, "U2", "Build a dashboard.\nVerify your work locally. Once you’re happy with the result, send me the final desktop screenshot here in Slack.").await?;
    assert!(p.slack.shared.lock().unwrap().is_empty());
    p.ask(2, "U2", "make it typescript and try again").await?;
    assert_eq!(vms.running(), 0);
    let shared = p.slack.shared.lock().unwrap();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].0, ROOT);
    assert_eq!(shared[0].1, "dashboard-desktop.png");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_reply_can_send_binary_chunks_and_text_without_following_links(db: PgPool) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    let command = "mkdir out && python3 -c 'open(\"out/demo.webm\", \"wb\").write(bytes(range(256))*9000)' && printf '<svg/>' > logo.svg && ln -s out shortcut && ln -s logo.svg link.svg";
    p.providers.choices.lock().unwrap().extend([
        sandbox_plan(),
        call("open", "sandbox_start", json!({})),
        call("build", "shell", json!({"command":command})),
        call(
            "unsafe_dir",
            "send_file",
            json!({"path":"shortcut/demo.webm"}),
        ),
        call("unsafe_file", "send_file", json!({"path":"link.svg"})),
        call("video", "send_file", json!({"path":"out/demo.webm"})),
        call("vector", "send_file", json!({"path":"logo.svg"})),
        call(
            "page",
            "file_write",
            json!({"name":"index.html","content":"<h1>Page</h1>"}),
        ),
        answer("The files are ready."),
    ]);
    p.ask(1, "U2", "Build a page with a demo and a logo")
        .await?;
    assert_eq!(vms.running(), 0);
    let shared = p.slack.shared.lock().unwrap();
    assert_eq!(
        shared
            .iter()
            .map(|(_, name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["demo.webm", "logo.svg", "index.html"]
    );
    assert_eq!(shared[0].2.len(), 256 * 9000);
    assert!(shared[0].2.iter().enumerate().all(|(i, b)| *b == i as u8));
    assert_eq!(shared[1].2, b"<svg/>");
    assert_eq!(shared[2].2, b"<h1>Page</h1>");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn the_implementer_can_choose_a_useful_file_for_the_thread(db: PgPool) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    for (n, request) in [
        (1, "Check the result in the background"),
        (2, "Run in the background and attach result.txt"),
    ] {
        p.providers.choices.lock().unwrap().extend([
            call("start", tools::START, json!({"task":"Check the result"})),
            answer("Started a background job."),
            call(
                "write",
                run::EXEC,
                json!({"command":"printf 'All checks passed' > result.txt && printf '\\000abc' > recording.mp4"}),
            ),
            call("clip", "send_file", json!({"path":"recording.mp4"})),
            call("send", "send_file", json!({"path":"result.txt"})),
            answer("Checked the result."),
        ]);
        p.ask(n, "U2", request).await?;
        claim_and_run(&p.app).await?;
        assert_eq!(vms.running(), 0);
        let shared = p.slack.shared.lock().unwrap();
        assert_eq!(shared.len(), 2 * n as usize);
        assert_eq!(
            shared[shared.len() - 2],
            (ROOT.into(), "recording.mp4".into(), b"\0abc".to_vec())
        );
        assert_eq!(
            shared.last().unwrap(),
            &(
                ROOT.into(),
                "result.txt".into(),
                b"All checks passed".to_vec()
            )
        );
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_chat_turn_queues_a_job_that_runs_commands_and_posts_their_outcomes(
    db: PgPool,
) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    // The chat model starts the job, then acknowledges it and ends the turn.
    p.providers.choices.lock().unwrap().extend([
        call(
            "c1",
            tools::START,
            json!({"task":"Write notes.txt and check it with a command."}),
        ),
        answer("Started a background job; it will post here."),
    ]);
    p.ask(1, "U2", "Please implement this in the background")
        .await?;
    let prompts = p.providers.prompts.lock().unwrap().clone();
    assert!(prompts[0]["tools"].to_string().contains(tools::START));
    assert!(
        p.slack.sent.lock().unwrap()[0]
            .3
            .contains("Started a background job")
    );
    let (id, pin, scope, sandbox): (uuid::Uuid, Value, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT id, model_pin, scope_revision, sandbox_revision FROM implementer_jobs",
    )
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!(pin["model"], "google/flash");
    assert!(!pin.to_string().contains("fixture-secret"));
    assert!(scope.is_some());
    assert_eq!(sandbox, Some(1));
    assert_eq!(state(&p.app, id).await?, State::Queued);
    // The progress message carries a Stop bound to this job.
    let progress = p
        .slack
        .plan_posts
        .lock()
        .unwrap()
        .iter()
        .find(|b| b.to_string().contains(controls::STOP_ACTION))
        .cloned()
        .unwrap();
    assert_eq!(progress["thread_ts"], ROOT);
    assert_eq!(
        progress["blocks"][1]["elements"][0]["value"],
        id.to_string()
    );
    // Nothing started a VM yet: the chat turn was released.
    assert_eq!(vms.starts(), 0);

    // The run: a command, an edit, a second command and a summary.
    p.providers.choices.lock().unwrap().extend([
        call(
            "r1",
            run::EXEC,
            json!({"command":"printf 'hello' > out.txt && cat out.txt"}),
        ),
        call(
            "r2",
            run::EDIT,
            json!({"changes":[{"op":"add","path":"notes.txt","content":"one\n"}]}),
        ),
        call(
            "r3",
            run::EXEC,
            json!({"command":"grep -c one notes.txt; exit 3"}),
        ),
        answer("Wrote out.txt and notes.txt; the check exited 3."),
    ]);
    claim_and_run(&p.app).await?;
    assert_eq!(state(&p.app, id).await?, State::Succeeded);
    assert_eq!((vms.starts(), vms.stops(), vms.running()), (1, 1, 0));
    let posted = results(&p.slack);
    assert_eq!(posted.len(), 1, "{posted:?}");
    let result = &posted[0];
    assert!(!result.contains("printf") && !result.contains("grep -c"));
    for part in [
        "Background Implementer finished.",
        "Command 1 → exit 0",
        "Command 2 → exit 3",
        "added notes.txt",
        "Used 3 tool calls.",
        "The workspace was deleted.",
    ] {
        assert!(result.contains(part), "{part}: {result}");
    }
    // The implementer saw only its own workspace tools and its own system prompt.
    let requests = implementer_requests(&p.providers);
    assert_eq!(requests.len(), 4);
    let first = &requests[0];
    let names: Vec<&str> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, [run::EXEC, run::POLL, run::EDIT, crate::files::SEND]);
    assert!(!first.to_string().contains("fixture-secret"));
    // The progress message was brought up to date and lost its button.
    let last = p.slack.updates.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last["blocks"].as_array().unwrap().len(), 1);
    assert!(last["text"].as_str().unwrap().contains("finished"));
    // Every sandbox step and the delivery were authorized and audited.
    let operations: Vec<String> = sqlx::query_scalar(
        "SELECT operation FROM audit_log WHERE run_id=$1 AND action='access.allow' ORDER BY id",
    )
    .bind(id)
    .fetch_all(&p.app.db)
    .await?;
    for operation in [
        "Sandbox.Open",
        "Sandbox.Exec",
        "Sandbox.Edit",
        "Sandbox.Deliver",
    ] {
        assert!(operations.iter().any(|o| o == operation), "{operation}");
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_repeated_start_or_a_busy_thread_returns_the_current_job(db: PgPool) -> Result<()> {
    let Setup { p, .. } = setup(db).await?;
    let first = tools::host(turn(&p.app, "100.000010", "U2").await?, 1);
    let queued = start(&first, "Do the task").await;
    assert_eq!(queued["status"], "queued", "{queued}");
    // The same turn again, as a redelivered event would.
    let again = start(&first, "Do the task").await;
    assert_eq!(again["status"], "already_started");
    assert_eq!(job_id(&again), job_id(&queued));
    // Another turn in the same thread while it is active.
    let second = tools::host(turn(&p.app, "100.000011", "U2").await?, 1);
    let busy = start(&second, "Do something else").await;
    assert_eq!(busy["status"], "busy");
    assert_eq!(job_id(&busy), job_id(&queued));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM implementer_jobs")
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(count, 1);
    // An unauthorized repository, a target or a VM is refused before anything is admitted.
    let third = tools::host(turn(&p.app, "100.000012", "U2").await?, 1);
    for (args, reason) in [
        (
            json!({"task":"x","repository":"acme/api"}),
            "repository_unavailable",
        ),
        (json!({"task":"x","branch":"main"}), "repository_metadata"),
        (json!({"task":"x","vm":"vm-1"}), "vm_selection"),
        (json!({"task":"x","target":"prod"}), "unknown_argument"),
        (json!({}), "missing_task"),
    ] {
        let refused = third.call(tools::START, args).await;
        assert_eq!(refused["reason"], reason, "{refused}");
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn controls_work_while_the_queue_is_full_and_a_chat_turn_runs(db: PgPool) -> Result<()> {
    let Setup { p, .. } = setup(db).await?;
    // Fill every slot, each in its own thread.
    for n in 0..jobs::DEFAULT_CAPACITY {
        let mut scope = turn(&p.app, &format!("100.00002{n}"), "U2").await?;
        Arc::get_mut(&mut scope).unwrap().1.root = format!("200.00000{n}");
        let queued = start(&tools::host(scope, 1), "Task").await;
        assert_eq!(queued["status"], "queued", "{queued}");
    }
    let host = tools::host(turn(&p.app, "100.000030", "U2").await?, 1);
    let full = start(&host, "One more").await;
    assert_eq!(full["reason"], "queue_full");
    // A chat turn is active in the first thread.
    let mut unrelated = question(40, "U2", "something unrelated");
    unrelated.root = "200.000000".into();
    unrelated.mention = true;
    assert!(queue::admit(&p.app, &unrelated).await?);
    let mut scope = turn(&p.app, "100.000031", "U2").await?;
    Arc::get_mut(&mut scope).unwrap().1.root = "200.000000".into();
    let owner = tools::host(scope, 1);
    let status = owner.call(tools::STATUS, json!({})).await;
    assert_eq!(status["job"]["state"], "queued", "{status}");
    let steered = owner
        .call(tools::STEER, json!({"direction":"Prefer pytest."}))
        .await;
    assert_eq!(steered["status"], "queued", "{steered}");
    // A direction cannot carry a model, a target or a permission.
    assert!(!tools::valid_for_test(
        tools::STEER,
        r#"{"direction":"x","model":"other/model"}"#
    ));
    let stopped = owner.call(tools::STOP, json!({})).await;
    assert_eq!(stopped["status"], "stopped", "{stopped}");
    // Someone else in the thread can neither see nor stop the job.
    let mut scope = turn(&p.app, "100.000032", "U3").await?;
    Arc::get_mut(&mut scope).unwrap().1.root = "200.000001".into();
    let other = tools::host(scope, 1);
    assert_eq!(
        other.call(tools::STOP, json!({})).await["reason"],
        "not_requester"
    );
    assert_eq!(
        other.call(tools::STATUS, json!({})).await["reason"],
        "not_requester"
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn steering_is_applied_once_in_order_before_the_next_model_turn(db: PgPool) -> Result<()> {
    let Setup { p, .. } = setup(db).await?;
    let host = tools::host(turn(&p.app, "100.000050", "U2").await?, 1);
    let id = job_id(&start(&host, "Write a file").await);
    // Queued before the run: taken before the first model turn.
    let steer = tools::host(turn(&p.app, "100.000051", "U2").await?, 1);
    let queued = steer
        .call(tools::STEER, json!({"direction":"FIRST-DIRECTION"}))
        .await;
    assert_eq!(queued["status"], "queued", "{queued}");
    // The same message again is not queued twice.
    assert_eq!(
        steer
            .call(tools::STEER, json!({"direction":"FIRST-DIRECTION"}))
            .await["status"],
        "already_queued"
    );
    p.providers.choices.lock().unwrap().extend([
        call("s1", run::EXEC, json!({"command":"echo one"})),
        answer("Done once."),
        answer("Applied the second direction too."),
    ]);
    // The first call goes through; the next one waits for the model.
    let gate = hold(&p.providers, 1);
    let app = p.app.clone();
    let running = tokio::spawn(async move { claim_and_run(&app).await });
    until("the command", async || tool_calls(&p.app, id).await == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // A second direction arrives while the model works on its answer.
    let later = tools::host(turn(&p.app, "100.000052", "U2").await?, 1);
    assert_eq!(
        later
            .call(tools::STEER, json!({"direction":"SECOND-DIRECTION"}))
            .await["status"],
        "queued"
    );
    release(&p.providers, &gate);
    running.await??;
    assert_eq!(state(&p.app, id).await?, State::Succeeded);
    let requests = implementer_requests(&p.providers);
    assert_eq!(requests.len(), 3);
    let systems: Vec<String> = requests
        .iter()
        .map(|r| r["messages"][0]["content"].to_string())
        .collect();
    // Every turn carries the first direction exactly once; the last turn
    // carries both, in the order they were sent.
    for system in &systems {
        assert_eq!(system.matches("FIRST-DIRECTION").count(), 1, "{system}");
    }
    assert!(
        systems[2].contains("1. FIRST-DIRECTION\\n2. SECOND-DIRECTION"),
        "{}",
        systems[2]
    );
    let states: Vec<String> =
        sqlx::query_scalar("SELECT state FROM implementer_directions WHERE job_id=$1 ORDER BY seq")
            .bind(id)
            .fetch_all(&p.app.db)
            .await?;
    assert_eq!(states, ["applied", "applied"]);
    let posted = results(&p.slack);
    assert!(posted[0].contains("Applied 2 directions"), "{posted:?}");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn stop_mid_command_cancels_it_tears_down_and_refuses_stale_or_foreign_stops(
    db: PgPool,
) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    let host = tools::host(turn(&p.app, "100.000070", "U2").await?, 1);
    let id = job_id(&start(&host, "Run something long").await);
    let progress = jobs::stored(&p.app, id)
        .await?
        .unwrap()
        .progress_ts
        .unwrap();
    p.providers.choices.lock().unwrap().extend([
        call(
            "l1",
            run::EXEC,
            json!({"command":"sleep 25", "timeout": 60}),
        ),
        answer("never reached"),
    ]);
    let app = p.app.clone();
    let started = std::time::Instant::now();
    let running = tokio::spawn(async move { claim_and_run(&app).await });
    until("the command to start", async || {
        tool_calls(&p.app, id).await == 1
    })
    .await;
    until("a live checklist during the command", async || {
        p.slack.updates.lock().unwrap().iter().any(|body| {
            let plan = &body["blocks"][0];
            body["ts"] == progress
                && plan["type"] == "plan"
                && plan["tasks"].as_array().is_some_and(|tasks| {
                    tasks.iter().any(|task| task["status"] == "complete")
                        && tasks.iter().any(|task| {
                            task["status"] == "in_progress" && task["title"] == "Running a command"
                        })
                })
                && body["blocks"][1]["elements"][0]["value"] == id.to_string()
        })
    })
    .await;
    assert!(!format!("{:?}", p.slack.updates.lock().unwrap()).contains("sleep 25"));

    // Someone else's click, and a click on another message, change nothing.
    assert_eq!(
        controls::click(&p.app, &stop_click(id, "U3", &progress)).await?,
        Click::Refused(Refusal::NotRequester)
    );
    assert!(
        p.slack
            .ephemerals
            .lock()
            .unwrap()
            .iter()
            .any(|(_, user, text)| user == "U3" && text.contains("Only the person"))
    );
    assert_eq!(
        controls::click(&p.app, &stop_click(id, "U2", "999.000001")).await?,
        Click::Ignored
    );
    assert_eq!(state(&p.app, id).await?, State::Working);

    // The requester's click, through Slack's own delivery path.
    crate::slack::commit(
        &p.app,
        &json!({"type":"interactive","envelope_id":"implementer-stop",
            "payload": stop_click(id, "U2", &progress)}),
    )
    .await?;
    running.await??;
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(state(&p.app, id).await?, State::Stopped);
    assert_eq!((vms.starts(), vms.stops(), vms.running()), (1, 1, 0));
    // Only one model call was made, and nothing was posted as a result.
    assert_eq!(implementer_requests(&p.providers).len(), 1);
    assert!(results(&p.slack).is_empty());
    let last = p.slack.updates.lock().unwrap().last().cloned().unwrap();
    assert!(last["text"].as_str().unwrap().contains("stopped"));
    assert_eq!(last["blocks"].as_array().unwrap().len(), 1);
    // A stale Stop on the finished job is refused and told so.
    assert_eq!(
        controls::click(&p.app, &stop_click(id, "U2", &progress)).await?,
        Click::Refused(Refusal::Finished)
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_tool_outside_the_list_is_refused_at_dispatch(db: PgPool) -> Result<()> {
    let Setup { p, .. } = setup(db).await?;
    let host = tools::host(turn(&p.app, "100.000080", "U2").await?, 1);
    let id = job_id(&start(&host, "Task").await);
    p.providers.choices.lock().unwrap().extend([
        call("d1", "slack_post_message", json!({"text":"hi"})),
        call("d2", "memory_write", json!({"text":"x"})),
        call("d3", run::EXEC, json!({"command":"true"})),
        answer("Done."),
    ]);
    claim_and_run(&p.app).await?;
    assert_eq!(state(&p.app, id).await?, State::Succeeded);
    let posted = results(&p.slack);
    assert!(posted[0].contains("Refused 2 calls"), "{posted:?}");
    assert!(posted[0].contains("Command 1 → exit 0"), "{posted:?}");
    // Refused names never count as tool calls.
    assert_eq!(jobs::stored(&p.app, id).await?.unwrap().tool_calls, 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_revoked_model_stops_dispatch_before_any_model_call(db: PgPool) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    let host = tools::host(turn(&p.app, "100.000090", "U2").await?, 1);
    let id = job_id(&start(&host, "Task").await);
    // The pinned model leaves tool calls behind, as if the catalog changed.
    sqlx::query(
        "UPDATE implementer_jobs SET model='other/chat',
            model_pin=jsonb_set(model_pin,'{model}','\"other/chat\"') WHERE id=$1",
    )
    .bind(id)
    .execute(&p.app.db)
    .await?;
    claim_and_run(&p.app).await?;
    assert_eq!(state(&p.app, id).await?, State::Failed);
    assert!(implementer_requests(&p.providers).is_empty());
    assert_eq!(vms.running(), 0);
    let posted = results(&p.slack);
    assert!(
        posted[0].contains("its model can no longer be used (model_without_tool_calls)"),
        "{posted:?}"
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn the_tool_call_and_spend_limits_stop_the_job(db: PgPool) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    let host = tools::host(turn(&p.app, "100.000100", "U2").await?, 1);
    let id = job_id(&start(&host, "Task").await);
    sqlx::query("UPDATE implementer_jobs SET max_tool_calls=1 WHERE id=$1")
        .bind(id)
        .execute(&p.app.db)
        .await?;
    p.providers.choices.lock().unwrap().extend([
        call("t1", run::EXEC, json!({"command":"echo one"})),
        call("t2", run::EXEC, json!({"command":"echo two"})),
        answer("never reached"),
    ]);
    claim_and_run(&p.app).await?;
    assert_eq!(state(&p.app, id).await?, State::Failed);
    let posted = results(&p.slack);
    assert!(
        posted[0].contains("used all of its tool calls"),
        "{posted:?}"
    );
    assert!(posted[0].contains("Command 1 → exit 0"), "{posted:?}");
    assert!(!posted[0].contains("echo two"), "{posted:?}");
    assert_eq!(vms.running(), 0);
    p.providers.choices.lock().unwrap().clear();

    // A reply that costs more than the job may spend stops the next turn.
    let host = tools::host(turn(&p.app, "100.000101", "U2").await?, 1);
    let id = job_id(&start(&host, "Task").await);
    sqlx::query("UPDATE implementer_jobs SET max_spend_micros=500 WHERE id=$1")
        .bind(id)
        .execute(&p.app.db)
        .await?;
    p.providers.choices.lock().unwrap().extend([
        call("m1", run::EXEC, json!({"command":"echo spent"})),
        answer("never reached"),
    ]);
    // A direction that arrives while the first reply is on its way comes too
    // late: the job stops for its budget before another model turn.
    let gate = hold(&p.providers, 0);
    let app = p.app.clone();
    let running = tokio::spawn(async move { claim_and_run(&app).await });
    until("the run", async || {
        matches!(state(&p.app, id).await, Ok(State::Working))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let late = tools::host(turn(&p.app, "100.000102", "U2").await?, 1);
    let late = late
        .call(tools::STEER, json!({"direction":"LATE-DIRECTION"}))
        .await;
    assert_eq!(late["status"], "queued", "{late}");
    release(&p.providers, &gate);
    running.await??;
    assert_eq!(state(&p.app, id).await?, State::Failed);
    let status = jobs::stored(&p.app, id).await?.unwrap();
    assert!(status.spend_micros >= 1_000, "{}", status.spend_micros);
    // One request for each job: each stopped before its next model turn.
    assert_eq!(implementer_requests(&p.providers).len(), 2);
    let posted = results(&p.slack);
    let last = posted.last().unwrap();
    assert!(last.contains("used all of its budget"), "{last}");
    assert!(last.contains("came too late"), "{last}");
    assert!(last.contains("LATE-DIRECTION"), "{last}");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn the_result_is_suppressed_when_the_channel_no_longer_allows_it(db: PgPool) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    let host = tools::host(turn(&p.app, "100.000110", "U2").await?, 1);
    let id = job_id(&start(&host, "Task").await);
    p.providers.choices.lock().unwrap().extend([
        call("a1", run::EXEC, json!({"command":"echo before"})),
        answer("All done."),
    ]);
    // Hold the final answer until the sandbox is turned off.
    let gate = hold(&p.providers, 1);
    let app = p.app.clone();
    let running = tokio::spawn(async move { claim_and_run(&app).await });
    until("the command", async || tool_calls(&p.app, id).await == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    sqlx::query("UPDATE channel_settings SET sandbox=false, sandbox_revision=2 WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    release(&p.providers, &gate);
    running.await??;
    assert_eq!(state(&p.app, id).await?, State::Succeeded);
    assert_eq!(vms.running(), 0);
    assert!(results(&p.slack).is_empty());
    let denied: Vec<String> = sqlx::query_scalar(
        "SELECT reason FROM audit_log WHERE run_id=$1 AND operation='Sandbox.Deliver'
           AND action='access.deny'",
    )
    .bind(id)
    .fetch_all(&p.app.db)
    .await?;
    assert_eq!(denied, ["sandbox_off"]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_restart_closes_jobs_left_running_and_runs_queued_ones(db: PgPool) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    let host = tools::host(turn(&p.app, "100.000120", "U2").await?, 1);
    let crashed = job_id(&start(&host, "Task").await);
    // A process claimed it and died: its lease runs out.
    let lease = jobs::claim(&p.app).await?.unwrap();
    sqlx::query("UPDATE implementer_jobs SET lease_until=now() - interval '1 second' WHERE id=$1")
        .bind(crashed)
        .execute(&p.app.db)
        .await?;
    drop(lease);
    let mut scope = turn(&p.app, "100.000121", "U2").await?;
    Arc::get_mut(&mut scope).unwrap().1.root = "200.000121".into();
    let queued = job_id(&start(&tools::host(scope, 1), "Queued task").await);
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([answer("Nothing to run.")]);
    let (drain, rx) = tokio::sync::watch::channel(());
    let app = p.app.clone();
    let serving = tokio::spawn(run::serve(app, rx));
    until("the queued job", async || {
        matches!(state(&p.app, queued).await, Ok(State::Succeeded))
    })
    .await;
    drop(drain);
    serving.await?;
    assert_eq!(state(&p.app, crashed).await?, State::Interrupted);
    assert_eq!(vms.running(), 0);
    // The interrupted job never ran again and posted nothing.
    assert_eq!(results(&p.slack).len(), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn the_tools_are_offered_only_with_the_runner_sandbox_and_permission(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    let job = turn(&p.app, "100.000130", "U2").await?;
    let offered = |app: App, job: Arc<(App, Job)>| async move {
        tools::offered_for_test(&app, &job.1, true).await
    };
    // No supervisor, no runner, sandbox off.
    assert_eq!(offered(p.app.clone(), job.clone()).await, None);
    let vms = Arc::new(Supervisor::default());
    assert!(p.app.sandboxes.install(vms));
    sqlx::query("UPDATE channel_settings SET sandbox=true, sandbox_revision=4 WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    // A supervisor and the permission, but no runner yet.
    assert_eq!(offered(p.app.clone(), job.clone()).await, None);
    p.app.implementer.enable();
    assert_eq!(offered(p.app.clone(), job.clone()).await, Some(4));
    assert_eq!(
        tools::offered_for_test(&p.app, &job.1, false).await,
        None,
        "scheduled and watch runs are never offered the tools"
    );
    sqlx::query("UPDATE channel_settings SET sandbox=false WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    assert_eq!(offered(p.app.clone(), job).await, None);
    Ok(())
}

mod kvm;
mod vms;

/// Run the broker and queue against a real connection fixture. Replace only
/// the guest's final tree so this test also runs without KVM.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn repository_results_follow_the_requester_and_the_child_lease(db: PgPool) -> Result<()> {
    use crate::results;
    use crate::sandbox::{
        policy::{self, Action, Mode},
        seed, verify,
    };
    use uuid::Uuid;
    let Setup { mut p, .. } = setup(db).await?;
    let (server, _) = super::channel_behavior::repository_fixture(&mut p).await?;
    let writes = crate::publish::tests::connect(&mut p.app).await;
    let app = &p.app;
    assert!(queue::admit(app, &question(1, "U2", "Edit owner/repo")).await?);
    let job = p.take(Stage::Read).await?;
    let host = tools::host(Arc::new((app.clone(), job.clone())), 1);
    let queued = host
        .call(
            tools::START,
            json!({"task":"Edit README","repository":"owner/repo"}),
        )
        .await;
    assert_eq!(queued["status"], "queued", "{queued}");
    let lease = jobs::claim(app).await?.unwrap();
    let pin = lease.pin.as_ref().unwrap().repository.as_ref().unwrap();
    assert_eq!(pin.revision, "a".repeat(40));
    let mut request = policy::Request::job(&job, Action::Open, Mode::Repository, 1);
    request.repository = Some(&pin.target);
    assert!(policy::check(app, &request).await.allowed);
    let mut previous = None;
    for background in [false, true] {
        let (origin, id, kind) = if background {
            // Release the parent lease before running the child.
            queue::complete(app, &job, "Started.").await?;
            p.step(Stage::Send).await?;
            (
                pin.origin(app, &lease).await?,
                lease.id,
                seed::JobKind::Background { parent: job.id },
            )
        } else {
            (Box::new(job.clone()), job.id, seed::JobKind::Interactive)
        };
        let provider = crate::repositories::SeedProvider::new(app, &origin)
            .await
            .unwrap();
        let seed = seed::seed(
            &provider,
            &seed::ClaimedDisks::default(),
            seed::Request {
                job: id,
                kind,
                repository: Some("owner/repo"),
                provider: None,
                revision: Some(&pin.revision),
                disk: seed::DiskId(Uuid::new_v4()),
            },
        )
        .await?;
        let mut final_tree = verify::Collected::from(&seed.tree);
        final_tree.entries.insert(
            "README.md".into(),
            verify::Reported::File {
                executable: false,
                content: b"private edit\n".to_vec(),
            },
        );
        let patch = verify::changes(&seed.binding, &final_tree).patch()?;
        let verified = verify::verify(&patch, &seed.tree, &seed.binding, &final_tree)?;
        let scope = verify::Scope {
            team: job.team_id.clone(),
            channel: job.channel.clone(),
            root: job.root.clone(),
        };
        let result = verify::Sealed::new(
            verified,
            &seed.binding,
            &job.actor,
            scope,
            &[],
            chrono::Utc::now(),
            chrono::TimeDelta::minutes(30),
        )?;
        if background {
            assert!(results::save(app, &origin, 1, &result).await.is_err());
            jobs::finish(app, &lease, jobs::Outcome::Succeeded)
                .await
                .unwrap();
        }
        results::save(app, &origin, 1, &result).await?;
        let read = if background {
            let mut event = question(2, "U2", "Review those edits");
            event.mention = true;
            assert!(queue::admit(app, &event).await?);
            p.take(Stage::Read).await?
        } else {
            job.clone()
        };
        assert_eq!(results::load(app, &read, result.id).await?, result);
        assert_eq!(results::latest(app, &read).await, Some(result.id));
        if let Some(old) = previous {
            assert!(results::load(app, &read, old).await.is_err());
        }
        previous = Some(result.id);
        let mut wrong = read.clone();
        wrong.actor = "U1".into();
        assert!(results::load(app, &wrong, result.id).await.is_err());
        if background {
            let args = crate::tools::ProposePr {
                result: result.id,
                title: "Improve README".into(),
            };
            let target = crate::proposals::prepare(app, &read, &args).await?;
            let card =
                crate::actions::stage(app, &read, crate::tools::Action::ProposePr(args), target)
                    .await?;
            queue::complete(app, &read, &card).await?;
            let send = p.take(Stage::Send).await?;
            let preview = crate::proposals::preview(app, &send).await?.unwrap();
            assert!(preview.contains("private edit"));
            worker::process(app, &send).await?;
            assert_eq!(writes(), 0);
            let mut confirm = question(3, "U2", &format!("confirm {}", read.id));
            confirm.mention = true;
            assert!(queue::admit(app, &confirm).await?);
            p.step(Stage::Read).await?;
            assert_eq!(writes(), 4);
            assert!(results::load(app, &read, result.id).await.is_err());
            let number: i64 = sqlx::query_scalar(
                "SELECT pr_number FROM sandbox_publications WHERE proposal_id=$1",
            )
            .bind(read.id)
            .fetch_one(&app.db)
            .await?;
            assert_eq!(number, 19);
        }
    }
    server.abort();
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn sandbox_requires_the_agents_own_plan_before_booting(db: PgPool) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    p.providers.choices.lock().unwrap().extend([
        call("early", "sandbox_start", json!({})),
        sandbox_plan(),
        call("start", "sandbox_start", json!({})),
        answer("Ready."),
    ]);
    let run = p.ask(1, "U2", "Run this in a sandbox").await?;
    p.app.sandboxes.finish(run).await;
    let prompts = p.providers.prompts.lock().unwrap();
    let reply = prompts[1]["messages"].as_array().unwrap().last().unwrap();
    assert!(reply.to_string().contains("plan_required"), "{reply}");
    assert!(reply.to_string().contains("update_plan"));
    assert_eq!(vms.starts(), 1);
    assert_eq!(vms.stops(), 1);
    let ack = prompts[2]["messages"].as_array().unwrap().last().unwrap();
    assert!(ack.to_string().contains("accepted"), "{ack}");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_quiet_follow_up_starts_a_sandbox_without_a_plan(db: PgPool) -> Result<()> {
    let Setup { p, vms } = setup(db).await?;
    sqlx::query("UPDATE channel_settings SET reply_mode='smart'")
        .execute(&p.app.db)
        .await?;
    p.providers.choices.lock().unwrap().push_back(answer("Hi."));
    p.ask(1, "U2", "Hello").await?;
    p.providers.choices.lock().unwrap().extend([
        smart_reply("ANSWER"),
        call("start", "sandbox_start", json!({})),
        answer("Ready."),
    ]);
    let mut event = question(2, "U2", "make it retro colored");
    event.ts = "300.000002".into();
    event.mention = false;
    assert!(queue::admit(&p.app, &event).await?);
    let read = p.take(Stage::Read).await?;
    worker::process(&p.app, &read).await?;
    p.app.sandboxes.finish(read.id).await;
    assert_eq!(vms.starts(), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_job_retries_a_busy_model_and_names_it_when_it_gives_up(db: PgPool) -> Result<()> {
    let Setup { p, .. } = setup(db).await?;
    let busy = || json!({"temporary":true});
    let host = tools::host(turn(&p.app, "100.000190", "U2").await?, 1);
    let id = job_id(&start(&host, "Task").await);
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([busy(), busy(), answer("Done.")]);
    claim_and_run(&p.app).await?;
    assert_eq!(state(&p.app, id).await?, State::Succeeded);

    let host = tools::host(turn(&p.app, "100.000191", "U2").await?, 1);
    let id = job_id(&start(&host, "Task").await);
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([busy(), busy(), busy()]);
    sqlx::query("UPDATE implementer_jobs SET deadline=now()+interval '4 seconds' WHERE id=$1")
        .bind(id)
        .execute(&p.app.db)
        .await?;
    claim_and_run(&p.app).await?;
    assert_eq!(state(&p.app, id).await?, State::Failed);
    let posted = results(&p.slack);
    assert!(
        posted
            .last()
            .unwrap()
            .contains("rate-limited or unavailable"),
        "{posted:?}"
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_job_survives_an_unusable_reply(db: PgPool) -> Result<()> {
    let Setup { p, .. } = setup(db).await?;
    let host = tools::host(turn(&p.app, "100.000192", "U2").await?, 1);
    let id = job_id(&start(&host, "Task").await);
    let mut cut = call("cut", run::EXEC, json!({}));
    cut["message"]["tool_calls"][0]["function"]["arguments"] = json!("{\"command\":");
    let failed = json!({"finish_reason":"error","message":{"role":"assistant","content":""}});
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([failed, cut, answer("Done.")]);
    claim_and_run(&p.app).await?;
    assert_eq!(state(&p.app, id).await?, State::Succeeded);
    Ok(())
}
