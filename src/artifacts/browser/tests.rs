//! The jail and the refusals, tested without a real browser: this test binary
//! plays Chromium behind the same launch line, records what it can see from
//! inside and answers the debugging pipe. The real browser is covered by
//! `artifacts::tests::screenshot`.
use super::*;
use crate::artifacts::{Page, Preset, Renderer};
use serde_json::Value;
use std::{
    io::{BufRead, Write},
    os::{fd::FromRawFd, unix::fs::PermissionsExt},
};

const NAME: &str = "artifacts::browser::tests::fake_browser";

/// A launcher script that starts this binary as the browser in `mode`.
struct Fake {
    dir: PathBuf,
    browser: PathBuf,
    /// A listener on the host's loopback that the jailed browser must not reach.
    _host: std::net::TcpListener,
}

impl Fake {
    fn new(mode: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("hoot-fake-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let host = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let browser = dir.join("browser");
        std::fs::write(
            &browser,
            format!(
                "#!/bin/sh\nHOOT_FAKE_BROWSER='{mode}' HOOT_FAKE_DIR='{}' HOOT_FAKE_PORT='{}' exec '{}' --exact {NAME} --ignored --nocapture --test-threads=1\n",
                dir.display(),
                host.local_addr().unwrap().port(),
                std::env::current_exe().unwrap().display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            dir,
            browser,
            _host: host,
        }
    }

    /// What each launched browser recorded, oldest first.
    fn launches(&self) -> Vec<Value> {
        let mut facts: Vec<Value> = std::fs::read_dir(&self.dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("facts-"))
            .map(|e| serde_json::from_slice(&std::fs::read(e.path()).unwrap()).unwrap())
            .collect();
        facts.sort_by_key(|f| f["launch"].as_u64());
        facts
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn gone(pid: &Value) -> bool {
    let stat = format!("/proc/{}/stat", pid.as_u64().unwrap());
    for _ in 0..40 {
        // A killed process may linger as a zombie until it is reaped.
        match std::fs::read_to_string(&stat) {
            Err(_) => return true,
            Ok(s)
                if s.rsplit_once(')')
                    .is_some_and(|(_, rest)| rest.starts_with(" Z")) =>
            {
                return true;
            }
            Ok(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    false
}

fn namespace(kind: &str) -> String {
    std::fs::read_link(format!("/proc/self/ns/{kind}"))
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn hi() -> Page {
    Page::diagram("<p>Hi</p>")
}

fn methods(facts: &Value) -> Vec<&str> {
    facts["methods"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect()
}

#[tokio::test]
#[ignore = "requires unprivileged user namespaces"]
async fn a_render_runs_jailed_with_scripts_off_and_leaves_nothing_behind() {
    let fake = Fake::new("sandboxed");
    let browser = Chromium::at(&fake.browser);
    assert!(!browser.available());
    assert_eq!(browser.check().await, Ok(()));
    assert!(browser.available());
    assert!(png(&browser.render(&hi()).await.unwrap().png));

    let launches = fake.launches();
    // The start-up test and the render. A passed test is never repeated.
    assert_eq!(launches.len(), 2);
    for seen in &launches {
        // No interface but the loopback, and that one is down.
        assert_eq!(seen["interfaces"], json!(["lo"]));
        assert_eq!(seen["reached_host"], false);
        assert_ne!(seen["net_namespace"], namespace("net"));
        assert_ne!(seen["user_namespace"], namespace("user"));
        assert_eq!(seen["processes"], PROCESSES);
        assert_eq!(seen["cpu_seconds"], CPU_SECONDS);
        assert_eq!(seen["core"], 0);
        assert_eq!(seen["no_new_privs"], true);
        assert_eq!(seen["leads_group"], true);
        assert_eq!(seen["environment"], json!(["HOME", "PATH"]));
        // Sandbox check first, scripts off before the document arrives.
        assert_eq!(
            methods(seen),
            [
                "Target.createTarget",
                "SystemInfo.getProcessInfo",
                "Target.attachToTarget",
                "Emulation.setScriptExecutionDisabled",
                "Emulation.setDeviceMetricsOverride",
                "Page.getFrameTree",
                "Page.setDocumentContent",
                "Page.getLayoutMetrics",
                "Page.captureScreenshot",
                "Browser.close",
            ]
        );
        assert_eq!(seen["scripts_disabled"], true);
        // The profile folder and every process are gone.
        assert!(!Path::new(seen["home"].as_str().unwrap()).exists());
        assert!(gone(&seen["pid"]));
    }
}

#[tokio::test]
#[ignore = "requires unprivileged user namespaces"]
async fn a_browser_without_its_sandbox_is_refused_before_it_sees_content() {
    let fake = Fake::new("open");
    let browser = Chromium::at(&fake.browser);
    assert_eq!(browser.check().await, Err("sandbox_missing"));
    assert!(!browser.available());
    let error = browser.render(&hi()).await.unwrap_err();
    assert_eq!(refusal(&error), "sandbox_missing");
    // One launch only: the failed test is kept, and the render starts nothing.
    let launches = fake.launches();
    assert_eq!(launches.len(), 1);
    // The browser was only asked about its processes, again and again, and
    // never given a page.
    let asked = methods(&launches[0]);
    assert_eq!(asked[0], "Target.createTarget");
    assert_eq!(asked.len(), 1 + SANDBOX_CHECKS as usize);
    assert!(asked[1..].iter().all(|m| *m == "SystemInfo.getProcessInfo"));
    assert!(gone(&launches[0]["pid"]));
}

#[tokio::test]
#[ignore = "requires unprivileged user namespaces"]
async fn a_page_is_laid_out_for_its_screen_and_measured_without_scripts() {
    let fake = Fake::new("sandboxed");
    let browser = Chromium::at(&fake.browser);
    let phone = Page {
        html: "<main class='page'>Hi</main>".into(),
        css: ".page{display:grid}@media (max-width:400px){.page{gap:4px}}".into(),
        preset: Preset::Phone,
    };
    let shot = browser.render(&phone).await.unwrap();
    // The fake reports a page 130.5 pixels too wide and 5000 pixels long.
    let facts = shot.facts.unwrap();
    assert_eq!((facts.page_width, facts.page_height), (521, 5000));
    assert!(facts.overflows() && facts.cut_off());
    assert_eq!(crate::artifacts::dimensions(&shot.png), Some((780, 5064)));
    let seen = &fake.launches()[1];
    assert_eq!(
        seen["screen"],
        json!({"width":390,"height":844,"deviceScaleFactor":2,"mobile":false})
    );
    // The picture is the screen's width and stops at three screens.
    assert_eq!(
        seen["shot"],
        json!({"format":"png","captureBeyondViewport":true,
            "clip":{"x":0,"y":0,"width":390,"height":2532,"scale":1}})
    );
    let document = seen["document"].as_str().unwrap();
    assert!(document.contains(
        "<style>.page{display:grid}@media (max-width:400px){.page{gap:4px}}</style><main class=\"page\">Hi</main>"
    ));
    assert!(document.contains("default-src 'none'"));
    assert_eq!(seen["scripts_disabled"], true);
    assert!(!methods(seen).iter().any(|m| m.starts_with("Runtime.")));

    // A desktop page that fits is one screen, and a diagram keeps its canvas.
    let fits = Fake::new("fits");
    let browser = Chromium::at(&fits.browser);
    let desktop = Page {
        preset: Preset::Desktop,
        ..hi()
    };
    let shot = browser.render(&desktop).await.unwrap();
    let facts = shot.facts.unwrap();
    assert_eq!((facts.page_width, facts.page_height), (1440, 900));
    assert!(!facts.overflows() && !facts.cut_off());
    assert_eq!(crate::artifacts::dimensions(&shot.png), Some((1440, 900)));
    let shot = browser.render(&hi()).await.unwrap();
    assert_eq!(crate::artifacts::dimensions(&shot.png), Some((1200, 900)));
    assert_eq!(fits.launches()[2]["shot"], json!({"format":"png"}));
    assert_eq!(
        fits.launches()[2]["screen"],
        json!({"width":1200,"height":900,"deviceScaleFactor":1,"mobile":false})
    );
}

#[tokio::test]
#[ignore = "requires unprivileged user namespaces"]
async fn a_picture_larger_than_its_screen_allows_is_refused() {
    let fake = Fake::new("oversize");
    let browser = Chromium::at(&fake.browser);
    assert_eq!(browser.check().await, Err("browser_failed"));
    assert!(browser.render(&hi()).await.is_err());
}

#[tokio::test]
async fn a_host_without_the_browser_is_refused() {
    let browser = Chromium::at("/nonexistent/chromium");
    assert_eq!(browser.check().await, Err("browser_missing"));
    assert!(!browser.available());
    let error = browser.render(&hi()).await.unwrap_err();
    assert_eq!(refusal(&error), "browser_missing");
}

#[tokio::test]
#[ignore = "requires unprivileged user namespaces"]
async fn renders_take_turns() {
    let fake = Fake::new("sandboxed");
    let browser = Chromium::at(&fake.browser);
    assert_eq!(browser.check().await, Ok(()));
    let pages = ["<p>1</p>", "<p>2</p>", "<p>3</p>"].map(Page::diagram);
    let (a, b, c) = tokio::join!(
        browser.render(&pages[0]),
        browser.render(&pages[1]),
        browser.render(&pages[2])
    );
    assert!(a.is_ok() && b.is_ok() && c.is_ok());
    assert_eq!(fake.launches().len(), 4);
    // A browser that starts while another is still open leaves this mark.
    assert!(!fake.dir.join("overlap").exists());
}

#[tokio::test]
#[ignore = "requires unprivileged user namespaces"]
async fn a_browser_that_holds_too_much_memory_is_stopped() {
    let fake = Fake::new("hungry");
    let mut browser = Chromium::at(&fake.browser);
    browser.memory = 32 * 1024 * 1024;
    let started = Instant::now();
    // The fake takes 128 MiB and then sleeps for a minute.
    assert_eq!(browser.check().await, Err("browser_failed"));
    assert!(started.elapsed() < Duration::from_secs(10));
    let launches = fake.launches();
    assert!(gone(&launches[0]["pid"]));
    assert!(!Path::new(launches[0]["home"].as_str().unwrap()).exists());
}

#[tokio::test]
#[ignore = "requires unprivileged user namespaces"]
async fn a_stuck_browser_is_killed_at_the_time_limit() {
    // The second launch never answers the screenshot.
    let fake = Fake::new("stuck_later");
    let mut browser = Chromium::at(&fake.browser);
    browser.time = Duration::from_millis(700);
    assert_eq!(browser.check().await, Ok(()));
    assert!(browser.render(&hi()).await.is_err());
    let launches = fake.launches();
    assert_eq!(launches.len(), 2);
    assert_eq!(
        methods(&launches[1]).last(),
        Some(&"Page.captureScreenshot")
    );
    assert!(gone(&launches[1]["pid"]));
    assert!(!Path::new(launches[1]["home"].as_str().unwrap()).exists());
    // The slot is free again for the next render.
    assert_eq!(browser.slot.available_permits(), 1);
}

#[test]
fn only_a_filter_hoot_does_not_have_counts_as_the_sandbox() {
    let status = |mode: u8, filters: Option<u8>| {
        let mut text = format!("Name:\tchrome\nNoNewPrivs:\t1\nSeccomp:\t{mode}\n");
        if let Some(filters) = filters {
            text += &format!("Seccomp_filters:\t{filters}\n");
        }
        text
    };
    // Hoot unfiltered, page process filtered.
    assert!(filtered_beyond(&status(0, Some(0)), &status(2, Some(1))));
    // Hoot itself runs under a container's filter: the page needs one more.
    assert!(filtered_beyond(&status(2, Some(1)), &status(2, Some(2))));
    assert!(!filtered_beyond(&status(2, Some(1)), &status(2, Some(1))));
    // No filter on the page process, or strict mode only.
    assert!(!filtered_beyond(&status(0, Some(0)), &status(0, Some(0))));
    assert!(!filtered_beyond(&status(0, Some(0)), &status(1, Some(0))));
    // Older kernels do not count filters.
    assert!(filtered_beyond(&status(0, None), &status(2, None)));
    assert!(!filtered_beyond(&status(2, None), &status(2, None)));
    assert!(!filtered_beyond("", ""));
}

#[test]
fn group_memory_counts_this_process() {
    // SAFETY: getpgrp has no preconditions.
    let group = unsafe { libc::getpgrp() };
    assert!(group_memory(group) > 0);
    assert_eq!(group_memory(libc::pid_t::MAX), 0);
}

fn rlimit(resource: libc::__rlimit_resource_t) -> u64 {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes one rlimit into the struct given.
    unsafe { libc::getrlimit(resource, &mut limit) };
    limit.rlim_max
}

/// An allow-everything system call filter, which is all the launcher looks
/// for on a page process.
fn filter_self() {
    let allow = libc::sock_filter {
        code: 0x06,
        jt: 0,
        jf: 0,
        k: 0x7fff_0000,
    };
    let program = libc::sock_fprog {
        len: 1,
        filter: &allow as *const _ as *mut _,
    };
    // The test harness runs this on a thread of its own, and the launcher
    // reads the state of the process, so the filter goes on every thread.
    // SAFETY: the program is one valid instruction and outlives the call.
    let set = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            libc::SECCOMP_FILTER_FLAG_TSYNC,
            &program as *const libc::sock_fprog,
        )
    };
    assert_eq!(set, 0);
}

#[test]
#[ignore = "plays the browser for the tests above and does nothing by itself"]
fn fake_browser() {
    let Ok(mode) = std::env::var("HOOT_FAKE_BROWSER") else {
        return;
    };
    let dir = PathBuf::from(std::env::var("HOOT_FAKE_DIR").unwrap());
    let port: u16 = std::env::var("HOOT_FAKE_PORT").unwrap().parse().unwrap();
    let pid = std::process::id();
    let launch = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("facts-"))
        .count();
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let mut environment: Vec<String> = std::env::vars()
        .map(|(key, _)| key)
        // The launcher script's own settings and what a shell adds by itself.
        .filter(|key| !key.starts_with("HOOT_FAKE_"))
        .filter(|key| !["PWD", "OLDPWD", "SHLVL", "_"].contains(&key.as_str()))
        .collect();
    environment.sort();
    let interfaces: Vec<String> = std::fs::read_to_string("/proc/net/dev")
        .unwrap()
        .lines()
        .skip(2)
        .filter_map(|line| Some(line.split_once(':')?.0.trim().to_owned()))
        .collect();
    let mut facts = json!({
        "launch": launch,
        "pid": pid,
        "home": std::env::var("HOME").unwrap(),
        "environment": environment,
        "interfaces": interfaces,
        "reached_host": std::net::TcpStream::connect(("127.0.0.1", port)).is_ok(),
        "net_namespace": namespace("net"),
        "user_namespace": namespace("user"),
        "processes": rlimit(libc::RLIMIT_NPROC),
        "cpu_seconds": rlimit(libc::RLIMIT_CPU),
        "core": rlimit(libc::RLIMIT_CORE),
        "no_new_privs": status.contains("NoNewPrivs:\t1"),
        // SAFETY: getpgrp has no preconditions.
        "leads_group": unsafe { libc::getpgrp() } as u32 == pid,
        "methods": [],
        "scripts_disabled": false,
    });
    let record = |facts: &Value| {
        std::fs::write(dir.join(format!("facts-{pid}")), facts.to_string()).unwrap();
    };
    record(&facts);
    let busy = dir.join("busy");
    if std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&busy)
        .is_err()
    {
        std::fs::write(dir.join("overlap"), "").unwrap();
    }
    if mode != "open" {
        filter_self();
    }
    // SAFETY: the launcher wires the debugging pipe to descriptors 3 and 4.
    let (mut input, mut output) = unsafe {
        (
            std::io::BufReader::new(std::fs::File::from_raw_fd(3)),
            std::fs::File::from_raw_fd(4),
        )
    };
    loop {
        let mut message = vec![];
        if input.read_until(0, &mut message).unwrap() == 0 {
            std::process::exit(0);
        }
        message.pop();
        let request: Value = serde_json::from_slice(&message).unwrap();
        let method = request["method"].as_str().unwrap().to_owned();
        facts["methods"].as_array_mut().unwrap().push(json!(method));
        if method == "Emulation.setScriptExecutionDisabled" {
            facts["scripts_disabled"] = request["params"]["value"].clone();
        }
        if method == "Emulation.setDeviceMetricsOverride" {
            facts["screen"] = request["params"].clone();
        }
        if method == "Page.setDocumentContent" {
            facts["document"] = request["params"]["html"].clone();
        }
        if method == "Page.captureScreenshot" {
            facts["shot"] = request["params"].clone();
        }
        record(&facts);
        let result = match method.as_str() {
            "Target.createTarget" => json!({"targetId":"page"}),
            "SystemInfo.getProcessInfo" => json!({"processInfo":[
                {"type":"browser","id":pid,"cpuTime":0.0},
                {"type":"renderer","id":pid,"cpuTime":0.0},
            ]}),
            "Target.attachToTarget" => json!({"sessionId":"session"}),
            "Page.getFrameTree" => json!({"frameTree":{"frame":{"id":"frame"}}}),
            // A page 130 pixels wider than its screen and 5000 pixels long,
            // or whatever the mode says.
            "Page.getLayoutMetrics" => json!({"cssContentSize":{
                "x":0,"y":0,
                "width":facts["screen"]["width"].as_f64().unwrap() + if mode == "fits" { 0. } else { 130.5 },
                "height":if mode == "fits" { 10. } else { 5000. },
            }}),
            "Page.captureScreenshot" => {
                if mode == "hungry" {
                    let held = vec![1u8; 128 * 1024 * 1024];
                    std::thread::sleep(Duration::from_secs(60));
                    drop(held);
                }
                if mode == "stuck_later" && launch > 0 {
                    std::thread::sleep(Duration::from_secs(60));
                }
                std::thread::sleep(Duration::from_millis(150));
                // A header for the size asked for, in device pixels.
                let scale = facts["screen"]["deviceScaleFactor"].as_u64().unwrap() as u32;
                let side = |name: &str| {
                    let css = request["params"]["clip"][name]
                        .as_u64()
                        .or(facts["screen"][name].as_u64())
                        .unwrap() as u32;
                    (css * if mode == "oversize" { 3 } else { scale }).to_be_bytes()
                };
                let mut picture = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
                picture.extend(side("width"));
                picture.extend(side("height"));
                picture.resize(2000, 0);
                json!({"data":STANDARD.encode(picture)})
            }
            _ => json!({}),
        };
        let mut reply = json!({"id":request["id"],"result":result});
        if !request["sessionId"].is_null() {
            reply["sessionId"] = request["sessionId"].clone();
        }
        let mut bytes = reply.to_string().into_bytes();
        bytes.push(0);
        output.write_all(&bytes).unwrap();
        if method == "Browser.close" {
            let _ = std::fs::remove_file(&busy);
            std::process::exit(0);
        }
    }
}
