use std::{env, process::ExitCode};

const HELP: &str = concat!(
    "Hoot — ",
    env!("CARGO_PKG_DESCRIPTION"),
    "

Usage: hoot [OPTIONS]

  -h, --help       Show this help
  -V, --version    Show the version

This preview only supports help and version output."
);

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => println!("{HELP}"),
        [arg] if arg == "-h" || arg == "--help" => println!("{HELP}"),
        [arg] if arg == "-V" || arg == "--version" => {
            println!("hoot {}", env!("CARGO_PKG_VERSION"))
        }
        _ => {
            eprintln!("Unsupported arguments. Run 'hoot --help' for usage.");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}
