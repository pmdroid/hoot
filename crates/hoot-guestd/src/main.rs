//! Entry point of `hoot-guestd` inside the sandbox VM.
//!
//! The daemon opens the virtio-serial control device, serves one host
//! session at a time and reopens the device when a session ends. It refuses
//! to start when commands would run as root or when anyone but root could
//! open the control device, unless a flag meant for development says so.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use hoot_guestd::{Daemon, DaemonConfig, SessionEnd, device};
use hoot_sandbox_protocol::PORT_NAME;

mod outbound;

const USAGE: &str =
    "usage: hoot-guestd --run-as UID:GID [--device PATH] [--workspace DIR] [--home DIR]
                   [--max-output-bytes N] [--max-timeout-secs N] [--max-concurrent N]
                   [--allow-root-workloads] [--insecure-device-permissions]";

struct Options {
    device: PathBuf,
    config: DaemonConfig,
    allow_root: bool,
    check_device: bool,
}

fn parse(args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut options = Options {
        device: PathBuf::from(format!("/dev/virtio-ports/{PORT_NAME}")),
        config: DaemonConfig::default(),
        allow_root: false,
        check_device: true,
    };
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--device" => options.device = PathBuf::from(value("--device")?),
            "--workspace" => options.config.workspace = PathBuf::from(value("--workspace")?),
            "--home" => options.config.home = Some(PathBuf::from(value("--home")?)),
            "--run-as" => {
                let text = value("--run-as")?;
                let (uid, gid) = text.split_once(':').ok_or("--run-as takes UID:GID")?;
                let uid = uid.parse().map_err(|_| "invalid uid")?;
                let gid = gid.parse().map_err(|_| "invalid gid")?;
                options.config.run_as = Some((uid, gid));
            }
            "--max-output-bytes" => {
                options.config.limits.max_output_limit = value("--max-output-bytes")?
                    .parse()
                    .map_err(|_| "invalid --max-output-bytes")?;
            }
            "--max-timeout-secs" => {
                let secs: u64 = value("--max-timeout-secs")?
                    .parse()
                    .map_err(|_| "invalid --max-timeout-secs")?;
                options.config.limits.max_timeout_ms = secs.saturating_mul(1000);
            }
            "--max-concurrent" => {
                options.config.limits.max_concurrent = value("--max-concurrent")?
                    .parse()
                    .map_err(|_| "invalid --max-concurrent")?;
            }
            "--allow-root-workloads" => options.allow_root = true,
            "--insecure-device-permissions" => options.check_device = false,
            "--help" | "-h" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    match options.config.run_as {
        Some((0, _)) | Some((_, 0)) if !options.allow_root => {
            return Err("--run-as must name an unprivileged user and group".into());
        }
        None if !options.allow_root => {
            return Err(format!("--run-as is required\n{USAGE}"));
        }
        _ => {}
    }
    if options.config.limits.max_concurrent == 0 || options.config.limits.max_timeout_ms == 0 {
        return Err("the limits must allow at least one command".into());
    }
    Ok(options)
}

/// `hoot-guestd edit --workspace DIR PATCH_JSON`, run by the daemon as the
/// workload account. Prints one edit outcome as JSON and never opens the
/// control device.
fn edit(mut args: impl Iterator<Item = String>) -> ExitCode {
    let (Some(flag), Some(workspace), Some(patch), None) =
        (args.next(), args.next(), args.next(), args.next())
    else {
        eprintln!("usage: hoot-guestd edit --workspace DIR PATCH_JSON");
        return ExitCode::from(2);
    };
    if flag != "--workspace" {
        eprintln!("usage: hoot-guestd edit --workspace DIR PATCH_JSON");
        return ExitCode::from(2);
    }
    let outcome = hoot_guestd::edit::run(std::path::Path::new(&workspace), &patch);
    match serde_json::to_string(&outcome) {
        Ok(text) => println!("{text}"),
        Err(_) => return ExitCode::FAILURE,
    }
    ExitCode::from(hoot_guestd::edit::exit_code(&outcome))
}

/// `hoot-guestd fs --workspace DIR REQUEST_JSON`, run by the daemon as the
/// workload account. Reads, lists or searches files, prints one outcome as
/// JSON and never opens the control device.
fn fs(mut args: impl Iterator<Item = String>) -> ExitCode {
    let (Some(flag), Some(workspace), Some(request), None) =
        (args.next(), args.next(), args.next(), args.next())
    else {
        eprintln!("usage: hoot-guestd fs --workspace DIR REQUEST_JSON");
        return ExitCode::from(2);
    };
    if flag != "--workspace" {
        eprintln!("usage: hoot-guestd fs --workspace DIR REQUEST_JSON");
        return ExitCode::from(2);
    }
    let outcome = hoot_guestd::fs::run(std::path::Path::new(&workspace), &request);
    match serde_json::to_string(&outcome) {
        Ok(text) => println!("{text}"),
        Err(_) => return ExitCode::FAILURE,
    }
    ExitCode::from(hoot_guestd::fs::exit_code(&outcome))
}

/// `hoot-guestd seed --workspace DIR --staging FILE STEP_JSON`, run by the
/// daemon as the workload account. Stages or unpacks a seed archive, prints
/// one outcome as JSON and never opens the control device.
fn seed(args: impl Iterator<Item = String>) -> ExitCode {
    const USAGE: &str = "usage: hoot-guestd seed --workspace DIR --staging FILE STEP_JSON";
    let args: Vec<String> = args.collect();
    let [flag, workspace, staging_flag, staging, step] = args.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if flag != "--workspace" || staging_flag != "--staging" {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let outcome = hoot_guestd::seed::run(
        std::path::Path::new(workspace),
        std::path::Path::new(staging),
        step,
    );
    match serde_json::to_string(&outcome) {
        Ok(text) => println!("{text}"),
        Err(_) => return ExitCode::FAILURE,
    }
    ExitCode::from(hoot_guestd::seed::exit_code(&outcome))
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().map(String::as_str) == Some(hoot_sandbox_protocol::edit::EDIT_COMMAND) {
        args.next();
        return edit(args);
    }
    if args.peek().map(String::as_str) == Some(hoot_sandbox_protocol::seed::SEED_COMMAND) {
        args.next();
        return seed(args);
    }
    if args.peek().map(String::as_str) == Some(hoot_sandbox_protocol::fs::FS_COMMAND) {
        args.next();
        return fs(args);
    }
    if args.peek().map(String::as_str) == Some(hoot_sandbox_protocol::fs::EXPORT_COMMAND) {
        use std::io::Write;
        args.next();
        let args: Vec<_> = args.collect();
        let [flag, workspace, request] = args.as_slice() else {
            return ExitCode::FAILURE;
        };
        if flag == "--workspace"
            && let Some(bytes) = hoot_guestd::fs::export(std::path::Path::new(workspace), request)
            && std::io::stdout().lock().write_all(&bytes).is_ok()
        {
            return ExitCode::SUCCESS;
        }
        return ExitCode::FAILURE;
    }
    daemon(args)
}

#[tokio::main]
async fn daemon(args: impl Iterator<Item = String>) -> ExitCode {
    let options = match parse(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("hoot-guestd: {message}");
            return ExitCode::from(2);
        }
    };
    let daemon = Daemon::new(options.config);
    outbound::start().await;
    let preview = daemon.clone();
    tokio::spawn(async move {
        let path = PathBuf::from(format!(
            "/dev/virtio-ports/{}",
            hoot_sandbox_protocol::preview::PORT
        ));
        if let Ok(file) = device::open_device(&path, true) {
            while let Ok(stream) = device::session_stream(&file) {
                let _ = preview.serve_preview(stream).await;
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    });
    eprintln!("hoot-guestd: instance {} starting", daemon.instance());
    let device = loop {
        match device::open_device(&options.device, options.check_device) {
            Ok(device) => break device,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                // Fail closed: a control device that workloads could open is
                // never served.
                eprintln!("hoot-guestd: refusing the control device: {error}");
                return ExitCode::FAILURE;
            }
            Err(error) => {
                eprintln!("hoot-guestd: cannot open the control device: {error}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    };
    loop {
        let stream = match device::session_stream(&device) {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("hoot-guestd: cannot use the control device: {error}");
                return ExitCode::FAILURE;
            }
        };
        match daemon.serve(stream).await {
            SessionEnd::Closed => {}
            SessionEnd::Failed(reason) => eprintln!("hoot-guestd: session closed: {reason}"),
        }
        // While no host is connected the port reads as closed at once, so
        // wait a little before the next session.
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> impl Iterator<Item = String> {
        list.iter()
            .map(|arg| arg.to_string())
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn root_workloads_need_an_explicit_flag() {
        assert!(parse(args(&[])).is_err());
        assert!(parse(args(&["--run-as", "0:0"])).is_err());
        assert!(parse(args(&["--run-as", "1000:0"])).is_err());
        let options = parse(args(&["--run-as", "1000:1000"])).unwrap();
        assert_eq!(options.config.run_as, Some((1000, 1000)));
        assert!(options.check_device);
        assert!(parse(args(&["--allow-root-workloads"])).is_ok());
    }

    #[test]
    fn limits_are_parsed() {
        let options = parse(args(&[
            "--run-as",
            "1000:1000",
            "--max-timeout-secs",
            "5",
            "--max-output-bytes",
            "4096",
            "--max-concurrent",
            "1",
            "--home",
            "/home/sandbox",
        ]))
        .unwrap();
        assert_eq!(
            options.config.home.as_deref(),
            Some(std::path::Path::new("/home/sandbox"))
        );
        assert_eq!(options.config.limits.max_timeout_ms, 5000);
        assert_eq!(options.config.limits.max_output_limit, 4096);
        assert_eq!(options.config.limits.max_concurrent, 1);
        assert!(parse(args(&["--run-as", "1:1", "--max-concurrent", "0"])).is_err());
        assert!(parse(args(&["--bogus"])).is_err());
    }
}
