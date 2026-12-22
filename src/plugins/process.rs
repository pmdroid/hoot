use super::*;
use std::{
    io::{self, Read, Write},
    os::fd::AsRawFd,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
};

use rquickjs::{Context, Function, Runtime};

const VERSION: u8 = 1;
const RUN: u8 = 1;
const REGISTER: u8 = 2;
const STATUS: u8 = 3;
const WALL: Duration = Duration::from_secs(3);
const HEAP: usize = 32 * 1024 * 1024;
const MAX_OUTPUT: usize = 256 * 1024;
const LIMIT: Duration = Duration::from_secs(1);

// The JavaScript engine. `serve` is the only caller and jails the process
// first, so the engine never runs in the service process itself.
fn with_planner<T>(
    source: &str,
    f: impl for<'js> FnOnce(rquickjs::Ctx<'js>, Function<'js>) -> rquickjs::Result<T>,
) -> rquickjs::Result<T> {
    let deadline = Instant::now() + LIMIT;
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(HEAP);
    runtime.set_max_stack_size(512 * 1024);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let context = Context::full(&runtime)?;
    context.with(|ctx| {
        ctx.eval::<(), _>(source)?;
        let run: Function = ctx.globals().get("hootRun")?;
        f(ctx, run)
    })
}

// No JavaScript exception, input or source text may enter host diagnostics.
fn execute(source: &str, input: Vec<u8>) -> rquickjs::Result<Option<String>> {
    with_planner(source, |ctx, run| {
        let result: rquickjs::Value = run.call((ctx.json_parse(input)?,))?;
        let json = ctx.json_stringify(result)?;
        json.map(|s| s.to_string()).transpose()
    })
}

fn serve(parent: u32) -> Option<()> {
    #[cfg(not(test))]
    let layers = sandbox::restrict(parent).ok()?;
    #[cfg(test)]
    let layers = if std::env::var_os("TEST_UNFILTERED").is_some() {
        sandbox::restrict_without_filter(parent)
    } else {
        sandbox::restrict(parent)
    }
    .ok()?;
    let mut pipe = io::stdin().lock();
    let mut header = [0; 10];
    pipe.read_exact(&mut header).ok()?;
    let source_len = u32::from_be_bytes(header[2..6].try_into().ok()?) as usize;
    let input_len = u32::from_be_bytes(header[6..10].try_into().ok()?) as usize;
    if header[0] != VERSION || source_len > crate::archive::LIMIT || input_len > MAX_INPUT {
        return None;
    }
    let mut source = vec![0; source_len];
    let mut input = vec![0; input_len];
    pipe.read_exact(&mut source).ok()?;
    pipe.read_exact(&mut input).ok()?;
    if pipe.read(&mut [0]).ok()? != 0 {
        return None;
    }
    let source = std::str::from_utf8(&source).ok()?;
    #[cfg(test)]
    match source {
        "probe" | "layers" => {
            // An empty object when every check held, or the ones that did not.
            let report = match source {
                "probe" => match tests::probe().as_slice() {
                    [] => serde_json::json!({}),
                    broken => serde_json::json!({ "broken": broken }),
                },
                _ => tests::layers(&layers),
            };
            let mut out = io::stdout().lock();
            out.write_all(&[VERSION, 0]).ok()?;
            out.write_all(report.to_string().as_bytes()).ok()?;
            return out.flush().ok();
        }
        "crash" => std::process::abort(),
        "hang" => loop {
            std::hint::spin_loop()
        },
        "park" => loop {
            std::thread::park()
        },
        _ => {}
    }
    let start = Instant::now();
    let result = match header[1] {
        RUN => execute(source, input),
        REGISTER if input.is_empty() => with_planner(source, |_, _| Ok(Some("true".into()))),
        // Runs no plugin code: the reply is the layers this worker applied.
        STATUS if source.is_empty() && input.is_empty() => Ok(serde_json::to_string(&layers).ok()),
        _ => return None,
    };
    let (status, json) = match result {
        Ok(Some(s)) if s.len() <= MAX_OUTPUT => (0, s),
        Ok(_) => (1, String::new()),
        Err(_) if start.elapsed() >= LIMIT => (2, String::new()),
        Err(_) => (3, String::new()),
    };
    let mut out = io::stdout().lock();
    out.write_all(&[VERSION, status]).ok()?;
    out.write_all(json.as_bytes()).ok()?;
    out.flush().ok()
}

pub fn worker(parent: u32) -> ! {
    std::process::exit(if serve(parent).is_some() { 0 } else { 1 })
}

// In the test binary the worker is the binary itself, and it has to start
// before the test harness: the harness runs every test on a second thread,
// and the jail refuses a process that is not single-threaded. The loader
// calls this before `main`, as it does in the service binary's own `main`.
#[cfg(test)]
#[used]
// SAFETY: an `.init_array` entry is a plain function pointer that the loader
// calls once with the process fully mapped. `start` is one.
#[unsafe(link_section = ".init_array")]
static START: extern "C" fn() = {
    extern "C" fn start() {
        if let Some(pid) = std::env::var("TEST_PARENT")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            worker(pid)
        }
        // Plays a host for a test that kills it while its worker waits.
        if std::env::var_os("TEST_HOST").is_some() {
            let timer = Deadline {
                end: Instant::now() + WALL,
                cancelled: &AtomicBool::new(false),
            };
            let _ = timer.exchange(RUN, "park", b"null");
            std::process::exit(0)
        }
    }
    start
};

/// The test a worker run names in its arguments. The worker never gets
/// here. If it did, it would run this one test and fail.
#[cfg(test)]
#[test]
fn child() {
    assert!(
        std::env::var_os("TEST_PARENT").is_none(),
        "the worker did not start before the test harness"
    );
}

struct Reap(Child);
impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Deadline<'a> {
    end: Instant,
    cancelled: &'a AtomicBool,
}
impl Deadline<'_> {
    fn check(&self) -> io::Result<()> {
        if Instant::now() >= self.end || self.cancelled.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    fn ready(&self, pipe: &impl AsRawFd, events: i16) -> io::Result<()> {
        let mut fd = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events,
            revents: 0,
        };
        loop {
            self.check()?;
            // Borrowed pipe remains open throughout this poll.
            match unsafe { libc::poll(&mut fd, 1, 25) } {
                0 => continue,
                -1 => return Err(io::Error::last_os_error()),
                _ => return Ok(()),
            }
        }
    }

    fn exchange(&self, op: u8, source: &str, input: &[u8]) -> io::Result<Vec<u8>> {
        let mut cmd = Command::new("/proc/self/exe");
        cmd.env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(not(test))]
        cmd.arg("--plugin-worker")
            .arg(std::process::id().to_string());
        #[cfg(test)]
        cmd.args([
            "--exact",
            "plugins::process::child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("TEST_PARENT", std::process::id().to_string());
        // Only the layer probe runs without the syscall filter.
        #[cfg(test)]
        if source == "layers" {
            cmd.env("TEST_UNFILTERED", "1");
        }
        self.check()?;
        let mut child = Reap(cmd.spawn()?);
        let mut tx = child.0.stdin.take().unwrap();
        let mut rx = child.0.stdout.take().unwrap();
        let mut header = vec![VERSION, op];
        header.extend((source.len() as u32).to_be_bytes());
        header.extend((input.len() as u32).to_be_bytes());
        for mut bytes in [header.as_slice(), source.as_bytes(), input] {
            while !bytes.is_empty() {
                self.ready(&tx, libc::POLLOUT)?;
                // At most PIPE_BUF after POLLOUT, with a single writer.
                let n = tx.write(&bytes[..bytes.len().min(4096)])?;
                if n == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                bytes = &bytes[n..];
            }
        }
        drop(tx);
        let mut reply = Vec::new();
        let mut buf = [0; 8192];
        loop {
            self.ready(&rx, libc::POLLIN)?;
            let n = rx.read(&mut buf)?;
            if n == 0 {
                break;
            }
            reply.extend(&buf[..n]);
            if reply.len() > MAX_OUTPUT + 128 {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        loop {
            self.check()?;
            if let Some(status) = child.0.try_wait()? {
                if !status.success() {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(reply)
    }
}

pub(super) fn invoke(source: &str, input: Option<&[u8]>, cancelled: &AtomicBool) -> Result<String> {
    ensure!(
        source.len() <= crate::archive::LIMIT && input.is_none_or(|v| v.len() <= MAX_INPUT),
        Fault::new(Class::TooLarge, "plugin input too large")
    );
    let timer = Deadline {
        end: Instant::now() + WALL,
        cancelled,
    };
    let failed = |class| Fault::new(class, "plugin execution failed");
    let op = if input.is_some() { RUN } else { REGISTER };
    let reply = timer
        .exchange(op, source, input.unwrap_or_default())
        .map_err(|e| {
            failed(if e.kind() == io::ErrorKind::TimedOut {
                Class::PluginTimeout
            } else {
                Class::PluginException
            })
        })?;
    match reply.as_slice() {
        [VERSION, 0, body @ ..] if body.len() <= MAX_OUTPUT => {
            String::from_utf8(body.to_vec()).map_err(|_| failed(Class::PluginOutput).into())
        }
        [VERSION, 2] => Err(failed(Class::PluginTimeout).into()),
        [VERSION, 3] => Err(failed(Class::PluginException).into()),
        _ => Err(failed(Class::PluginOutput).into()),
    }
}

/// Start one jailed worker that runs no plugin code and ask which layers it
/// applied.
pub(super) fn status() -> Result<Isolation> {
    let timer = Deadline {
        end: Instant::now() + WALL,
        cancelled: &AtomicBool::new(false),
    };
    let reply = timer.exchange(STATUS, "", &[])?;
    match reply.as_slice() {
        [VERSION, 0, body @ ..] => Ok(serde_json::from_slice(body)?),
        _ => anyhow::bail!("plugin isolation unavailable"),
    }
}

#[cfg(test)]
mod tests;

#[tokio::test]
async fn kernel_denials_and_worker_failure_leave_host_available() {
    let (log, _guard) = crate::telemetry::capture::Capture::start();
    let good = Planner::new(
        "fixture",
        "globalThis.hootRun=x=>({id:x.id,prior:globalThis.last??null,current:globalThis.last=x.id})",
    );
    for (id, source) in [
        "crash",
        "throw Error('private-source')",
        "globalThis.hootRun=()=>({x:'a'.repeat(300000)})",
        "globalThis.hootRun=()=>({x:'x'.repeat(64000000)})",
        "while(true){}",
    ]
    .into_iter()
    .enumerate()
    {
        let err = Planner::new("fixture", source)
            .run(serde_json::json!({"secret":"private-input"}))
            .await
            .unwrap_err();
        assert!(!format!("{err:?}").contains("private"));
        assert_eq!(
            good.run(serde_json::json!({"id":id})).await.unwrap(),
            serde_json::json!({"id":id,"prior":null,"current":id})
        );
        log.assert_safe(&["private-input", "private-source"]);
    }
    assert!(check_registration("while(true){}").await.is_err());
    assert!(check_registration("globalThis.hootRun=x=>x").await.is_ok());
    assert_eq!(
        Planner::new("fixture", "probe")
            .run(Value::Null)
            .await
            .unwrap(),
        serde_json::json!({})
    );
}

#[tokio::test]
async fn wall_deadline_kills_and_reaps_even_without_a_js_interrupt() {
    let timer = Deadline {
        end: Instant::now() + Duration::from_millis(150),
        cancelled: &AtomicBool::new(false),
    };
    assert_eq!(
        timer.exchange(RUN, "hang", b"null").unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    assert!(check_registration("globalThis.hootRun=x=>x").await.is_ok());
}
