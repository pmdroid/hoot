//! The browser Hoot renders mockups in, and everything that confines it.
//!
//! Chromium keeps its own sandbox: no flag here ever switches it off, and a
//! render is refused unless a page process is seen running under it. Around
//! that, the whole browser starts in a fresh user and network namespace with
//! no interface at all, with a cap on processes and processor time, in its
//! own process group that is killed on every exit. A watchdog ends a render
//! whose processes together hold too much memory, and one render runs at a
//! time. A host that cannot give this refuses to render and the caller falls
//! back to text.
use super::{Facts, Page, Pipe, Preset, Shot, Temp, dimensions, document, png};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use std::{
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use tokio::{io::BufReader, sync::Semaphore};

/// One render, from waiting for the slot to the validated picture.
const RENDER: Duration = Duration::from_secs(15);
/// The start-up test may meet a cold browser, so it gets longer.
const TEST: Duration = Duration::from_secs(30);
/// A failed test is tried again after this long, never on every request.
const RETEST: Duration = Duration::from_secs(600);
/// Private memory all of the browser's processes may hold together.
const MEMORY: u64 = 1024 * 1024 * 1024;
/// Processes and threads inside the browser's user namespace.
const PROCESSES: u64 = 1024;
/// Processor seconds any one browser process may use.
const CPU_SECONDS: u64 = 30;
const WATCH: Duration = Duration::from_millis(250);
/// How often, and how far apart, a new page process is checked for its filter.
const SANDBOX_CHECKS: u32 = 20;
const SANDBOX_WAIT: Duration = Duration::from_millis(100);

/// Why a host cannot render. Fixed labels, safe for logs and the dashboard.
pub(crate) type Refusal = &'static str;

/// Headless Chromium behind a private debugging pipe.
pub struct Chromium {
    binary: PathBuf,
    memory: u64,
    time: Duration,
    /// One render at a time per Hoot instance.
    slot: Semaphore,
    tested: tokio::sync::Mutex<Option<(std::result::Result<(), Refusal>, Instant)>>,
    ready: AtomicBool,
}

impl Default for Chromium {
    fn default() -> Self {
        Self::at("/usr/bin/chromium")
    }
}

impl Chromium {
    pub(crate) fn at(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            memory: MEMORY,
            time: RENDER,
            slot: Semaphore::new(1),
            tested: tokio::sync::Mutex::new(None),
            ready: AtomicBool::new(false),
        }
    }

    /// Render a fixed page under every limit and require the browser's own
    /// sandbox on its page process. The answer is kept: a pass for good, a
    /// failure until the next retest.
    async fn test(&self) -> std::result::Result<(), Refusal> {
        let mut tested = self.tested.lock().await;
        if let Some((known, at)) = *tested
            && (known.is_ok() || at.elapsed() < RETEST)
        {
            return known;
        }
        let fixed = Page::diagram("<p>Hoot</p>");
        let outcome = match tokio::time::timeout(TEST, self.guarded(&fixed)).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(refusal(&e)),
            Err(_) => Err("browser_timeout"),
        };
        match outcome {
            Ok(()) => tracing::info!(
                event = "render.sandbox",
                ready = true,
                "mockup renderer is sandboxed"
            ),
            Err(reason) => tracing::warn!(
                event = "render.sandbox",
                ready = false,
                reason,
                "mockups fall back to text on this host"
            ),
        }
        self.ready.store(outcome.is_ok(), Ordering::Relaxed);
        *tested = Some((outcome, Instant::now()));
        outcome
    }

    async fn guarded(&self, page: &Page) -> Result<Shot> {
        let doc = document(page)?;
        let _slot = self.slot.acquire().await?;
        capture(&self.binary, doc, page.preset, self.memory).await
    }
}

#[async_trait::async_trait]
impl super::Renderer for Chromium {
    async fn render(&self, page: &Page) -> Result<Shot> {
        if let Err(reason) = self.test().await {
            bail!(Refused(reason));
        }
        let outcome = match tokio::time::timeout(self.time, self.guarded(page)).await {
            Ok(outcome) => outcome,
            Err(_) => Err(Refused("browser_timeout").into()),
        };
        if let Err(e) = &outcome {
            // The fixed label only: the page and the cause stay out of logs.
            tracing::warn!(
                event = "render.failed",
                reason = refusal(e),
                "mockup not rendered"
            );
        }
        outcome
    }

    async fn check(&self) -> std::result::Result<(), Refusal> {
        self.test().await
    }

    fn available(&self) -> bool {
        self.ready.load(Ordering::Relaxed)
    }
}

/// A refusal with its fixed label, so a caller can log it without the cause.
#[derive(Debug)]
struct Refused(Refusal);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Refused {}

fn refusal(e: &anyhow::Error) -> Refusal {
    e.downcast_ref::<Refused>()
        .map_or("browser_failed", |r| r.0)
}

/// Kills every process of the browser's group when the render ends, however
/// it ends. The group id is the browser's own pid, alive until it is reaped.
struct Group(libc::pid_t);
impl Drop for Group {
    fn drop(&mut self) {
        // SAFETY: a plain signal to a process group this module created.
        unsafe { libc::killpg(self.0, libc::SIGKILL) };
    }
}

struct Stop(tokio::task::JoinHandle<()>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn capture(binary: &Path, doc: String, preset: Preset, memory: u64) -> Result<Shot> {
    ensure!(binary.is_file(), Refused("browser_missing"));
    let path = std::env::temp_dir().join(format!("hoot-{}", uuid::Uuid::new_v4()));
    std::fs::DirBuilder::new().mode(0o700).create(&path)?;
    let tmp = Temp(path);
    // Fixed flags and descriptor wiring only. HTML travels as JSON after
    // launch. The sandbox flags are Chromium's defaults: none is given here.
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .args([
            "-c",
            r#"exec "$0" --remote-debugging-pipe --headless --no-startup-window --disable-background-networking --disable-component-update --disable-dev-shm-usage --disable-extensions --disable-sync --no-first-run --user-data-dir="$HOME/profile" 3<&0 4>&1 </dev/null >/dev/null"#,
        ])
        .arg(binary)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &tmp.0)
        .current_dir(&tmp.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    jail::confine(&mut command)?;
    let mut child = command.spawn().map_err(|e| {
        tracing::debug!(
            event = "render.jail",
            errno = e.raw_os_error(),
            "browser jail failed"
        );
        Refused("jail_unavailable")
    })?;
    let group = Group(child.id().context("browser pid")? as libc::pid_t);
    let _watch = Stop(tokio::spawn(watch(group.0, memory)));
    let mut pipe = Pipe {
        input: child.stdin.take().context("stdin")?,
        output: BufReader::new(child.stdout.take().context("stdout")?),
        seq: 0,
        session: None,
    };
    let page = pipe
        .send("Target.createTarget", json!({"url":"about:blank"}))
        .await?;
    // The page process exists now and has seen nothing from a tool yet. A
    // process that just started installs its filter a moment later, so the
    // check is repeated for a short while before the browser is refused.
    let mut sandboxed = false;
    for _ in 0..SANDBOX_CHECKS {
        let processes = pipe.send("SystemInfo.getProcessInfo", json!({})).await?;
        sandboxed = page_processes_sandboxed(&processes);
        if sandboxed {
            break;
        }
        tokio::time::sleep(SANDBOX_WAIT).await;
    }
    ensure!(sandboxed, Refused("sandbox_missing"));
    let attached = pipe
        .send(
            "Target.attachToTarget",
            json!({"targetId":page["targetId"],"flatten":true}),
        )
        .await?;
    pipe.session = Some(attached["sessionId"].as_str().context("session")?.into());
    pipe.send(
        "Emulation.setScriptExecutionDisabled",
        json!({"value":true}),
    )
    .await?;
    let (width, height) = preset.size();
    pipe.send(
        "Emulation.setDeviceMetricsOverride",
        json!({"width":width,"height":height,"deviceScaleFactor":preset.scale(),"mobile":false}),
    )
    .await?;
    let frame = pipe.send("Page.getFrameTree", json!({})).await?;
    pipe.send(
        "Page.setDocumentContent",
        json!({"frameId":frame["frameTree"]["frame"]["id"],"html":doc}),
    )
    .await?;
    // Measured by the browser's own layout. No script runs for it.
    let metrics = pipe.send("Page.getLayoutMetrics", json!({})).await?;
    let facts = measured(preset, &metrics["cssContentSize"]);
    let request = match preset {
        Preset::Diagram => json!({"format":"png"}),
        // A page is captured from its top to its end, or to the tallest
        // picture allowed, at the width of its screen.
        _ => json!({
            "format":"png",
            "captureBeyondViewport":true,
            "clip":{"x":0,"y":0,"width":width,"height":facts.page_height.min(preset.tallest()),"scale":1},
        }),
    };
    let shot = pipe.send("Page.captureScreenshot", request).await?;
    let bytes = STANDARD.decode(shot["data"].as_str().context("screenshot")?)?;
    ensure!(png(&bytes), "invalid screenshot");
    // The cap on pixels: never more than the screen's own tallest picture.
    ensure!(
        dimensions(&bytes).is_some_and(|(wide, tall)| {
            wide <= width * preset.scale() && tall <= preset.tallest() * preset.scale()
        }),
        "oversize screenshot"
    );
    pipe.session = None;
    let _ = pipe.send("Browser.close", json!({})).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    drop(group);
    Ok(Shot {
        png: bytes,
        facts: Some(facts),
    })
}

/// The laid-out size of the document, never smaller than its screen and
/// never a number a page could use to say anything: both are capped.
fn measured(preset: Preset, content: &serde_json::Value) -> Facts {
    let (width, height) = preset.size();
    let side = |name: &str, least: u32| {
        (content[name]
            .as_f64()
            .unwrap_or_default()
            .ceil()
            .clamp(0., 100_000.) as u32)
            .max(least)
    };
    Facts {
        preset,
        page_width: side("width", width),
        page_height: side("height", height),
    }
}

/// Every page process the browser lists must run under a system call filter
/// that Hoot's own process does not have. Chromium only installs one when its
/// sandbox is on, so a browser started without it is refused before it is
/// handed any content.
fn page_processes_sandboxed(processes: &serde_json::Value) -> bool {
    let Ok(own) = std::fs::read_to_string("/proc/self/status") else {
        return false;
    };
    let pages: Vec<i64> = processes["processInfo"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["type"] == "renderer")
        .filter_map(|p| p["id"].as_i64())
        .collect();
    !pages.is_empty()
        && pages.iter().all(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/status"))
                .is_ok_and(|status| filtered_beyond(&own, &status))
        })
}

/// Reads two `/proc/<pid>/status` texts. True when `other` is in seccomp
/// filter mode with more filters than `own`. Kernels before 5.9 do not count
/// filters; there `own` must not be filtered at all.
fn filtered_beyond(own: &str, other: &str) -> bool {
    let field = |status: &str, name: &str| -> Option<u64> {
        status.lines().find_map(|line| {
            line.strip_prefix(name)?
                .strip_prefix(':')?
                .trim()
                .parse()
                .ok()
        })
    };
    if field(other, "Seccomp") != Some(2) {
        return false;
    }
    match (
        field(own, "Seccomp_filters"),
        field(other, "Seccomp_filters"),
    ) {
        (Some(own), Some(other)) => other > own,
        _ => field(own, "Seccomp") == Some(0),
    }
}

/// Ends the render when the browser's processes hold too much memory.
async fn watch(group: libc::pid_t, limit: u64) {
    loop {
        tokio::time::sleep(WATCH).await;
        let held = tokio::task::spawn_blocking(move || group_memory(group))
            .await
            .unwrap_or(0);
        if held > limit {
            tracing::warn!(event = "render.limit", limit = "memory", "browser stopped");
            // SAFETY: a plain signal to the group this render created.
            unsafe { libc::killpg(group, libc::SIGKILL) };
            return;
        }
    }
}

/// Private resident memory of every process in the group, in bytes.
fn group_memory(group: libc::pid_t) -> u64 {
    // SAFETY: sysconf has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as u64;
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let dir = entry.path();
            dir.file_name()?.to_str()?.parse::<u32>().ok()?;
            let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
            // "pid (name) state parent group …": the name may hold spaces.
            let after = stat.rsplit_once(')')?.1;
            let in_group = after
                .split_whitespace()
                .nth(2)?
                .parse::<libc::pid_t>()
                .ok()?
                == group;
            if !in_group {
                return None;
            }
            let statm = std::fs::read_to_string(dir.join("statm")).ok()?;
            let mut pages = statm.split_whitespace().skip(1);
            let resident: u64 = pages.next()?.parse().ok()?;
            let shared: u64 = pages.next()?.parse().ok()?;
            Some(resident.saturating_sub(shared) * page)
        })
        .sum()
}

#[cfg(target_os = "linux")]
mod jail {
    use super::{CPU_SECONDS, PROCESSES};
    use std::{ffi::CStr, io};

    /// Makes the spawned process start in its own user and network namespace
    /// with the limits above. Runs between fork and exec, so it only makes
    /// system calls and touches memory prepared here.
    pub(super) fn confine(command: &mut tokio::process::Command) -> anyhow::Result<()> {
        // SAFETY: these three read the caller's ids and cannot fail.
        let (parent, uid, gid) = unsafe { (libc::getpid(), libc::geteuid(), libc::getegid()) };
        let uid_map = format!("{uid} {uid} 1\n").into_bytes();
        let gid_map = format!("{gid} {gid} 1\n").into_bytes();
        // SAFETY: `enter` only makes async-signal-safe system calls and reads
        // the two buffers moved into the closure.
        unsafe { command.pre_exec(move || enter(parent, &uid_map, &gid_map)) };
        Ok(())
    }

    fn done(result: libc::c_int) -> io::Result<()> {
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    unsafe fn limit(resource: libc::__rlimit_resource_t, max: u64) -> io::Result<()> {
        let limit = libc::rlimit {
            rlim_cur: max,
            rlim_max: max,
        };
        done(unsafe { libc::setrlimit(resource, &limit) })
    }

    unsafe fn put(path: &CStr, bytes: &[u8]) -> io::Result<()> {
        unsafe {
            let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            done(fd)?;
            let written = libc::write(fd, bytes.as_ptr().cast(), bytes.len());
            let error = io::Error::last_os_error();
            libc::close(fd);
            if written != bytes.len() as isize {
                return Err(error);
            }
        }
        Ok(())
    }

    unsafe fn enter(parent: libc::pid_t, uid_map: &[u8], gid_map: &[u8]) -> io::Result<()> {
        unsafe {
            // The browser never outlives Hoot.
            done(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL))?;
            if libc::getppid() != parent {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            limit(libc::RLIMIT_CORE, 0)?;
            // A new network namespace has no interface but a loopback that is
            // down: nothing in the browser can reach any address. The user
            // namespace maps only the caller's own id and is what makes the
            // network namespace possible without privileges.
            done(libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET))?;
            put(c"/proc/self/setgroups", b"deny")?;
            put(c"/proc/self/uid_map", uid_map)?;
            put(c"/proc/self/gid_map", gid_map)?;
            // Set after the namespace exists, so it counts the browser's
            // processes and not everything else this user runs.
            limit(libc::RLIMIT_NPROC, PROCESSES)?;
            limit(libc::RLIMIT_CPU, CPU_SECONDS)?;
            // No setuid helper may raise privileges again. Chromium's
            // namespace sandbox works without one.
            done(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0))
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod jail {
    pub(super) fn confine(_: &mut tokio::process::Command) -> anyhow::Result<()> {
        anyhow::bail!(super::Refused("unsupported_host"))
    }
}

// The fake browser in these tests uses Linux namespaces and seccomp.
#[cfg(all(test, target_os = "linux"))]
mod tests;
